//! The shared-mime-info database (`/usr/share/mime`): file name globs, aliases,
//! parent types and descriptions. Read directly from its generated files.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
};

struct Glob {
    weight: u32,
    ty: String,
    pat: String,
    cs: bool,
}

pub struct Mime {
    dirs: Vec<PathBuf>,
    globs: Vec<Glob>,
    /// Lowercase extension (no dot) → types, best first.
    ext_types: HashMap<String, Vec<String>>,
    exts: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
    alias_of: HashMap<String, Vec<String>>,
    parents: HashMap<String, Vec<String>>,
    pub known: HashSet<String>,
    lang: Vec<String>,
    comments: RefCell<HashMap<String, String>>,
}

impl Mime {
    pub fn load(dirs: Vec<PathBuf>, locale: &[String]) -> Mime {
        let mut m = Mime {
            dirs,
            globs: vec![],
            ext_types: HashMap::new(),
            exts: HashMap::new(),
            aliases: HashMap::new(),
            alias_of: HashMap::new(),
            parents: HashMap::new(),
            known: HashSet::new(),
            // shared-mime-info uses "pt-BR", not "pt_BR".
            lang: locale.iter().filter(|l| !l.contains('@')).map(|l| l.replace('_', "-")).collect(),
            comments: RefCell::new(HashMap::new()),
        };
        let mut seen_pat = HashSet::new();
        // The first directory (the user's) wins for a duplicated pattern.
        for d in m.dirs.clone() {
            if let Ok(s) = fs::read_to_string(d.join("types")) {
                m.known.extend(s.lines().filter(|l| !l.is_empty()).map(String::from));
            }
            if let Ok(s) = fs::read_to_string(d.join("aliases")) {
                for l in s.lines() {
                    if let Some((a, t)) = l.split_once(' ') {
                        m.aliases.entry(a.to_string()).or_insert_with(|| t.to_string());
                    }
                }
            }
            if let Ok(s) = fs::read_to_string(d.join("subclasses")) {
                for l in s.lines() {
                    if let Some((c, p)) = l.split_once(' ') {
                        let v = m.parents.entry(c.to_string()).or_default();
                        if !v.iter().any(|x| x == p) {
                            v.push(p.to_string());
                        }
                    }
                }
            }
            if let Ok(s) = fs::read_to_string(d.join("globs2")) {
                for l in s.lines() {
                    if l.starts_with('#') {
                        continue;
                    }
                    let mut it = l.splitn(4, ':');
                    let (Some(w), Some(ty), Some(pat)) = (it.next(), it.next(), it.next()) else { continue };
                    if ty == "__NOGLOBS__" || !seen_pat.insert(pat.to_string()) {
                        continue;
                    }
                    let cs = it.next().is_some_and(|f| f.split(',').any(|f| f == "cs"));
                    m.globs.push(Glob { weight: w.parse().unwrap_or(50), ty: ty.to_string(), pat: pat.to_string(), cs });
                }
            }
        }
        for (a, t) in &m.aliases {
            m.alias_of.entry(t.clone()).or_default().push(a.clone());
        }
        m.globs.sort_by(|a, b| b.weight.cmp(&a.weight).then(b.pat.len().cmp(&a.pat.len())));
        for g in &m.globs {
            if let Some(e) = g.pat.strip_prefix("*.").filter(|e| !e.contains(['*', '?', '['])) {
                let v = m.exts.entry(g.ty.clone()).or_default();
                let dot = format!(".{e}");
                if !v.contains(&dot) {
                    v.push(dot);
                }
                let v = m.ext_types.entry(e.to_lowercase()).or_default();
                if !v.contains(&g.ty) {
                    v.push(g.ty.clone());
                }
            }
            m.known.insert(g.ty.clone());
        }
        m
    }

    /// The canonical name for a type (resolves aliases like application/x-pdf).
    pub fn canon(&self, t: &str) -> String {
        self.aliases.get(t).cloned().unwrap_or_else(|| t.to_string())
    }

    pub fn aliases_of(&self, t: &str) -> Vec<String> {
        self.alias_of.get(t).cloned().unwrap_or_default()
    }

    /// Direct parents, plus the implicit text/plain parent of every text/* type.
    pub fn parents(&self, t: &str) -> Vec<String> {
        let mut v = self.parents.get(t).cloned().unwrap_or_default();
        if t.starts_with("text/") && t != "text/plain" && !v.iter().any(|p| p == "text/plain") {
            v.push("text/plain".into());
        }
        v
    }

