// qdrop: the command you bind to a hotkey. Sends a command to the running qdropd over an
// abstract unix socket, or starts qdropd first. Uses only the standard library (no X, no cairo),
// so it starts in about a millisecond.
#![forbid(unsafe_code)]

use std::io::{IsTerminal, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::time::{Duration, Instant};

fn usage() {
    println!(
        "usage: qdrop [toggle|show|hide|quit|reload]\n\
         \x20      qdrop FILE...          share files or folders (opens the window)\n\
         \x20      qdrop -- FILE...       the same, for names like \"show\" or \"-x\"\n\
         \x20      qdrop --text TEXT...   share text (several words are joined with spaces)\n\
         \x20      CMD | qdrop --text     share what CMD prints (also: qdrop --text - < FILE)\n\
         \x20 toggle  show the window, or hide it if it is focused (default)\n\
         \x20 show    show it          hide  hide it (stops the server)\n\
         \x20 quit    stop the background process\n\
         \x20 reload  re-read ~/.config/qdrop/config\n\
         Received files go to ~/Downloads/qdrop (save_dir in the config)."
    );
}

fn uid() -> u32 {
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

fn spawn_daemon() {
    let mut exe = std::env::current_exe().unwrap_or_default();
    exe.set_file_name("qdropd");
    let prog = if exe.exists() { exe.into_os_string() } else { "qdropd".into() };
    let _ = std::process::Command::new(prog)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut msg: Vec<u8> = Vec::new();
    match args.first().map(|a| a.as_bytes()) {
        None => msg.extend_from_slice(b"toggle"),
        Some(b"-h" | b"--help") => return usage(),
        Some(c @ (b"toggle" | b"show" | b"hide" | b"quit" | b"reload")) if args.len() == 1 => msg.extend_from_slice(c),
        Some(b"--text") => {
            let rest = &args[1..];
            let mut text: Vec<u8> = Vec::new();
            if rest.is_empty() || (rest.len() == 1 && rest[0] == "-") {
                if rest.is_empty() && std::io::stdin().is_terminal() {
                    return usage();
                }
                // the daemon reads at most 4 MB per command; it cuts text to max_text itself
                if std::io::stdin().lock().take((4 << 20) - 16).read_to_end(&mut text).is_err() {
                    eprintln!("qdrop: can't read the text from stdin");
                    std::process::exit(1);
                }
            } else {
                for (i, a) in rest.iter().enumerate() {
                    if i > 0 {
                        text.push(b' ');
                    }
                    text.extend_from_slice(a.as_bytes());
                }
            }
            text.retain(|&b| b != 0); // NUL separates the parts of a command
            if text.iter().all(u8::is_ascii_whitespace) {
                eprintln!("qdrop: no text to share");
                std::process::exit(1);
            }
            msg.extend_from_slice(b"text\0");
            msg.extend_from_slice(&text);
        }
        Some(first) => {
            let files = if first == b"--" { &args[1..] } else { &args[..] };
            if files.is_empty() {
                return usage();
            }
            msg.extend_from_slice(b"share");
            let cwd = std::env::current_dir().unwrap_or_default();
            for a in files {
                let p = std::path::Path::new(a);
                let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
                if !abs.exists() {
                    eprintln!("qdrop: {}: no such file", p.display());
                    std::process::exit(1);
                }
                msg.push(0);
                msg.extend_from_slice(abs.as_os_str().as_bytes());
            }
        }
    }
    let name = format!("qdrop-{}", uid());
    let addr = SocketAddr::from_abstract_name(name.as_bytes()).expect("socket name");
    let mut s = match UnixStream::connect_addr(&addr) {
        Ok(s) => s,
        Err(_) => {
            if msg == b"quit" || msg == b"hide" {
                return; // nothing running: nothing to do
            }
            spawn_daemon();
            let t0 = Instant::now();
            loop {
                if let Ok(s) = UnixStream::connect_addr(&addr) {
                    break s;
                }
                if t0.elapsed() > Duration::from_secs(5) {
                    eprintln!("qdrop: qdropd did not start (run `QDROP_DEBUG=1 qdropd --show` to see why)");
                    std::process::exit(1);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    if s.write_all(&msg).is_err() {
        std::process::exit(1);
    }
    let _ = s.shutdown(std::net::Shutdown::Write);
}
