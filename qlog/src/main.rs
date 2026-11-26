#![forbid(unsafe_code)]

mod app;
mod fmt;
mod journal;
mod theme;
mod timespec;
mod ui;
mod unit;

use anyhow::{bail, Result};
use app::{App, External};
use clap::Parser;
use crossterm::{
    event::{self, Event, KeyEvent, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use journal::{Anchor, BootSel, Cmd, Files, Filter, Out, Pat, Scope, Side, UnitSel};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::{
    io::{self, Write},
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Fast terminal journal viewer: live, colored, filtered.
#[derive(Parser)]
#[command(name = "qlog", version)]
struct Cli {
    /// Show only this unit (nginx, nginx.service, a user unit, …)
    unit: Option<String>,
    /// Only the user journal (and treat UNIT as a user unit)
    #[arg(long, conflicts_with = "system")]
    user: bool,
    /// Only the system journal (and treat UNIT as a system unit)
    #[arg(long)]
    system: bool,
    /// Minimum priority: emerg, alert, crit, err, warning, notice, info, debug or 0-7
    #[arg(short, long)]
    priority: Option<String>,
    /// Only this boot: 0 is the current one, -1 the one before, or a boot id
    #[arg(short, long, num_args = 0..=1, default_missing_value = "0", allow_hyphen_values = true)]
    boot: Option<String>,
    /// Start time: -1h, today, yesterday, 10:30, 2026-11-25 14:00
    #[arg(short = 'S', long, allow_hyphen_values = true)]
    since: Option<String>,
    /// End time, same forms as --since
    #[arg(short = 'U', long, allow_hyphen_values = true)]
    until: Option<String>,
    /// Kernel messages only
    #[arg(short, long)]
    kernel: bool,
    /// Only entries containing this text (case-insensitive unless it has capitals)
    #[arg(short, long)]
    grep: Option<String>,
    /// Disable colors (also honors NO_COLOR)
    #[arg(long)]
    no_color: bool,
    /// Print the last N matching lines and exit, without the full-screen view
    #[arg(short = 'n', long, value_name = "N")]
    print: Option<usize>,
}

pub enum Ev {
    Key(KeyEvent),
    Resize,
    J(Out),
    Units(Vec<(Scope, String)>),
    Boots(Vec<journal::Boot>),
    Unit(unit::State),
}

fn prio(s: &str) -> Result<u8> {
    const N: [&str; 8] = ["emerg", "alert", "crit", "err", "warning", "notice", "info", "debug"];
    if let Ok(n) = s.parse::<u8>() {
        if n <= 7 {
            return Ok(n);
        }
    }
    let s = s.to_ascii_lowercase();
    let s = match s.as_str() {
        "error" => "err",
        "warn" => "warning",
        "critical" => "crit",
        "emergency" => "emerg",
        x => x,
    };
    match N.iter().position(|&x| x == s) {
        Some(i) => Ok(i as u8),
        None => bail!("unknown priority \"{s}\": use emerg, alert, crit, err, warning, notice, info, debug or 0-7"),
    }
}

/// An executable on PATH or in ~/.local/bin (hotkey launchers often have a short PATH).
pub fn find_exe(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(h).join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mono = cli.no_color || std::env::var_os("NO_COLOR").is_some();
    let files = if cli.user {
        Files::User
    } else if cli.system {
        Files::System
    } else {
        Files::All
    };
    let tz = jiff::tz::TimeZone::system();
    let now = jiff::Timestamp::now();
    let time = |s: &Option<String>| -> Result<Option<u64>> {
        match s {
            None => Ok(None),
            Some(s) => match timespec::parse(s, now, &tz) {
                Some(t) => Ok(Some(t)),
                None => bail!("can't read the time \"{s}\" (try -1h, today, 10:30, 2026-11-25 14:00)"),
            },
        }
    };
    let filter = Filter {
        unit: cli.unit.as_deref().map(|u| UnitSel {
            name: app::unit_name(u),
            scope: if cli.user {
                Some(Scope::User)
            } else if cli.system {
                Some(Scope::System)
            } else {
                None
            },
        }),
        prio: cli.priority.as_deref().map(prio).transpose()?,
        boot: cli.boot.as_deref().map(|b| match b.parse::<i32>() {
            Ok(n) if n <= 0 => BootSel::Offset(n),
            _ => BootSel::Id(b.replace('-', "")),
        }),
        since: time(&cli.since)?,
        until: time(&cli.until)?,
        kernel: cli.kernel,
        grep: cli.grep.as_deref().and_then(Pat::new),
    };

    let (tx, rx) = mpsc::channel();
    let (ctx, crx) = mpsc::channel();
    journal::spawn(files, tx.clone(), crx);

    if let Some(n) = cli.print {
        return print(n, filter, &ctx, &rx);
    }

    journal::meta(files, tx.clone());
    let (utx, urx) = mpsc::channel();
    unit::spawn(tx.clone(), urx);
    let banner = files != Files::User && journal::system_hidden();
    let input = Input::start(tx);
    let mut app = App::new(ctx, utx, mono, filter, banner);
    run(&mut app, &rx, &input)
}

/// --print: the last N lines, oldest first, like `journalctl -n N`.
fn print(n: usize, filter: Filter, tx: &Sender<Cmd>, rx: &Receiver<Ev>) -> Result<()> {
    let _ = tx.send(Cmd::Reset { gen: 1, filter, anchor: Anchor::Tail, page: n.max(1) });
    let mut chunks = Vec::new();
    loop {
        match rx.recv()? {
            Ev::J(Out::Fetched { side: Side::Older, entries, done, .. }) => {
                chunks.push(entries);
                if done {
                    break;
                }
            }
            Ev::J(Out::Note(m)) => eprintln!("qlog: {m}"),
            _ => {}
        }
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    for e in chunks.iter().rev().flatten().take(n) {
        let ind = " ".repeat(e.time.len() + e.ident.len() + 3);
        for (i, l) in e.lines().enumerate() {
            let r = if i == 0 { writeln!(out, "{} {}: {l}", e.time, e.ident) } else { writeln!(out, "{ind}{l}") };
            if r.is_err() {
                return Ok(()); // closed pipe (| head)
            }
        }
    }
    let _ = out.flush();
    Ok(())
}

/// Reads terminal input on its own thread, so the main loop can sleep on one channel.
/// It can be paused while another program (qsvc) owns the terminal.
struct Input {
    paused: Arc<AtomicBool>,
    idle: Receiver<()>,
    handle: thread::Thread,
}

impl Input {
    fn start(tx: Sender<Ev>) -> Self {
        let paused = Arc::new(AtomicBool::new(false));
        let (itx, irx) = mpsc::channel();
        let p = paused.clone();
        let h = thread::spawn(move || loop {
            if p.load(Ordering::Acquire) {
                let _ = itx.send(());
                while p.load(Ordering::Acquire) {
                    thread::park();
                }
                continue;
            }
            // poll() never consumes input, so a pause between poll and read is safe.
            match event::poll(Duration::from_millis(250)) {
                Ok(true) if !p.load(Ordering::Acquire) => {
                    let ev = match event::read() {
                        Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => Ev::Key(k),
                        Ok(Event::Resize(..)) => Ev::Resize,
                        Ok(_) => continue,
                        Err(_) => return,
                    };
                    if tx.send(ev).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(_) => return,
            }
        });
        Input { paused, idle: irx, handle: h.thread().clone() }
    }

    fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        let _ = self.idle.recv_timeout(Duration::from_secs(1));
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::Release);
        self.handle.unpark();
    }
}

fn setup() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)
}

fn restore() {
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    let _ = disable_raw_mode();
}

fn event(app: &mut App, ev: Ev) {
    match ev {
        Ev::Key(k) => app.key(k),
        Ev::Resize => {}
        Ev::J(o) => app.event_journal(o),
        Ev::Units(u) => app.units = Some(u),
        Ev::Boots(b) => app.boots = Some(b),
        Ev::Unit(s) => {
            if app.filter.unit.as_ref().is_some_and(|u| u.name == s.name) {
                app.unit_state = Some(s);
            }
        }
    }
}

fn run(app: &mut App, rx: &Receiver<Ev>, input: &Input) -> Result<()> {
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
            app.tick();
            term.draw(|f| ui::draw(f, app))?;
            if let Some(text) = app.copy.take() {
                // OSC 52: the terminal puts it on the clipboard (alacritty, kitty, ghostty, foot…).
                let b = fmt::base64(&text.as_bytes()[..text.len().min(100_000)]);
                let mut out = io::stdout();
                let _ = write!(out, "\x1b]52;c;{b}\x07");
                let _ = out.flush();
            }
            if let Some(External::Qsvc(args)) = app.external.take() {
                if let Some(exe) = app.qsvc.clone() {
                    input.pause();
                    restore();
                    if let Err(e) = Command::new(exe).args(&args).status() {
                        app.toast(format!("cannot run qsvc: {e}"), true);
                    }
                    setup()?;
                    term.clear()?;
                    input.resume();
                }
                continue;
            }
            // Sleep until something happens; nothing polls while idle.
            let ev = match app.deadline() {
                Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(ev) => Some(ev),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return Ok(()),
                },
                None => Some(rx.recv()?),
            };
            if let Some(ev) = ev {
                event(app, ev);
                // Drain the backlog before the next frame: one redraw per burst.
                let t0 = Instant::now();
                while let Ok(ev) = rx.try_recv() {
                    event(app, ev);
                    if app.quit || app.external.is_some() || t0.elapsed() > Duration::from_millis(30) {
                        break;
                    }
                }
            }
            if app.quit {
                return Ok(());
            }
        }
    })();
    restore();
    res
}
