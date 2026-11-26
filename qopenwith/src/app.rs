use crate::{
    doctor::{self, Finding, Fix},
    edit::{Change, Op, Store},
    xdg::{Cat, Db, CATS},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Types,
    Apps,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Main,
    Doctor,
}

pub enum Pending {
    /// `<desktop>-mimeapps.list` beats mimeapps.list for these types: change it there too?
    Override { types: Vec<String>, app: String, files: Vec<PathBuf> },
    /// Make `app` the default for every type of a category it opens.
    Many { types: Vec<String>, app: String, cat: Option<Cat> },
    Fix(usize),
}

pub enum Mode {
    Normal,
    Search,
    Help,
    /// Choose any installed app, not just the ones that declare the type.
    Pick { q: String, sel: usize },
    Confirm(Pending),
}

pub struct App {
    pub db: Db,
    pub store: Store,
    pub mono: bool,
    pub rows: Vec<usize>,
    pub cat: Option<Cat>,
    pub search: String,
    pub sel: usize,
    pub off: usize,
    pub asel: usize,
    pub aoff: usize,
    pub focus: Focus,
    pub view: View,
    pub mode: Mode,
    pub toast: Option<(String, bool, Instant)>,
    pub findings: Vec<Finding>,
    pub dsel: usize,
    pub quit: bool,
    pub list_h: usize,
    pub apps_h: usize,
}

impl App {
    pub fn new(db: Db, store: Store, mono: bool) -> App {
        let mut a = App {
            db,
            store,
            mono,
            rows: vec![],
            cat: None,
            search: String::new(),
            sel: 0,
            off: 0,
            asel: 0,
            aoff: 0,
            focus: Focus::Types,
            view: View::Main,
            mode: Mode::Normal,
            toast: None,
            findings: vec![],
            dsel: 0,
            quit: false,
            list_h: 10,
            apps_h: 5,
        };
        a.refilter();
        a
    }

    /// Jump to a type (from the command line): select it and focus its apps.
    pub fn jump(&mut self, t: &str) {
        let i = self.db.ensure_type(t);
        self.cat = None;
        self.search.clear();
        self.refilter();
        if let Some(p) = self.rows.iter().position(|&r| r == i) {
            self.sel = p;
        }
        self.focus = Focus::Apps;
        self.asel = 0;
    }

    pub fn toast(&mut self, m: impl Into<String>, err: bool) {
        self.toast = Some((m.into(), err, Instant::now()));
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.toast.as_ref().map(|t| t.2 + Duration::from_secs(if t.1 { 8 } else { 4 }))
    }

    pub fn tick(&mut self) {
        if self.deadline().is_some_and(|d| Instant::now() >= d) {
            self.toast = None;
        }
    }

    pub fn current(&self) -> Option<usize> {
        self.rows.get(self.sel).copied()
    }

    pub fn refilter(&mut self) {
        let keep = self.current().map(|i| self.db.types[i].name.clone());
        let q = self.search.trim().to_lowercase();
        if let Some(ext) = q.strip_prefix('.').or_else(|| q.strip_prefix("*.")) {
            // ".py" finds text/x-python even if no app lists it.
            for t in self.db.mime.types_for_ext(ext).to_vec() {
                self.db.ensure_type(&t);
            }
        } else if q.contains('/') && self.db.mime.known.contains(&q) {
            self.db.ensure_type(&q);
        }
        let db = &self.db;
        self.rows = (0..db.types.len())
            .filter(|&i| {
                let r = &db.types[i];
                if self.cat.is_some_and(|c| c != r.cat) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                if let Some(ext) = q.strip_prefix('.').or_else(|| q.strip_prefix("*.")) {
                    return db.mime.exts(&r.name).iter().any(|e| e[1..].to_lowercase().starts_with(ext));
                }
                r.name.to_lowercase().contains(&q)
                    || r.res.cands.iter().any(|c| c.id.to_lowercase().contains(&q) || db.app_name(&c.id).to_lowercase().contains(&q))
                    || db.mime.exts(&r.name).iter().any(|e| e[1..].to_lowercase() == q)
                    || db.mime.comment(&r.name).to_lowercase().contains(&q)
            })
            .collect();
        // Direct extension hits first when searching by extension.
        self.sel = keep.and_then(|n| self.rows.iter().position(|&i| self.db.types[i].name == n)).unwrap_or(0);
        self.clamp();
    }

