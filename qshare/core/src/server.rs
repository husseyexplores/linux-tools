//! Samba's own state: its user database, who is connected, and whether share folders are reachable.

use crate::sys::Accounts;
use std::{fs, os::unix::fs::MetadataExt, path::Path};

#[derive(Clone, Debug)]
pub struct SmbUser {
    pub name: String,
    pub uid: String,
    pub disabled: bool,
    pub no_password: bool,
}

/// `pdbedit -L -w` (smbpasswd format): name:uid:LM:NT:[flags]:LCT. The hashes are dropped here.
pub fn parse_pdbedit(out: &str) -> Vec<SmbUser> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 5 {
                return None;
            }
            let flags = f[4];
            Some(SmbUser { name: f[0].to_string(), uid: f[1].to_string(), disabled: flags.contains('D'), no_password: flags.contains('N') })
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub pid: String,
    pub user: String,
    pub machine: String,
    pub ip: String,
    pub proto: String,
    pub shares: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct OpenFile {
    pub pid: String,
    pub share: String,
    pub name: String,
    pub rw: String,
    pub lock: String,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub sessions: Vec<Session>,
    pub files: Vec<OpenFile>,
}

fn sval(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        x => x.to_string(),
    }
}

fn ip_of(host: &str) -> String {
    // "ipv4:192.168.1.5:50544" / "ipv6:[fe80::1]:445"
    let h = host.strip_prefix("ipv4:").or_else(|| host.strip_prefix("ipv6:")).unwrap_or(host);
    match h.rsplit_once(':') {
        Some((a, p)) if p.chars().all(|c| c.is_ascii_digit()) => a.trim_matches(['[', ']']).to_string(),
        _ => h.to_string(),
    }
}

/// `smbstatus --json` (Samba 4.16+).
pub fn parse_status_json(s: &str) -> Option<Status> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let mut st = Status::default();
    if let Some(m) = v.get("sessions").and_then(|x| x.as_object()) {
        for x in m.values() {
            let host = sval(&x["hostname"]);
            st.sessions.push(Session {
                pid: sval(&x["server_id"]["pid"]),
                user: sval(&x["username"]),
                machine: sval(&x["remote_machine"]),
                ip: ip_of(&host),
                proto: sval(&x["session_dialect"]),
                shares: vec![],
            });
        }
    }
    if let Some(m) = v.get("tcons").and_then(|x| x.as_object()) {
        for x in m.values() {
            let pid = sval(&x["server_id"]["pid"]);
            let svc = sval(&x["service"]);
            if let Some(s) = st.sessions.iter_mut().find(|s| s.pid == pid) {
                if !s.shares.contains(&svc) && svc != "IPC$" {
                    s.shares.push(svc);
                }
            }
        }
    }
    if let Some(m) = v.get("open_files").and_then(|x| x.as_object()) {
        for x in m.values() {
            let share = sval(&x["service_path"]);
            let name = sval(&x["filename"]);
            if let Some(opens) = x.get("opens").and_then(|o| o.as_object()) {
                for o in opens.values() {
                    let am = &o["access_mask"];
                    let rw = match (am["READ_DATA"].as_bool().unwrap_or(false), am["WRITE_DATA"].as_bool().unwrap_or(false)) {
                        (true, true) => "rw",
                        (false, true) => "w",
                        (true, false) => "r",
                        _ => "",
                    };
                    st.files.push(OpenFile {
                        pid: sval(&o["server_id"]["pid"]),
                        share: share.clone(),
                        name: name.clone(),
                        rw: rw.into(),
                        lock: o["oplock"]["text"].as_str().or_else(|| o["lease"]["text"].as_str()).unwrap_or("").to_string(),
                    });
                }
            }
        }
    }
    Some(st)
}

/// Plain `smbstatus` output, for Samba before 4.16.
pub fn parse_status_text(s: &str) -> Status {
    let mut st = Status::default();
    let mut sect = 0;
    for l in s.lines() {
        let t = l.trim();
        if t.starts_with("PID") && t.contains("Username") {
            sect = 1;
            continue;
        }
        if t.starts_with("Service") && t.contains("pid") {
            sect = 2;
            continue;
        }
        if t.starts_with("Pid") && t.contains("DenyMode") {
            sect = 3;
            continue;
        }
        if t.is_empty() || t.starts_with("---") || t.starts_with("Locked files") || t.starts_with("Samba version") {
            continue;
        }
        let w: Vec<&str> = t.split_whitespace().collect();
        match sect {
            1 if w.len() >= 4 => {
                let machine = w[3].to_string();
                let ip = match w.get(4) {
                    Some(x) if x.starts_with('(') => ip_of(x.trim_matches(['(', ')'])),
                    _ => ip_of(w[3]),
                };
                st.sessions.push(Session { pid: w[0].into(), user: w[1].into(), machine, ip, proto: w.iter().find(|x| x.starts_with("SMB") || x.starts_with("NT1")).unwrap_or(&"").to_string(), ..Default::default() });
            }
            2 if w.len() >= 3 => {
                if let Some(s) = st.sessions.iter_mut().find(|s| s.pid == w[1]) {
                    if w[0] != "IPC$" {
                        s.shares.push(w[0].into());
                    }
                }
            }
            3 if w.len() >= 8 => {
                // Pid User DenyMode Access R/W Oplock SharePath Name Time(5 words)
                let rest = &w[6..w.len().saturating_sub(5).max(7)];
                st.files.push(OpenFile { pid: w[0].into(), rw: w[4].into(), lock: w[5].into(), share: rest[0].into(), name: rest[1..].join(" "), ..Default::default() });
            }
            _ => {}
        }
    }
    st
}

