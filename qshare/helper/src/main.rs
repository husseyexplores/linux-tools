//! qshare-helper: the only part of the qshare GUI that runs as root, started through
//! `pkexec`. It reads one request (JSON, `qshare_core::plan::Request`) on stdin, checks
//! every operation against a fixed list of what it may do and with which values, and only
//! then carries them out, without a shell. Anything unexpected is refused before any change.
//!
//! `--check` validates a request without changing anything (any user may run it).
#![forbid(unsafe_code)]

use qshare_core::{
    client, fstab,
    plan::{FileKind, Op, Read, Request},
    sys::{self, Accounts, Distro},
};
use std::{
    fs,
    io::{Read as _, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::{exit, Command, Stdio},
};

const SMB_CONF: &str = "/etc/samba/smb.conf";
const FSTAB: &str = "/etc/fstab";
const SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const MAX_FILE: usize = 1 << 20;

/// Who asked (pkexec says; sudo too). Root itself counts as uid 0.
struct Caller {
    uid: u32,
    gid: u32,
    home: PathBuf,
}

fn caller(acc: &Accounts) -> Caller {
    let uid = ["PKEXEC_UID", "SUDO_UID"].iter().find_map(|k| std::env::var(k).ok()?.parse().ok()).unwrap_or_else(|| nix::unistd::getuid().as_raw());
    let u = acc.users.iter().find(|u| u.uid == uid);
    Caller { uid, gid: u.map(|u| u.gid).unwrap_or(uid), home: u.map(|u| PathBuf::from(&u.home)).unwrap_or_default() }
}

fn user_name_ok(n: &str) -> bool {
    let mut c = n.chars();
    matches!(c.next(), Some(x) if x.is_ascii_alphabetic() || x == '_') && n.len() <= 32 && c.all(|x| x.is_ascii_alphanumeric() || "_.-".contains(x))
}

/// An absolute, plain path (no `..`, no `.`), not a system folder.
fn user_path(p: &str) -> Result<PathBuf, String> {
    let pb = PathBuf::from(p);
    if !pb.is_absolute() || p.contains('\0') || p.contains('\n') {
        return Err(format!("not a plain absolute path: {p}"));
    }
    if pb.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(format!("path with . or ..: {p}"));
    }
    let deny = ["/etc", "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/boot", "/proc", "/sys", "/dev", "/var/lib", "/var/log", "/root", "/snap"];
    if pb == Path::new("/") || deny.iter().any(|d| pb.starts_with(d)) || (pb.starts_with("/run") && !pb.starts_with("/run/media")) {
        return Err(format!("{p} is a system folder"));
    }
    Ok(pb)
}

fn existing_dir(p: &str) -> Result<PathBuf, String> {
    let pb = user_path(p)?;
    // Not through a symlink to somewhere else.
    match fs::symlink_metadata(&pb) {
        Ok(m) if m.is_dir() => Ok(pb),
        Ok(_) => Err(format!("{p} isn't a folder")),
        Err(e) => Err(format!("{p}: {e}")),
    }
}

/// A unit qshare may touch: Samba's own, or an automount unit for a path.
fn unit_ok(u: &str, automount: bool) -> bool {
    if automount {
        u.ends_with(".automount") && u.len() < 256 && u.chars().all(|c| c.is_ascii_alphanumeric() || ":_.\\-".contains(c))
    } else {
        ["smbd.service", "smb.service"].contains(&u)
    }
}

fn smb_mount(mp: &str) -> bool {
    client::mounts().iter().any(|m| m.mp == mp)
}

