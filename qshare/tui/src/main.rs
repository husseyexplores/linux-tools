#![forbid(unsafe_code)]

mod app;
mod job;
mod theme;
mod ui;

use anyhow::{bail, Context, Result};
use app::{Act, App, External, View, VIEWS};
use qshare_core::{client, conf, doctor, server, service, sys};
use std::{
    io::{Read as _, Write as _},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
};
use clap::Parser;
use crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::{io, path::PathBuf, time::Instant};

const SMB_CONF: &str = "/etc/samba/smb.conf";
const FSTAB: &str = "/etc/fstab";

/// Samba without the hand-editing: share folders, Samba users, who's connected, a doctor that
/// explains what's broken, and mounting other machines' shares (now or at boot).
#[derive(Parser)]
#[command(name = "qshare", version)]
struct Cli {
    /// Start in this view: shares, users, status, doctor, network, mounts
    view: Option<String>,
    /// Print what the doctor finds
    #[arg(long)]
    doctor: bool,
    /// Print the shares
    #[arg(long)]
    list: bool,
    /// Print SMB mounts and fstab entries
    #[arg(long)]
    mounts: bool,
    /// Find SMB servers on the network and print them
    #[arg(long)]
    scan: bool,
    /// Share a folder (name from --name, or the folder's name)
    #[arg(long, value_name = "FOLDER")]
    add: Option<String>,
    /// Change a share (with the options below)
    #[arg(long, value_name = "SHARE")]
    set: Option<String>,
    /// Stop sharing (the folder itself stays)
    #[arg(long, value_name = "SHARE")]
    remove: Option<String>,
    /// Share name for --add, or a new name for --set
    #[arg(long)]
    name: Option<String>,
    /// Folder for --set
    #[arg(long)]
    path: Option<String>,
    #[arg(long)]
    comment: Option<String>,
    #[arg(long, conflicts_with = "read_only")]
    writable: bool,
    #[arg(long)]
    read_only: bool,
    /// Anyone on the network, no password
    #[arg(long, conflicts_with = "no_guest")]
    guest: bool,
    #[arg(long)]
    no_guest: bool,
    /// Who may log in, comma separated ("" for every Samba user)
    #[arg(long, value_name = "LIST")]
    users: Option<String>,
    /// Not listed when browsing (reachable by name)
    #[arg(long, conflicts_with = "visible")]
    hidden: bool,
    #[arg(long)]
    visible: bool,
    /// Use another smb.conf (a copy to try things on)
    #[arg(long, value_name = "FILE")]
    conf: Option<PathBuf>,
    /// Use another fstab
    #[arg(long, value_name = "FILE")]
    fstab: Option<PathBuf>,
    /// Disable colors (also honors NO_COLOR)
    #[arg(long)]
    no_color: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mono = cli.no_color || std::env::var_os("NO_COLOR").is_some();
    let abs = |p: &PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone());
    let conf_path = cli.conf.as_ref().map(abs).unwrap_or_else(|| PathBuf::from(SMB_CONF));
    let live = cli.conf.as_ref().is_none_or(|c| std::fs::canonicalize(c).ok() == std::fs::canonicalize(SMB_CONF).ok());
    let fstab_path = cli.fstab.as_ref().map(abs).unwrap_or_else(|| PathBuf::from(FSTAB));
    let live_fstab = cli.fstab.as_ref().is_none_or(|c| std::fs::canonicalize(c).ok() == std::fs::canonicalize(FSTAB).ok());
    let mut app = App::new(mono, conf_path, live, fstab_path, live_fstab);

    if cli.add.is_some() || cli.set.is_some() || cli.remove.is_some() {
        return edit(&cli, &mut app);
    }
    if cli.list {
        if let Some(e) = &app.conf_err {
            bail!("{e}");
        }
        for (s, p) in app.shares.iter().zip(&app.pstate) {
            let who = if s.guest { "guests".to_string() } else if s.users.is_empty() { "all users".into() } else { s.users.join(",") };
            let ok = match p {
                _ if s.printable || conf::is_special(&s.name) => "-".to_string(),
                server::PathState::Ok => "ok".to_string(),
                server::PathState::Missing => "missing: the folder doesn't exist".to_string(),
                server::PathState::Unmounted(at) => format!("missing: drive not mounted (nothing below {at})"),
                server::PathState::NotDir => "not a folder".to_string(),
                server::PathState::Denied(d, w, need) => format!("{w} lacks {need} on {d}"),
            };
            println!("{}\t{}\t{}\t{who}\t{ok}", s.name, s.path.as_deref().unwrap_or("-"), if s.writable { "rw" } else { "ro" });
        }
        return Ok(());
    }
    if cli.doctor {
        app.run_doctor();
        if app.findings.is_empty() {
            println!("All good: nothing to fix.");
        }
        for x in &app.findings {
            let m = match x.sev {
                doctor::Sev::Error => "✗",
                doctor::Sev::Warn => "!",
                doctor::Sev::Info => "i",
            };
            println!("{m} {}", x.title);
            for d in &x.detail {
                println!("    {d}");
            }
            if let Some((l, _)) = &x.fix {
                println!("    fix (in qshare, doctor view): {l}");
            }
        }
        return Ok(());
    }
    if cli.mounts {
        app.check_mounts();
        let n = app.mrows.iter().filter(|r| r.mounted.is_some()).count();
        let end = Instant::now() + std::time::Duration::from_secs(5);
        while app.health.len() < n && Instant::now() < end {
            if let Ok(ev) = app.rx.recv_timeout(std::time::Duration::from_millis(200)) {
                if let client::Ev::Health { mp, h } = ev {
                    app.health.insert(mp, h);
                }
            }
        }
        for r in &app.mrows {
            let state = match (&r.mounted, app.health.get(&r.mp)) {
                (Some(_), Some(h)) => format!("mounted {h:?}").to_lowercase(),
                (Some(_), None) => "mounted".into(),
                (None, _) if r.auto => "automount".into(),
                (None, _) => "not mounted".into(),
            };
            println!("{}\t{}\t{}\t{state}", r.src, r.mp, if r.entry.is_some() { "fstab" } else { "-" });
        }
        return Ok(());
    }
    if cli.scan {
        app.scan();
        while !app.scanning.is_empty() {
            match app.rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(ev) => app.event(ev),
                Err(_) => break,
            }
        }
        for h in &app.hosts {
            println!("{}\t{}\t{}{}", h.display(), h.addr, h.via.join(","), if h.local { "\tthis computer" } else { "" });
        }
        return Ok(());
    }

    if let Some(v) = &cli.view {
        match VIEWS.iter().find(|x| x.name().starts_with(&v.to_lowercase())) {
            Some(x) => app.go(*x),
            None => bail!("no view {v}: shares, users, status, doctor, network, mounts"),
        }
    } else if !app.conf_exists && app::has_smbd() {
        app.go(View::Doctor);
    }
    let r = run(&mut app);
    app.cleanup();
    r
}