    /// The type and all its ancestors, nearest first (the order GLib checks them in).
    pub fn lineage(&self, t: &str) -> Vec<String> {
        let mut out = vec![t.to_string()];
        let mut i = 0;
        while i < out.len() && out.len() < 12 {
            for p in self.parents(&out[i].clone()) {
                let p = self.canon(&p);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
            i += 1;
        }
        out
    }

    pub fn exts(&self, t: &str) -> &[String] {
        self.exts.get(t).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Types whose `*.ext` glob is exactly this extension (no dot, any case).
    pub fn types_for_ext(&self, ext: &str) -> &[String] {
        self.ext_types.get(&ext.to_lowercase()).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Glob match on a file name, per the spec: highest weight, then longest pattern.
    pub fn for_name(&self, name: &str) -> Option<String> {
        let lower = name.to_lowercase();
        self.globs
            .iter()
            .find(|g| if g.cs { glob_match(&g.pat, name) } else { glob_match(&g.pat.to_lowercase(), &lower) })
            .map(|g| g.ty.clone())
    }

    /// The type's description ("PDF document"), from its XML file, in the user's language.
    pub fn comment(&self, t: &str) -> String {
        if let Some(c) = self.comments.borrow().get(t) {
            return c.clone();
        }
        let c = self.read_comment(t);
        self.comments.borrow_mut().insert(t.to_string(), c.clone());
        c
    }

    fn read_comment(&self, t: &str) -> String {
        if let Some(s) = t.strip_prefix("x-scheme-handler/") {
            return match s {
                "http" | "https" => format!("{s}:// web links"),
                "mailto" => "mailto: e-mail links".into(),
                _ => format!("{s}: links"),
            };
        }
        if t.contains("..") {
            return String::new();
        }
        for d in &self.dirs {
            let Ok(x) = fs::read_to_string(d.join(format!("{t}.xml"))) else { continue };
            let mut plain = None;
            let mut rest = x.as_str();
            while let Some(i) = rest.find("<comment") {
                rest = &rest[i + 8..];
                let Some(close) = rest.find('>') else { break };
                let attrs = &rest[..close];
                let body_start = close + 1;
                let Some(end) = rest[body_start..].find("</comment>") else { break };
                let body = unescape(&rest[body_start..body_start + end]);
                if attrs.trim().is_empty() {
                    plain.get_or_insert(body);
                } else if let Some(l) = attrs.split("xml:lang=\"").nth(1).and_then(|s| s.split('"').next()) {
                    if self.lang.iter().any(|x| x == l) {
                        return body;
                    }
                }
                rest = &rest[body_start + end..];
            }
            if let Some(p) = plain {
                return p;
            }
        }
        String::new()
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// fnmatch-style matching for shared-mime-info globs: `*`, `?` and `[...]`.
pub fn glob_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = s.chars().collect();
    fn class(p: &[char], c: char) -> Option<(bool, usize)> {
        // Returns (matched, length of the [...] including brackets).
        let mut i = 1;
        let neg = matches!(p.get(1), Some('!') | Some('^'));
        if neg {
            i += 1;
        }
        let mut hit = false;
        let start = i;
        while i < p.len() && (p[i] != ']' || i == start) {
            if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                if p[i] <= c && c <= p[i + 2] {
                    hit = true;
                }
                i += 3;
            } else {
                if p[i] == c {
                    hit = true;
                }
                i += 1;
            }
        }
        (i < p.len()).then_some((hit != neg, i + 1))
    }
    fn go(p: &[char], s: &[char]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some('*') => (0..=s.len()).any(|i| go(&p[1..], &s[i..])),
            Some('?') => !s.is_empty() && go(&p[1..], &s[1..]),
            Some('[') if !s.is_empty() => match class(p, s[0]) {
                Some((true, n)) => go(&p[n..], &s[1..]),
                Some((false, _)) => false,
                None => s[0] == '[' && go(&p[1..], &s[1..]),
            },
            Some(c) => s.first() == Some(c) && go(&p[1..], &s[1..]),
        }
    }
    go(&p, &s)
}

#[cfg(test)]
mod tests {
    use super::glob_match;
    #[test]
    fn globs() {
        assert!(glob_match("*.pdf", "a.pdf"));
        assert!(!glob_match("*.pdf", "a.pdfx"));
        assert!(glob_match("makefile", "makefile"));
        assert!(glob_match("*.[ch]", "x.h"));
        assert!(!glob_match("*.[!ch]", "x.h"));
        assert!(glob_match("readme*", "readme.md"));
        assert!(glob_match("*.tar.gz", "a.tar.gz"));
    }
}