/// Checks one operation. Nothing runs until every operation of the request passed.
fn check(op: &Op, who: &Caller, acc: &Accounts, pw: Option<&str>) -> Result<(), String> {
    match op {
        Op::InstallFile { kind, path, contents } => {
            let want = match kind {
                FileKind::SmbConf { reload } => {
                    if reload.as_deref().is_some_and(|u| !unit_ok(u, false)) {
                        return Err("unexpected unit to reload".into());
                    }
                    SMB_CONF
                }
                FileKind::Fstab { umount, restart, stop, .. } => {
                    if restart.iter().chain(stop).any(|u| !unit_ok(u, true)) {
                        return Err("unexpected unit".into());
                    }
                    if umount.as_deref().is_some_and(|m| !smb_mount(m)) {
                        return Err("can only unmount SMB mounts".into());
                    }
                    FSTAB
                }
            };
            if path != Path::new(want) {
                return Err(format!("this kind of file goes only to {want}"));
            }
            if contents.len() > MAX_FILE || contents.contains('\0') {
                return Err("the new file is too big or not text".into());
            }
        }
        Op::SetSambaPassword { user, .. } => {
            if !user_name_ok(user) || acc.user(user).is_none() {
                return Err(format!("no Unix user {user}"));
            }
            match pw {
                Some(p) if !p.is_empty() && !p.contains(['\n', '\r', '\0']) => {}
                _ => return Err("a password is needed (one line, not empty)".into()),
            }
        }
        Op::SambaUser { user, .. } => {
            if !user_name_ok(user) || acc.user(user).is_none() {
                return Err(format!("no Unix user {user}"));
            }
        }
        Op::AddUnixUser { user } => {
            if !user_name_ok(user) || acc.user(user).is_some() {
                return Err(format!("can't add the user {user}"));
            }
        }
        Op::Mkdir { path, .. } => {
            user_path(path)?;
        }
        Op::Chmod { path, mode, .. } => {
            if mode != "o+x" && mode != "o+rx" {
                return Err("only o+x or o+rx".into());
            }
            existing_dir(path)?;
        }
        Op::SetFacl { path, user, perms, .. } => {
            if !["x", "rx", "rwx"].contains(&perms.as_str()) || !user_name_ok(user) || acc.user(user).is_none() {
                return Err("unexpected ACL".into());
            }
            existing_dir(path)?;
        }
        Op::Mount { src, mp, opts } => {
            let (h, s) = fstab::split_unc(src);
            if !src.starts_with("//") || h.is_empty() || s.is_empty() || src.contains([',', '\n', '\0']) || h.contains([' ', '\\']) {
                return Err(format!("not a share: {src}"));
            }
            existing_dir(mp)?;
            for o in opts {
                let (k, v) = o.split_once('=').unwrap_or((o.as_str(), ""));
                match k {
                    "guest" | "ro" | "rw" | "nofail" | "_netdev" | "noperm" | "nosuid" | "nodev" | "noexec" | "seal" | "nounix" | "mfsymlinks" if v.is_empty() => {}
                    "vers" if v.chars().all(|c| c.is_ascii_digit() || c == '.') || v == "default" => {}
                    "username" | "domain" if !v.is_empty() && !v.contains([',', '\n', '\0', '%']) => {}
                    "iocharset" if v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') => {}
                    "file_mode" | "dir_mode" if v.len() <= 5 && v.chars().all(|c| c.is_digit(8)) => {}
                    "sec" if ["ntlmssp", "ntlmv2", "krb5", "krb5i", "none"].contains(&v) => {}
                    "uid" if v.parse() == Ok(who.uid) => {}
                    "gid" if v.parse() == Ok(who.gid) => {}
                    "credentials" => check_creds(v, who)?,
                    _ => return Err(format!("mount option not allowed: {o}")),
                }
            }
        }
        Op::MountFstab { mp } => {
            let t = fs::read_to_string(FSTAB).unwrap_or_default();
            if !fstab::Fstab::parse(&t).entries().iter().any(|e| e.mp == *mp) {
                return Err(format!("{mp} isn't an SMB entry in {FSTAB}"));
            }
        }
        Op::Unmount { mp, .. } => {
            if !smb_mount(mp) {
                return Err(format!("{mp} isn't an SMB mount"));
            }
        }
        Op::InstallPackages { pkgs } => {
            let ok = ["samba", "smbclient", "samba-client", "cifs-utils", "wsdd", "avahi", "avahi-utils", "avahi-tools"];
            if pkgs.is_empty() || pkgs.iter().any(|p| !ok.contains(&p.as_str())) {
                return Err("only Samba's packages".into());
            }
        }
        Op::UfwAllowSamba { .. } | Op::FirewalldAllowSamba { .. } => {}
        Op::SeLabel { path } => {
            existing_dir(path)?;
        }
        Op::SetSebool { name } => {
            if name != "samba_enable_home_dirs" {
                return Err("only samba_enable_home_dirs".into());
            }
        }
        Op::Kill { pid } => {
            let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            if comm.trim() != "smbd" || *pid <= 1 {
                return Err("only an smbd client process".into());
            }
        }
    }
    Ok(())
}

