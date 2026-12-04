//! /etc/fstab, edited one line at a time: every other line stays byte for byte.

#[derive(Clone, Debug)]
pub struct Entry {
    pub line: usize,
    pub src: String,
    pub mp: String,
    pub opts: Vec<String>,
}

impl Entry {
    pub fn opt(&self, k: &str) -> Option<&str> {
        self.opts.iter().find_map(|o| o.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
    }
    pub fn has(&self, k: &str) -> bool {
        self.opts.iter().any(|o| o == k)
    }
    /// (host, share) from //host/share.
    pub fn host_share(&self) -> (String, String) {
        split_unc(&self.src)
    }
}

pub fn split_unc(src: &str) -> (String, String) {
    let s = src.trim_start_matches(['/', '\\']);
    match s.split_once(['/', '\\']) {
        Some((h, sh)) => (h.to_string(), sh.trim_end_matches('/').to_string()),
        None => (s.to_string(), String::new()),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Fstab {
    pub lines: Vec<String>,
    pub nl_end: bool,
}

pub fn escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            ' ' => o.push_str("\\040"),
            '\t' => o.push_str("\\011"),
            '\n' => o.push_str("\\012"),
            '\\' => o.push_str("\\134"),
            '#' => o.push_str("\\043"),
            _ => o.push(c),
        }
    }
    o
}

/// Undoes fstab's and mountinfo's octal escapes (\040 for a space).
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
            o.push(v as u8);
            i += 4;
        } else {
            o.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&o).into_owned()
}

pub fn is_smb(fstype: &str) -> bool {
    matches!(fstype, "cifs" | "smb3" | "smbfs")
}

impl Fstab {
    pub fn parse(text: &str) -> Fstab {
        Fstab { lines: text.lines().map(String::from).collect(), nl_end: text.ends_with('\n') || text.is_empty() }
    }

    pub fn text(&self) -> String {
        let mut s = self.lines.join("\n");
        if self.nl_end && !self.lines.is_empty() {
            s.push('\n');
        }
        s
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let t = l.trim();
                if t.starts_with('#') || t.is_empty() {
                    return None;
                }
                let f: Vec<&str> = t.split_whitespace().collect();
                if f.len() < 3 || !is_smb(f[2]) {
                    return None;
                }
                Some(Entry {
                    line: i,
                    src: unescape(f[0]),
                    mp: unescape(f[1]),
                    opts: f.get(3).map(|o| o.split(',').map(String::from).collect()).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Any entry (not only SMB) that mounts on `mp`.
    pub fn line_for_mp(&self, mp: &str) -> Option<usize> {
        self.lines.iter().position(|l| {
            let t = l.trim();
            !t.starts_with('#') && t.split_whitespace().nth(1).map(unescape).as_deref() == Some(mp)
        })
    }

    pub fn set_line(&mut self, i: usize, l: String) {
        self.lines[i] = l;
    }

    pub fn add(&mut self, l: String) {
        while self.lines.last().is_some_and(|l| l.trim().is_empty()) {
            self.lines.pop();
        }
        self.lines.push(l);
        self.nl_end = true;
    }

    pub fn remove(&mut self, i: usize) {
        self.lines.remove(i);
        // A "# qshare" note we wrote right above it goes too.
        if i > 0 && self.lines[i - 1].trim_start().starts_with("# qshare:") {
            self.lines.remove(i - 1);
        }
    }
}

pub fn build(src: &str, mp: &str, opts: &[String]) -> String {
    format!("{}  {}  cifs  {}  0  0", escape(src), escape(mp), opts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIX: &str = "# /etc/fstab\nUUID=abc / ext4 defaults 0 1\n\n//nas/Media\\040Files /mnt/nas/media cifs credentials=/root/.c,uid=1000,nofail 0 0\n#//old/x /mnt/x cifs guest 0 0\ntmpfs /tmp tmpfs defaults 0 0\n";

    #[test]
    fn roundtrip() {
        let mut f = Fstab::parse(FIX);
        let e = f.entries();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].src, "//nas/Media Files");
        assert_eq!(e[0].host_share(), ("nas".into(), "Media Files".into()));
        assert_eq!(e[0].opt("uid"), Some("1000"));
        assert_eq!(f.text(), FIX);
        let l = build("//nas/Media Files", "/mnt/nas/media", &["guest".into(), "nofail".into()]);
        assert_eq!(l, "//nas/Media\\040Files  /mnt/nas/media  cifs  guest,nofail  0  0");
        f.set_line(e[0].line, l.clone());
        assert_eq!(f.entries()[0].opts, vec!["guest", "nofail"]);
        f.add(build("//pc/x", "/home/u/mnt/pc/x", &["guest".into()]));
        assert_eq!(f.entries().len(), 2);
        f.remove(f.entries()[1].line);
        f.remove(f.entries()[0].line);
        assert_eq!(f.text(), "# /etc/fstab\nUUID=abc / ext4 defaults 0 1\n\n#//old/x /mnt/x cifs guest 0 0\ntmpfs /tmp tmpfs defaults 0 0\n");
    }
}
