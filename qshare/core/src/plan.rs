//! Root steps as data. Core never runs them: a frontend carries them out its own way
//! (the TUI as one `sudo sh -c` in the real terminal, a GUI through a fixed-purpose helper).

use crate::sys::{self, Distro};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// What to do after a file is installed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FileKind {
    /// smb.conf: validated with testparm, then the service reloaded (if given).
    SmbConf { reload: Option<String> },
    /// fstab: validated with findmnt --verify, then systemd re-reads it.
    Fstab { daemon_reload: bool, umount: Option<String>, restart: Vec<String>, stop: Vec<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum UserAct {
    Enable,
    Disable,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Umount {
    Normal,
    Lazy,
    Force,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    /// Back up `path`, install `contents` (mode 644, root:root), validate, restore the
    /// backup if validation fails, then reload.
    InstallFile { kind: FileKind, path: PathBuf, contents: String },
    /// smbpasswd (-a for a new user). The password is typed into smbpasswd itself by the
    /// TUI; a GUI helper may feed it on stdin (`smbpasswd -s`).
    SetSambaPassword { user: String, add: bool },
    SambaUser { user: String, act: UserAct },
    /// A Unix account that can't log in (no home, nologin shell), for share-only users.
    AddUnixUser { user: String },
    Mkdir { path: String, root: bool },
    /// Only o+x (pass through) or o+rx (read), never write for everyone.
    Chmod { path: String, mode: String, root: bool },
    SetFacl { path: String, user: String, perms: String, root: bool },
    Mount { src: String, mp: String, opts: Vec<String> },
    /// Mount an fstab entry by its mount point.
    MountFstab { mp: String },
    Unmount { mp: String, how: Umount },
    InstallPackages { pkgs: Vec<String> },
    UfwAllowSamba { wsdd: bool },
    FirewalldAllowSamba { wsdd: bool },
    SeLabel { path: String },
    SetSebool { name: String },
    Kill { pid: u32 },
}

/// Things only root may read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Read {
    SambaUsers,
    Connections,
    /// Plain smbstatus, for Samba before 4.16 (no --json).
    ConnectionsText,
    Firewall(Vec<String>),
}

impl Read {
    pub fn argv(&self) -> Vec<String> {
        match self {
            Read::SambaUsers => sys::sv(&["pdbedit", "-L", "-w"]),
            Read::Connections => sys::sv(&["smbstatus", "--json"]),
            Read::ConnectionsText => sys::sv(&["smbstatus"]),
            Read::Firewall(a) => a.clone(),
        }
    }
}

/// What a change needs from root, with what to show before it runs.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub label: String,
    pub ops: Vec<Op>,
    /// A unified diff of the file it changes (empty for commands only).
    pub diff: Vec<String>,
    /// Extra lines for the confirmation (an fstab line, a warning).
    pub note: Vec<String>,
}

impl Plan {
    pub fn new(label: impl Into<String>, ops: Vec<Op>) -> Plan {
        Plan { label: label.into(), ops, ..Default::default() }
    }
    pub fn needs_root(&self) -> bool {
        self.ops.iter().any(|o| o.root())
    }
    /// Needs a terminal: something there asks for a password itself.
    pub fn interactive(&self) -> bool {
        self.ops.iter().any(|o| matches!(o, Op::SetSambaPassword { .. }) || matches!(o, Op::Mount { opts, .. } if opts.iter().any(|x| x.starts_with("username=")) && !opts.iter().any(|x| x.starts_with("credentials="))))
    }
}

impl Op {
    pub fn root(&self) -> bool {
        match self {
            Op::Mkdir { root, .. } | Op::Chmod { root, .. } | Op::SetFacl { root, .. } => *root,
            _ => true,
        }
    }

