//! Changes to mimeapps.list that keep the file as you wrote it: comments, order, blank
//! lines and other sections stay; only the lines for the changed types are touched.
//! Every change is backed up first and can be undone.

use crate::xdg::{ADDED, DEFAULT, REMOVED, SECTIONS};
use anyhow::{Context, Result};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub struct Doc {
    lines: Vec<String>,
    nl_end: bool,
}

fn header(l: &str) -> Option<&str> {
    let t = l.trim();
    (t.starts_with('[') && t.ends_with(']')).then(|| &t[1..t.len() - 1])
}

fn key(l: &str) -> Option<&str> {
    let t = l.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    t.split_once('=').map(|(k, _)| k.trim())
}

fn vals(l: &str) -> Vec<String> {
    l.split_once('=').map(|(_, v)| v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
}

fn line(k: &str, v: &[String]) -> String {
    format!("{k}={};", v.join(";"))
}

impl Doc {
    pub fn parse(s: &str) -> Doc {
        Doc { lines: s.lines().map(String::from).collect(), nl_end: s.is_empty() || s.ends_with('\n') }
    }

    pub fn text(&self) -> String {
        let mut s = self.lines.join("\n");
        if self.nl_end && !self.lines.is_empty() {
            s.push('\n');
        }
        s
    }

    /// Body line ranges of every group with this name (a file may repeat a group).
    fn ranges(&self, sec: &str) -> Vec<(usize, usize)> {
        let mut out = vec![];
        let mut cur: Option<usize> = None;
        for (i, l) in self.lines.iter().enumerate() {
            if let Some(h) = header(l) {
                if let Some(s) = cur.take() {
                    out.push((s, i));
                }
                if h == sec {
                    cur = Some(i + 1);
                }
            }
        }
        if let Some(s) = cur {
            out.push((s, self.lines.len()));
        }
        out
    }

    /// Indices of lines in `sec` whose key is one of `keys`.
    fn find(&self, sec: &str, keys: &[String]) -> Vec<usize> {
        self.ranges(sec).into_iter().flat_map(|(a, b)| a..b).filter(|&i| key(&self.lines[i]).is_some_and(|k| keys.iter().any(|x| x == k))).collect()
    }

    pub fn get(&self, sec: usize, keys: &[String]) -> Vec<String> {
        self.find(SECTIONS[sec], keys).last().map(|&i| vals(&self.lines[i])).unwrap_or_default()
    }

    /// Set `keys[0]=v`, replacing the last line for any of `keys` in place and dropping the others.
    pub fn set(&mut self, sec: usize, keys: &[String], v: &[String]) {
        let name = SECTIONS[sec];
        let hits = self.find(name, keys);
        let new = line(&keys[0], v);
        if let Some(&last) = hits.last() {
            self.lines[last] = new;
            for &i in hits.iter().rev().skip(1) {
                self.lines.remove(i);
            }
            return;
        }
        if let Some(&(a, b)) = self.ranges(name).last() {
            // Right after the group's last entry, so blank lines and comments that lead
            // into the next group stay with it.
            let at = (a..b).rev().find(|&i| key(&self.lines[i]).is_some()).map(|i| i + 1).unwrap_or(a);
            self.lines.insert(at, new);
        } else {
            if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                self.lines.push(String::new());
            }
            self.lines.push(format!("[{name}]"));
            self.lines.push(new);
            self.nl_end = true;
        }
    }

    pub fn remove(&mut self, sec: usize, keys: &[String]) {
        for i in self.find(SECTIONS[sec], keys).into_iter().rev() {
            self.lines.remove(i);
        }
    }

    /// Rewrite every association line; `f` returns None to drop the line.
    fn map_all(&mut self, mut f: impl FnMut(&str, Vec<String>) -> Option<Vec<String>>) {
        for s in SECTIONS {
            for (a, b) in self.ranges(s).into_iter().rev() {
                for i in (a..b).rev() {
                    let Some(k) = key(&self.lines[i]).map(String::from) else { continue };
                    let old = vals(&self.lines[i]);
                    match f(&k, old.clone()) {
                        None => {
                            self.lines.remove(i);
                        }
                        Some(v) if v != old => self.lines[i] = line(&k, &v),
                        Some(_) => {}
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Op {
    /// Make `app` the default: [Default Applications] type=app; first in [Added
    /// Associations] (as GLib does it); out of [Removed Associations].
    /// With `assoc` false only the [Default Applications] line is written (for
    /// `<desktop>-mimeapps.list`, where only that line matters).
    SetDefault { keys: Vec<String>, app: String, assoc: bool },
    /// Drop your [Default Applications] line, so the system's choice applies again.
    Reset { keys: Vec<String> },
    /// Remove an app ID from every line (it's not installed any more).
    DropApp { app: String },
    /// Keep only the last of repeated keys in each group (the one GLib uses).
    Dedupe,
}

pub fn apply(doc: &mut Doc, op: &Op) {
    match op {
        Op::SetDefault { keys, app, assoc } => {
            doc.set(DEFAULT, keys, std::slice::from_ref(app));
            if !assoc {
                return;
            }
            let mut added = doc.get(ADDED, keys);
            added.retain(|a| a != app);
            added.insert(0, app.clone());
            doc.set(ADDED, keys, &added);
            let mut rm = doc.get(REMOVED, keys);
            if rm.contains(app) {
                rm.retain(|a| a != app);
                if rm.is_empty() {
                    doc.remove(REMOVED, keys);
                } else {
                    doc.set(REMOVED, keys, &rm);
                }
            }
        }
        Op::Reset { keys } => doc.remove(DEFAULT, keys),
        Op::DropApp { app } => doc.map_all(|_, mut v| {
            v.retain(|a| a != app);
            (!v.is_empty()).then_some(v)
        }),
        Op::Dedupe => {
            for s in SECTIONS {
                let mut seen = std::collections::HashSet::new();
                let ranges = doc.ranges(s);
                for (a, b) in ranges.into_iter().rev() {
                    for i in (a..b).rev() {
                        if let Some(k) = key(&doc.lines[i]).map(String::from) {
                            if !seen.insert(k) {
                                doc.lines.remove(i);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Change {
    Edit(PathBuf, Vec<Op>),
    Write(PathBuf, String),
    /// Move a file out of the way (kept in the backup folder, and undoable).
    Remove(PathBuf),
}

impl Change {
    fn path(&self) -> &Path {
        match self {
            Change::Edit(p, _) | Change::Write(p, _) | Change::Remove(p) => p,
        }
    }
}

struct Snap {
    label: String,
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
}

pub struct Store {
    pub dir: PathBuf,
    undo: Vec<Snap>,
    backed_up: Vec<PathBuf>,
}

/// Write through symlinks (dotfile managers link ~/.config/mimeapps.list).
fn real(p: &Path) -> PathBuf {
    if fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
    } else {
        p.to_path_buf()
    }
}

fn write_atomic(p: &Path, data: &[u8]) -> Result<()> {
    let dir = p.parent().context("no parent directory")?;
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let name = p.file_name().context("no file name")?.to_string_lossy();
    let tmp = dir.join(format!(".{name}.qopenwith-tmp"));
    let mode = fs::metadata(p).map(|m| m.permissions().mode()).unwrap_or(0o644);
    let mut f = fs::File::create(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    fs::rename(&tmp, p).with_context(|| format!("cannot replace {}", p.display()))
}

fn stamp() -> String {
    jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string()
}

impl Store {
    pub fn new(state_home: &Path) -> Store {
        Store { dir: state_home.join("qopenwith"), undo: vec![], backed_up: vec![] }
    }

    /// Copy a file into the backup folder (once per session), or mark that it didn't exist.
    fn backup(&mut self, p: &Path, old: &Option<Vec<u8>>) -> Result<()> {
        if self.backed_up.iter().any(|b| b == p) {
            return Ok(());
        }
        let dir = self.dir.join("backups");
        fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut base = format!("{name}.{}", stamp());
        let mut n = 1;
        while dir.join(&base).exists() || dir.join(format!("{base}.absent")).exists() {
            n += 1;
            base = format!("{name}.{}-{n}", stamp());
        }
        match old {
            Some(b) => fs::write(dir.join(&base), b)?,
            None => fs::write(dir.join(format!("{base}.absent")), p.display().to_string())?,
        }
        // Where it came from, for --undo.
        let _ = fs::write(dir.join(format!("{base}.path")), p.display().to_string());
        self.backed_up.push(p.to_path_buf());
        self.prune(&dir, &name);
        Ok(())
    }

    fn prune(&self, dir: &Path, name: &str) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let pre = format!("{name}.");
        let mut v: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&pre) && !n.ends_with(".path"))
            .collect();
        v.sort();
        let extra = v.len().saturating_sub(30);
        for n in &v[..extra] {
            let _ = fs::remove_file(dir.join(n));
            let base = n.trim_end_matches(".absent");
            let _ = fs::remove_file(dir.join(format!("{base}.path")));
        }
    }

    /// Apply changes as one undo step. Returns how many files actually changed.
    pub fn commit(&mut self, label: &str, changes: &[Change]) -> Result<usize> {
        let mut snap = Snap { label: label.to_string(), files: vec![] };
        let mut done = 0;
        let res = (|| -> Result<()> {
            for c in changes {
                let p = real(c.path());
                let old = fs::read(&p).ok();
                let new: Option<Vec<u8>> = match c {
                    Change::Edit(_, ops) => {
                        let text = old.as_deref().map(String::from_utf8_lossy).unwrap_or_default();
                        let mut doc = Doc::parse(&text);
                        for op in ops {
                            apply(&mut doc, op);
                        }
                        Some(doc.text().into_bytes())
                    }
                    Change::Write(_, s) => Some(s.clone().into_bytes()),
                    Change::Remove(_) => None,
                };
                if new == old {
                    continue;
                }
                self.backup(&p, &old)?;
                snap.files.push((p.clone(), old));
                match new {
                    Some(b) => write_atomic(&p, &b)?,
                    None => fs::remove_file(&p).with_context(|| format!("cannot remove {}", p.display()))?,
                }
                done += 1;
            }
            Ok(())
        })();
        if let Err(e) = res {
            // Put back what was already written, so a failure changes nothing.
            for (p, old) in snap.files.iter().rev() {
                let _ = restore(p, old);
            }
            return Err(e);
        }
        if !snap.files.is_empty() {
            self.undo.push(snap);
        }
        Ok(done)
    }

    /// Undo the last change of this session.
    pub fn undo(&mut self) -> Result<Option<String>> {
        let Some(s) = self.undo.pop() else { return Ok(None) };
        for (p, old) in s.files.iter().rev() {
            restore(p, old)?;
        }
        Ok(Some(s.label))
    }

    /// `--undo`: put back the newest backup of `target`. Run again, it steps further back.
    /// The file it replaces is kept in `undone/`, outside the chain.
    pub fn restore_latest(&mut self, target: &Path) -> Result<String> {
        let dir = self.dir.join("backups");
        let p = real(target);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let pre = format!("{name}.");
        let mut v: Vec<String> = fs::read_dir(&dir)
            .with_context(|| format!("no backups in {}", dir.display()))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&pre) && !n.ends_with(".path"))
            .filter(|n| {
                let base = n.trim_end_matches(".absent");
                fs::read_to_string(dir.join(format!("{base}.path"))).map(|s| Path::new(s.trim()) == p).unwrap_or(true)
            })
            .collect();
        v.sort();
        let Some(newest) = v.pop() else { anyhow::bail!("no backup of {} in {}", p.display(), dir.display()) };
        let old = if newest.ends_with(".absent") { None } else { Some(fs::read(dir.join(&newest))?) };
        let cur = fs::read(&p).ok();
        if let Some(cur) = &cur {
            let u = self.dir.join("undone");
            fs::create_dir_all(&u)?;
            fs::write(u.join(format!("{name}.{}", stamp())), cur)?;
        }
        restore(&p, &old)?;
        // The backup we restored from is used up, so the next --undo goes one further back.
        let _ = fs::remove_file(dir.join(&newest));
        let _ = fs::remove_file(dir.join(format!("{}.path", newest.trim_end_matches(".absent"))));
        Ok(newest)
    }
}

fn restore(p: &Path, old: &Option<Vec<u8>>) -> Result<()> {
    match old {
        Some(b) => write_atomic(p, b),
        None => match fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str, op: Op) -> String {
        let mut d = Doc::parse(s);
        apply(&mut d, &op);
        d.text()
    }

    #[test]
    fn set_keeps_layout() {
        let s = "# mine\n[Default Applications]\ntext/plain=a.desktop;\n\n[Added Associations]\ntext/plain=b.desktop;a.desktop;\n\n# end\n";
        let out = run(s, Op::SetDefault { keys: vec!["text/plain".into()], app: "c.desktop".into(), assoc: true });
        assert_eq!(out, "# mine\n[Default Applications]\ntext/plain=c.desktop;\n\n[Added Associations]\ntext/plain=c.desktop;b.desktop;a.desktop;\n\n# end\n");
    }

    #[test]
    fn set_adds_sections_and_keys() {
        let out = run("", Op::SetDefault { keys: vec!["image/png".into()], app: "v.desktop".into(), assoc: true });
        assert_eq!(out, "[Default Applications]\nimage/png=v.desktop;\n\n[Added Associations]\nimage/png=v.desktop;\n");
        let s = "[Default Applications]\nimage/png=v.desktop;\n\n[Added Associations]\n";
        let out = run(s, Op::SetDefault { keys: vec!["image/gif".into()], app: "v.desktop".into(), assoc: true });
        assert_eq!(out, "[Default Applications]\nimage/png=v.desktop;\nimage/gif=v.desktop;\n\n[Added Associations]\nimage/gif=v.desktop;\n");
    }

    #[test]
    fn set_replaces_aliases_and_unremoves() {
        let s = "[Default Applications]\napplication/x-pdf=old.desktop;\napplication/pdf=old2.desktop\n[Removed Associations]\napplication/pdf=n.desktop;\n";
        let out = run(s, Op::SetDefault { keys: vec!["application/pdf".into(), "application/x-pdf".into()], app: "n.desktop".into(), assoc: true });
        assert_eq!(out, "[Default Applications]\napplication/pdf=n.desktop;\n[Removed Associations]\n\n[Added Associations]\napplication/pdf=n.desktop;\n");
    }

    #[test]
    fn insert_before_next_groups_comment() {
        let s = "[Added Associations]\na/b=x.desktop;\n\n# about the next group\n[Other]\nk=v\n";
        let out = run(s, Op::SetDefault { keys: vec!["c/d".into()], app: "y.desktop".into(), assoc: false });
        assert!(out.ends_with("[Default Applications]\nc/d=y.desktop;\n"));
        let mut d = Doc::parse(s);
        d.set(ADDED, &["c/d".to_string()], &["y.desktop".to_string()]);
        assert_eq!(d.text(), "[Added Associations]\na/b=x.desktop;\nc/d=y.desktop;\n\n# about the next group\n[Other]\nk=v\n");
    }

    #[test]
    fn drop_and_dedupe() {
        let s = "[Default Applications]\na/b=gone.desktop;\nc/d=gone.desktop;x.desktop;\nc/d=y.desktop;\n";
        assert_eq!(run(s, Op::DropApp { app: "gone.desktop".into() }), "[Default Applications]\nc/d=x.desktop;\nc/d=y.desktop;\n");
        assert_eq!(run(s, Op::Dedupe), "[Default Applications]\na/b=gone.desktop;\nc/d=y.desktop;\n");
    }

    #[test]
    fn reset_and_no_trailing_newline() {
        let s = "[Default Applications]\na/b=x.desktop;\nc/d=y.desktop;";
        assert_eq!(run(s, Op::Reset { keys: vec!["a/b".into()] }), "[Default Applications]\nc/d=y.desktop;");
    }
}