    fn clamp(&mut self) {
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        let n = self.current().map(|i| self.db.types[i].res.cands.len()).unwrap_or(0);
        self.asel = self.asel.min(n.saturating_sub(1));
    }

    fn reload(&mut self) {
        let keep = self.current().map(|i| self.db.types[i].name.clone());
        self.db = self.db.reloaded();
        self.refilter();
        if let Some(n) = keep {
            if let Some(p) = self.rows.iter().position(|&i| self.db.types[i].name == n) {
                self.sel = p;
            }
        }
        if self.view == View::Doctor {
            self.findings = doctor::run(&self.db);
            self.dsel = self.dsel.min(self.findings.len().saturating_sub(1));
        }
        self.clamp();
    }

    fn keys_for(&self, t: &str) -> Vec<String> {
        let mut k = vec![t.to_string()];
        k.extend(self.db.mime.aliases_of(t));
        k
    }

    /// Set `app` as the default for `types`, asking first about overriding files.
    fn set(&mut self, types: Vec<String>, app: String) {
        let mut files: Vec<PathBuf> = vec![];
        for t in &types {
            for (fi, e) in self.db.user_overrides(t) {
                if e.apps.first() != Some(&app) && !files.contains(&self.db.lists[fi].path) {
                    files.push(self.db.lists[fi].path.clone());
                }
            }
        }
        if files.is_empty() {
            self.write(types, app, vec![]);
        } else {
            self.mode = Mode::Confirm(Pending::Override { types, app, files });
        }
    }

    fn write(&mut self, types: Vec<String>, app: String, also: Vec<PathBuf>) {
        let target = self.db.env.target();
        let ops: Vec<Op> = types.iter().map(|t| Op::SetDefault { keys: self.keys_for(t), app: app.clone(), assoc: true }).collect();
        let mut ch = vec![Change::Edit(target, ops)];
        for f in also {
            let ops = types
                .iter()
                .filter(|t| self.db.user_overrides(t).iter().any(|(fi, _)| self.db.lists[*fi].path == f))
                .map(|t| Op::SetDefault { keys: self.keys_for(t), app: app.clone(), assoc: false })
                .collect();
            ch.push(Change::Edit(f, ops));
        }
        let name = self.db.app_name(&app);
        let label = if types.len() == 1 { format!("{} → {name}", types[0]) } else { format!("{} types → {name}", types.len()) };
        match self.store.commit(&label, &ch) {
            Err(e) => self.toast(format!("not saved: {e:#}"), true),
            Ok(_) => {
                self.reload();
                self.after_write();
                let wrong: Vec<&String> = types.iter().filter(|t| self.db.row(t).and_then(|r| r.res.default.as_ref()) != Some(&app)).collect();
                if let Some(t) = wrong.first() {
                    let by = self.db.row(t).map(|r| self.why_short(&r.res)).unwrap_or_default();
                    self.toast(format!("saved, but {t} still opens with something else: {by}"), true);
                } else {
                    self.toast(format!("{label}   (u undo)"), false);
                }
            }
        }
    }

    pub fn why_short(&self, r: &crate::xdg::Res) -> String {
        match &r.why {
            crate::xdg::Why::Default { file, line } => format!("{}:{line}", self.db.list_label(*file)),
            crate::xdg::Why::Added { file, line } => format!("{}:{line} [Added Associations]", self.db.list_label(*file)),
            crate::xdg::Why::Declared { dir } => format!("{}/mimeinfo.cache", self.db.env.short(&self.db.dirs[*dir].path)),
            crate::xdg::Why::Nothing => "nothing".into(),
        }
    }

    /// KDE caches associations in sycoca; rebuild it so Plasma sees the change now.
    fn after_write(&self) {
        if self.db.env.is("kde") {
            for c in ["kbuildsycoca6", "kbuildsycoca5"] {
                if Command::new(c).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok() {
                    break;
                }
            }
        }
    }

