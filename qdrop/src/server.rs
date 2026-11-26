// The LAN HTTP server. It runs only while the window is shown: bound to the chosen interface's
// IPv4 address (never 0.0.0.0), it only accepts peers from that interface's subnet, and every URL
// starts with one of two random 128-bit tokens: one that lets the phone read what is shared, and
// one that lets it upload. Nothing else is reachable. Too many requests with a wrong token stop
// the server.

use crate::http::{self, Conn, HttpError, Method, Request};
use crate::share::{Kind, Shares, ZipState};
use crate::util::{self, content_disposition, hex, now_ms, pct_decode, sanitize_filename, token_eq};
use rustix::event::{PollFd, PollFlags};
use rustix::fs::{Mode, OFlags, RenameFlags};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

const MAX_CONNS: usize = 16;
const MAX_REQUESTS_PER_CONN: usize = 1000;
const BAD_TOKEN_LIMIT: u32 = 20;
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const FREE_SPACE_MARGIN: u64 = 64 << 20;
const PROGRESS_EVERY_MS: u64 = 120;
/// Unfinished resumable uploads kept while the server runs (each one is a part file on disk).
const MAX_PENDING: usize = 64;
/// How long a resumed upload waits for the cut-off connection that still owns it to let go.
const TAKEOVER_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PState {
    Running,
    Done,
    Failed,
    /// A resumable upload whose connection broke: the phone can continue it.
    Paused,
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub id: u64,
    pub up: bool,
    pub name: String,
    pub done: u64,
    pub total: u64,
    pub state: PState,
}

#[derive(Debug)]
pub enum Event {
    Activity,
    Progress(Progress),
    Received { name: String, path: PathBuf, size: u64 },
    Text(String),
    Downloaded { id: u32 },
    Tripwire,
    Wake,
    Wifi(String, Option<crate::net::Wifi>),
    SharesAdded { added: usize, error: Option<String> },
}

/// Sends events to the UI thread and wakes its poll().
#[derive(Clone)]
pub struct Notify {
    pub tx: Sender<Event>,
    pub wake: Arc<UnixStream>,
}

impl Notify {
    pub fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        let _ = (&*self.wake).write(&[1]);
    }
}

pub struct Opts {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub port: u16,
    pub shares: Shares,
    pub save_dir: Arc<RwLock<PathBuf>>,
    pub max_upload: u64,
    pub max_text: usize,
    pub notify: Notify,
    pub host_label: String,
}

struct Inner {
    o: Opts,
    port: u16,
    host_ok: String,
    send_token: String,
    recv_token: String,
    stop: AtomicBool,
    bad: AtomicU32,
    conns: Mutex<HashMap<u64, TcpStream>>,
    next_conn: AtomicU64,
    active_conns: AtomicUsize,
    pub transfers: AtomicUsize,
    pub last_activity: AtomicU64,
    next_transfer: AtomicU64,
    /// Resumable uploads by the phone's upload id
    pending: Mutex<HashMap<String, Pending>>,
}

/// An unfinished resumable upload: the bytes so far are in `part` inside `dir`.
struct Pending {
    dir: Arc<OwnedFd>,
    dir_path: PathBuf,
    part: String,
    name: String,
    size: u64,
    /// Connection currently writing to it
    owner: Option<u64>,
    progress_id: u64,
    touched: u64,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // the server is gone, and with it the tokens: nobody can resume these
        for (_, p) in self.pending.get_mut().unwrap().drain() {
            let _ = rustix::fs::unlinkat(&*p.dir, p.part.as_str(), rustix::fs::AtFlags::empty());
        }
    }
}