/// A credentials file must be the caller's own, private, in qshare's folder (or root's).
fn check_creds(v: &str, who: &Caller) -> Result<(), String> {
    let p = PathBuf::from(v);
    let mine = who.uid != 0 && p.starts_with(who.home.join(".config/qshare/credentials"));
    let roots = p.starts_with("/etc/samba/credentials");
    if !(mine || roots) || p.components().any(|c| matches!(c, Component::ParentDir)) || v.contains([',', '\n', '\0']) {
        return Err("credentials must be under ~/.config/qshare/credentials or /etc/samba/credentials".into());
    }
    let m = fs::symlink_metadata(&p).map_err(|e| format!("{v}: {e}"))?;
    let owner = if mine { who.uid } else { 0 };
    if !m.is_file() || m.uid() != owner || m.permissions().mode() & 0o077 != 0 {
        return Err(format!("{v} must be a file of its owner only (mode 600)"));
    }
    Ok(())
}

fn check_read(r: &Read) -> Result<(), String> {
    match r {
        Read::SambaUsers | Read::Connections | Read::ConnectionsText => Ok(()),
        Read::Firewall(a) => {
            let ok: [&[&str]; 4] = [&["ufw", "status", "verbose"], &["firewall-cmd", "--list-all"], &["nft", "list", "ruleset"], &["iptables", "-S", "INPUT"]];
            if ok.iter().any(|x| x.iter().map(|s| s.to_string()).collect::<Vec<_>>() == *a) {
                Ok(())
            } else {
                Err("unexpected read".into())
            }
        }
    }
}

// ---- carrying out ----

/// Under `QSHARE_HELPER_TEST_ROOT` (honored only when NOT root) files go below that folder
/// and nothing system-wide runs: for testing the install logic without root.
fn test_root() -> Option<PathBuf> {
    if nix::unistd::geteuid().is_root() {
        return None;
    }
    std::env::var_os("QSHARE_HELPER_TEST_ROOT").map(PathBuf::from)
}

fn real(p: &Path) -> PathBuf {
    match test_root() {
        Some(r) => r.join(p.strip_prefix("/").unwrap_or(p)),
        None => p.to_path_buf(),
    }
}

fn run(argv: &[String]) -> Result<(), String> {
    if test_root().is_some() {
        eprintln!("(test) would run: {}", sys::shell(argv));
        return Ok(());
    }
    let st = Command::new(&argv[0]).args(&argv[1..]).env("PATH", SAFE_PATH).stdin(Stdio::null()).status().map_err(|e| format!("{}: {e}", argv[0]))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("{} failed (exit {})", sys::shell(argv), st.code().unwrap_or(-1)))
    }
}

/// Errors in a file, as its own checker counts them.
fn errors(kind: &FileKind, p: &Path) -> usize {
    let ps = p.display().to_string();
    match kind {
        FileKind::SmbConf { .. } => match Command::new("testparm").args(["-s", "--suppress-prompt", &ps]).env("PATH", SAFE_PATH).stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(s) if s.success() => 0,
            Ok(_) => 1,
            Err(_) => 0,
        },
        FileKind::Fstab { .. } => match Command::new("findmnt").args(["--verify", "--tab-file", &ps]).env("PATH", SAFE_PATH).output() {
            Ok(o) => {
                let t = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                t.lines().filter(|l| l.contains("[E]") || l.contains("parse error at")).count()
            }
            Err(_) => 0,
        },
    }
}

