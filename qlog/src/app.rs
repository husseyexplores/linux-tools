//! View state: a bounded window of entries around the selection, filters, and keys.
//!
//! The window is the only journal data in memory. It grows at whichever edge the selection
//! approaches (the reader fetches by cursor) and is trimmed at the far edge past CAP.

use crate::{
    fmt,
    journal::{Anchor, Boot, BootSel, Cmd, Entry, Filter, Out, Pat, Scope, Side, UnitSel},
    timespec,
    theme::Theme,
    unit,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::VecDeque,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

/// Entries per fetch.
pub const PAGE: usize = 500;
/// Most entries kept in memory.
const CAP: usize = 5_000;
/// Fetch more when the selection gets this close to an edge of the window.
const MARGIN: usize = 200;

/// One edge of the window.
#[derive(Default)]
struct Edge {
    /// Cursor to continue from.
    from: Option<String>,
    /// The journal has nothing more on this side.
    end: bool,
    pending: bool,
    seq: u64,
}

pub enum Prompt {
    Search,
    Time,
}

#[derive(Clone)]
pub enum Pick {
    Unit(Option<UnitSel>),
    Boot(Option<BootSel>),
}

pub struct Item {
    pub label: String,
    pub hint: String,
    pub value: Pick,
}

pub struct Picker {
    pub title: &'static str,
    pub items: Vec<Item>,
    pub query: String,
    pub sel: usize,
}

impl Picker {
    pub fn visible(&self) -> Vec<&Item> {
        let q = self.query.to_lowercase();
        self.items.iter().filter(|i| q.is_empty() || i.label.to_lowercase().contains(&q) || i.hint.to_lowercase().contains(&q)).collect()
    }
}

pub enum Mode {
    Normal,
    Prompt(Prompt, String),
    Picker(Picker),
    Detail { fields: Option<Vec<(String, String)>>, scroll: usize },
    Help,
}

pub enum External {
    Qsvc(Vec<String>),
}

pub struct App {
    pub theme: Theme,
    pub tz: jiff::tz::TimeZone,
    tx: Sender<Cmd>,
    unit_tx: Sender<Option<(String, Option<Scope>)>>,
    pub filter: Filter,
    pub entries: VecDeque<Entry>,
    pub sel: usize,
    /// First visible row: entry index and row within that entry.
    pub top: (usize, usize),
    pub follow: bool,
    pub new_count: usize,
    older: Edge,
    newer: Edge,
    gen: u64,
    pub span: Option<(u64, u64)>,
    pub search: Option<Pat>,
    /// A search beyond the window is running: direction and time reached.
    pub finding: Option<(Side, Option<u64>)>,
    pub mode: Mode,
    pub units: Option<Vec<(Scope, String)>>,
    pub boots: Option<Vec<Boot>>,
    pub unit_state: Option<unit::State>,
    pub banner: bool,
    toast: Option<(String, bool, Instant)>,
    pub wrap: bool,
    /// Rows of the log area, set by the last draw.
    pub view_h: usize,
    pub quit: bool,
    pub external: Option<External>,
    /// Text to put on the clipboard (OSC 52) after the next draw.
    pub copy: Option<String>,
    /// qsvc is installed: `S` opens the unit there. Otherwise the key doesn't exist.
    pub qsvc: Option<std::path::PathBuf>,
}

pub fn unit_name(s: &str) -> String {
    if s.contains('.') {
        s.to_string()
    } else {
        format!("{s}.service")
    }
}

impl App {
    pub fn new(tx: Sender<Cmd>, unit_tx: Sender<Option<(String, Option<Scope>)>>, mono: bool, filter: Filter, banner: bool) -> Self {
        let mut a = App {
            theme: Theme { mono },
            tz: jiff::tz::TimeZone::system(),
            tx,
            unit_tx,
            filter,
            entries: VecDeque::new(),
            sel: 0,
            top: (0, 0),
            follow: true,
            new_count: 0,
            older: Edge::default(),
            newer: Edge::default(),
            gen: 0,
            span: None,
            search: None,
            finding: None,
            mode: Mode::Normal,
            units: None,
            boots: None,
            unit_state: None,
            banner,
            toast: None,
            wrap: false,
            view_h: 20,
            quit: false,
            external: None,
            copy: None,
            qsvc: crate::find_exe("qsvc"),
        };
        a.search = a.filter.grep.clone();
        a.unit_changed();
        a.reset(Anchor::Tail);
        a
    }

    pub fn toast(&mut self, msg: impl Into<String>, bad: bool) {
        self.toast = Some((msg.into(), bad, Instant::now() + Duration::from_secs(4)));
    }

    pub fn toast_text(&self) -> Option<(&str, bool)> {
        self.toast.as_ref().filter(|t| t.2 > Instant::now()).map(|t| (t.0.as_str(), t.1))
    }

    /// When the main loop must wake up without an event (toast expiry).
    pub fn deadline(&self) -> Option<Instant> {
        self.toast.as_ref().map(|t| t.2).filter(|&d| d > Instant::now())
    }

    pub fn tick(&mut self) {
        if self.toast.as_ref().is_some_and(|t| t.2 <= Instant::now()) {
            self.toast = None;
        }
    }

    /// Anything still loading at the edges of an empty or short window.
    pub fn loading(&self) -> bool {
        (self.older.pending || self.newer.pending) && self.entries.len() < self.view_h
    }

    pub fn at_tail(&self) -> bool {
        self.newer.end && !self.newer.pending
    }

    pub fn at_head(&self) -> bool {
        self.older.end
    }

    pub fn selected(&self) -> Option<&Entry> {
        self.entries.get(self.sel.min(self.entries.len().saturating_sub(1)))
    }

    fn reset(&mut self, anchor: Anchor) {
        self.gen += 1;
        self.entries.clear();
        self.sel = 0;
        self.top = (0, 0);
        self.new_count = 0;
        self.finding = None;
        self.older = Edge { pending: true, ..Default::default() };
        self.newer = Edge { pending: true, ..Default::default() };
        self.follow = matches!(anchor, Anchor::Tail) && self.filter.until.is_none();
        let _ = self.tx.send(Cmd::Reset { gen: self.gen, filter: self.filter.clone(), anchor, page: PAGE });
    }

    /// Filters changed: stay at the same moment unless following.
    fn refilter(&mut self) {
        let anchor = match self.selected() {
            Some(e) if !self.follow => Anchor::Time(e.ts),
            _ => Anchor::Tail,
        };
        let follow = self.follow;
        self.reset(anchor);
        if follow {
            self.follow = self.filter.until.is_none();
        }
    }

    fn unit_changed(&mut self) {
        self.unit_state = None;
        let _ = self.unit_tx.send(self.filter.unit.as_ref().map(|u| (u.name.clone(), u.scope)));
    }

    fn edge(&mut self, side: Side) -> &mut Edge {
        match side {
            Side::Older => &mut self.older,
            Side::Newer => &mut self.newer,
        }
    }

    pub fn event_journal(&mut self, o: Out) {
        match o {
            Out::Reset { gen, span } if gen == self.gen => self.span = span,
            Out::Fetched { gen, side, seq, entries, resume, end, done } if gen == self.gen => {
                let e = self.edge(side);
                if !e.pending || e.seq != seq {
                    return;
                }
                if resume.is_some() {
                    e.from = resume;
                }
                e.end = end;
                e.pending = !done;
                let n = entries.len();
                match side {
                    Side::Older => {
                        for x in entries.into_iter().rev() {
                            self.entries.push_front(x);
                        }
                        if !self.follow || self.entries.len() > n {
                            self.sel += n;
                            self.top.0 += n;
                        }
                    }
                    Side::Newer => self.entries.extend(entries),
                }
                self.settle();
            }
            Out::Live { gen, entries, more } if gen == self.gen => {
                let n = entries.len() + more;
                if !self.follow {
                    self.new_count += n;
                }
                if self.at_tail() {
                    self.entries.extend(entries);
                    if more > 0 {
                        // Some weren't decoded: load them like any other newer entries.
                        self.newer.end = false;
                        self.newer.from = self.entries.back().map(|e| e.cursor.clone());
                    }
                    self.settle();
                }
            }
            Out::Scanning { gen, ts } if gen == self.gen => {
                if let Some(f) = &mut self.finding {
                    f.1 = Some(ts);
                }
            }
            Out::Found { gen, cursor } if gen == self.gen => {
                let Some((side, _)) = self.finding.take() else { return };
                match cursor {
                    Some(c) => {
                        self.reset(Anchor::Cursor(c));
                        self.follow = false;
                    }
                    None => self.toast(if side == Side::Older { "no older match" } else { "no newer match" }, false),
                }
            }
            Out::Detail(f) => {
                if let Mode::Detail { fields, .. } = &mut self.mode {
                    *fields = Some(f);
                }
            }
            Out::Note(n) => self.toast(n, true),
            _ => {}
        }
    }

    /// After the window changed: keep following, trim, and fetch at the edges.
    fn settle(&mut self) {
        if self.follow {
            self.sel = self.entries.len().saturating_sub(1);
        }
        let len = self.entries.len();
        if len > CAP {
            let k = len - CAP * 3 / 4;
            if self.sel >= len / 2 {
                self.entries.drain(..k);
                self.sel -= k;
                self.top = if self.top.0 >= k { (self.top.0 - k, self.top.1) } else { (0, 0) };
                self.cancel(Side::Older);
                self.older.end = false;
                self.older.from = self.entries.front().map(|e| e.cursor.clone());
            } else {
                self.entries.truncate(len - k);
                self.cancel(Side::Newer);
                self.newer.end = false;
                self.newer.from = self.entries.back().map(|e| e.cursor.clone());
                self.follow = false;
            }
        }
        // sel may point one past the window while an anchor's entries are still loading;
        // drawing clamps it.
        let len = self.entries.len();
        let sel = self.sel.min(len.saturating_sub(1));
        if sel < MARGIN {
            self.fetch(Side::Older);
        }
        if len - sel <= MARGIN {
            self.fetch(Side::Newer);
        }
    }

    fn cancel(&mut self, side: Side) {
        let e = self.edge(side);
        if e.pending {
            e.pending = false;
            e.seq += 1;
            let _ = self.tx.send(Cmd::Cancel { side });
        }
    }

    fn fetch(&mut self, side: Side) {
        let gen = self.gen;
        let e = self.edge(side);
        if e.end || e.pending {
            return;
        }
        let Some(from) = e.from.clone() else { return };
        e.seq += 1;
        e.pending = true;
        let seq = e.seq;
        let _ = self.tx.send(Cmd::Fetch { gen, side, seq, from, n: PAGE });
    }

    fn select(&mut self, i: isize) {
        let max = self.entries.len().saturating_sub(1) as isize;
        let to = i.clamp(0, max.max(0)) as usize;
        if to < self.sel {
            self.follow = false;
        }
        self.sel = to;
        self.settle();
    }

    fn mv(&mut self, d: isize) {
        self.select(self.sel as isize + d);
    }

    fn to_tail(&mut self) {
        self.new_count = 0;
        if self.at_tail() && self.filter.until.is_none() {
            self.follow = true;
            self.settle();
        } else {
            self.reset(Anchor::Tail);
        }
    }

    pub fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.key_normal(k, ctrl),
            Mode::Help => {}
            Mode::Prompt(p, buf) => self.key_prompt(k, p, buf),
            Mode::Picker(p) => self.key_picker(k, p),
            Mode::Detail { fields, scroll } => self.key_detail(k, fields, scroll),
        }
    }

    fn key_normal(&mut self, k: KeyEvent, ctrl: bool) {
        let page = self.view_h.saturating_sub(2).max(1) as isize;
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc => {
                if self.finding.take().is_some() {
                    let _ = self.tx.send(Cmd::CancelFind);
                } else if self.filter.grep.is_none() {
                    self.search = None;
                }
            }
            KeyCode::Char('j') | KeyCode::Down => self.mv(1),
            KeyCode::Char('k') | KeyCode::Up => self.mv(-1),
            KeyCode::Char('d') if ctrl => self.mv(page / 2),
            KeyCode::Char('u') if ctrl => self.mv(-page / 2),
            KeyCode::Char('f') if ctrl => self.mv(page),
            KeyCode::Char('b') if ctrl => self.mv(-page),
            KeyCode::PageDown => self.mv(page),
            KeyCode::PageUp => self.mv(-page),
            KeyCode::Char('g') | KeyCode::Home => {
                if self.at_head() {
                    self.select(0);
                } else {
                    self.reset(Anchor::Head);
                }
                self.follow = false;
            }
            KeyCode::Char('G') | KeyCode::End => self.to_tail(),
            KeyCode::Char(' ') => {
                if self.follow {
                    self.follow = false;
                } else {
                    self.to_tail();
                }
            }
            KeyCode::Char('u') => self.open_units(),
            KeyCode::Char('U') => {
                if self.filter.unit.take().is_some() {
                    self.unit_changed();
                    self.refilter();
                }
            }
            KeyCode::Char('e') => {
                self.filter.prio = if self.filter.prio == Some(3) { None } else { Some(3) };
                self.refilter();
            }
            KeyCode::Char('p') => {
                self.filter.prio = match self.filter.prio {
                    None => Some(5),
                    Some(5) => Some(4),
                    Some(4) => Some(3),
                    Some(3) => Some(2),
                    _ => None,
                };
                self.refilter();
            }
            KeyCode::Char('b') => self.open_boots(),
            KeyCode::Char('B') => {
                if self.filter.boot.take().is_some() {
                    self.refilter();
                }
            }
            KeyCode::Char('K') => {
                self.filter.kernel = !self.filter.kernel;
                self.refilter();
            }
            KeyCode::Char('t') => {
                let cur = match (self.filter.since, self.filter.until) {
                    (None, None) => String::new(),
                    (s, u) => format!(
                        "{}..{}",
                        s.map(|s| self.civil(s)).unwrap_or_default(),
                        u.map(|u| self.civil(u)).unwrap_or_default()
                    ),
                };
                self.mode = Mode::Prompt(Prompt::Time, cur);
            }
            KeyCode::Char('/') => self.mode = Mode::Prompt(Prompt::Search, String::new()),
            KeyCode::Char('n') => self.find(Side::Older),
            KeyCode::Char('N') => self.find(Side::Newer),
            KeyCode::Char('f') => {
                if self.filter.grep.is_some() {
                    self.filter.grep = None;
                    self.refilter();
                } else if let Some(p) = self.search.clone() {
                    self.filter.grep = Some(p);
                    self.refilter();
                } else {
                    self.toast("search first with /, then f shows only matching lines", false);
                }
            }
            KeyCode::Enter => {
                if let Some(c) = self.selected().map(|e| e.cursor.clone()) {
                    let _ = self.tx.send(Cmd::Detail { cursor: c });
                    self.mode = Mode::Detail { fields: None, scroll: 0 };
                }
            }
            KeyCode::Char('y') => {
                if let Some(e) = self.selected() {
                    self.copy = Some(format!("{} {}: {}", e.time, e.ident, e.msg));
                    self.toast("copied", false);
                }
            }
            KeyCode::Char('S') => self.qsvc(),
            KeyCode::Char('w') => self.wrap = !self.wrap,
            KeyCode::Char('c') => {
                let unit = self.filter.unit.is_some();
                self.filter = Filter::default();
                self.search = None;
                if unit {
                    self.unit_changed();
                }
                self.refilter();
            }
            KeyCode::Char('x') => self.banner = false,
            KeyCode::Char('?') => self.mode = Mode::Help,
            _ => {}
        }
    }

    fn civil(&self, us: u64) -> String {
        jiff::Timestamp::from_microsecond(i64::try_from(us).unwrap_or(i64::MAX))
            .map(|t| t.to_zoned_datetime(self.tz.clone()).strftime("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default()
    }

    fn key_prompt(&mut self, k: KeyEvent, p: Prompt, mut buf: String) {
        match k.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                match p {
                    Prompt::Search => {
                        self.search = Pat::new(&buf);
                        if self.filter.grep.is_some() {
                            self.filter.grep = self.search.clone();
                            self.refilter();
                        } else if let (Some(pat), Some(e)) = (&self.search, self.selected()) {
                            let mut b = Vec::new();
                            if !pat.is_match(&e.msg, &mut b) && !pat.is_match(&e.ident, &mut b) {
                                self.find(Side::Older);
                            }
                        }
                    }
                    Prompt::Time => match timespec::range(&buf, jiff::Timestamp::now(), &self.tz) {
                        Ok((s, u)) => {
                            self.filter.since = s;
                            self.filter.until = u;
                            self.refilter();
                        }
                        Err(e) => {
                            self.toast(e, true);
                            self.mode = Mode::Prompt(p, buf);
                        }
                    },
                }
                return;
            }
            KeyCode::Backspace => {
                buf.pop();
            }
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => buf.clear(),
            KeyCode::Char(c) => buf.push(c),
            _ => {}
        }
        self.mode = Mode::Prompt(p, buf);
    }

    fn key_picker(&mut self, k: KeyEvent, mut p: Picker) {
        let n = p.visible().len();
        match k.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let Some(v) = p.visible().get(p.sel).map(|i| i.value.clone()) {
                    match v {
                        Pick::Unit(u) => {
                            if u != self.filter.unit {
                                self.filter.unit = u;
                                self.unit_changed();
                                self.refilter();
                            }
                        }
                        Pick::Boot(b) => {
                            if b != self.filter.boot {
                                self.filter.boot = b;
                                self.refilter();
                            }
                        }
                    }
                }
                return;
            }
            KeyCode::Down => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
            KeyCode::Up => p.sel = p.sel.saturating_sub(1),
            KeyCode::PageDown => p.sel = (p.sel + 10).min(n.saturating_sub(1)),
            KeyCode::PageUp => p.sel = p.sel.saturating_sub(10),
            KeyCode::Backspace => {
                p.query.pop();
                p.sel = 0;
            }
            KeyCode::Char(c) => {
                p.query.push(c);
                p.sel = 0;
            }
            _ => {}
        }
        self.mode = Mode::Picker(p);
    }

    fn key_detail(&mut self, k: KeyEvent, fields: Option<Vec<(String, String)>>, mut scroll: usize) {
        let page = self.view_h.saturating_sub(4).max(1);
        match k.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => return,
            KeyCode::Char('j') | KeyCode::Down => scroll += 1,
            KeyCode::Char('k') | KeyCode::Up => scroll = scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => scroll += page,
            KeyCode::PageUp => scroll = scroll.saturating_sub(page),
            KeyCode::Char('g') | KeyCode::Home => scroll = 0,
            KeyCode::Char('y') => {
                if let Some(f) = &fields {
                    self.copy = Some(f.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n"));
                    self.toast("copied all fields", false);
                }
            }
            _ => {}
        }
        let max = fields.as_ref().map_or(0, |f| f.len().saturating_sub(1));
        self.mode = Mode::Detail { fields, scroll: scroll.min(max) };
    }

    fn open_units(&mut self) {
        let mut items = vec![Item { label: "All units".into(), hint: String::new(), value: Pick::Unit(None) }];
        if let Some((sc, u)) = self.selected().and_then(|e| e.unit.clone()) {
            items.push(Item { label: u.clone(), hint: "this line's unit".into(), value: Pick::Unit(Some(UnitSel { name: u, scope: Some(sc) })) });
        }
        match &self.units {
            Some(units) => items.extend(units.iter().map(|(sc, u)| Item {
                label: u.clone(),
                hint: if *sc == Scope::User { "user".into() } else { String::new() },
                value: Pick::Unit(Some(UnitSel { name: u.clone(), scope: Some(*sc) })),
            })),
            None => items.push(Item { label: "(still listing units…)".into(), hint: String::new(), value: Pick::Unit(self.filter.unit.clone()) }),
        }
        self.mode = Mode::Picker(Picker { title: "Unit", items, query: String::new(), sel: 0 });
    }

    fn open_boots(&mut self) {
        let mut items = vec![Item { label: "All boots".into(), hint: String::new(), value: Pick::Boot(None) }];
        match &self.boots {
            Some(b) => {
                let n = b.len();
                for (i, boot) in b.iter().enumerate().rev() {
                    let off = i as i64 - (n as i64 - 1);
                    let end = if off == 0 { "now".to_string() } else { fmt::short(boot.last, &self.tz) };
                    items.push(Item {
                        label: format!("{off:>3}  {} → {end}", fmt::short(boot.first, &self.tz)),
                        hint: boot.id.get(..8).unwrap_or("").to_string(),
                        value: Pick::Boot(Some(BootSel::Id(boot.id.clone()))),
                    });
                }
            }
            None => items.push(Item { label: "This boot".into(), hint: "(still listing boots…)".into(), value: Pick::Boot(Some(BootSel::Offset(0))) }),
        }
        self.mode = Mode::Picker(Picker { title: "Boot", items, query: String::new(), sel: 0 });
    }

    /// n / N: the next match in the window, or a search past its edge.
    fn find(&mut self, side: Side) {
        let Some(pat) = self.search.clone() else {
            self.toast("nothing to search for: press / first", false);
            return;
        };
        let mut b = Vec::new();
        let hit = |e: &Entry, b: &mut Vec<u8>| pat.is_match(&e.msg, b) || pat.is_match(&e.ident, b);
        let found = match side {
            Side::Older => (0..self.sel).rev().find(|&i| hit(&self.entries[i], &mut b)),
            Side::Newer => (self.sel + 1..self.entries.len()).find(|&i| hit(&self.entries[i], &mut b)),
        };
        if let Some(i) = found {
            self.follow = false;
            self.select(i as isize);
            return;
        }
        let gen = self.gen;
        let (end, from) = match side {
            Side::Older => (self.older.end, self.entries.front().map(|e| e.cursor.clone()).or(self.older.from.clone())),
            Side::Newer => (self.at_tail(), self.entries.back().map(|e| e.cursor.clone()).or(self.newer.from.clone())),
        };
        match from {
            Some(from) if !end => {
                self.finding = Some((side, None));
                let _ = self.tx.send(Cmd::Find { gen, side, from, pat });
            }
            _ => self.toast(if side == Side::Older { "no older match" } else { "no newer match" }, false),
        }
    }

    fn qsvc(&mut self) {
        if self.qsvc.is_none() {
            return;
        }
        let sel = match &self.filter.unit {
            Some(u) => Some((u.scope.or(self.unit_state.as_ref().and_then(|s| s.scope)), u.name.clone())),
            None => self.selected().and_then(|e| e.unit.clone()).map(|(s, u)| (Some(s), u)),
        };
        let mut args = Vec::new();
        if let Some((scope, name)) = sel {
            if scope == Some(Scope::User) {
                args.push("--user".to_string());
            }
            args.push(name);
        }
        self.external = Some(External::Qsvc(args));
    }
}
