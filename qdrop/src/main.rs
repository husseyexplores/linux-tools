// qdropd: the background process with the window. Started by `qdrop` (or at login), it stays
// hidden until shown; the HTTP server runs only while the window is visible.
#![forbid(unsafe_code)]

mod config;
mod http;
mod net;
mod pages;
mod server;
mod share;
mod theme;
mod ui;
mod util;
mod xwin;
mod zip;

use rustix::event::{PollFd, PollFlags, Timespec};
use std::io::Read;
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use x11rb::connection::Connection;

pub fn sock_name() -> String {
    format!("qdrop-{}", rustix::process::getuid().as_raw())
}

/// Leftovers of a crash or a kill: partial uploads (only ever ours: ".qdrop-<hex>.part") and
/// clipboard images.
fn clean_stale(save_dir: &std::path::Path) {
    if let Ok(rd) = std::fs::read_dir(save_dir) {
        for e in rd.flatten() {
            let n = e.file_name();
            let b = n.as_bytes();
            if b.starts_with(b".qdrop-") && b.ends_with(b".part") && b.len() == 7 + 16 + 5 {
                if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(config::runtime_dir()) {
        for e in rd.flatten() {
            if e.file_name().as_bytes().ends_with(b".png") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn handle_command(ui: &mut ui::Ui, msg: &[u8]) -> xwin::Res<()> {
    let mut parts = msg.split(|&b| b == 0);
    let cmd = parts.next().unwrap_or(b"");
    crate::dbg_log!("command {:?}", String::from_utf8_lossy(cmd));
    match cmd {
        b"show" => ui.show()?,
        b"hide" => ui.hide()?,
        b"toggle" | b"" => ui.toggle()?,
        b"quit" => ui.quit = true,
        b"reload" => ui.reload_config()?,
        b"share" => {
            let paths: Vec<PathBuf> = parts
                .filter(|p| !p.is_empty())
                .map(|p| PathBuf::from(std::ffi::OsStr::from_bytes(p)))
                .filter(|p| p.is_absolute())
                .collect();
            ui.show()?;
            ui.add_paths(paths);
        }
        b"text" => {
            let t = parts.next().unwrap_or(b"");
            ui.show()?;
            ui.add_text(String::from_utf8_lossy(t).into_owned());
        }
        _ => {}
    }
    Ok(())
}

/// Commands from the `qdrop` client. Only the same user may send them (checked with
/// SO_PEERCRED: abstract sockets have no file permissions).
fn read_control(ui: &mut ui::Ui, l: &UnixListener) -> xwin::Res<()> {
    loop {
        let (mut s, _) = match l.accept() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(_) => return Ok(()),
        };
        let me = rustix::process::getuid().as_raw();
        match rustix::net::sockopt::socket_peercred(&s) {
            Ok(c) if c.uid.as_raw() == me => {}
            _ => continue,
        }
        let _ = s.set_nonblocking(false);
        let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(500)));
        let mut msg = Vec::new();
        if (&mut s).take(4 << 20).read_to_end(&mut msg).is_err() {
            continue;
        }
        handle_command(ui, &msg)?;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: qdropd [--show]\nThe qdrop background process. Use the `qdrop` command to show/hide it.");
        return;
    }
    if args.first().map(|s| s.as_str()) == Some("--headless") {
        return headless(&args[1..]);
    }
    let show = args.iter().any(|a| a == "--show");

    // One daemon per user: the abstract socket name is the lock.
    let addr = SocketAddr::from_abstract_name(sock_name().as_bytes()).expect("socket name");
    let listener = match UnixListener::bind_addr(&addr) {
        Ok(l) => l,
        Err(_) => {
            if show {
                if let Ok(mut s) = UnixStream::connect_addr(&addr) {
                    let _ = std::io::Write::write_all(&mut s, b"show");
                }
            }
            return;
        }
    };
    listener.set_nonblocking(true).expect("nonblocking");

    let cfg = config::load();
    clean_stale(&cfg.save_dir);
    let (tx, rx) = std::sync::mpsc::channel();
    let (wake_tx, wake_rx) = UnixStream::pair().expect("socketpair");
    wake_tx.set_nonblocking(true).ok();
    wake_rx.set_nonblocking(true).ok();
    let notify = server::Notify { tx, wake: Arc::new(wake_tx) };
    let shares = share::new_shares();
    let mut ui = match ui::Ui::new(cfg, notify, shares) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("qdropd: {e}");
            std::process::exit(1);
        }
    };
    if show {
        if let Err(e) = ui.show() {
            eprintln!("qdropd: {e}");
        }
    }
    if let Err(e) = run(&mut ui, &listener, &rx, &wake_rx) {
        crate::dbg_log!("exit: {e}");
    }
    let _ = ui.hide();
    let _ = ui.x.conn.flush();
}

fn run(
    ui: &mut ui::Ui,
    listener: &UnixListener,
    rx: &std::sync::mpsc::Receiver<server::Event>,
    wake_rx: &UnixStream,
) -> xwin::Res<()> {
    let mut pending: Option<x11rb::protocol::Event> = None;
    loop {
        if let Some(ev) = pending.take() {
            ui.handle_x_event(ev)?;
        }
        while let Some(ev) = ui.x.conn.poll_for_event()? {
            ui.handle_x_event(ev)?;
        }
        while let Ok(ev) = rx.try_recv() {
            ui.on_event(ev)?;
        }
        let mut sink = [0u8; 256];
        while matches!((&*wake_rx).read(&mut sink), Ok(n) if n > 0) {}
        read_control(ui, listener)?;
        if ui.quit {
            return Ok(());
        }
        if let Some(t) = ui.theme.as_mut() {
            if t.reload_at > 0 && util::now_ms() >= t.reload_at {
                t.reload_at = 0;
                ui.reload_theme()?;
            }
        }
        let next = ui.tick()?;
        if ui.need_redraw && ui.visible {
            ui.prepare_frame();
            ui.redraw()?;
        } else if ui.need_border && ui.visible {
            ui.redraw_border()?;
        }
        ui.x.conn.flush()?;
        // replies read during the work above may have queued events: handle them before sleeping
        if let Some(ev) = ui.x.conn.poll_for_event()? {
            pending = Some(ev);
            continue;
        }
        let now = util::now_ms();
        let mut deadline = next;
        if let Some(t) = &ui.theme {
            if t.reload_at > 0 && (deadline == 0 || t.reload_at < deadline) {
                deadline = t.reload_at;
            }
        }
        let ts = (deadline > 0).then(|| {
            let ms = deadline.saturating_sub(now) + 1;
            Timespec { tv_sec: (ms / 1000) as i64, tv_nsec: ((ms % 1000) * 1_000_000) as i64 }
        });
        let theme_fd = ui.theme.as_ref().map(|t| t.fd());
        let xs = ui.x.conn.stream();
        let mut fds = vec![
            PollFd::new(xs, PollFlags::IN),
            PollFd::new(listener, PollFlags::IN),
            PollFd::new(wake_rx, PollFlags::IN),
        ];
        let tfd;
        if let Some(fd) = theme_fd {
            tfd = fd;
            fds.push(PollFd::from_borrowed_fd(tfd.as_fd(), PollFlags::IN));
        }
        match rustix::event::poll(&mut fds, ts.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        let theme_ready = fds.len() > 3 && !fds[3].revents().is_empty();
        drop(fds);
        if theme_ready {
            if let Some(t) = ui.theme.as_mut() {
                t.read();
            }
        }
    }
}

/// `qdropd --headless [FILE... | text:STRING]`: only the server, no window. Prints the two URLs
/// and the server's events. For testing (curl) and for scripts.
fn headless(args: &[String]) {
    let cfg = config::load();
    let list = net::interfaces();
    let Some(ifc) = net::pick(&list, &cfg.interface) else {
        eprintln!("qdropd: no network");
        std::process::exit(1)
    };
    let shares = share::new_shares();
    let (tx, rx) = std::sync::mpsc::channel();
    let (wa, _wb) = UnixStream::pair().expect("socketpair");
    wa.set_nonblocking(true).ok();
    let notify = server::Notify { tx, wake: Arc::new(wa) };
    let mut new = Vec::new();
    for a in args {
        if let Some(t) = a.strip_prefix("text:") {
            new.push(("Text".to_string(), share::Kind::Text { text: t.to_string() }, None));
            continue;
        }
        match share::open_path(std::path::Path::new(a)) {
            Ok((n, k)) => new.push((n, k, None)),
            Err(e) => eprintln!("qdropd: {e}"),
        }
    }
    share::add(&shares, new);
    share::refresh_zip(&shares, || {});
    let srv = match server::Server::start(server::Opts {
        ip: ifc.ip,
        prefix: ifc.prefix,
        port: cfg.port,
        shares,
        save_dir: Arc::new(std::sync::RwLock::new(cfg.save_dir.clone())),
        max_upload: cfg.max_upload,
        max_text: cfg.max_text,
        notify,
        host_label: net::hostname(),
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("qdropd: {e}");
            std::process::exit(1);
        }
    };
    println!("send {}", srv.send_url(false));
    println!("recv {}", srv.recv_url(false));
    use std::io::Write;
    let _ = std::io::stdout().flush();
    for ev in rx {
        eprintln!("{ev:?}");
        if matches!(ev, server::Event::Tripwire) {
            break;
        }
    }
}