/// Backup, install (644, root), validate, restore on new errors, reload.
fn install(kind: &FileKind, path: &Path, contents: &str) -> Result<String, String> {
    let t = real(path);
    if let Some(d) = t.parent() {
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let had = t.exists();
    let before = if had { errors(kind, &t) } else { 0 };
    let bak = sys::backup_name(&t);
    if had {
        fs::copy(&t, &bak).map_err(|e| format!("backup: {e}"))?;
    }
    let tmp = t.with_extension("qshare-new");
    {
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp).map_err(|e| e.to_string())?;
        f.write_all(contents.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    if test_root().is_none() {
        nix::unistd::chown(&tmp, Some(nix::unistd::Uid::from_raw(0)), Some(nix::unistd::Gid::from_raw(0))).map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp, &t).map_err(|e| e.to_string())?;
    if errors(kind, &t) > before {
        if had {
            fs::copy(&bak, &t).map_err(|e| format!("restoring the backup failed: {e}"))?;
        } else {
            let _ = fs::remove_file(&t);
        }
        return Err(format!("{} finds new errors in the new {}: the old one is back", if matches!(kind, FileKind::SmbConf { .. }) { "testparm" } else { "findmnt --verify" }, path.display()));
    }
    match kind {
        FileKind::SmbConf { reload } => {
            if let Some(u) = reload {
                let _ = run(&sys::sv(&["systemctl", "reload", u]));
            }
        }
        FileKind::Fstab { daemon_reload, umount, restart, stop } => {
            for u in stop {
                let _ = run(&sys::sv(&["systemctl", "stop", u]));
            }
            if let Some(m) = umount {
                let _ = run(&sys::sv(&["umount", m]));
            }
            if *daemon_reload {
                run(&sys::sv(&["systemctl", "daemon-reload"]))?;
            }
            for u in restart {
                run(&sys::sv(&["systemctl", "restart", u]))?;
            }
        }
    }
    Ok(if had { format!("backup: {}", bak.display()) } else { String::new() })
}

fn set_password(user: &str, add: bool, pw: &str) -> Result<(), String> {
    if test_root().is_some() {
        eprintln!("(test) would set the Samba password of {user}");
        return Ok(());
    }
    let mut a = vec!["-s"];
    if add {
        a.push("-a");
    }
    let mut ch = Command::new("smbpasswd").args(&a).arg(user).env("PATH", SAFE_PATH).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(|e| format!("smbpasswd: {e}"))?;
    if let Some(mut i) = ch.stdin.take() {
        // Twice: new password, then the confirmation. Never echoed or logged.
        let _ = i.write_all(format!("{pw}\n{pw}\n").as_bytes());
    }
    let st = ch.wait().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("smbpasswd failed for {user}"))
    }
}

fn read(r: &Read) -> Result<String, String> {
    let argv = r.argv();
    let o = Command::new(&argv[0]).args(&argv[1..]).env("PATH", SAFE_PATH).stdin(Stdio::null()).output().map_err(|e| format!("{}: {e}", argv[0]))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("failed").to_string())
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("qshare-helper: {msg}");
    exit(1)
}

fn main() {
    let check_only = std::env::args().nth(1).as_deref() == Some("--check");
    if !check_only && !nix::unistd::geteuid().is_root() && test_root().is_none() {
        fail("run me through pkexec (I change system files)");
    }
    let mut input = String::new();
    if std::io::stdin().take(4 * MAX_FILE as u64).read_to_string(&mut input).is_err() {
        fail("can't read the request");
    }
    let req: Request = serde_json::from_str(&input).unwrap_or_else(|e| fail(&format!("bad request: {e}")));
    let acc = Accounts::load();
    let who = caller(&acc);
    if req.ops.is_empty() == req.read.is_none() {
        fail("a request has either operations or one read");
    }
    if let Some(r) = &req.read {
        if let Err(e) = check_read(r) {
            fail(&e);
        }
    }
    for op in &req.ops {
        if let Err(e) = check(op, &who, &acc, req.password.as_deref()) {
            fail(&e);
        }
    }
    if check_only {
        println!("ok");
        return;
    }
    if let Some(r) = &req.read {
        match read(r) {
            Ok(out) => print!("{out}"),
            Err(e) => fail(&e),
        }
        return;
    }
    let d = Distro::detect();
    for op in &req.ops {
        let res = match op {
            Op::InstallFile { kind, path, contents } => install(kind, path, contents).map(|m| {
                if !m.is_empty() {
                    println!("{m}");
                }
            }),
            Op::SetSambaPassword { user, add } => set_password(user, *add, req.password.as_deref().unwrap_or_default()),
            op => op.argvs(&d).unwrap_or_default().iter().try_for_each(|a| run(a)),
        };
        if let Err(e) = res {
            fail(&e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths() {
        assert!(user_path("/home/u/Videos").is_ok());
        assert!(user_path("/srv/share").is_ok());
        assert!(user_path("/run/media/u/disk").is_ok());
        for bad in ["/", "/etc/samba", "/usr/x", "/home/u/../../etc", "relative", "/run/user/1000", "/root/x", "/var/lib/samba"] {
            assert!(user_path(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn names_and_units() {
        assert!(user_name_ok("hsy") && user_name_ok("smb1") && !user_name_ok("-rf") && !user_name_ok("a b") && !user_name_ok("x;y"));
        assert!(unit_ok("smbd.service", false) && !unit_ok("sshd.service", false));
        assert!(unit_ok("home-u-mnt-nas-media.automount", true) && !unit_ok("x.service", true) && !unit_ok("a;b.automount", true));
    }
}