    /// The shell lines that carry it out. `staged` is where the frontend put a new file's
    /// contents (readable by root); every value is quoted.
    pub fn shell(&self, d: &Distro, staged: Option<&Path>) -> Vec<String> {
        let q = |s: &str| sys::shell(&[s.to_string()]);
        let cmd = |a: &[&str]| sys::shell(&sys::sv(a));
        match self {
            Op::InstallFile { kind, path, .. } => {
                let t = q(&path.display().to_string());
                let n = q(&staged.map(|p| p.display().to_string()).unwrap_or_default());
                let b = q(&sys::backup_name(path).display().to_string());
                let mut v = vec![format!("t={t}; b={b}; n={n}")];
                match kind {
                    FileKind::SmbConf { reload } => {
                        v.push("mkdir -p \"$(dirname \"$t\")\"".into());
                        v.push("ok0=1; if [ -e \"$t\" ]; then cp -p \"$t\" \"$b\"; testparm -s --suppress-prompt \"$t\" >/dev/null 2>&1 || ok0=0; fi".into());
                        v.push("install -m 0644 -o root -g root \"$n\" \"$t\"".into());
                        v.push("if ! testparm -s --suppress-prompt \"$t\" >/dev/null 2>&1 && [ $ok0 = 1 ]; then echo 'testparm rejects the new smb.conf: the old one is back' >&2; [ -e \"$b\" ] && cp -p \"$b\" \"$t\"; exit 1; fi".into());
                        if let Some(u) = reload {
                            v.push(format!("systemctl reload {} || true", q(u)));
                        }
                    }
                    FileKind::Fstab { daemon_reload, umount, restart, stop } => {
                        v.push("cp -p \"$t\" \"$b\"".into());
                        v.push("e0=$(findmnt --verify --tab-file \"$t\" 2>&1 | grep -c -e '\\[E\\]' -e 'parse error at' || true)".into());
                        v.push("install -m 0644 -o root -g root \"$n\" \"$t\"".into());
                        v.push("e1=$(findmnt --verify --tab-file \"$t\" 2>&1 | grep -c -e '\\[E\\]' -e 'parse error at' || true)".into());
                        v.push("if [ \"$e1\" -gt \"$e0\" ]; then echo 'findmnt --verify finds new errors: the old fstab is back' >&2; findmnt --verify --tab-file \"$t\" >&2 || true; cp -p \"$b\" \"$t\"; exit 1; fi".into());
                        for u in stop {
                            v.push(format!("systemctl stop {} || true", q(u)));
                        }
                        if let Some(m) = umount {
                            v.push(format!("umount {} || true", q(m)));
                        }
                        if *daemon_reload {
                            v.push("systemctl daemon-reload".into());
                        }
                        for u in restart {
                            v.push(format!("systemctl restart {}", q(u)));
                        }
                    }
                }
                v
            }
            Op::SetSambaPassword { user, add } => vec![if *add { cmd(&["smbpasswd", "-a", user]) } else { cmd(&["smbpasswd", user]) }],
            Op::SambaUser { user, act } => vec![cmd(&["smbpasswd", match act {
                UserAct::Enable => "-e",
                UserAct::Disable => "-d",
                UserAct::Remove => "-x",
            }, user])],
            Op::AddUnixUser { user } => {
                let nologin = sys::which("nologin").map(|p| p.display().to_string()).unwrap_or_else(|| "/usr/sbin/nologin".into());
                vec![cmd(&["useradd", "-M", "-s", &nologin, user])]
            }
            Op::Mkdir { path, .. } => vec![cmd(&["mkdir", "-p", path])],
            Op::Chmod { path, mode, .. } => vec![cmd(&["chmod", mode, path])],
            Op::SetFacl { path, user, perms, .. } => vec![cmd(&["setfacl", "-m", &format!("u:{user}:{perms}"), path])],
            Op::Mount { src, mp, opts } => vec![cmd(&["mount", "-t", "cifs", src, mp, "-o", &opts.join(",")])],
            Op::MountFstab { mp } => vec![cmd(&["mount", mp])],
            Op::Unmount { mp, how } => vec![match how {
                Umount::Normal => cmd(&["umount", mp]),
                Umount::Lazy => cmd(&["umount", "-l", mp]),
                Umount::Force => cmd(&["umount", "-f", mp]),
            }],
            Op::InstallPackages { pkgs } => {
                let mut a = d.install_cmd();
                a.extend(pkgs.iter().cloned());
                vec![sys::shell(&a)]
            }
            Op::UfwAllowSamba { wsdd } => {
                let mut v = vec![cmd(&["ufw", "allow", "139,445/tcp"]), cmd(&["ufw", "allow", "137,138/udp"])];
                if *wsdd {
                    v.push(cmd(&["ufw", "allow", "3702/udp"]));
                    v.push(cmd(&["ufw", "allow", "5357/tcp"]));
                }
                v
            }
            Op::FirewalldAllowSamba { wsdd } => {
                let mut v = vec![cmd(&["firewall-cmd", "--permanent", "--add-service=samba"])];
                if *wsdd {
                    v.push(cmd(&["firewall-cmd", "--permanent", "--add-port=3702/udp", "--add-port=5357/tcp"]));
                }
                v.push(cmd(&["firewall-cmd", "--reload"]));
                v
            }
            Op::SeLabel { path } => {
                if sys::which("semanage").is_some() {
                    vec![cmd(&["semanage", "fcontext", "-a", "-t", "samba_share_t", &format!("{}(/.*)?", path.trim_end_matches('/'))]), cmd(&["restorecon", "-R", path])]
                } else {
                    vec![cmd(&["chcon", "-R", "-t", "samba_share_t", path])]
                }
            }
            Op::SetSebool { name } => vec![cmd(&["setsebool", "-P", name, "on"])],
            Op::Kill { pid } => vec![format!("kill {pid}")],
        }
    }

