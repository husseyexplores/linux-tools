//! The machine: distro, programs, services, users, addresses, and running things as root.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    Debian,
    Arch,
    Fedora,
    Suse,
    Other,
}

#[derive(Clone, Debug)]
pub struct Distro {
    pub fam: Family,
    pub name: String,
    pub omarchy: bool,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

impl Distro {
    pub fn detect() -> Distro {
        let txt = fs::read_to_string("/etc/os-release").or_else(|_| fs::read_to_string("/usr/lib/os-release")).unwrap_or_default();
        let mut kv = HashMap::new();
        for l in txt.lines() {
            if let Some((k, v)) = l.split_once('=') {
                kv.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
            }
        }
        let ids = format!("{} {}", kv.get("ID").cloned().unwrap_or_default(), kv.get("ID_LIKE").cloned().unwrap_or_default()).to_lowercase();
        let has = |w: &str| ids.split_whitespace().any(|x| x == w);
        let fam = if has("debian") || has("ubuntu") {
            Family::Debian
        } else if has("arch") {
            Family::Arch
        } else if has("fedora") || has("rhel") || has("centos") {
            Family::Fedora
        } else if has("suse") || has("opensuse") {
            Family::Suse
        } else {
            Family::Other
        };
        let h = home();
        let omarchy = h.join(".local/share/omarchy").is_dir() || h.join(".config/omarchy").is_dir();
        let name = kv.get("NAME").cloned().unwrap_or_else(|| "Linux".into());
        Distro { fam, name, omarchy }
    }

    pub fn label(&self) -> String {
        if self.omarchy {
            "Omarchy".into()
        } else {
            self.name.split_whitespace().next().unwrap_or("Linux").to_string()
        }
    }

    /// The packages that provide a piece, on this distro.
    pub fn packages(&self, what: Pkg) -> Option<Vec<String>> {
        let p: &[&str] = match (self.fam, what) {
            (Family::Debian, Pkg::Server) => &["samba"],
            (Family::Debian, Pkg::Client) => &["smbclient"],
            (Family::Arch, Pkg::Server | Pkg::Client) => &["samba"],
            (Family::Fedora | Family::Suse, Pkg::Server) => &["samba"],
            (Family::Fedora | Family::Suse, Pkg::Client) => &["samba-client"],
            (Family::Other, _) => return None,
            (_, Pkg::Cifs) => &["cifs-utils"],
            (_, Pkg::Wsdd) => &["wsdd"],
        };
        Some(p.iter().map(|s| s.to_string()).collect())
    }

    /// The package manager's install command, without the packages.
    pub fn install_cmd(&self) -> Vec<String> {
        sv(match self.fam {
            Family::Debian => &["apt-get", "install", "-y"],
            Family::Arch => &["pacman", "-S", "--needed", "--noconfirm"],
            Family::Fedora => &["dnf", "install", "-y"],
            Family::Suse => &["zypper", "install", "-y"],
            Family::Other => &["false"],
        })
    }

    pub fn install(&self, what: Pkg) -> Option<Vec<String>> {
        let mut v = self.install_cmd();
        v.extend(self.packages(what)?);
        Some(v)
    }