pub struct Server {
    inner: Arc<Inner>,
    stop_tx: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start(o: Opts) -> std::io::Result<Server> {
        let listener = bind(o.ip, o.port)?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (stop_tx, stop_rx) = UnixStream::pair()?;
        let inner = Arc::new(Inner {
            host_ok: format!("{}:{port}", o.ip),
            o,
            port,
            send_token: util::new_token(),
            recv_token: util::new_token(),
            stop: AtomicBool::new(false),
            bad: AtomicU32::new(0),
            conns: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
            active_conns: AtomicUsize::new(0),
            transfers: AtomicUsize::new(0),
            last_activity: AtomicU64::new(now_ms()),
            next_transfer: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
        });
        let i2 = inner.clone();
        let thread = std::thread::Builder::new()
            .name("qdrop-accept".into())
            .spawn(move || accept_loop(i2, listener, stop_rx))?;
        crate::dbg_log!("server on {}:{port}", inner.o.ip);
        Ok(Server { inner, stop_tx, thread: Some(thread) })
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }
    pub fn ip(&self) -> Ipv4Addr {
        self.inner.o.ip
    }
    pub fn send_url(&self, upper: bool) -> String {
        self.url(&self.inner.send_token, upper)
    }
    pub fn recv_url(&self, upper: bool) -> String {
        self.url(&self.inner.recv_token, upper)
    }
    fn url(&self, tok: &str, upper: bool) -> String {
        let s = format!("http://{}:{}/{}", self.inner.o.ip, self.inner.port, tok);
        if upper {
            s.to_ascii_uppercase()
        } else {
            // the token stays upper case either way (it's matched case-insensitively)
            s
        }
    }
    pub fn busy(&self) -> bool {
        self.inner.transfers.load(Ordering::Relaxed) > 0
    }
    pub fn idle_ms(&self) -> u64 {
        now_ms().saturating_sub(self.inner.last_activity.load(Ordering::Relaxed))
    }
    pub fn touch(&self) {
        self.inner.last_activity.store(now_ms(), Ordering::Relaxed);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        let _ = self.stop_tx.write(&[1]);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // cut every open connection; their threads end on the error and clean up partial files
        for (_, s) in self.inner.conns.lock().unwrap().drain() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        crate::dbg_log!("server stopped");
    }
}

fn bind(ip: Ipv4Addr, port: u16) -> std::io::Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind((ip, 0));
    }
    let mut last = None;
    for p in port..=port.saturating_add(9) {
        match TcpListener::bind((ip, p)) {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::ErrorKind::AddrInUse.into()))
}

fn in_subnet(peer: Ipv4Addr, ip: Ipv4Addr, prefix: u8) -> bool {
    let mask: u32 = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) };
    (u32::from(peer) & mask) == (u32::from(ip) & mask)
}