    /// The same steps as argument lists (no shell), for a helper. `None` for the two ops a
    /// carrier must do itself: installing a file and setting a password.
    pub fn argvs(&self, d: &Distro) -> Option<Vec<Vec<String>>> {
        let v = |a: &[&str]| sys::sv(a);
        Some(match self {
            Op::InstallFile { .. } | Op::SetSambaPassword { .. } => return None,
            Op::SambaUser { user, act } => vec![v(&["smbpasswd", match act {
                UserAct::Enable => "-e",
                UserAct::Disable => "-d",
                UserAct::Remove => "-x",
            }, user])],
            Op::AddUnixUser { user } => {
                let nologin = sys::which("nologin").map(|p| p.display().to_string()).unwrap_or_else(|| "/usr/sbin/nologin".into());
                vec![v(&["useradd", "-M", "-s", &nologin, user])]
            }
            Op::Mkdir { path, .. } => vec![v(&["mkdir", "-p", "--", path])],
            Op::Chmod { path, mode, .. } => vec![v(&["chmod", mode, "--", path])],
            Op::SetFacl { path, user, perms, .. } => vec![v(&["setfacl", "-m", &format!("u:{user}:{perms}"), "--", path])],
            Op::Mount { src, mp, opts } => vec![v(&["mount", "-t", "cifs", src, mp, "-o", &opts.join(",")])],
            Op::MountFstab { mp } => vec![v(&["mount", "--target", mp])],
            Op::Unmount { mp, how } => vec![match how {
                Umount::Normal => v(&["umount", mp]),
                Umount::Lazy => v(&["umount", "-l", mp]),
                Umount::Force => v(&["umount", "-f", mp]),
            }],
            Op::InstallPackages { pkgs } => {
                let mut a = d.install_cmd();
                a.extend(pkgs.iter().cloned());
                vec![a]
            }
            Op::UfwAllowSamba { wsdd } => {
                let mut r = vec![v(&["ufw", "allow", "139,445/tcp"]), v(&["ufw", "allow", "137,138/udp"])];
                if *wsdd {
                    r.push(v(&["ufw", "allow", "3702/udp"]));
                    r.push(v(&["ufw", "allow", "5357/tcp"]));
                }
                r
            }
            Op::FirewalldAllowSamba { wsdd } => {
                let mut r = vec![v(&["firewall-cmd", "--permanent", "--add-service=samba"])];
                if *wsdd {
                    r.push(v(&["firewall-cmd", "--permanent", "--add-port=3702/udp", "--add-port=5357/tcp"]));
                }
                r.push(v(&["firewall-cmd", "--reload"]));
                r
            }
            Op::SeLabel { path } => {
                if sys::which("semanage").is_some() {
                    vec![v(&["semanage", "fcontext", "-a", "-t", "samba_share_t", &format!("{}(/.*)?", path.trim_end_matches('/'))]), v(&["restorecon", "-R", path])]
                } else {
                    vec![v(&["chcon", "-R", "-t", "samba_share_t", path])]
                }
            }
            Op::SetSebool { name } => vec![v(&["setsebool", "-P", name, "on"])],
            Op::Kill { pid } => vec![v(&["kill", &pid.to_string()])],
        })
    }

