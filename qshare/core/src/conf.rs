//! smb.conf, read and edited line by line: comments, blank lines, order, spelling and
//! every option qshare doesn't know stay exactly as they were. Only the lines of the
//! options being changed are touched.

use std::collections::HashSet;

#[derive(Clone, Debug)]
pub struct Param {
    /// The key as written ("writeable", "Read Only").
    pub key: String,
    /// Lowercase, without whitespace: how Samba compares names.
    pub norm: String,
    pub value: String,
    /// First physical line, and how many it spans (`\` continuations).
    pub line: usize,
    pub nlines: usize,
}

#[derive(Clone, Debug)]
pub struct Sec {
    pub name: String,
    pub head: usize,
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, Default)]
pub struct Conf {
    pub lines: Vec<String>,
    pub secs: Vec<Sec>,
    pub nl_end: bool,
}

/// Option aliases Samba accepts, and whether the alias means the opposite.
fn canon(norm: &str) -> (&str, bool) {
    match norm {
        "writeable" | "writable" | "writeok" => ("readonly", true),
        "public" => ("guestok", false),
        "browsable" => ("browseable", false),
        "directory" => ("path", false),
        "allowhosts" => ("hostsallow", false),
        "denyhosts" => ("hostsdeny", false),
        "protocol" | "maxprotocol" => ("servermaxprotocol", false),
        "minprotocol" => ("serverminprotocol", false),
        "user" | "users" | "username" => ("username", false),
        _ => (norm, false),
    }
}

pub fn norm(k: &str) -> String {
    k.chars().filter(|c| !c.is_whitespace()).flat_map(|c| c.to_lowercase()).collect()
}

/// How qshare writes an option it adds.
fn display(c: &str) -> &str {
    match c {
        "readonly" => "read only",
        "guestok" => "guest ok",
        "validusers" => "valid users",
        "writelist" => "write list",
        "hostsallow" => "hosts allow",
        "maptoguest" => "map to guest",
        "serverminprotocol" => "server min protocol",
        _ => c,
    }
}

pub fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_lowercase().as_str() {
        "yes" | "true" | "1" | "on" => Some(true),
        "no" | "false" | "0" | "off" => Some(false),
        _ => None,
    }
}

fn yn(b: bool) -> String {
    if b { "yes" } else { "no" }.into()
}