/// --add / --set / --remove: the same edit as in the TUI, on the command line.
fn edit(cli: &Cli, app: &mut App) -> Result<()> {
    if let Some(e) = &app.conf_err {
        if app.conf_exists {
            bail!("{e}");
        }
    }
    let mut new = app.conf.clone();
    let label;
    if let Some(n) = &cli.remove {
        new.remove(n).map_err(anyhow::Error::msg)?;
        label = format!("removed [{n}]");
    } else {
        let old = cli.set.clone();
        let base = match &old {
            Some(n) => {
                let s = app.shares.iter().find(|s| s.name.eq_ignore_ascii_case(n)).ok_or_else(|| anyhow::anyhow!("no share [{n}]"))?;
                conf::Spec { name: s.name.clone(), path: s.path.clone().unwrap_or_default(), comment: s.comment.clone(), writable: s.writable, guest: s.guest, users: s.users.clone(), browseable: s.browseable }
            }
            None => {
                let p = std::fs::canonicalize(sys::expand(cli.add.as_deref().unwrap())).unwrap_or_else(|_| PathBuf::from(sys::expand(cli.add.as_deref().unwrap())));
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                conf::Spec { name, path: p.display().to_string(), browseable: true, users: if cli.guest { vec![] } else { vec![app.me.clone()] }, ..Default::default() }
            }
        };
        let mut s = base;
        if let Some(n) = &cli.name {
            s.name = n.clone();
        }
        if let Some(p) = &cli.path {
            s.path = sys::expand(p);
        }
        if let Some(c) = &cli.comment {
            s.comment = c.clone();
        }
        if cli.writable {
            s.writable = true;
        }
        if cli.read_only {
            s.writable = false;
        }
        if cli.guest {
            s.guest = true;
        }
        if cli.no_guest {
            s.guest = false;
        }
        if cli.hidden {
            s.browseable = false;
        }
        if cli.visible {
            s.browseable = true;
        }
        if let Some(u) = &cli.users {
            s.users = conf::split_list(u);
        }
        new.apply(old.as_deref(), &s).map_err(anyhow::Error::msg)?;
        if s.guest {
            if let Some(g) = new.global() {
                if !matches!(new.get(g, "maptoguest").map(|x| x.to_lowercase()).as_deref(), Some("bad user" | "bad password")) {
                    new.set(g, "maptoguest", Some("bad user"));
                }
            }
        }
        label = if old.is_some() { format!("[{}] saved", s.name) } else { format!("added [{}] → {}", s.name, s.path) };
    }
    match app.prepare_conf(&new, &label).map_err(anyhow::Error::msg)? {
        Act::Direct(p, t, l, ..) => {
            let bak = app::write_with_backup(&p, &t)?;
            println!("{l} (backup: {})", bak.display());
        }
        Act::Job(j) => {
            let j = j.prepare(&app.distro)?;
            let d = job::run_tty(&j, app.el);
            for p in &j.cleanup {
                let _ = std::fs::remove_file(p);
            }
            if !d.ok {
                bail!("{}", d.err);
            }
            println!("{label}");
        }
        Act::Svc(_) => {}
    }
    Ok(())
}

