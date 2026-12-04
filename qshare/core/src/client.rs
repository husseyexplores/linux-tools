//! Other machines' shares: finding servers, listing their shares, and the mounts on this machine.

use crate::{fstab, sys};
use std::{
    fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket},
    path::Path,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub addr: String,
    pub via: &'static str,
}

pub enum Ev {
    Found(Found),
    ScanDone(&'static str),
    Shares { host: String, res: Result<Vec<RShare>, String> },
    Vers { host: String, vers: Option<String> },
    Health { mp: String, h: Health },
    Status(Option<String>),
}

fn rand_uuid() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn between<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    // Matches <any:Tag ...>value</any:Tag> without caring about the namespace prefix.
    let open = s.find(&format!(":{tag}>")).or_else(|| s.find(&format!(":{tag} ")))?;
    let rest = &s[open..];
    let start = rest.find('>')? + 1;
    let end = rest[start..].find("</")?;
    Some(rest[start..start + end].trim())
}

/// WS-Discovery: what Windows 10/11 (and wsdd on Linux) answer to. A probe, then a Get for the name.
pub fn wsd(tx: Sender<Ev>) {
    let probe = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsd="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:wsdp="http://schemas.xmlsoap.org/ws/2006/02/devprof"><soap:Header><wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To><wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action><wsa:MessageID>urn:uuid:{}</wsa:MessageID></soap:Header><soap:Body><wsd:Probe><wsd:Types>wsdp:Device</wsd:Types></wsd:Probe></soap:Body></soap:Envelope>"#,
        rand_uuid()
    );
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        let _ = tx.send(Ev::ScanDone("wsd"));
        return;
    };
    let _ = sock.set_multicast_ttl_v4(1);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
    let dst: SocketAddr = "239.255.255.250:3702".parse().unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut gets = vec![];
    let end = Instant::now() + Duration::from_millis(2500);
    let mut sent = 0;
    let mut buf = vec![0u8; 65536];
    while Instant::now() < end {
        // UDP gets lost; ask twice.
        if sent < 2 {
            let _ = sock.send_to(probe.as_bytes(), dst);
            sent += 1;
        }
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
        if !msg.contains("ProbeMatch") {
            continue;
        }
        let ip = from.ip().to_string();
        if !seen.insert(ip.clone()) {
            continue;
        }
        let epr = between(&msg, "Address").unwrap_or("").to_string();
        let xaddr = between(&msg, "XAddrs").and_then(|x| x.split_whitespace().find(|a| a.contains(&ip)).or_else(|| x.split_whitespace().next())).map(String::from);
        let tx = tx.clone();
        gets.push(std::thread::spawn(move || {
            let name = wsd_name(&ip, &epr, xaddr.as_deref()).unwrap_or_default();
            let _ = tx.send(Ev::Found(Found { name, addr: ip, via: "wsd" }));
        }));
    }
    for g in gets {
        let _ = g.join();
    }
    let _ = tx.send(Ev::ScanDone("wsd"));
}