    pub fn pick_list(&self, q: &str) -> Vec<usize> {
        let q = q.to_lowercase();
        let mut v: Vec<usize> = (0..self.db.apps.len())
            .filter(|&i| {
                let a = &self.db.apps[i];
                a.installed() && (q.is_empty() || a.name.to_lowercase().contains(&q) || a.id.to_lowercase().contains(&q))
            })
            .collect();
        v.sort_by_key(|&i| (self.db.apps[i].no_display, self.db.apps[i].name.to_lowercase()));
        v
    }

    fn launch(&mut self, cmd: &[String]) {
        match Command::new(&cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(_) => self.toast(format!("started {}", cmd[0]), false),
            Err(e) => self.toast(format!("cannot run {}: {e}", cmd[0]), true),
        }
    }

    pub fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Help => {}
            Mode::Search => self.key_search(k, ctrl),
            Mode::Pick { q, sel } => self.key_pick(k, ctrl, q, sel),
            Mode::Confirm(p) => self.key_confirm(k.code, p),
            Mode::Normal => match self.view {
                View::Main => self.key_main(k.code),
                View::Doctor => self.key_doctor(k.code),
            },
        }
    }

    fn key_search(&mut self, k: KeyEvent, ctrl: bool) {
        match k.code {
            KeyCode::Enter => {}
            KeyCode::Esc => {
                self.search.clear();
                self.refilter();
            }
            KeyCode::Down | KeyCode::Up => {
                self.key_main(k.code);
                self.mode = Mode::Search;
            }
            KeyCode::Backspace => {
                self.search.pop();
                self.refilter();
                self.mode = Mode::Search;
            }
            KeyCode::Char('u') if ctrl => {
                self.search.clear();
                self.refilter();
                self.mode = Mode::Search;
            }
            KeyCode::Char(c) if !ctrl => {
                self.search.push(c);
                self.refilter();
                self.mode = Mode::Search;
            }
            _ => self.mode = Mode::Search,
        }
    }

    fn key_pick(&mut self, k: KeyEvent, ctrl: bool, mut q: String, mut sel: usize) {
        let list = self.pick_list(&q);
        match k.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let (Some(&ai), Some(ti)) = (list.get(sel), self.current()) {
                    let (id, t) = (self.db.apps[ai].id.clone(), self.db.types[ti].name.clone());
                    self.set(vec![t], id);
                }
                return;
            }
            KeyCode::Up => sel = sel.saturating_sub(1),
            KeyCode::Down => sel = (sel + 1).min(list.len().saturating_sub(1)),
            KeyCode::PageUp => sel = sel.saturating_sub(10),
            KeyCode::PageDown => sel = (sel + 10).min(list.len().saturating_sub(1)),
            KeyCode::Backspace => {
                q.pop();
                sel = 0;
            }
            KeyCode::Char('u') if ctrl => {
                q.clear();
                sel = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                q.push(c);
                sel = 0;
            }
            _ => {}
        }
        self.mode = Mode::Pick { q, sel };
    }

    fn key_confirm(&mut self, code: KeyCode, p: Pending) {
        let yes = matches!(code, KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter);
        let no = matches!(code, KeyCode::Char('n') | KeyCode::Char('N'));
        match p {
            Pending::Override { types, app, files } => {
                if yes {
                    self.write(types, app, files);
                } else if no {
                    self.write(types, app, vec![]);
                } else if code != KeyCode::Esc {
                    self.mode = Mode::Confirm(Pending::Override { types, app, files });
                }
            }
            Pending::Many { types, app, cat } => {
                if yes {
                    self.set(types, app);
                } else if !(no || code == KeyCode::Esc) {
                    self.mode = Mode::Confirm(Pending::Many { types, app, cat });
                }
            }
            Pending::Fix(i) => {
                if yes {
                    self.fix(i);
                } else if !(no || code == KeyCode::Esc) {
                    self.mode = Mode::Confirm(Pending::Fix(i));
                }
            }
        }
    }

    fn fix(&mut self, i: usize) {
        let Some(f) = self.findings.get(i).cloned() else { return };
        let Some((label, fix)) = f.fix else { return };
        match fix {
            Fix::Launch(cmd) => self.launch(&cmd),
            Fix::Files(ch) => match self.store.commit(&label, &ch) {
                Ok(_) => {
                    self.reload();
                    self.after_write();
                    // On to the next thing that has a fix.
                    let n = self.findings.len();
                    if let Some(j) = (0..n).map(|k| (i + k) % n).find(|&j| self.findings[j].fix.is_some()) {
                        self.dsel = j;
                    }
                    self.toast(format!("done: {label}   (u undo)"), false);
                }
                Err(e) => self.toast(format!("fix failed: {e:#}"), true),
            },
        }
    }

    fn undo(&mut self) {
        match self.store.undo() {
            Ok(Some(l)) => {
                self.reload();
                self.after_write();
                self.toast(format!("undone: {l}"), false);
            }
            Ok(None) => self.toast("nothing to undo in this session (qopenwith --undo restores the last backup)", false),
            Err(e) => self.toast(format!("undo failed: {e:#}"), true),
        }
    }

    fn move_by(cur: usize, len: usize, d: isize) -> usize {
        (cur as isize + d).clamp(0, len.saturating_sub(1) as isize) as usize
    }

    fn key_main(&mut self, code: KeyCode) {
        let cands = self.current().map(|i| self.db.types[i].res.cands.len()).unwrap_or(0);
        let (len, page) = match self.focus {
            Focus::Types => (self.rows.len(), self.list_h.max(1) as isize),
            Focus::Apps => (cands, self.apps_h.max(1) as isize),
        };
        let mv = |s: &mut Self, d: isize| match s.focus {
            Focus::Types => {
                s.sel = Self::move_by(s.sel, len, d);
                s.asel = 0;
                s.aoff = 0;
            }
            Focus::Apps => s.asel = Self::move_by(s.asel, len, d),
        };
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') if self.focus == Focus::Apps => self.focus = Focus::Types,
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.refilter();
                } else if self.cat.is_some() {
                    self.cat = None;
                    self.refilter();
                }
            }
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char('/') => {
                self.focus = Focus::Types;
                self.mode = Mode::Search;
            }
            KeyCode::Up | KeyCode::Char('k') => mv(self, -1),
            KeyCode::Down | KeyCode::Char('j') => mv(self, 1),
            KeyCode::PageUp => mv(self, -page),
            KeyCode::PageDown => mv(self, page),
            KeyCode::Home | KeyCode::Char('g') => mv(self, -(len as isize)),
            KeyCode::End | KeyCode::Char('G') => mv(self, len as isize),
            KeyCode::Tab | KeyCode::BackTab => {
                let i = self.cat.map(|c| CATS.iter().position(|&x| x == c).unwrap() + 1).unwrap_or(0);
                let n = CATS.len() + 1;
                let j = if code == KeyCode::Tab { (i + 1) % n } else { (i + n - 1) % n };
                self.cat = (j > 0).then(|| CATS[j - 1]);
                self.sel = 0;
                self.focus = Focus::Types;
                self.refilter();
            }
            KeyCode::Char(c @ '0'..='9') => {
                let j = c as usize - '0' as usize;
                self.cat = (j > 0).then(|| CATS[j - 1]);
                self.sel = 0;
                self.focus = Focus::Types;
                self.refilter();
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => match self.focus {
                Focus::Types => {
                    if self.current().is_some() {
                        self.focus = Focus::Apps;
                        self.asel = 0;
                        self.aoff = 0;
                    }
                }
                Focus::Apps => {
                    let Some(ti) = self.current() else { return };
                    let r = &self.db.types[ti];
                    let Some(c) = r.res.cands.get(self.asel) else { return };
                    let (t, id) = (r.name.clone(), c.id.clone());
                    if r.res.default.as_ref() == Some(&id) && r.res.via.is_none() && matches!(r.res.why, crate::xdg::Why::Default { .. }) {
                        self.toast(format!("{} is already the default", self.db.app_name(&id)), false);
                    } else {
                        self.set(vec![t], id);
                    }
                }
            },
            KeyCode::Char('a') => {
                let Some(ti) = self.current() else { return };
                let r = &self.db.types[ti];
                let id = match self.focus {
                    Focus::Apps => r.res.cands.get(self.asel).map(|c| c.id.clone()),
                    Focus::Types => r.res.default.clone(),
                };
                let Some(id) = id else { return };
                let cat = self.cat.unwrap_or(r.cat);
                let types: Vec<String> = self
                    .db
                    .types
                    .iter()
                    .filter(|t| t.cat == cat && t.res.cands.iter().any(|c| c.id == id && c.via.is_none()))
                    // Also where it only wins as the first match: write it down so every tool agrees.
                    .filter(|t| !(t.res.default.as_ref() == Some(&id) && t.res.via.is_none() && matches!(t.res.why, crate::xdg::Why::Default { .. })))
                    .map(|t| t.name.clone())
                    .collect();
                if types.is_empty() {
                    self.toast(format!("{} already opens every {} type it supports", self.db.app_name(&id), cat.name()), false);
                } else {
                    self.mode = Mode::Confirm(Pending::Many { types, app: id, cat: Some(cat) });
                }
            }
            KeyCode::Char('o') => {
                if self.current().is_some() {
                    self.mode = Mode::Pick { q: String::new(), sel: 0 };
                }
            }
            KeyCode::Char('x') => {
                let Some(ti) = self.current() else { return };
                let t = self.db.types[ti].name.clone();
                let keys = self.keys_for(&t);
                let target = self.db.env.target();
                let mine = self.db.lists.iter().any(|f| f.path == target && keys.iter().any(|k| f.sec[crate::xdg::DEFAULT].contains_key(k)));
                if !mine {
                    self.toast(format!("{t}: you have no default of your own in ~/.config/mimeapps.list"), false);
                    return;
                }
                match self.store.commit(&format!("{t}: back to the system default"), &[Change::Edit(target, vec![Op::Reset { keys }])]) {
                    Ok(_) => {
                        self.reload();
                        self.after_write();
                        let now = self.db.row(&t).and_then(|r| r.res.default.clone()).map(|d| self.db.app_name(&d)).unwrap_or_else(|| "nothing".into());
                        self.toast(format!("{t}: your default removed, now opens with {now}   (u undo)"), false);
                    }
                    Err(e) => self.toast(format!("not saved: {e:#}"), true),
                }
            }
            KeyCode::Char('u') => self.undo(),
            KeyCode::Char('r') => {
                self.reload();
                self.toast("reloaded", false);
            }
            KeyCode::Char('D') => {
                self.findings = doctor::run(&self.db);
                self.dsel = 0;
                self.view = View::Doctor;
            }
            KeyCode::Char('X') if self.db.env.is("xfce") => self.launch(&["xfce4-mime-settings".into()]),
            _ => {}
        }
        self.clamp();
    }

    fn key_doctor(&mut self, code: KeyCode) {
        let len = self.findings.len();
        match code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('D') | KeyCode::Left => self.view = View::Main,
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Up | KeyCode::Char('k') => self.dsel = Self::move_by(self.dsel, len, -1),
            KeyCode::Down | KeyCode::Char('j') => self.dsel = Self::move_by(self.dsel, len, 1),
            KeyCode::Home | KeyCode::Char('g') => self.dsel = 0,
            KeyCode::End | KeyCode::Char('G') => self.dsel = len.saturating_sub(1),
            KeyCode::Enter | KeyCode::Char('f') => {
                match self.findings.get(self.dsel) {
                    Some(f) if f.fix.is_some() => self.mode = Mode::Confirm(Pending::Fix(self.dsel)),
                    Some(_) => self.toast("no automatic fix for this one; the details say what to do", false),
                    None => {}
                }
            }
            KeyCode::Char('u') => self.undo(),
            KeyCode::Char('r') => {
                self.reload();
                self.findings = doctor::run(&self.db);
                self.toast("checked again", false);
            }
            _ => {}
        }
    }
}