fn setup() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)
}

fn restore() {
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    let _ = disable_raw_mode();
}

fn run(app: &mut App) -> Result<()> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info)
    }));
    setup()?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    term.clear()?;
    let res = (|| -> Result<()> {
        loop {
            while let Ok(ev) = app.rx.try_recv() {
                app.event(ev);
            }
            if app.doctor_due {
                // Show "checking…" first; the checks take a moment.
                term.draw(|f| ui::draw(f, app))?;
            }
            app.tick();
            term.draw(|f| ui::draw(f, app))?;
            while let Ok((op, out)) = app.svc_rx.try_recv() {
                app.service_done(op, out);
            }
            if let Some(ext) = app.external.take() {
                // Hand the real terminal over: sudo, smbpasswd, mount.cifs or pkttyagent
                // ask for passwords themselves; qshare never sees them.
                restore();
                match ext {
                    External::Job(job) => {
                        let d = job::run_tty(&job, app.el);
                        setup()?;
                        term.clear()?;
                        app.finish(&job, d);
                    }
                    External::Auth(op) => {
                        eprintln!("qshare: {} {} needs authentication.", op.action.verb(), op.unit);
                        let out = match tty_agent() {
                            Ok(mut agent) => {
                                let out = match app.conn.as_ref() {
                                    Some(c) => service::run(c, &op),
                                    None => service::Outcome::Err("no D-Bus".into()),
                                };
                                let _ = agent.kill();
                                let _ = agent.wait();
                                match out {
                                    service::Outcome::NeedAuth => service::Outcome::Denied("no polkit agent could ask for a password".into()),
                                    o => o,
                                }
                            }
                            Err(e) => service::Outcome::Denied(format!("cannot start pkttyagent: {e}")),
                        };
                        setup()?;
                        term.clear()?;
                        app.svc_busy += 1;
                        app.service_done(op, out);
                    }
                    External::Reexec => {
                        app.cleanup();
                        return Err(sudo_exec()).context("failed to run sudo");
                    }
                }
                continue;
            }
            // Sleep until a key comes (or a message times out, or background work reports).
            let ready = match app.deadline() {
                Some(d) => event::poll(d.saturating_duration_since(Instant::now()))?,
                None => true,
            };
            if !ready {
                continue;
            }
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
                _ => {}
            }
            if app.quit {
                return Ok(());
            }
        }
    })();
    restore();
    res
}

/// Last resort: qshare again under sudo. Mounts then belong to root and ~ is /root.
fn sudo_exec() -> io::Error {
    match std::env::current_exe() {
        Ok(exe) => Command::new("sudo").arg("--").arg(exe).args(std::env::args_os().skip(1)).exec(),
        Err(e) => e,
    }
}

/// Starts a terminal polkit agent, as systemctl does, and waits until it is registered.
fn tty_agent() -> io::Result<std::process::Child> {
    let (mut r, w) = io::pipe()?;
    // The child must inherit the write end: clear close-on-exec on it.
    let fd = w.as_raw_fd();
    nix::fcntl::fcntl(fd, nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::empty())).map_err(io::Error::from)?;
    let child = Command::new("pkttyagent")
        .args(["--notify-fd", &fd.to_string(), "--fallback"])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn();
    drop(w);
    let child = child?;
    // pkttyagent closes the fd once it is registered (or exits on failure).
    let mut buf = [0u8; 16];
    let _ = r.read(&mut buf);
    let _ = io::stderr().flush();
    Ok(child)
}