/// Who a share's folder must let in: (label, uid, gids, needs write).
pub struct Who {
    pub label: String,
    pub uid: u32,
    pub gids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PathState {
    Ok,
    Missing,
    /// On a drive that isn't mounted (/run/media, /media, /mnt).
    Unmounted(String),
    NotDir,
    /// (folder, who, what is missing)
    Denied(String, String, &'static str),
}

/// Walks from / to the share folder checking the permission bits for each user (ACLs aside).
pub fn check_path(path: &str, who: &[Who], write: bool) -> PathState {
    let p = Path::new(path);
    if !p.exists() {
        for base in ["/run/media/", "/media/", "/mnt/"] {
            if path.starts_with(base) {
                // The deepest existing ancestor isn't a mount point: the drive is gone.
                let mut a = p.parent();
                while let Some(d) = a {
                    if d.exists() {
                        return PathState::Unmounted(d.display().to_string());
                    }
                    a = d.parent();
                }
            }
        }
        return PathState::Missing;
    }
    if !p.is_dir() {
        return PathState::NotDir;
    }
    let mut chain: Vec<&Path> = p.ancestors().collect();
    chain.reverse();
    for w in who {
        if w.uid == 0 {
            continue;
        }
        for (i, d) in chain.iter().enumerate() {
            let Ok(m) = fs::metadata(d) else { continue };
            let mode = m.mode();
            let bits = if m.uid() == w.uid {
                (mode >> 6) & 7
            } else if w.gids.contains(&m.gid()) {
                (mode >> 3) & 7
            } else {
                mode & 7
            };
            let last = i == chain.len() - 1;
            let need: (u32, &'static str) = if !last {
                (1, "x (enter)")
            } else if write {
                (7, "rwx (read and write)")
            } else {
                (5, "rx (read)")
            };
            // The permission bits say no; an ACL (setfacl) may still say yes.
            if bits & need.0 != need.0 && !acl_allows(d, w.uid, &w.gids, m.uid(), m.gid(), need.0).unwrap_or(false) {
                return PathState::Denied(d.display().to_string(), w.label.clone(), need.1);
            }
        }
    }
    PathState::Ok
}

fn perm_bits(p: &str) -> u32 {
    p.chars().zip([4, 2, 1]).map(|(c, b)| if c == '-' { 0 } else { b }).sum()
}

/// POSIX ACL check (the kernel's order: owner, named user, groups, other; the mask caps
/// named users and all groups). `None` when the folder has no extended ACL.
pub fn acl_decide(acl: &str, uid: u32, gids: &[u32], owner: u32, group: u32, need: u32) -> Option<bool> {
    let mut named_users = vec![];
    let mut named_groups = vec![];
    let (mut user_obj, mut group_obj, mut other, mut mask) = (None, None, None, None);
    for l in acl.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        // "user:1001:r-x" (getfacl -n; an effective-rights comment may follow)
        let mut f = l.split(':');
        let (kind, q, perms) = (f.next()?, f.next()?, f.next()?);
        let bits = perm_bits(perms.split_whitespace().next().unwrap_or(""));
        match (kind, q) {
            ("user", "") => user_obj = Some(bits),
            ("user", id) => named_users.push((id.parse::<u32>().ok()?, bits)),
            ("group", "") => group_obj = Some(bits),
            ("group", id) => named_groups.push((id.parse::<u32>().ok()?, bits)),
            ("mask", _) => mask = Some(bits),
            ("other", _) => other = Some(bits),
            _ => {}
        }
    }
    if named_users.is_empty() && named_groups.is_empty() && mask.is_none() {
        return None;
    }
    let mask = mask.unwrap_or(7);
    let ok = |b: u32| b & need == need;
    if uid == owner {
        return Some(ok(user_obj?));
    }
    if let Some((_, b)) = named_users.iter().find(|(u, _)| *u == uid) {
        return Some(ok(b & mask));
    }
    let mut groups: Vec<u32> = named_groups.iter().filter(|(g, _)| gids.contains(g)).map(|(_, b)| *b).collect();
    if gids.contains(&group) {
        groups.push(group_obj?);
    }
    if !groups.is_empty() {
        return Some(groups.iter().any(|b| ok(b & mask)));
    }
    Some(ok(other?))
}

fn acl_allows(d: &Path, uid: u32, gids: &[u32], owner: u32, group: u32, need: u32) -> Option<bool> {
    crate::sys::which("getfacl")?;
    let p = d.display().to_string();
    let o = crate::sys::run(&["getfacl", "-cpn", "--", &p], 3)?;
    if !o.ok {
        return None;
    }
    acl_decide(&o.stdout, uid, gids, owner, group, need)
}

/// The accounts a share is used as: forced user, listed users, the guest account.
pub fn who_for(share: &crate::conf::Share, acc: &Accounts, guest_account: &str, me: &str) -> Vec<Who> {
    let mk = |n: &str, label: String| acc.user(n).map(|u| Who { label, uid: u.uid, gids: acc.gids(n) });
    if let Some(f) = &share.force_user {
        return mk(f, format!("{f} (force user)")).into_iter().collect();
    }
    let mut v = vec![];
    for u in &share.users {
        if let Some(g) = u.strip_prefix('@').or_else(|| u.strip_prefix('+')) {
            for m in acc.groups.get(g).map(|x| x.1.clone()).unwrap_or_default() {
                v.extend(mk(&m, m.clone()));
            }
        } else if !u.contains('%') {
            v.extend(mk(u, u.clone()));
        }
    }
    if share.users.is_empty() && !share.guest {
        v.extend(mk(me, me.to_string()));
    }
    if share.guest {
        v.extend(mk(guest_account, format!("guests ({guest_account})")));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acls() {
        // The quran folder: 750 hsy:hsy plus user:smb1:r-x.
        let a = "user::rwx\nuser:1001:r-x\ngroup::---\nmask::r-x\nother::---\n";
        assert_eq!(acl_decide(a, 1001, &[1001, 100], 1000, 1000, 5), Some(true));
        assert_eq!(acl_decide(a, 1001, &[1001, 100], 1000, 1000, 7), Some(false));
        assert_eq!(acl_decide(a, 1002, &[1002], 1000, 1000, 1), Some(false));
        // The mask caps a named user's rights.
        let b = "user::rwx\nuser:1001:rwx\ngroup::---\nmask::r--\nother::---\n";
        assert_eq!(acl_decide(b, 1001, &[], 1000, 1000, 5), Some(false));
        // Named group.
        let c = "user::rwx\ngroup::---\ngroup:100:--x\nmask::--x\nother::---\n";
        assert_eq!(acl_decide(c, 1001, &[100], 1000, 1000, 1), Some(true));
        // No extended entries: the mode decides.
        assert_eq!(acl_decide("user::rwx\ngroup::r-x\nother::---\n", 1001, &[], 1000, 1000, 1), None);
    }

    #[test]
    fn pdbedit() {
        let u = parse_pdbedit("hsy:1000:XXXX:ABCD:[U          ]:LCT-6560F5A2:\nbob:1001:X:Y:[DU         ]:LCT-0:\n");
        assert_eq!(u.len(), 2);
        assert!(!u[0].disabled && u[1].disabled);
    }
    #[test]
    fn status_json() {
        let j = r#"{"sessions":{"1":{"server_id":{"pid":"4242"},"username":"hsy","remote_machine":"192.168.1.5","hostname":"ipv4:192.168.1.5:50544","session_dialect":"SMB3_11","encryption":{"cipher":"","degree":"none"}}},
        "tcons":{"2":{"server_id":{"pid":"4242"},"service":"Media"}},
        "open_files":{"/srv/media/a.mkv":{"service_path":"/srv/media","filename":"a.mkv","opens":{"x":{"server_id":{"pid":"4242"},"access_mask":{"READ_DATA":true,"WRITE_DATA":false},"oplock":{"text":"BATCH"}}}}}}"#;
        let s = parse_status_json(j).unwrap();
        assert_eq!(s.sessions[0].ip, "192.168.1.5");
        assert_eq!(s.sessions[0].shares, vec!["Media"]);
        assert_eq!(s.files[0].rw, "r");
    }
    #[test]
    fn status_text() {
        let t = "\nSamba version 4.15.13\nPID     Username     Group        Machine                                   Protocol Version  Encryption           Signing\n----------------------------------------------------------------------------------------------------------------------------------------\n12345   hsy          hsy          192.168.1.5 (ipv4:192.168.1.5:50544)      SMB3_11           -                    partial(AES-128-CMAC)\n\nService      pid     Machine       Connected at                     Encryption   Signing\n---------------------------------------------------------------------------------------------\nMedia        12345   192.168.1.5   Fri Dec  4 10:00:00 2026 +05     -            -\n\nLocked files:\nPid          User(ID)   DenyMode   Access      R/W        Oplock           SharePath   Name   Time\n--------------------------------------------------------------------------------------------------\n12345        1000       DENY_NONE  0x120089    RDONLY     NONE             /srv/media   a.mkv   Fri Dec  4 10:00:00 2026\n";
        let s = parse_status_text(t);
        assert_eq!(s.sessions.len(), 1);
        assert_eq!(s.sessions[0].ip, "192.168.1.5");
        assert_eq!(s.sessions[0].proto, "SMB3_11");
        assert_eq!(s.sessions[0].shares, vec!["Media"]);
        assert_eq!(s.files[0].share, "/srv/media");
        assert_eq!(s.files[0].name, "a.mkv");
    }
}