    /// The install line for every distro, for messages.
    pub fn install_hint(&self, what: Pkg) -> String {
        match self.install(what) {
            Some(v) => format!("sudo {}", v.join(" ")),
            None => match what {
                Pkg::Server => "install the samba package (apt install samba · pacman -S samba · dnf install samba)".into(),
                Pkg::Client => "install smbclient (apt install smbclient · pacman -S samba · dnf install samba-client)".into(),
                Pkg::Cifs => "install cifs-utils (apt / pacman / dnf install cifs-utils)".into(),
                Pkg::Wsdd => "install wsdd (apt / pacman / dnf install wsdd)".into(),
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pkg {
    Server,
    Client,
    Cifs,
    Wsdd,
}

/// Finds a program on PATH, and in the sbin folders a normal user's PATH may lack.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let extra = ["/usr/local/sbin", "/usr/sbin", "/sbin", "/usr/bin", "/bin"].map(PathBuf::from);
    std::env::split_paths(&path).chain(extra).map(|d| d.join(name)).find(|p| fs::metadata(p).is_ok_and(|m| m.is_file()))
}

pub fn is_root() -> bool {
    nix::unistd::geteuid().is_root()
}

pub fn me() -> String {
    nix::unistd::User::from_uid(nix::unistd::getuid()).ok().flatten().map(|u| u.name).or_else(|| std::env::var("USER").ok()).unwrap_or_default()
}

pub struct Out {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a command, giving up after `secs` (the child is killed).
pub fn run(argv: &[&str], secs: u64) -> Option<Out> {
    run_in(argv, None, secs)
}

pub fn run_in(argv: &[&str], input: Option<&str>, secs: u64) -> Option<Out> {
    let prog = if argv[0].contains('/') { PathBuf::from(argv[0]) } else { which(argv[0])? };
    let mut child = Command::new(prog)
        .args(&argv[1..])
        .env("LC_ALL", "C")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let (Some(i), Some(mut si)) = (input, child.stdin.take()) {
        let _ = si.write_all(i.as_bytes());
    }
    // Read both pipes on threads so a chatty child can't block on a full pipe.
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let t1 = std::thread::spawn(move || {
        let mut s = vec![];
        let _ = so.read_to_end(&mut s);
        s
    });
    let t2 = std::thread::spawn(move || {
        let mut s = vec![];
        let _ = se.read_to_end(&mut s);
        s
    });
    let end = Instant::now() + Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = String::from_utf8_lossy(&t1.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&t2.join().unwrap_or_default()).into_owned();
    Some(Out { ok: status.is_some_and(|s| s.success()), code: status.and_then(|s| s.code()), stdout, stderr })
}

static READY: AtomicBool = AtomicBool::new(false);

/// How root steps are run: directly when already root, else through sudo, else pkexec.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Elevate {
    Root,
    Sudo,
    Pkexec,
    None,
}

impl Elevate {
    pub fn detect() -> Elevate {
        if is_root() {
            Elevate::Root
        } else if which("sudo").is_some() {
            Elevate::Sudo
        } else if which("pkexec").is_some() {
            Elevate::Pkexec
        } else {
            Elevate::None
        }
    }
    pub fn wrap(self, argv: &[String]) -> Vec<String> {
        let mut v = match self {
            Elevate::Root | Elevate::None => vec![],
            Elevate::Sudo => vec!["sudo".to_string()],
            Elevate::Pkexec => vec!["pkexec".to_string()],
        };
        v.extend(argv.iter().cloned());
        v
    }
    /// Can root commands run now without asking for a password?
    pub fn ready(self) -> bool {
        match self {
            Elevate::Root => true,
            Elevate::Sudo => {
                let ok = run(&["sudo", "-n", "true"], 3).is_some_and(|o| o.ok);
                READY.store(ok, Ordering::Relaxed);
                ok
            }
            _ => false,
        }
    }
    /// Root, or sudo that worked a moment ago: no process started to find out.
    pub fn ready_cached(self) -> bool {
        self == Elevate::Root || (self == Elevate::Sudo && READY.load(Ordering::Relaxed))
    }
    pub fn mark_ready(self) {
        if self == Elevate::Sudo {
            READY.store(true, Ordering::Relaxed);
        }
    }
    /// A root command run without a terminal (only once `ready()`).
    pub fn quiet(self, argv: &[String]) -> Vec<String> {
        match self {
            Elevate::Sudo => {
                let mut v = vec!["sudo".to_string(), "-n".to_string()];
                v.extend(argv.iter().cloned());
                v
            }
            _ => self.wrap(argv),
        }
    }
}

/// Shell-quotes a command for showing it.
pub fn shell(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

pub fn stamp() -> String {
    jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string()
}

/// `<file>.qshare-<time>`, with -2, -3… when two writes land in the same second.
pub fn backup_name(p: &Path) -> PathBuf {
    let base = format!("{}.qshare-{}", p.display(), stamp());
    let mut b = PathBuf::from(&base);
    let mut n = 2;
    while b.exists() {
        b = PathBuf::from(format!("{base}-{n}"));
        n += 1;
    }
    b
}

/// A private folder for temporary files (tmpfs under /run/user when there is one).
pub fn scratch() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("qshare-{}", nix::unistd::getuid()));
    let _ = fs::create_dir_all(&d);
    let _ = set_mode(&d, 0o700);
    d
}

pub fn set_mode(p: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
}

/// Writes a file only its owner can read (mode 600 from the start).
pub fn write_private(p: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let _ = fs::remove_file(p);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(p)?;
    f.write_all(text.as_bytes())
}

/// Can the current user replace this file without root?
pub fn writable(p: &Path) -> bool {
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let ok = |q: &Path| nix::unistd::access(q, nix::unistd::AccessFlags::W_OK).is_ok();
    ok(dir) && (!p.exists() || ok(p))
}

// ---- services ----

#[derive(Clone, Debug, Default)]
pub struct Unit {
    pub name: String,
    pub what: &'static str,
    pub exists: bool,
    pub active: String,
    pub enabled: String,
}

impl Unit {
    pub fn running(&self) -> bool {
        self.active == "active"
    }
    pub fn is_enabled(&self) -> bool {
        matches!(self.enabled.as_str(), "enabled" | "enabled-runtime" | "static" | "alias" | "indirect")
    }
}

const UNIT_DIRS: [&str; 5] = ["/etc/systemd/system", "/run/systemd/system", "/usr/lib/systemd/system", "/lib/systemd/system", "/usr/local/lib/systemd/system"];

fn unit_exists(n: &str) -> bool {
    UNIT_DIRS.iter().any(|d| Path::new(d).join(n).exists())
}

/// The first of these unit names this system has (or the first, if none).
fn pick(names: &[&str]) -> (String, bool) {
    for n in names {
        if unit_exists(n) {
            return (n.to_string(), true);
        }
    }
    (names[0].to_string(), false)
}

/// smbd/nmbd on Debian and Ubuntu, smb/nmb on Fedora, Arch and SUSE; wsdd under its several names.
pub fn units(d: &Distro) -> Vec<Unit> {
    let (smb, nmb): (&[&str], &[&str]) = match d.fam {
        Family::Debian => (&["smbd.service", "smb.service"], &["nmbd.service", "nmb.service"]),
        _ => (&["smb.service", "smbd.service"], &["nmb.service", "nmbd.service"]),
    };
    let mut v = vec![];
    for (names, what) in [(smb, "file sharing"), (nmb, "NetBIOS names (old Windows browsing)"), (&["wsdd-server.service", "wsdd.service", "wsdd2.service"][..], "lets Windows 10/11 see this machine")] {
        let (name, exists) = pick(names);
        v.push(Unit { name, what, exists, ..Default::default() });
    }
    refresh_units(&mut v);
    v
}

pub fn refresh_units(v: &mut [Unit]) {
    let names: Vec<&str> = v.iter().map(|u| u.name.as_str()).collect();
    let mut argv = vec!["systemctl", "show", "--no-pager", "-p", "Id,ActiveState,UnitFileState,LoadState"];
    argv.extend(&names);
    let Some(o) = run(&argv, 5) else { return };
    for block in o.stdout.split("\n\n") {
        let mut m = HashMap::new();
        for l in block.lines() {
            if let Some((k, val)) = l.split_once('=') {
                m.insert(k, val);
            }
        }
        if let Some(u) = v.iter_mut().find(|u| Some(&u.name.as_str()) == m.get("Id")) {
            u.active = m.get("ActiveState").unwrap_or(&"").to_string();
            u.enabled = m.get("UnitFileState").unwrap_or(&"").to_string();
            if m.get("LoadState") == Some(&"loaded") {
                u.exists = true;
            }
        }
    }
}

// ---- users and groups ----

#[derive(Clone, Debug)]
pub struct PwUser {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

#[derive(Clone, Debug, Default)]
pub struct Accounts {
    pub users: Vec<PwUser>,
    /// group name → (gid, members)
    pub groups: HashMap<String, (u32, Vec<String>)>,
}

impl Accounts {
    pub fn load() -> Accounts {
        let users = fs::read_to_string("/etc/passwd")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                (f.len() >= 7).then(|| PwUser { name: f[0].into(), uid: f[2].parse().unwrap_or(u32::MAX), gid: f[3].parse().unwrap_or(u32::MAX), home: f[5].into() })
            })
            .collect();
        let groups = fs::read_to_string("/etc/group")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                (f.len() >= 4).then(|| (f[0].to_string(), (f[2].parse().unwrap_or(u32::MAX), f[3].split(',').filter(|s| !s.is_empty()).map(String::from).collect())))
            })
            .collect();
        Accounts { users, groups }
    }