fn accept_loop(inner: Arc<Inner>, listener: TcpListener, stop_rx: UnixStream) {
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let mut fds = [PollFd::new(&listener, PollFlags::IN), PollFd::new(&stop_rx, PollFlags::IN)];
        match rustix::event::poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return,
        }
        if !fds[1].revents().is_empty() || inner.stop.load(Ordering::SeqCst) {
            return;
        }
        loop {
            let (stream, peer) = match listener.accept() {
                Ok(x) => x,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break, // e.g. EMFILE: try again on the next wakeup
            };
            let ok_peer = match peer {
                SocketAddr::V4(a) => in_subnet(*a.ip(), inner.o.ip, inner.o.prefix),
                SocketAddr::V6(_) => false,
            };
            if !ok_peer {
                crate::dbg_log!("refused {peer}: outside the local subnet");
                continue; // dropped: closes the socket
            }
            if inner.active_conns.load(Ordering::SeqCst) >= MAX_CONNS {
                let mut s = stream;
                let _ = http::send_simple(&mut s, 503, "text/plain", b"Busy", false, "Retry-After: 2\r\n", false);
                continue;
            }
            let id = inner.next_conn.fetch_add(1, Ordering::Relaxed);
            if let Ok(c) = stream.try_clone() {
                inner.conns.lock().unwrap().insert(id, c);
            }
            inner.active_conns.fetch_add(1, Ordering::SeqCst);
            let i2 = inner.clone();
            let spawned = std::thread::Builder::new().name("qdrop-conn".into()).spawn(move || {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
                let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
                let _ = stream.set_nodelay(true);
                handle_conn(&i2, stream, id);
                i2.conns.lock().unwrap().remove(&id);
                i2.active_conns.fetch_sub(1, Ordering::SeqCst);
            });
            if spawned.is_err() {
                inner.conns.lock().unwrap().remove(&id);
                inner.active_conns.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

fn handle_conn(inner: &Arc<Inner>, stream: TcpStream, id: u64) {
    let mut conn = Conn::new(stream);
    conn.id = id;
    for _ in 0..MAX_REQUESTS_PER_CONN {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let req = match conn.read_request() {
            Ok(r) => r,
            Err(HttpError::Bad(code, msg)) => {
                let _ = http::send_simple(&mut conn.stream, code, "text/plain; charset=utf-8", msg.as_bytes(), false, "", false);
                return;
            }
            Err(_) => return,
        };
        let keep = req.keep_alive;
        match route(inner, &mut conn, &req) {
            Ok(true) if keep => {}
            _ => return,
        }
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '<' => o.push_str("\\u003c"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

type R = std::io::Result<bool>; // Ok(true) = connection can be reused

fn reply(conn: &mut Conn, req: &Request, code: u16, ctype: &str, body: &[u8], extra: &str) -> R {
    let keep = req.keep_alive && conn.body_pending == 0;
    http::send_simple(&mut conn.stream, code, ctype, body, keep, extra, req.method == Method::Head)?;
    Ok(keep)
}

fn reply_json(conn: &mut Conn, req: &Request, code: u16, body: &str) -> R {
    reply(conn, req, code, "application/json", body.as_bytes(), "")
}

fn reply_text(conn: &mut Conn, req: &Request, code: u16, msg: &str) -> R {
    reply(conn, req, code, "text/plain; charset=utf-8", msg.as_bytes(), "")
}

fn reply_page(conn: &mut Conn, req: &Request, code: u16, html: impl FnOnce(&str) -> String) -> R {
    let nonce = hex(&util::random_bytes::<12>());
    let body = html(&nonce);
    let csp = crate::pages::csp(&nonce);
    reply(conn, req, code, "text/html; charset=utf-8", body.as_bytes(), &csp)
}

fn query_param(q: &str, key: &str) -> Option<String> {
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then(|| pct_decode(v, true))
    })
}

fn route(inner: &Arc<Inner>, conn: &mut Conn, req: &Request) -> R {
    if req.host.as_deref().is_some_and(|h| h != inner.host_ok) {
        // DNS rebinding and the like: only our own address is a valid Host
        return reply_text(conn, req, 421, "Wrong host");
    }
    let segs: Vec<&str> = req.path.split('/').skip(1).collect();
    let first = segs.first().copied().unwrap_or("");
    let rest: Vec<&str> = segs[1..].iter().copied().filter(|s| !s.is_empty()).collect();

    if token_eq(first, &inner.send_token) {
        activity(inner);
        return send_routes(inner, conn, req, &rest);
    }
    if token_eq(first, &inner.recv_token) {
        activity(inner);
        return recv_routes(inner, conn, req, &rest);
    }
    // browsers ask for these on their own; not an attack
    let harmless = matches!(first, "favicon.ico" | "robots.txt") || first.starts_with("apple-touch-icon");
    if !harmless {
        let n = inner.bad.fetch_add(1, Ordering::SeqCst) + 1;
        crate::dbg_log!("bad token #{n}: {}", req.path);
        if n >= BAD_TOKEN_LIMIT {
            inner.o.notify.send(Event::Tripwire);
            return Ok(false);
        }
    }
    reply_page(conn, req, 404, |n| {
        crate::pages::message_page(n, "Link expired", "Scan the QR code in qdrop on the computer again.")
    })
}

fn activity(inner: &Inner) {
    inner.last_activity.store(now_ms(), Ordering::Relaxed);
    inner.o.notify.send(Event::Activity);
}

fn base_path(_inner: &Inner, tok: &str) -> String {
    format!("/{tok}")
}

// ---------------------------------------------------------------- sending to the phone

fn send_routes(inner: &Arc<Inner>, conn: &mut Conn, req: &Request, rest: &[&str]) -> R {
    if req.method == Method::Put {
        return reply_text(conn, req, 405, "Method not allowed");
    }
    let base = base_path(inner, &inner.send_token);
    match rest {
        [] => {
            let l = inner.o.shares.read().unwrap();
            let html = |n: &str| crate::pages::share_page(&l, &base, n);
            let nonce = hex(&util::random_bytes::<12>());
            let body = html(&nonce);
            drop(l);
            let csp = crate::pages::csp(&nonce);
            reply(conn, req, 200, "text/html; charset=utf-8", body.as_bytes(), &csp)
        }
        ["s"] => {
            let l = inner.o.shares.read().unwrap();
            let j = match &l.zip {
                ZipState::Ready(_) => r#"{"zip":"ready","pct":100}"#.to_string(),
                ZipState::Preparing { done, total } => {
                    let pct = if *total == 0 { 100 } else { done.load(Ordering::Relaxed) * 100 / total };
                    format!(r#"{{"zip":"preparing","pct":{}}}"#, pct.min(99))
                }
                ZipState::Failed(_) => r#"{"zip":"failed","pct":0}"#.into(),
                ZipState::NotNeeded => r#"{"zip":"none","pct":0}"#.into(),
            };
            drop(l);
            reply_json(conn, req, 200, &j)
        }
        ["f", id, ..] | ["v", id] => {
            let inline = rest[0] == "v";
            let Ok(id) = id.parse::<u32>() else { return reply_text(conn, req, 404, "Not found") };
            let item = inner.o.shares.read().unwrap().find(id);
            let Some(item) = item else {
                return reply_page(conn, req, 410, |n| {
                    crate::pages::message_page(n, "No longer shared", "This item was removed in qdrop. Go back and reload.")
                });
            };
            match &item.kind {
                Kind::File { file, .. } => {
                    if inline && !util::previewable(&item.name) {
                        return reply_text(conn, req, 404, "Not found");
                    }
                    let file = file.clone();
                    serve_file(inner, conn, req, &file, &item.name, inline, item.id)
                }
                _ => reply_text(conn, req, 404, "Not found"),
            }
        }
        ["zip", gen, ..] => serve_zip(inner, conn, req, gen.parse().unwrap_or(0)),
        _ => reply_text(conn, req, 404, "Not found"),
    }
}

struct Tracker<'a> {
    inner: &'a Inner,
    p: Progress,
    last: u64,
    /// State reported when dropped while still running
    on_drop: PState,
}

impl<'a> Tracker<'a> {
    fn new(inner: &'a Inner, up: bool, name: &str, total: u64) -> Tracker<'a> {
        let id = inner.next_transfer.fetch_add(1, Ordering::Relaxed);
        Tracker::with_id(inner, id, up, name, 0, total, PState::Failed)
    }
    fn with_id(inner: &'a Inner, id: u64, up: bool, name: &str, done: u64, total: u64, on_drop: PState) -> Tracker<'a> {
        inner.transfers.fetch_add(1, Ordering::SeqCst);
        let t = Tracker {
            inner,
            p: Progress { id, up, name: name.to_string(), done, total, state: PState::Running },
            last: 0,
            on_drop,
        };
        inner.o.notify.send(Event::Progress(t.p.clone()));
        t
    }
    fn add(&mut self, n: u64) {
        self.p.done += n;
        let t = now_ms();
        if t - self.last >= PROGRESS_EVERY_MS {
            self.last = t;
            self.inner.last_activity.store(t, Ordering::Relaxed);
            self.inner.o.notify.send(Event::Progress(self.p.clone()));
        }
    }
    fn finish(mut self, ok: bool) {
        self.p.state = if ok { PState::Done } else { PState::Failed };
    }
}

impl Drop for Tracker<'_> {
    fn drop(&mut self) {
        if self.p.state == PState::Running {
            self.p.state = self.on_drop; // ended by an error or a cut connection
        }
        self.inner.last_activity.store(now_ms(), Ordering::Relaxed);
        self.inner.transfers.fetch_sub(1, Ordering::SeqCst);
        self.inner.o.notify.send(Event::Progress(self.p.clone()));
    }
}

fn sendfile_all(stream: &TcpStream, file: &File, mut off: u64, len: u64, mut on: impl FnMut(u64)) -> std::io::Result<()> {
    let end = off + len;
    while off < end {
        let want = ((end - off) as usize).min(4 << 20);
        match rustix::fs::sendfile(stream, file, Some(&mut off), want) {
            Ok(0) => return Err(std::io::Error::other("file got shorter while sending")),
            Ok(n) => on(n as u64),
            Err(rustix::io::Errno::INTR) => {}
            Err(rustix::io::Errno::AGAIN) => return Err(std::io::ErrorKind::TimedOut.into()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn serve_file(inner: &Inner, conn: &mut Conn, req: &Request, file: &File, name: &str, inline: bool, id: u32) -> R {
    let size = rustix::fs::fstat(file)?.st_size as u64;
    let (code, start, len, mut extra) = match req.range.as_deref().map(|r| http::parse_range(r, size)) {
        Some(Err(())) => {
            let h = format!("Content-Range: bytes */{size}\r\n");
            return reply(conn, req, 416, "text/plain", b"", &h);
        }
        Some(Ok(Some((a, b)))) => (206, a, b - a + 1, format!("Content-Range: bytes {a}-{b}/{size}\r\n")),
        _ => (200, 0, size, String::new()),
    };
    extra.push_str("Accept-Ranges: bytes\r\n");
    extra.push_str(&format!(
        "Content-Disposition: {}\r\n",
        content_disposition(if inline { "inline" } else { "attachment" }, name)
    ));
    let keep = req.keep_alive;
    let h = http::head(code, util::mime_for(name), len, keep, &extra);
    conn.stream.write_all(h.as_bytes())?;
    if req.method == Method::Head || len == 0 {
        return Ok(keep);
    }
    if inline {
        // previews aren't listed as transfers in the window
        sendfile_all(&conn.stream, file, start, len, |_| {})?;
        return Ok(keep);
    }
    let mut tr = Tracker::new(inner, false, name, len);
    sendfile_all(&conn.stream, file, start, len, |n| tr.add(n))?;
    tr.p.done = len;
    let whole = start + len == size;
    tr.finish(true);
    if whole {
        inner.o.notify.send(Event::Downloaded { id });
    }
    Ok(keep)
}

struct SocketSink<'a, 'b> {
    stream: &'a TcpStream,
    tr: &'a mut Tracker<'b>,
}

impl crate::zip::Sink for SocketSink<'_, '_> {
    fn bytes(&mut self, b: &[u8]) -> std::io::Result<()> {
        let mut s = self.stream;
        s.write_all(b)?;
        self.tr.add(b.len() as u64);
        Ok(())
    }
    fn file(&mut self, f: &File, len: u64) -> std::io::Result<()> {
        let tr = &mut *self.tr;
        sendfile_all(self.stream, f, 0, len, |n| tr.add(n))
    }
}

fn serve_zip(inner: &Inner, conn: &mut Conn, req: &Request, gen: u64) -> R {
    // The CRCs may still be being computed: wait for them (the phone just sees a slow start).
    let deadline = now_ms() + 10 * 60 * 1000;
    let (plan, zip_name) = loop {
        {
            let l = inner.o.shares.read().unwrap();
            if l.gen != gen {
                drop(l);
                return reply_page(conn, req, 410, |n| {
                    crate::pages::message_page(n, "The list changed", "Go back and reload the page to get the new zip.")
                });
            }
            match &l.zip {
                ZipState::Ready(p) => break (p.clone(), l.zip_name()),
                ZipState::Preparing { .. } => {}
                ZipState::Failed(e) => {
                    let e = e.clone();
                    drop(l);
                    return reply_text(conn, req, 500, &format!("Zip not available: {e}"));
                }
                ZipState::NotNeeded => {
                    drop(l);
                    return reply_text(conn, req, 404, "Not found");
                }
            }
        }
        if inner.stop.load(Ordering::SeqCst) || now_ms() > deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let extra = format!("Content-Disposition: {}\r\n", content_disposition("attachment", &zip_name));
    let h = http::head(200, "application/zip", plan.total, req.keep_alive, &extra);
    conn.stream.write_all(h.as_bytes())?;
    if req.method == Method::Head {
        return Ok(req.keep_alive);
    }
    let mut tr = Tracker::new(inner, false, &zip_name, plan.total);
    let stream = conn.stream.try_clone()?;
    let mut sink = SocketSink { stream: &stream, tr: &mut tr };
    crate::zip::write(&plan, &mut sink)?;
    tr.p.done = plan.total;
    tr.finish(true);
    Ok(req.keep_alive)
}

// ---------------------------------------------------------------- receiving from the phone

fn free_space(dir: &std::path::Path) -> Option<u64> {
    let mut p = dir.to_path_buf();
    loop {
        if let Ok(st) = rustix::fs::statvfs(&p) {
            return Some(st.f_bavail.saturating_mul(st.f_frsize));
        }
        if !p.pop() {
            return None;
        }
    }
}

fn recv_routes(inner: &Arc<Inner>, conn: &mut Conn, req: &Request, rest: &[&str]) -> R {
    let base = base_path(inner, &inner.recv_token);
    match (req.method, rest) {
        (Method::Get | Method::Head, []) => {
            let max = inner.o.max_upload;
            let host = inner.o.host_label.clone();
            reply_page(conn, req, 200, |n| crate::pages::upload_page(&base, n, max, &host))
        }
        (Method::Get | Method::Head, ["space"]) => {
            let want: u64 = query_param(&req.query, "bytes").and_then(|v| v.parse().ok()).unwrap_or(0);
            let dir = inner.o.save_dir.read().unwrap().clone();
            let free = free_space(&dir).unwrap_or(u64::MAX);
            let j = if want.saturating_add(FREE_SPACE_MARGIN) > free {
                format!(
                    r#"{{"ok":false,"error":{}}}"#,
                    json_str(&format!(
                        "Not enough space on the computer: needs {}, {} free.",
                        util::human_size(want),
                        util::human_size(free.saturating_sub(FREE_SPACE_MARGIN))
                    ))
                )
            } else {
                r#"{"ok":true}"#.into()
            };
            reply_json(conn, req, 200, &j)
        }
        (Method::Put, ["u"]) => upload(inner, conn, req),
        (Method::Get | Method::Head, ["u", id]) if valid_upload_id(id) => resume_status(inner, conn, req, id),
        (Method::Put, ["u", id]) if valid_upload_id(id) => upload_resumable(inner, conn, req, id),
        (Method::Put, ["t"]) => upload_text(inner, conn, req),
        (Method::Put, _) => reply_json(conn, req, 404, r#"{"error":"Not found"}"#),
        _ => reply_text(conn, req, 404, "Not found"),
    }
}

/// Removes the partial file unless disarmed.
struct PartGuard<'a> {
    dir: &'a OwnedFd,
    name: String,
    armed: bool,
}

impl Drop for PartGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = rustix::fs::unlinkat(self.dir, self.name.as_str(), rustix::fs::AtFlags::empty());
        }
    }
}

fn json_err(msg: &str) -> String {
    format!(r#"{{"error":{}}}"#, json_str(msg))
}

fn open_save_dir(dir: &std::path::Path) -> std::io::Result<OwnedFd> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    Ok(rustix::fs::open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?)
}

fn continue_if_asked(conn: &mut Conn, req: &Request) -> std::io::Result<()> {
    if req.expect_continue {
        conn.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    Ok(())
}

fn upload(inner: &Inner, conn: &mut Conn, req: &Request) -> R {
    let Some(len) = req.content_length else {
        return reply_json(conn, req, 411, &json_err("Length required"));
    };
    if len > inner.o.max_upload {
        let m = format!("Too big: the limit is {} per file.", util::human_size(inner.o.max_upload));
        return reply_json(conn, req, 413, &json_err(&m));
    }
    let raw = query_param(&req.query, "name").unwrap_or_default();
    let name = sanitize_filename(&raw);
    let dir_path = inner.o.save_dir.read().unwrap().clone();
    let dir = match open_save_dir(&dir_path) {
        Ok(d) => d,
        Err(e) => return reply_json(conn, req, 500, &json_err(&format!("Can't open the save folder: {e}"))),
    };
    let free = rustix::fs::fstatvfs(&dir).map(|s| s.f_bavail.saturating_mul(s.f_frsize)).unwrap_or(u64::MAX);
    if len.saturating_add(FREE_SPACE_MARGIN) > free {
        return reply_json(conn, req, 507, &json_err("Not enough space on the computer."));
    }
    let part = format!(".qdrop-{}.part", hex(&util::random_bytes::<8>()));
    let fd = match rustix::fs::openat(
        &dir,
        part.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    ) {
        Ok(f) => f,
        Err(e) => return reply_json(conn, req, 500, &json_err(&format!("Can't create the file: {e}"))),
    };
    let mut guard = PartGuard { dir: &dir, name: part.clone(), armed: true };
    let mut file = File::from(fd);
    continue_if_asked(conn, req)?;

    let mut tr = Tracker::new(inner, true, &name, len);
    let mut left = len;
    let first = conn.take_buffered(left.min(usize::MAX as u64) as usize).to_vec();
    file.write_all(&first)?;
    left -= first.len() as u64;
    tr.add(first.len() as u64);
    let mut buf = vec![0u8; 256 << 10];
    while left > 0 {
        let want = (left as usize).min(buf.len());
        let n = match conn.stream.read(&mut buf[..want]) {
            Ok(0) => return Ok(false), // the phone gave up; the guard removes the part file
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        file.write_all(&buf[..n])?;
        left -= n as u64;
        tr.add(n as u64);
        if inner.stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
    }
    conn.body_pending = 0;
    file.sync_data()?;
    drop(file);
    let saved = match place(&dir, &part, &name) {
        Ok(s) => s,
        Err(e) => return reply_json(conn, req, 500, &json_err(&format!("Can't save the file: {e}"))),
    };
    guard.armed = false;
    tr.p.done = len;
    tr.finish(true);
    let _ = rustix::fs::fsync(&dir);
    inner.o.notify.send(Event::Received { name: saved.clone(), path: dir_path.join(&saved), size: len });
    reply_json(conn, req, 201, &format!(r#"{{"name":{}}}"#, json_str(&saved)))
}

// ---------------------------------------------------------------- resumable uploads
//
// The upload page picks a random id per file (128 bits, as hex) and sends
//   PUT /R/u/<id>?name=N&size=TOTAL&offset=OFF   with bytes OFF..TOTAL as the body.
// If the connection breaks, the part file stays (while the server runs) and
//   GET /R/u/<id>  ->  {"offset":bytes_on_disk,"size":TOTAL}
// tells the page where to continue. A PUT whose offset doesn't match what is on disk gets
// 409 {"offset":n}. A new PUT for an id that an older, stuck connection still holds cuts that
// connection off first, so a phone that lost Wi-Fi mid-upload can carry on right away.

fn valid_upload_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn part_len(p: &Pending) -> Option<u64> {
    rustix::fs::statat(&*p.dir, p.part.as_str(), rustix::fs::AtFlags::SYMLINK_NOFOLLOW).ok().map(|st| st.st_size as u64)
}

fn resume_status(inner: &Inner, conn: &mut Conn, req: &Request, id: &str) -> R {
    let j = match inner.pending.lock().unwrap().get(id) {
        Some(p) => format!(r#"{{"offset":{},"size":{}}}"#, part_len(p).unwrap_or(0), p.size),
        None => r#"{"offset":0}"#.to_string(),
    };
    reply_json(conn, req, 200, &j)
}

/// Gives up the claim on a pending upload when the request ends, however it ends.
struct Claim<'a> {
    inner: &'a Inner,
    id: &'a str,
    conn: u64,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.inner.pending.lock().unwrap().get_mut(self.id) {
            if p.owner == Some(self.conn) {
                p.owner = None;
                p.touched = now_ms();
            }
        }
    }
}

fn conflict(conn: &mut Conn, req: &Request, offset: u64, msg: &str) -> R {
    reply_json(conn, req, 409, &format!(r#"{{"offset":{offset},"error":{}}}"#, json_str(msg)))
}

/// Make room for one more pending upload: drop the least recently used idle one.
fn evict_one(map: &mut HashMap<String, Pending>) -> bool {
    let Some(k) = map.iter().filter(|(_, p)| p.owner.is_none()).min_by_key(|(_, p)| p.touched).map(|(k, _)| k.clone()) else {
        return false;
    };
    if let Some(p) = map.remove(&k) {
        let _ = rustix::fs::unlinkat(&*p.dir, p.part.as_str(), rustix::fs::AtFlags::empty());
    }
    true
}

fn upload_resumable(inner: &Inner, conn: &mut Conn, req: &Request, id: &str) -> R {
    let Some(len) = req.content_length else {
        return reply_json(conn, req, 411, &json_err("Length required"));
    };
    let num = |k: &str| query_param(&req.query, k).and_then(|v| v.parse::<u64>().ok());
    let (Some(size), offset) = (num("size"), num("offset").unwrap_or(0)) else {
        return reply_json(conn, req, 400, &json_err("size missing"));
    };
    if size > inner.o.max_upload {
        let m = format!("Too big: the limit is {} per file.", util::human_size(inner.o.max_upload));
        return reply_json(conn, req, 413, &json_err(&m));
    }
    if offset.checked_add(len) != Some(size) {
        return reply_json(conn, req, 400, &json_err("offset + body length must equal size"));
    }
    let name = sanitize_filename(&query_param(&req.query, "name").unwrap_or_default());

    // claim the upload (creating it on offset 0), cutting off a stale connection that still holds it
    let deadline = now_ms() + TAKEOVER_WAIT.as_millis() as u64;
    let (dir, dir_path, part, progress_id) = loop {
        let mut map = inner.pending.lock().unwrap();
        match map.get_mut(id) {
            Some(p) if p.size != size || p.name != name => {
                drop(map);
                return reply_json(conn, req, 400, &json_err("This upload id belongs to another file."));
            }
            Some(p) if p.owner.is_none() || p.owner == Some(conn.id) => {
                p.owner = Some(conn.id);
                p.touched = now_ms();
                break (p.dir.clone(), p.dir_path.clone(), p.part.clone(), p.progress_id);
            }
            Some(p) => {
                let old = p.owner.unwrap_or(0);
                drop(map);
                if now_ms() >= deadline {
                    return conflict(conn, req, 0, "This file is still being sent on another connection.");
                }
                if let Some(s) = inner.conns.lock().unwrap().get(&old) {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            None if offset != 0 => {
                drop(map);
                return conflict(conn, req, 0, "Starting over: the computer doesn't have the start of this file.");
            }
            None => {
                if map.len() >= MAX_PENDING && !evict_one(&mut map) {
                    drop(map);
                    return reply_json(conn, req, 503, &json_err("Too many uploads at once."));
                }
                let dir_path = inner.o.save_dir.read().unwrap().clone();
                let dir = match open_save_dir(&dir_path) {
                    Ok(d) => Arc::new(d),
                    Err(e) => {
                        drop(map);
                        return reply_json(conn, req, 500, &json_err(&format!("Can't open the save folder: {e}")));
                    }
                };
                let part = format!(".qdrop-{}.part", hex(&util::random_bytes::<8>()));
                if let Err(e) = rustix::fs::openat(
                    &*dir,
                    part.as_str(),
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o644),
                ) {
                    drop(map);
                    return reply_json(conn, req, 500, &json_err(&format!("Can't create the file: {e}")));
                }
                let progress_id = inner.next_transfer.fetch_add(1, Ordering::Relaxed);
                map.insert(
                    id.to_string(),
                    Pending {
                        dir: dir.clone(),
                        dir_path: dir_path.clone(),
                        part: part.clone(),
                        name: name.clone(),
                        size,
                        owner: Some(conn.id),
                        progress_id,
                        touched: now_ms(),
                    },
                );
                break (dir, dir_path, part, progress_id);
            }
        }
    };
    let _claim = Claim { inner, id, conn: conn.id };

    let free = rustix::fs::fstatvfs(&*dir).map(|s| s.f_bavail.saturating_mul(s.f_frsize)).unwrap_or(u64::MAX);
    if len.saturating_add(FREE_SPACE_MARGIN) > free {
        return reply_json(conn, req, 507, &json_err("Not enough space on the computer."));
    }
    let fd = match rustix::fs::openat(&*dir, part.as_str(), OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()) {
        Ok(f) => f,
        Err(e) => {
            forget(inner, id);
            return reply_json(conn, req, 500, &json_err(&format!("The partial file is gone: {e}")));
        }
    };
    let have = rustix::fs::fstat(&fd).map(|st| st.st_size as u64).unwrap_or(0);
    if have > size {
        forget(inner, id);
        return conflict(conn, req, 0, "Starting over.");
    }
    if have != offset {
        return conflict(conn, req, have, "Continuing from where the computer left off.");
    }
    let mut file = File::from(fd);
    use std::io::Seek;
    file.seek(std::io::SeekFrom::Start(offset))?;
    continue_if_asked(conn, req)?;

    let mut tr = Tracker::with_id(inner, progress_id, true, &name, offset, size, PState::Paused);
    let mut left = len;
    let first = conn.take_buffered(left.min(usize::MAX as u64) as usize).to_vec();
    file.write_all(&first)?;
    left -= first.len() as u64;
    tr.add(first.len() as u64);
    let mut buf = vec![0u8; 256 << 10];
    while left > 0 {
        let want = (left as usize).min(buf.len());
        let n = match conn.stream.read(&mut buf[..want]) {
            Ok(0) => return Ok(false), // connection lost: the part file stays for a resume
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        file.write_all(&buf[..n])?;
        left -= n as u64;
        tr.add(n as u64);
        if inner.stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
    }
    conn.body_pending = 0;
    file.sync_data()?;
    drop(file);
    let saved = match place(&dir, &part, &name) {
        Ok(s) => s,
        Err(e) => {
            forget(inner, id);
            return reply_json(conn, req, 500, &json_err(&format!("Can't save the file: {e}")));
        }
    };
    inner.pending.lock().unwrap().remove(id);
    tr.p.done = size;
    tr.finish(true);
    let _ = rustix::fs::fsync(&*dir);
    inner.o.notify.send(Event::Received { name: saved.clone(), path: dir_path.join(&saved), size });
    reply_json(conn, req, 201, &format!(r#"{{"name":{}}}"#, json_str(&saved)))
}

/// Drop a pending upload and its part file.
fn forget(inner: &Inner, id: &str) {
    if let Some(p) = inner.pending.lock().unwrap().remove(id) {
        let _ = rustix::fs::unlinkat(&*p.dir, p.part.as_str(), rustix::fs::AtFlags::empty());
    }
}

/// Rename the finished part file to `name`, or "name (2)" and so on: never replaces a file.
fn place(dir: &OwnedFd, part: &str, name: &str) -> std::io::Result<String> {
    for k in 1..10000u32 {
        let cand = if k == 1 { name.to_string() } else { util::numbered_name(name, k) };
        match rustix::fs::renameat_with(dir, part, dir, cand.as_str(), RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(cand),
            Err(rustix::io::Errno::EXIST) => continue,
            Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS) => {
                // file system without RENAME_NOREPLACE: link() also fails if the name exists
                match rustix::fs::linkat(dir, part, dir, cand.as_str(), rustix::fs::AtFlags::empty()) {
                    Ok(()) => {
                        let _ = rustix::fs::unlinkat(dir, part, rustix::fs::AtFlags::empty());
                        return Ok(cand);
                    }
                    Err(rustix::io::Errno::EXIST) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

fn upload_text(inner: &Inner, conn: &mut Conn, req: &Request) -> R {
    let Some(len) = req.content_length else {
        return reply_json(conn, req, 411, &json_err("Length required"));
    };
    if len > inner.o.max_text as u64 {
        return reply_json(conn, req, 413, &json_err("Text too long"));
    }
    continue_if_asked(conn, req)?;
    let mut body = conn.take_buffered(len as usize).to_vec();
    if (body.len() as u64) < len {
        let mut rest = vec![0u8; len as usize - body.len()];
        conn.stream.read_exact(&mut rest)?;
        body.extend_from_slice(&rest);
    }
    conn.body_pending = 0;
    let text: String = String::from_utf8_lossy(&body).chars().filter(|&c| c != '\0').collect();
    if !text.trim().is_empty() {
        inner.o.notify.send(Event::Text(text));
    }
    reply_json(conn, req, 201, "{}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subnet() {
        let ip = Ipv4Addr::new(192, 168, 1, 16);
        assert!(in_subnet(Ipv4Addr::new(192, 168, 1, 200), ip, 24));
        assert!(!in_subnet(Ipv4Addr::new(192, 168, 2, 1), ip, 24));
        assert!(!in_subnet(Ipv4Addr::new(10, 0, 0, 1), ip, 24));
        assert!(in_subnet(Ipv4Addr::new(10, 0, 0, 1), ip, 0));
    }
    #[test]
    fn json_escapes() {
        assert_eq!(json_str("a\"b\\c\n</script>"), "\"a\\\"b\\\\c\\u000a\\u003c/script>\"");
    }
}