    /// The new file's contents, for the frontend to stage.
    pub fn contents(&self) -> Option<&str> {
        match self {
            Op::InstallFile { contents, .. } => Some(contents),
            _ => None,
        }
    }
}

/// Checks a new smb.conf with testparm: Err with the errors it would add (old ones don't count).
pub fn check_conf(path: &Path, exists: bool, text: &str) -> Result<(), String> {
    if sys::which("testparm").is_none() {
        return Ok(());
    }
    let tmp = sys::scratch().join(format!("check.{}", sys::stamp()));
    std::fs::write(&tmp, text).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
    let old: std::collections::HashSet<String> = if exists { crate::doctor::testparm(path).map(|x| x.0.into_iter().collect()).unwrap_or_default() } else { Default::default() };
    let res = crate::doctor::testparm(&tmp);
    let _ = std::fs::remove_file(&tmp);
    if let Some((e, _)) = res {
        let fresh: Vec<String> = e.into_iter().filter(|x| !old.contains(x)).collect();
        if !fresh.is_empty() {
            return Err(format!("testparm rejects it, nothing written: {}", fresh.join(" · ")));
        }
    }
    Ok(())
}

/// Checks a new fstab with findmnt --verify: Err with the errors it would add.
pub fn check_fstab(path: &Path, text: &str) -> Result<(), String> {
    if sys::which("findmnt").is_none() {
        return Ok(());
    }
    let tmp = sys::scratch().join(format!("fstab.{}", sys::stamp()));
    std::fs::write(&tmp, text).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
    let errs = |p: &Path| -> std::collections::HashSet<String> {
        let ps = p.display().to_string();
        sys::run(&["findmnt", "--verify", "--tab-file", &ps], 10)
            .map(|o| {
                let mut cur = String::new();
                let mut v = std::collections::HashSet::new();
                for l in o.stdout.lines().chain(o.stderr.lines()) {
                    if l.contains("parse error at") {
                        v.insert(l.split(" -- ").next().unwrap_or(l).split(':').next_back().unwrap_or(l).trim().to_string());
                    } else if !l.starts_with(' ') && !l.starts_with('\t') {
                        cur = l.trim().to_string();
                    } else if l.contains("[E]") && !l.contains("unreachable") && !l.contains("mount.cifs") && !l.contains("does not exist") {
                        v.insert(format!("{cur}: {}", l.trim()));
                    }
                }
                v
            })
            .unwrap_or_default()
    };
    let old = errs(path);
    let fresh: Vec<String> = errs(&tmp).difference(&old).cloned().collect();
    let _ = std::fs::remove_file(&tmp);
    if !fresh.is_empty() {
        return Err(format!("findmnt --verify rejects it, nothing written: {}", fresh.join(" · ")));
    }
    Ok(())
}