    pub fn user(&self, n: &str) -> Option<&PwUser> {
        self.users.iter().find(|u| u.name == n)
    }

    /// Every group id a user is in (primary and supplementary).
    pub fn gids(&self, n: &str) -> Vec<u32> {
        let mut v: Vec<u32> = self.user(n).map(|u| vec![u.gid]).unwrap_or_default();
        v.extend(self.groups.values().filter(|(_, m)| m.iter().any(|x| x == n)).map(|(g, _)| *g));
        v
    }

    pub fn in_group(&self, user: &str, group: &str) -> bool {
        match self.groups.get(group) {
            Some((gid, m)) => m.iter().any(|x| x == user) || self.user(user).is_some_and(|u| u.gid == *gid),
            None => false,
        }
    }
}

// ---- network ----

/// This machine's IPv4 networks as (address, prefix length), loopback excluded.
pub fn nets() -> Vec<([u8; 4], u8)> {
    let Some(o) = run(&["ip", "-4", "-o", "addr", "show"], 3) else { return vec![] };
    o.stdout
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            it.find(|w| *w == "inet")?;
            let (a, p) = it.next()?.split_once('/')?;
            let ip: std::net::Ipv4Addr = a.parse().ok()?;
            (!ip.is_loopback()).then(|| (ip.octets(), p.parse().unwrap_or(24)))
        })
        .collect()
}