/// Asks a WSD host for its computer name (an HTTP POST of a SOAP Get).
fn wsd_name(ip: &str, epr: &str, xaddr: Option<&str>) -> Option<String> {
    let url = xaddr.map(String::from).unwrap_or_else(|| format!("http://{ip}:5357/{}", epr.trim_start_matches("urn:uuid:")));
    let rest = url.strip_prefix("http://")?;
    let (hostport, path) = rest.split_once('/').map(|(h, p)| (h.to_string(), format!("/{p}"))).unwrap_or((rest.to_string(), "/".into()));
    let addr = if hostport.contains(':') && !hostport.starts_with('[') { hostport.clone() } else { format!("{hostport}:5357") };
    let sa = addr.to_socket_addrs().ok()?.next()?;
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing"><soap:Header><wsa:To>{epr}</wsa:To><wsa:Action>http://schemas.xmlsoap.org/ws/2004/09/transfer/Get</wsa:Action><wsa:MessageID>urn:uuid:{}</wsa:MessageID><wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo></soap:Header><soap:Body/></soap:Envelope>"#,
        rand_uuid()
    );
    let mut s = TcpStream::connect_timeout(&sa, Duration::from_millis(1500)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    let req = format!("POST {path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/soap+xml\r\nUser-Agent: wsd\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    s.write_all(req.as_bytes()).ok()?;
    let mut resp = vec![];
    let _ = s.take(256 * 1024).read_to_end(&mut resp);
    let r = String::from_utf8_lossy(&resp);
    // "NAME/Workgroup:WORKGROUP" or "NAME/Domain:corp"
    let c = between(&r, "Computer")?;
    Some(c.split('/').next().unwrap_or(c).to_string())
}

/// NetBIOS: a broadcast for every name, then which of them run a file server (<20>).
pub fn netbios(tx: Sender<Ev>) {
    if sys::which("nmblookup").is_some() {
        if let Some(o) = sys::run(&["nmblookup", "*"], 6) {
            let mut ips: Vec<String> = o.stdout.lines().filter(|l| l.contains("*<00>")).filter_map(|l| l.split_whitespace().find(|w| w.parse::<Ipv4Addr>().is_ok())).map(String::from).collect();
            ips.dedup();
            let mut hs = vec![];
            for ip in ips {
                let tx = tx.clone();
                hs.push(std::thread::spawn(move || {
                    let Some(o) = sys::run(&["nmblookup", "-A", &ip], 5) else { return };
                    let mut name = String::new();
                    let mut server = false;
                    for l in o.stdout.lines() {
                        let t = l.trim();
                        if t.contains("<20>") {
                            server = true;
                            name = t.split_whitespace().next().unwrap_or("").to_string();
                        } else if name.is_empty() && t.contains("<00>") && !t.contains("<GROUP>") {
                            name = t.split_whitespace().next().unwrap_or("").to_string();
                        }
                    }
                    if server {
                        let _ = tx.send(Ev::Found(Found { name, addr: ip, via: "netbios" }));
                    }
                }));
            }
            for h in hs {
                let _ = h.join();
            }
        }
    }
    let _ = tx.send(Ev::ScanDone("netbios"));
}

/// mDNS: macOS, NAS boxes and Linux machines running Avahi announce _smb._tcp.
pub fn mdns(tx: Sender<Ev>) {
    if sys::which("avahi-browse").is_some() {
        if let Some(o) = sys::run(&["avahi-browse", "-rtpk", "_smb._tcp"], 6) {
            for l in o.stdout.lines().filter(|l| l.starts_with('=')) {
                let f: Vec<&str> = l.split(';').collect();
                if f.len() > 8 && f[2] == "IPv4" {
                    let host = f[6].trim_end_matches(".local").to_string();
                    let _ = tx.send(Ev::Found(Found { name: host, addr: f[7].to_string(), via: "mdns" }));
                }
            }
        }
    }
    let _ = tx.send(Ev::ScanDone("mdns"));
}

/// A host typed in by hand: resolve it and see whether port 445 answers.
pub fn manual(tx: Sender<Ev>, host: String) {
    let addr = (host.as_str(), 445).to_socket_addrs().ok().and_then(|mut a| a.find(|x| x.is_ipv4()).or_else(|| (host.as_str(), 445).to_socket_addrs().ok()?.next()));
    let a = addr.map(|a| a.ip().to_string()).unwrap_or_default();
    let name = if a == host { String::new() } else { host.clone() };
    let _ = tx.send(Ev::Found(Found { name, addr: if a.is_empty() { host } else { a }, via: "manual" }));
    let _ = tx.send(Ev::ScanDone("manual"));
}

pub fn port_open(host: &str, ms: u64) -> bool {
    let Ok(addrs) = (host, 445).to_socket_addrs() else { return false };
    addrs.into_iter().any(|a| TcpStream::connect_timeout(&a, Duration::from_millis(ms)).is_ok())
}

#[derive(Clone, Debug)]
pub struct RShare {
    pub name: String,
    pub kind: String,
    pub comment: String,
}

/// smbclient's -A file and mount.cifs' credentials= file share one format.
pub fn creds_text(user: &str, pass: &str, domain: &str) -> String {
    let mut s = format!("username={user}\npassword={pass}\n");
    if !domain.is_empty() {
        s.push_str(&format!("domain={domain}\n"));
    }
    s
}

/// Lists a server's shares with `smbclient -L` (as guest, or with a credentials file).
pub fn list_shares(host: &str, creds: Option<&Path>) -> Result<Vec<RShare>, String> {
    if sys::which("smbclient").is_none() {
        return Err("smbclient isn't installed".into());
    }
    let target = format!("//{host}");
    let cf = creds.map(|p| p.display().to_string());
    let mut argv = vec!["smbclient", "-L", &target, "-g"];
    match &cf {
        Some(c) => argv.extend(["-A", c.as_str()]),
        None => argv.push("-N"),
    }
    let o = sys::run(&argv, 12).ok_or("smbclient didn't answer in 12 s")?;
    let mut v = vec![];
    for l in o.stdout.lines() {
        let f: Vec<&str> = l.splitn(3, '|').collect();
        if f.len() >= 2 && matches!(f[0], "Disk" | "Printer" | "IPC") {
            v.push(RShare { kind: f[0].into(), name: f[1].into(), comment: f.get(2).unwrap_or(&"").to_string() });
        }
    }
    if v.is_empty() || !o.ok {
        let all = format!("{}{}", o.stdout, o.stderr);
        if let Some(code) = all.split_whitespace().find(|w| w.starts_with("NT_STATUS_")) {
            if v.is_empty() {
                return Err(explain_status(code));
            }
        }
        if v.is_empty() {
            return Err(all.lines().find(|l| !l.trim().is_empty()).unwrap_or("no shares").trim().to_string());
        }
    }
    v.sort_by_key(|s| (s.kind != "Disk", s.name.ends_with('$'), s.name.to_lowercase()));
    Ok(v)
}

pub fn explain_status(code: &str) -> String {
    let why = match code {
        "NT_STATUS_ACCESS_DENIED" | "NT_STATUS_LOGON_FAILURE" | "NT_STATUS_WRONG_PASSWORD" => "needs a user name and password (c)",
        "NT_STATUS_ACCOUNT_DISABLED" => "that account is disabled on the server",
        "NT_STATUS_CONNECTION_REFUSED" => "nothing listens on port 445 there (Samba stopped, or a firewall)",
        "NT_STATUS_HOST_UNREACHABLE" | "NT_STATUS_NETWORK_UNREACHABLE" => "the host can't be reached",
        "NT_STATUS_IO_TIMEOUT" => "no answer: the host is off or a firewall drops port 445",
        "NT_STATUS_INVALID_NETWORK_RESPONSE" | "NT_STATUS_CONNECTION_DISCONNECTED" | "NT_STATUS_CONNECTION_RESET" => "the server hung up: it may speak only SMB1, which this client refuses",
        "NT_STATUS_BAD_NETWORK_NAME" => "no such share",
        "NT_STATUS_NOT_SUPPORTED" => "the server refused the protocol (SMB1 only?)",
        "NT_STATUS_UNSUCCESSFUL" | "NT_STATUS_OBJECT_NAME_NOT_FOUND" => "the name can't be resolved",
        _ => "",
    };
    if why.is_empty() {
        code.to_string()
    } else {
        format!("{why} ({code})")
    }
}

/// The newest SMB dialect a server speaks, as mount.cifs' vers= value.
pub fn probe_vers(host: &str) -> Option<String> {
    sys::which("smbclient")?;
    let target = format!("//{host}");
    for (proto, vers) in [("SMB3_11", "3.1.1"), ("SMB3_02", "3.02"), ("SMB3_00", "3.0"), ("SMB2_10", "2.1"), ("SMB2_02", "2.0"), ("NT1", "1.0")] {
        let min = format!("client min protocol={proto}");
        let max = format!("client max protocol={proto}");
        let o = sys::run(&["smbclient", "-L", &target, "-N", "-g", "--option", &min, "--option", &max], 6)?;
        let all = format!("{}{}", o.stdout, o.stderr);
        let refused = ["protocol negotiation failed", "NT_STATUS_CONNECTION_DISCONNECTED", "NT_STATUS_CONNECTION_RESET", "NT_STATUS_INVALID_NETWORK_RESPONSE", "NT_STATUS_NOT_SUPPORTED", "NT_STATUS_INVALID_PARAMETER"];
        if all.contains("NT_STATUS_CONNECTION_REFUSED") || all.contains("NT_STATUS_IO_TIMEOUT") || all.contains("NT_STATUS_HOST_UNREACHABLE") {
            return None;
        }
        if !refused.iter().any(|r| all.contains(r)) {
            return Some(vers.into());
        }
    }
    None
}

// ---- mounts ----

#[derive(Clone, Debug, PartialEq)]
pub enum Health {
    Ok,
    /// The folder doesn't answer: the server went away while mounted.
    Hung,
    /// Port 445 on the server doesn't answer.
    Unreachable,
    /// The folder can't be read (an automount that failed: wrong password, no such share).
    Error(String),
}

#[derive(Clone, Debug)]
pub struct Mounted {
    pub src: String,
    pub mp: String,
    pub fstype: String,
    pub opts: String,
}

/// SMB mounts (and systemd automount points) from /proc/self/mountinfo.
pub fn mounts() -> Vec<Mounted> {
    let txt = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    txt.lines()
        .filter_map(|l| {
            let (a, b) = l.split_once(" - ")?;
            let af: Vec<&str> = a.split(' ').collect();
            let bf: Vec<&str> = b.split(' ').collect();
            if af.len() < 6 || bf.len() < 3 {
                return None;
            }
            let fstype = bf[0];
            (fstab::is_smb(fstype) || fstype == "autofs").then(|| Mounted { src: fstab::unescape(bf[1]), mp: fstab::unescape(af[4]), fstype: fstype.into(), opts: format!("{},{}", af[5], bf[2]) })
        })
        .collect()
}

/// Checks a mount without hanging the caller: a stuck CIFS mount blocks stat() for minutes.
pub fn health(tx: Sender<Ev>, mp: String, host: String) {
    std::thread::spawn(move || {
        let (t2, r2) = std::sync::mpsc::channel();
        let p = mp.clone();
        std::thread::spawn(move || {
            let r = fs::read_dir(&p).map(|_| ()).map_err(|e| e.to_string());
            let _ = t2.send(r);
        });
        let h = match r2.recv_timeout(Duration::from_secs(4)) {
            Ok(Ok(())) => Health::Ok,
            Ok(Err(e)) => Health::Error(e),
            Err(_) => {
                if port_open(&host, 1500) {
                    Health::Hung
                } else {
                    Health::Unreachable
                }
            }
        };
        let _ = tx.send(Ev::Health { mp, h });
    });
}

/// Is `ip` one of this machine's own addresses?
pub fn is_local(ip: &str) -> bool {
    let Ok(a) = ip.parse::<IpAddr>() else { return false };
    if a.is_loopback() {
        return true;
    }
    sys::nets().iter().any(|(o, _)| IpAddr::V4(Ipv4Addr::from(*o)) == a)
}

/// A server found on the network (merged from every way it answered).
#[derive(Clone, Debug)]
pub struct Host {
    pub name: String,
    pub addr: String,
    pub via: Vec<&'static str>,
    /// This machine itself.
    pub local: bool,
}

impl Host {
    pub fn display(&self) -> String {
        if self.name.is_empty() {
            self.addr.clone()
        } else {
            self.name.clone()
        }
    }
}

/// Adds a found server, or folds it into the one already known by address or name.
pub fn merge(hosts: &mut Vec<Host>, f: Found) {
    let key = |h: &Host| h.addr.eq_ignore_ascii_case(&f.addr) || (!f.name.is_empty() && (h.name.eq_ignore_ascii_case(&f.name) || h.addr.eq_ignore_ascii_case(&f.name)));
    if let Some(h) = hosts.iter_mut().find(|h| key(h)) {
        if !h.via.contains(&f.via) {
            h.via.push(f.via);
        }
        if h.name.is_empty() || (h.name == h.addr && !f.name.is_empty()) {
            h.name = f.name.clone();
        }
        if h.addr.parse::<IpAddr>().is_err() && f.addr.parse::<IpAddr>().is_ok() {
            h.addr = f.addr.clone();
        }
        return;
    }
    let local = is_local(&f.addr);
    hosts.push(Host { name: f.name, addr: f.addr, via: vec![f.via], local });
    hosts.sort_by_key(|h| (h.local, h.display().to_lowercase()));
}