/// What a GUI sends to `qshare-helper` (JSON on its stdin): root steps, or one read.
/// `password` is only for `SetSambaPassword`; the helper never prints or logs it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub ops: Vec<Op>,
    #[serde(default)]
    pub read: Option<Read>,
    #[serde(default)]
    pub password: Option<String>,
}

/// A unified-style diff (- old, + new, 2 lines of context), for showing before writing.
pub fn diff(old: &str, new: &str) -> Vec<String> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let (n, m) = (a.len(), b.len());
    // LCS table: config files are small.
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let mut ops: Vec<(char, &str, usize)> = vec![];
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push((' ', a[i], j));
            i += 1;
            j += 1;
        } else if j < m && (i == n || t[i][j + 1] > t[i + 1][j]) {
            ops.push(('+', b[j], j));
            j += 1;
        } else {
            ops.push(('-', a[i], j));
            i += 1;
        }
    }
    let keep: Vec<bool> = (0..ops.len()).map(|k| (k.saturating_sub(2)..(k + 3).min(ops.len())).any(|x| ops[x].0 != ' ')).collect();
    let mut out = vec![];
    let mut gap = false;
    for (k, (c, l, j)) in ops.iter().enumerate() {
        if keep[k] {
            if gap || (out.is_empty() && k > 0) {
                out.push(format!("… around line {}", j + 1));
            }
            gap = false;
            out.push(format!("{c} {l}"));
        } else {
            gap = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diffs() {
        let d = diff("a\nb\nc\nd\ne\nf\ng\nh\ni\n", "a\nb\nC\nd\ne\nf\ng\nh\ni\nj\n");
        assert_eq!(d, vec!["  a", "  b", "- c", "+ C", "  d", "  e", "… around line 8", "  h", "  i", "+ j"]);
    }
    #[test]
    fn script_quotes() {
        let d = Distro { fam: sys::Family::Debian, name: "Debian".into(), omarchy: false };
        let s = Op::Mount { src: "//nas/My Files".into(), mp: "/home/u/mnt/x".into(), opts: vec!["username=u".into()] }.shell(&d, None);
        assert_eq!(s, vec!["mount -t cifs '//nas/My Files' /home/u/mnt/x -o username=u"]);
    }

    /// Runs the rendered install script as the user on temp files (ownership flags
    /// dropped): a good file lands with a backup; a broken one is rolled back.
    #[test]
    fn install_script_rolls_back() {
        if sys::which("findmnt").is_none() {
            return;
        }
        let d = Distro { fam: sys::Family::Debian, name: "Debian".into(), omarchy: false };
        let dir = std::env::temp_dir().join(format!("qshare-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let t = dir.join("fstab");
        let orig = "UUID=abc / ext4 defaults 0 1\n";
        let run = |new: &str| -> bool {
            let staged = dir.join("staged");
            std::fs::write(&staged, new).unwrap();
            let op = Op::InstallFile { kind: FileKind::Fstab { daemon_reload: false, umount: None, restart: vec![], stop: vec![] }, path: t.clone(), contents: new.into() };
            let script = format!("set -e\n{}", op.shell(&d, Some(&staged)).join("\n")).replace(" -o root -g root", "");
            std::process::Command::new("sh").args(["-c", &script]).stderr(std::process::Stdio::null()).status().unwrap().success()
        };
        std::fs::write(&t, orig).unwrap();
        // A broken line (no mount point): findmnt finds a new error, the old file comes back.
        assert!(!run("UUID=abc / ext4 defaults 0 1\nbroken\n"));
        assert_eq!(std::fs::read_to_string(&t).unwrap(), orig);
        let _ = std::fs::create_dir_all(dir.join("mp"));
        let good = format!("UUID=abc / ext4 defaults 0 1\ntmpfs {} tmpfs defaults 0 0\n", dir.join("mp").display());
        let good = good.as_str();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(run(good));
        assert_eq!(std::fs::read_to_string(&t).unwrap(), good);
        let backups = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".qshare-")).count();
        assert!(backups >= 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