/// Whether `addr` is let in by a Samba `hosts allow` list (prefixes, CIDR, masks, EXCEPT).
pub fn allowed_by(list: &str, addr: [u8; 4]) -> bool {
    let words = crate::conf::split_list(list);
    let ip = std::net::Ipv4Addr::from(addr);
    let s = ip.to_string();
    let matches = |w: &str| -> bool {
        let w = w.trim();
        if w.eq_ignore_ascii_case("all") {
            return true;
        }
        if w.ends_with('.') {
            return s.starts_with(w);
        }
        if let Some((net, m)) = w.split_once('/') {
            let Ok(n) = net.parse::<std::net::Ipv4Addr>() else { return false };
            let mask: u32 = if let Ok(bits) = m.parse::<u32>() {
                if bits == 0 { 0 } else { u32::MAX << (32 - bits.min(32)) }
            } else if let Ok(mm) = m.parse::<std::net::Ipv4Addr>() {
                u32::from(mm)
            } else {
                return false;
            };
            return u32::from(n) & mask == u32::from(ip) & mask;
        }
        w == s
    };
    // "a b EXCEPT c": in a but not c.
    let mut ok = false;
    let mut except = false;
    for w in words {
        if w.eq_ignore_ascii_case("except") {
            except = true;
            continue;
        }
        if except {
            if ok && matches(&w) {
                ok = false;
            }
        } else if matches(&w) {
            ok = true;
        }
    }
    ok
}

pub fn short(p: &str) -> String {
    let h = home();
    let h = h.to_string_lossy();
    match p.strip_prefix(h.as_ref()) {
        Some(r) if h != "/" && (r.is_empty() || r.starts_with('/')) => format!("~{r}"),
        _ => p.to_string(),
    }
}

pub fn expand(p: &str) -> String {
    match p.strip_prefix('~') {
        Some(r) if r.is_empty() || r.starts_with('/') => format!("{}{r}", home().display()),
        _ => p.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosts_allow() {
        let a = [192, 168, 1, 16];
        assert!(allowed_by("192.168.1. 127.", a));
        assert!(allowed_by("192.168.0.0/16", a));
        assert!(allowed_by("192.168.1.0/255.255.255.0", a));
        assert!(!allowed_by("10.0.0.0/8, 127.0.0.1", a));
        assert!(!allowed_by("192.168. EXCEPT 192.168.1.16", a));
        assert!(allowed_by("ALL", a));
    }
}

/// A name safe for a file or folder.
pub fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect()
}

/// systemd's unit name for a path (systemd-escape -p).
pub fn unit_escape(p: &str) -> String {
    let t = p.trim_matches('/');
    if t.is_empty() {
        return "-".into();
    }
    let mut o = String::new();
    for (i, b) in t.bytes().enumerate() {
        match b {
            b'/' => o.push('-'),
            b'.' if i == 0 => o.push_str("\\x2e"),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b':' | b'_' | b'.' => o.push(b as char),
            _ => o.push_str(&format!("\\x{b:02x}")),
        }
    }
    o
}

/// Writes a user-owned file: a timestamped copy first, then the new text through a rename.
pub fn write_with_backup(path: &Path, text: &str) -> std::io::Result<PathBuf> {
    let bak = backup_name(path);
    if path.exists() {
        fs::copy(path, &bak)?;
    }
    let tmp = PathBuf::from(format!("{}.qshare-new", path.display()));
    fs::write(&tmp, text)?;
    if let Ok(m) = fs::metadata(path) {
        let _ = fs::set_permissions(&tmp, m.permissions());
    }
    fs::rename(&tmp, path)?;
    Ok(bak)
}
