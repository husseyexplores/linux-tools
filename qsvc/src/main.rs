#![forbid(unsafe_code)]

mod app;
mod bus;
mod fmt;
mod journal;
mod theme;
mod ui;

use anyhow::{Context, Result};
use app::{App, External, ScopeFilter};
use bus::{Details, Outcome, Scope, Unit};
use clap::Parser;
use crossterm::{
    event::{self, Event, KeyEvent, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Fast terminal systemd manager: units, live journal, one-key actions.
#[derive(Parser)]
#[command(name = "qsvc", version)]
struct Cli {
    /// Open this unit's journal right away (name, name without .service, or prefix)
    unit: Option<String>,
    /// Only user units
    #[arg(long, conflicts_with = "system")]
    user: bool,
    /// Only system units
    #[arg(long)]
    system: bool,
    /// Disable colors (also honors NO_COLOR)
    #[arg(long)]
    no_color: bool,
}

pub enum Ev {
    Key(KeyEvent),
    Resize,
    Bus(Scope, zbus::blocking::Connection),
    BusDown(Scope, String),
    /// Units of one scope; the bool is false while unit file states are still loading.
    Units(Scope, Vec<Unit>, bool),
    JobDone(Scope, String, String),
    Toast(String, bool),
    Done(app::Pending, Outcome),
    Details(u64, Scope, String, std::result::Result<Details, String>),
    JLines(u64, Vec<journal::Line>),
    JEnd(u64),
    JNotes(u64, Vec<String>),
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = nix::unistd::geteuid().is_root();
    let mono = cli.no_color || std::env::var_os("NO_COLOR").is_some();
    let scope_f = if cli.user {
        ScopeFilter::User
    } else if cli.system {
        ScopeFilter::System
    } else {
        ScopeFilter::All
    };
    if root && cli.user {
        anyhow::bail!("--user needs your own login, not root");
    }

    let (tx, rx) = mpsc::channel();
    // Bus connections and the first ListUnits run in the background; the first frame
    // draws before they finish.
    bus::watch(Scope::System, tx.clone());
    if !root {
        bus::watch(Scope::User, tx.clone());
    }
    let input = Input::start(tx.clone());
    let mut app = App::new(tx, root, mono, scope_f, cli.unit);
    run(&mut app, &rx, &input)
}

/// Reads terminal input on its own thread, so the main loop can sleep on one channel.
/// It can be paused while another program (editor, password prompt) owns the terminal.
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
            if let Some(job) = app.external.take() {
                if matches!(job, External::Sudo) {
                    restore();
                    return Err(sudo_exec()).context("failed to run sudo");
                }
                input.pause();
                restore();
                external(app, job);
                setup()?;
                term.clear()?;
                input.resume();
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
                app.event(ev);
                // Drain the backlog before the next frame: one redraw per burst.
                while let Ok(ev) = rx.try_recv() {
                    app.event(ev);
                    if app.quit || app.external.is_some() {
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

fn sudo_exec() -> io::Error {
    match std::env::current_exe() {
        Ok(exe) => Command::new("sudo").arg("--").arg(exe).args(std::env::args_os().skip(1)).exec(),
        Err(e) => e,
    }
}

fn external(app: &mut App, job: External) {
    match job {
        External::Edit(scope, unit) => {
            let mut cmd = if scope == Scope::System && !app.root {
                let mut c = Command::new("sudo");
                c.arg("systemctl");
                c
            } else {
                Command::new("systemctl")
            };
            if scope == Scope::User {
                cmd.arg("--user");
            }
            cmd.args(["edit", "--", &unit]);
            match cmd.status() {
                Ok(s) if s.success() => app.toast(format!("{unit}: edited"), false),
                Ok(_) => app.toast(format!("{unit}: edit cancelled or failed"), true),
                Err(e) => app.toast(format!("cannot run systemctl edit: {e}"), true),
            }
        }
        External::Auth(p) => {
            eprintln!("qsvc: {} needs authentication.", p.label());
            match tty_agent() {
                Ok(mut agent) => {
                    app.dispatch_blocking(p);
                    let _ = agent.kill();
                    let _ = agent.wait();
                }
                Err(e) => {
                    app.toast(format!("cannot start pkttyagent: {e}"), true);
                    app.mode = app::Mode::SudoAsk(format!("{}: no polkit agent available", p.label()));
                }
            }
        }
        External::Qlog(scope, unit) => {
            let Some(exe) = app.qlog.clone() else { return };
            let flag = if scope == Scope::User { "--user" } else { "--system" };
            if let Err(e) = Command::new(exe).args([flag, "--", &unit]).status() {
                app.toast(format!("cannot run qlog: {e}"), true);
            }
        }
        External::Sudo => {}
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