/// Splits a Samba user list ("hsy, bob @staff" or "\"Jane Doe\"").
pub fn split_list(v: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut q = false;
    for c in v.chars() {
        match c {
            '"' => q = !q,
            ',' | ' ' | '\t' if !q => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn join_list(v: &[String]) -> String {
    v.iter().map(|u| if u.contains(' ') { format!("\"{u}\"") } else { u.clone() }).collect::<Vec<_>>().join(" ")
}

fn is_comment(l: &str) -> bool {
    let t = l.trim_start();
    t.starts_with('#') || t.starts_with(';')
}

/// Shares Samba treats specially: not folders someone added.
pub fn is_special(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), "global" | "homes" | "printers" | "print$")
}

impl Conf {
    pub fn parse(text: &str) -> Conf {
        let mut c = Conf { lines: text.lines().map(String::from).collect(), secs: vec![], nl_end: text.ends_with('\n') || text.is_empty() };
        c.reparse();
        c
    }

    pub fn text(&self) -> String {
        let mut s = self.lines.join("\n");
        if self.nl_end && !self.lines.is_empty() {
            s.push('\n');
        }
        s
    }

    fn reparse(&mut self) {
        self.secs.clear();
        let mut i = 0;
        while i < self.lines.len() {
            let start = i;
            let mut logical = String::new();
            loop {
                let l = if i == start { self.lines[i].trim_end() } else { self.lines[i].trim() };
                i += 1;
                if let Some(s) = l.strip_suffix('\\') {
                    if !is_comment(l) && i < self.lines.len() {
                        logical.push_str(s.trim_end());
                        logical.push(' ');
                        continue;
                    }
                }
                logical.push_str(l);
                break;
            }
            let t = logical.trim();
            if t.is_empty() || is_comment(t) {
                continue;
            }
            if let Some(rest) = t.strip_prefix('[') {
                if let Some(end) = rest.find(']') {
                    self.secs.push(Sec { name: rest[..end].trim().to_string(), head: start, params: vec![] });
                    continue;
                }
            }
            if let Some((k, v)) = t.split_once('=') {
                if let Some(sec) = self.secs.last_mut() {
                    let key = k.trim().to_string();
                    sec.params.push(Param { norm: norm(&key), key, value: v.trim().to_string(), line: start, nlines: i - start });
                }
            }
        }
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.secs.iter().position(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn global(&self) -> Option<usize> {
        self.find("global")
    }

    /// The last line of section `i` that holds an option (or its header).
    fn last_line(&self, i: usize) -> usize {
        let s = &self.secs[i];
        s.params.last().map(|p| p.line + p.nlines - 1).unwrap_or(s.head)
    }

    /// The raw value of an option in section `i`: (value, written as an inverse alias).
    pub fn raw(&self, i: usize, c: &str) -> Option<(&str, bool)> {
        self.secs[i].params.iter().rev().find_map(|p| {
            let (k, inv) = canon(&p.norm);
            (k == c).then_some((p.value.as_str(), inv))
        })
    }

    pub fn get(&self, i: usize, c: &str) -> Option<&str> {
        self.raw(i, c).map(|(v, _)| v)
    }

    pub fn get_bool(&self, i: usize, c: &str) -> Option<bool> {
        let (v, inv) = self.raw(i, c)?;
        parse_bool(v).map(|b| b != inv)
    }

    /// A share's option, falling back to [global], then to Samba's default.
    pub fn eff_bool(&self, i: usize, c: &str, default: bool) -> bool {
        self.get_bool(i, c).or_else(|| self.global().and_then(|g| self.get_bool(g, c))).unwrap_or(default)
    }

    pub fn eff(&self, i: usize, c: &str) -> Option<&str> {
        self.get(i, c).or_else(|| self.global().and_then(|g| self.get(g, c)))
    }

    /// Sets (or with `None` removes) an option of section `i`, keeping the alias and
    /// indentation already used. Earlier duplicates (dead: the last one wins) are dropped.
    pub fn set(&mut self, i: usize, c: &str, v: Option<&str>) {
        let hits: Vec<(usize, usize, bool, String)> =
            self.secs[i].params.iter().filter(|p| canon(&p.norm).0 == c).map(|p| (p.line, p.nlines, canon(&p.norm).1, p.key.clone())).collect();
        let mut drop: Vec<(usize, usize)> = vec![];
        match (v, hits.last()) {
            (None, _) => drop.extend(hits.iter().map(|h| (h.0, h.1))),
            (Some(v), Some((line, n, inv, key))) => {
                let val = if *inv { parse_bool(v).map(|b| yn(!b)).unwrap_or_else(|| v.to_string()) } else { v.to_string() };
                let indent: String = self.lines[*line].chars().take_while(|c| c.is_whitespace()).collect();
                self.lines[*line] = format!("{indent}{key} = {val}");
                drop.extend(hits[..hits.len() - 1].iter().map(|h| (h.0, h.1)));
                if *n > 1 {
                    drop.push((line + 1, n - 1));
                }
            }
            (Some(v), None) => {
                let at = self.last_line(i) + 1;
                let indent = self.secs[i]
                    .params
                    .last()
                    .map(|p| self.lines[p.line].chars().take_while(|c| c.is_whitespace()).collect::<String>())
                    .unwrap_or_else(|| "   ".into());
                self.lines.insert(at, format!("{indent}{} = {v}", display(c)));
            }
        }
        drop.sort();
        for (l, n) in drop.into_iter().rev() {
            self.lines.drain(l..l + n);
        }
        self.reparse();
    }

    pub fn set_bool(&mut self, i: usize, c: &str, b: bool, default: bool) {
        // Written only when it differs from what the share would get anyway.
        let inherited = self.global().filter(|&g| g != i).and_then(|g| self.get_bool(g, c)).unwrap_or(default);
        if self.raw(i, c).is_some() || b != inherited {
            self.set(i, c, Some(&yn(b)));
        }
    }

    pub fn add_section(&mut self, name: &str, params: &[(&str, String)]) {
        while self.lines.last().is_some_and(|l| l.trim().is_empty()) {
            self.lines.pop();
        }
        if !self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.lines.push(format!("[{name}]"));
        for (k, v) in params {
            self.lines.push(format!("   {} = {v}", display(k)));
        }
        self.nl_end = true;
        self.reparse();
    }

    /// Removes a section with its options, and the comments right above it when they name it.
    pub fn remove_section(&mut self, i: usize) {
        let mut start = self.secs[i].head;
        let lname = self.secs[i].name.to_lowercase();
        let mut s = start;
        let floor = if i > 0 { self.last_line(i - 1) + 1 } else { 0 };
        while s > floor && is_comment(&self.lines[s - 1]) {
            s -= 1;
        }
        if (s..start).any(|l| self.lines[l].to_lowercase().contains(&lname)) {
            start = s;
        }
        // Up to its last option: comments and blank lines after it may not be about it, so they stay.
        let end = self.last_line(i) + 1;
        self.lines.drain(start..end);
        // Don't leave two blank lines where the section was.
        if start > 0 && self.lines.get(start - 1).is_some_and(|l| l.trim().is_empty()) && self.lines.get(start).is_none_or(|l| l.trim().is_empty()) {
            self.lines.remove(start - 1);
        }
        self.reparse();
    }

    pub fn rename(&mut self, i: usize, new: &str) {
        let h = self.secs[i].head;
        let indent: String = self.lines[h].chars().take_while(|c| c.is_whitespace()).collect();
        self.lines[h] = format!("{indent}[{new}]");
        self.reparse();
    }

    /// Every option of section `i` qshare doesn't edit itself.
    pub fn others(&self, i: usize) -> Vec<&Param> {
        let known: HashSet<&str> = ["path", "comment", "readonly", "guestok", "browseable", "validusers"].into();
        self.secs[i].params.iter().filter(|p| !known.contains(canon(&p.norm).0)).collect()
    }
}

/// A share as the shares view shows it.
#[derive(Clone, Debug)]
pub struct Share {
    pub sec: usize,
    pub name: String,
    pub path: Option<String>,
    pub comment: String,
    pub writable: bool,
    pub guest: bool,
    pub users: Vec<String>,
    pub browseable: bool,
    pub printable: bool,
    pub available: bool,
    pub force_user: Option<String>,
}

impl Conf {
    pub fn shares(&self) -> Vec<Share> {
        (0..self.secs.len())
            .filter(|&i| !self.secs[i].name.eq_ignore_ascii_case("global"))
            .map(|i| Share {
                sec: i,
                name: self.secs[i].name.clone(),
                path: self.get(i, "path").map(String::from),
                comment: self.get(i, "comment").unwrap_or("").to_string(),
                writable: !self.eff_bool(i, "readonly", true),
                guest: self.eff_bool(i, "guestok", false),
                users: self.eff(i, "validusers").map(split_list).unwrap_or_default(),
                browseable: self.eff_bool(i, "browseable", true),
                printable: self.eff_bool(i, "printable", false),
                available: self.eff_bool(i, "available", true),
                force_user: self.eff(i, "forceuser").map(String::from),
            })
            .collect()
    }
}

/// What the add/edit form produces.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub name: String,
    pub path: String,
    pub comment: String,
    pub writable: bool,
    pub guest: bool,
    pub users: Vec<String>,
    pub browseable: bool,
}

pub fn check_name(n: &str) -> Result<(), String> {
    if n.trim().is_empty() {
        return Err("a share needs a name".into());
    }
    if n.chars().any(|c| "[]\\/:*?\"<>|=,;+".contains(c) || c.is_control()) {
        return Err("share names can't contain [ ] \\ / : * ? \" < > | = , ; +".into());
    }
    if n.chars().count() > 80 {
        return Err("share names are at most 80 characters".into());
    }
    if is_special(n) {
        return Err(format!("[{n}] is a name Samba reserves"));
    }
    Ok(())
}

impl Conf {
    /// Adds a share, or updates `old` (renaming it if the name changed).
    pub fn apply(&mut self, old: Option<&str>, s: &Spec) -> Result<(), String> {
        // `valid users` shuts guests out: a guest share has no user list.
        let mut s = s.clone();
        if s.guest {
            s.users.clear();
        }
        let s = &s;
        let name = s.name.trim();
        if old.is_none_or(|o| o != name) {
            check_name(name)?;
        }
        if old.is_none_or(|o| !o.eq_ignore_ascii_case(name)) && self.find(name).is_some() {
            return Err(format!("a share named [{name}] already exists"));
        }
        if !s.path.starts_with('/') && !old.is_some_and(is_special) {
            return Err("the folder must be a full path (starting with /)".into());
        }
        let i = match old {
            None => {
                let mut p: Vec<(&str, String)> = vec![("path", s.path.clone())];
                if !s.comment.trim().is_empty() {
                    p.push(("comment", s.comment.trim().to_string()));
                }
                p.push(("browseable", yn(s.browseable)));
                p.push(("readonly", yn(!s.writable)));
                p.push(("guestok", yn(s.guest)));
                if !s.users.is_empty() {
                    p.push(("validusers", join_list(&s.users)));
                }
                self.add_section(name, &p);
                return Ok(());
            }
            Some(o) => self.find(o).ok_or_else(|| format!("[{o}] is no longer in smb.conf"))?,
        };
        if self.secs[i].name != name {
            self.rename(i, name);
        }
        if self.get(i, "path") != Some(s.path.as_str()) && !(s.path.is_empty() && self.get(i, "path").is_none()) {
            self.set(i, "path", Some(&s.path));
        }
        let c = s.comment.trim();
        if self.get(i, "comment").unwrap_or("") != c {
            self.set(i, "comment", if c.is_empty() { None } else { Some(c) });
        }
        self.set_bool(i, "readonly", !s.writable, true);
        self.set_bool(i, "guestok", s.guest, false);
        self.set_bool(i, "browseable", s.browseable, true);
        let cur = self.get(i, "validusers").map(split_list).unwrap_or_default();
        if cur != s.users {
            let j = join_list(&s.users);
            self.set(i, "validusers", if s.users.is_empty() { None } else { Some(&j) });
        }
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let i = self.find(name).ok_or_else(|| format!("no share [{name}]"))?;
        self.remove_section(i);
        Ok(())
    }
}

/// What a fresh install should start with (Arch and Omarchy ship no smb.conf).
pub const DEFAULT_CONF: &str = "\
# smb.conf written by qshare. Every option: `man smb.conf`.
# Shares go below [global], one [section] per shared folder.

[global]
   workgroup = WORKGROUP
   server string = %h
   server role = standalone server
   # Wrong passwords fail; unknown user names become the guest (for guest shares).
   map to guest = bad user
   # Windows finds this machine through wsdd, not NetBIOS.
   disable netbios = yes
   smb ports = 445
   # No printer sharing.
   load printers = no
   printing = bsd
   printcap name = /dev/null
   disable spoolss = yes
   log file = /var/log/samba/log.%m
   max log size = 1000
";

#[cfg(test)]
mod tests {
    use super::*;

    const FIX: &str = "\
# top comment
[global]
   workgroup = WORKGROUP
   ; read only = no
   socket options = TCP_NODELAY \\
      IPTOS_LOWDELAY

# Media for the TV
[Media]
   path = /srv/media
   writeable = yes
   vfs objects = fruit streams_xattr
   comment = old
   comment = films

[Docs]
\tpath = /srv/docs
\tGuest OK = yes
";

    #[test]
    fn parses() {
        let c = Conf::parse(FIX);
        assert_eq!(c.secs.len(), 3);
        assert_eq!(c.get(0, "socketoptions"), Some("TCP_NODELAY IPTOS_LOWDELAY"));
        let sh = c.shares();
        assert!(sh[0].writable);
        assert_eq!(sh[0].comment, "films");
        assert!(sh[1].guest && !sh[1].writable);
        assert_eq!(c.text(), FIX);
    }

    #[test]
    fn edit_keeps_everything_else() {
        let mut c = Conf::parse(FIX);
        let s = Spec { name: "Media".into(), path: "/srv/media".into(), comment: "films".into(), writable: false, guest: false, users: vec!["hsy".into(), "bob".into()], browseable: true };
        c.apply(Some("Media"), &s).unwrap();
        let t = c.text();
        assert!(t.contains("   writeable = no\n"), "{t}");
        assert!(t.contains("vfs objects = fruit streams_xattr"));
        assert!(t.contains("# Media for the TV"));
        assert!(t.contains("   ; read only = no"));
        assert!(t.contains("   valid users = hsy bob\n"));
        // Guests on: the user list goes (it would shut guests out).
        let mut g = s.clone();
        g.guest = true;
        let mut c2 = c.clone();
        c2.apply(Some("Media"), &g).unwrap();
        assert!(!c2.text().contains("valid users") && c2.shares()[0].guest);
        // Lines it didn't need to touch stay, even a dead duplicate.
        assert!(t.contains("   comment = old\n   comment = films\n"));
        assert!(!c.shares()[0].guest && !c.shares()[0].writable);
        // Docs untouched.
        assert!(t.ends_with("[Docs]\n\tpath = /srv/docs\n\tGuest OK = yes\n"));
    }

    #[test]
    fn add_rename_remove() {
        let mut c = Conf::parse(FIX);
        let s = Spec { name: "New One".into(), path: "/home/u/x".into(), writable: true, browseable: true, ..Default::default() };
        c.apply(None, &s).unwrap();
        assert!(c.apply(None, &s).is_err());
        assert!(c.text().ends_with("[New One]\n   path = /home/u/x\n   browseable = yes\n   read only = no\n   guest ok = no\n"));
        let mut s2 = s.clone();
        s2.name = "Renamed".into();
        c.apply(Some("New One"), &s2).unwrap();
        assert!(c.find("Renamed").is_some() && c.find("New One").is_none());
        c.remove("Renamed").unwrap();
        c.remove("Docs").unwrap();
        assert_eq!(c.text(), FIX.split("\n[Docs]").next().unwrap());
        c.remove("Media").unwrap();
        assert!(!c.text().contains("Media for the TV"));
        assert!(c.text().contains("IPTOS_LOWDELAY"));
    }

    #[test]
    fn remove_keeps_trailing_comments() {
        let mut c = Conf::parse("[global]\n   a = 1\n\n[Last]\n   path = /x\n\n# restart: sudo systemctl restart smbd\n");
        c.remove("Last").unwrap();
        assert_eq!(c.text(), "[global]\n   a = 1\n\n# restart: sudo systemctl restart smbd\n");
    }

    #[test]
    fn set_continuation() {
        let mut c = Conf::parse(FIX);
        c.set(0, "socketoptions", Some("TCP_NODELAY"));
        assert!(c.text().contains("   socket options = TCP_NODELAY\n\n# Media"));
        let g = c.global().unwrap();
        c.set(g, "maptoguest", Some("bad user"));
        assert!(c.text().contains("socket options = TCP_NODELAY\n   map to guest = bad user\n"));
    }

    #[test]
    fn lists() {
        assert_eq!(split_list("hsy, bob @staff \"Jane Doe\""), vec!["hsy", "bob", "@staff", "Jane Doe"]);
        assert_eq!(join_list(&["a".into(), "Jane Doe".into()]), "a \"Jane Doe\"");
    }
}
