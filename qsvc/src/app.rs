use crate::{
    bus::{self, Action, Details, Outcome, Scope, Unit},
    journal::{Journal, Line},
    Ev,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, Instant},
};
use zbus::{blocking::Connection, zvariant::OwnedObjectPath};

pub const TYPES: [&str; 7] = ["service", "timer", "socket", "target", "path", "mount", "all"];
/// Journal priority filter steps: show entries with priority <= value.
pub const PRIOS: [(u8, &str); 4] = [(7, "all"), (5, "notice+"), (4, "warning+"), (3, "error+")];
const DETAILS_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScopeFilter {
    All,
    System,
    User,
}

impl ScopeFilter {
    pub fn allows(self, s: Scope) -> bool {
        match self {
            ScopeFilter::All => true,
            ScopeFilter::System => s == Scope::System,
            ScopeFilter::User => s == Scope::User,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    List,
    Journal,
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub action: Action,
    pub scope: Scope,
    pub unit: String,
}

impl Pending {
    pub fn label(&self) -> String {
        if self.action == Action::DaemonReload {
            format!("daemon-reload ({})", self.scope.word())
        } else {
            format!("{} {} ({})", self.action.verb(), self.unit, self.scope.word())
        }
    }
}

pub enum Mode {
    Normal,
    Search,
    Help,
    Confirm(Pending),
    /// polkit said no; offer to re-run under sudo.
    SudoAsk(String),
}

/// Work that needs the real terminal, so the TUI steps aside while it runs.
pub enum External {
    Edit(Scope, String),
    /// Open the unit in qlog (the full journal viewer).
    Qlog(Scope, String),
    /// Run an action with a terminal polkit agent (no graphical agent available).
    Auth(Pending),
    Sudo,
}

struct DReq {
    gen: u64,
    conn: Connection,
    scope: Scope,
    name: String,
    path: OwnedObjectPath,
    kind: String,
}

pub struct App {
    pub tx: Sender<Ev>,
    pub root: bool,
    pub mono: bool,
    pub tz: jiff::tz::TimeZone,
    pub conns: [Option<Connection>; 2],
    pub units: [Vec<Unit>; 2],
    pub loaded: [bool; 2],
    pub files_ready: [bool; 2],
    pub down: [Option<String>; 2],

    pub rows: Vec<(Scope, usize)>,
    pub sel: usize,
    pub offset: usize,
    pub list_h: usize,
    pub scope_f: ScopeFilter,
    pub type_f: usize,
    pub failed_only: bool,
    pub active_only: bool,
    pub search: String,
    search_before: String,

    pub view: View,
    pub mode: Mode,
    pub journal: Option<Journal>,
    pub jgen: u64,
    pub jfilter: String,
    pub jprio: usize,
    /// Absolute indexes (journal.dropped + position) of entries passing the filters.
    pub jidx: VecDeque<usize>,
    /// Filtered entries hidden below the bottom edge; 0 = following.
    pub jscroll: usize,
    pub jnew: usize,
    pub jpage: usize,
    pub wrap: bool,
    pub boot_only: bool,

    pub det: Option<(Scope, String, Details)>,
    det_gen: u64,
    det_at: Instant,
    det_tx: Sender<DReq>,

    pub toast: Option<(String, bool, Instant)>,
    jobs: HashMap<(Scope, String), Action>,
    pub pending_open: Option<String>,
    pub external: Option<External>,
    /// qlog is installed: `L` opens the unit there. Otherwise the key doesn't exist.
    pub qlog: Option<std::path::PathBuf>,
    pub quit: bool,
}

/// An executable on PATH or in ~/.local/bin (hotkey launchers often have a short PATH).
fn find_exe(name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(std::path::PathBuf::from(h).join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

fn idx(s: Scope) -> usize {
    match s {
        Scope::System => 0,
        Scope::User => 1,
    }
}

impl App {
    pub fn new(tx: Sender<Ev>, root: bool, mono: bool, scope_f: ScopeFilter, open: Option<String>) -> Self {
        let (det_tx, det_rx) = mpsc::channel::<DReq>();
        let dtx = tx.clone();
        thread::spawn(move || {
            while let Ok(mut r) = det_rx.recv() {
                // Only the latest request matters (fast scrolling queues many).
                while let Ok(n) = det_rx.try_recv() {
                    r = n;
                }
                let res = bus::details(&r.conn, &r.path, &r.kind).map_err(|e| e.to_string());
                if dtx.send(Ev::Details(r.gen, r.scope, r.name, res)).is_err() {
                    return;
                }
            }
        });
        let mut down = [None, None];
        if root {
            down[1] = Some("user units are not shown when running as root".into());
        }
        App {
            tx,
            root,
            mono,
            tz: jiff::tz::TimeZone::system(),
            conns: [None, None],
            units: [vec![], vec![]],
            loaded: [false, root],
            files_ready: [false, root],
            down,
            rows: vec![],
            sel: 0,
            offset: 0,
            list_h: 20,
            scope_f,
            type_f: 0,
            failed_only: false,
            active_only: false,
            search: String::new(),
            search_before: String::new(),
            view: View::List,
            mode: Mode::Normal,
            journal: None,
            jgen: 0,
            jfilter: String::new(),
            jprio: 0,
            jidx: VecDeque::new(),
            jscroll: 0,
            jnew: 0,
            jpage: 20,
            wrap: true,
            boot_only: false,
            det: None,
            det_gen: 0,
            det_at: Instant::now(),
            det_tx,
            toast: None,
            jobs: HashMap::new(),
            pending_open: open,
            external: None,
            qlog: find_exe("qlog"),
            quit: false,
        }
    }

    pub fn toast(&mut self, s: impl Into<String>, err: bool) {
        self.toast = Some((s.into(), err, Instant::now()));
    }

    /// When the main loop must wake up even without events.
    pub fn deadline(&self) -> Option<Instant> {
        let mut d: Option<Instant> = None;
        let mut at = |t: Instant| d = Some(d.map_or(t, |x| x.min(t)));
        if let Some((_, err, t)) = &self.toast {
            at(*t + Duration::from_secs(if *err { 8 } else { 4 }));
        }
        if self.det_live() {
            at(self.det_at + DETAILS_EVERY);
        }
        d
    }

    /// Details worth refreshing: memory and CPU only change while a unit runs.
    fn det_live(&self) -> bool {
        self.det.as_ref().is_some_and(|(s, n, _)| self.find(*s, n).is_some_and(|u| u.active != "inactive"))
    }

    pub fn tick(&mut self) {
        if let Some((_, err, t)) = &self.toast {
            if t.elapsed() >= Duration::from_secs(if *err { 8 } else { 4 }) {
                self.toast = None;
            }
        }
        if self.det_live() && self.det_at.elapsed() >= DETAILS_EVERY {
            self.request_details(false);
        }
    }

    pub fn find(&self, scope: Scope, name: &str) -> Option<&Unit> {
        self.units[idx(scope)].iter().find(|u| u.name == name)
    }

    pub fn row_unit(&self, i: usize) -> Option<&Unit> {
        self.rows.get(i).map(|&(s, k)| &self.units[idx(s)][k])
    }

    pub fn selected(&self) -> Option<&Unit> {
        self.row_unit(self.sel)
    }

    /// The unit actions apply to: the journal's unit, or the selected row.
    fn target(&self) -> Option<(Scope, String)> {
        match (&self.view, &self.journal) {
            (View::Journal, Some(j)) => Some((j.scope, j.unit.clone())),
            _ => self.selected().map(|u| (u.scope, u.name.clone())),
        }
    }

    pub fn conn(&self, s: Scope) -> Option<&Connection> {
        self.conns[idx(s)].as_ref()
    }

    pub fn rebuild(&mut self) {
        let keep = self.selected().map(|u| (u.scope, u.name.clone()));
        let q = self.search.to_lowercase();
        let ty = TYPES[self.type_f];
        self.rows.clear();
        for scope in [Scope::System, Scope::User] {
            if !self.scope_f.allows(scope) {
                continue;
            }
            for (k, u) in self.units[idx(scope)].iter().enumerate() {
                if ty != "all" && u.kind() != ty {
                    continue;
                }
                if self.failed_only && !u.failed() {
                    continue;
                }
                if self.active_only && u.active == "inactive" {
                    continue;
                }
                if !q.is_empty() && !u.name.to_lowercase().contains(&q) && !u.desc.to_lowercase().contains(&q) {
                    continue;
                }
                self.rows.push((scope, k));
            }
        }
        // Failed units first across both scopes, then by name.
        let units = &self.units;
        self.rows.sort_by(|a, b| {
            let (ua, ub) = (&units[idx(a.0)][a.1], &units[idx(b.0)][b.1]);
            ub.failed().cmp(&ua.failed()).then_with(|| ua.name.cmp(&ub.name)).then_with(|| idx(a.0).cmp(&idx(b.0)))
        });
        if let Some((s, n)) = keep {
            if let Some(i) = self.rows.iter().position(|&(rs, k)| rs == s && self.units[idx(rs)][k].name == n) {
                self.sel = i;
            }
        }
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        self.selection_changed();
    }

    fn selection_changed(&mut self) {
        let cur = self.selected().map(|u| (u.scope, u.name.clone()));
        let same = matches!((&self.det, &cur), (Some((s, n, _)), Some((cs, cn))) if s == cs && n == cn);
        if !same {
            self.det = None;
            self.request_details(true);
        }
    }

    fn request_details(&mut self, new: bool) {
        self.det_at = Instant::now();
        let Some((scope, name)) = self.target() else { return };
        let Some(u) = self.find(scope, &name) else { return };
        let kind = u.kind().to_string();
        let (Some(path), Some(conn)) = (u.path.clone(), self.conn(scope).cloned()) else {
            if new {
                self.det = None;
            }
            return;
        };
        if new {
            self.det_gen += 1;
        }
        let _ = self.det_tx.send(DReq { gen: self.det_gen, conn, scope, name, path, kind });
    }

    pub fn event(&mut self, ev: Ev) {
        match ev {
            Ev::Key(k) => self.key(k),
            Ev::Resize => {}
            Ev::Bus(s, c) => self.conns[idx(s)] = Some(c),
            Ev::BusDown(s, e) => {
                self.loaded[idx(s)] = true;
                self.files_ready[idx(s)] = true;
                self.down[idx(s)] = Some(e);
                self.try_open();
            }
            Ev::Units(s, units, files_ready) => {
                self.units[idx(s)] = units;
                self.loaded[idx(s)] = true;
                self.files_ready[idx(s)] |= files_ready;
                self.rebuild();
                // State changes (e.g. after a restart) refresh the details right away.
                if self.det.as_ref().is_some_and(|(ds, _, _)| *ds == s) {
                    self.request_details(false);
                }
                self.try_open();
            }
            Ev::JobDone(s, unit, result) => {
                if let Some(a) = self.jobs.remove(&(s, unit.clone())) {
                    match result.as_str() {
                        "done" => self.toast(format!("{unit}: {} done", a.verb()), false),
                        "skipped" => self.toast(format!("{unit}: {} skipped (nothing to do)", a.verb()), false),
                        r => self.toast(format!("{unit}: {} {r}, see the journal (Enter)", a.verb()), true),
                    }
                }
            }
            Ev::Toast(s, err) => self.toast(s, err),
            Ev::Done(p, out) => self.done(p, out),
            Ev::Details(gen, s, name, res) => {
                if gen == self.det_gen {
                    match res {
                        Ok(d) => self.det = Some((s, name, d)),
                        Err(_) => self.det = None,
                    }
                }
            }
            Ev::JLines(gen, lines) => self.jlines(gen, lines),
            Ev::JEnd(gen) => {
                if let Some(j) = self.journal.as_mut().filter(|j| j.gen == gen) {
                    j.ended = true;
                }
            }
            Ev::JNotes(gen, notes) => {
                if let Some(j) = self.journal.as_mut().filter(|j| j.gen == gen) {
                    j.notes.extend(notes);
                }
            }
        }
    }

    /// `qsvc nginx`: open that unit's journal once the lists are in.
    fn try_open(&mut self) {
        let Some(want) = self.pending_open.clone() else { return };
        let scopes: Vec<Scope> = [Scope::System, Scope::User].into_iter().filter(|&s| self.scope_f.allows(s)).collect();
        let svc = format!("{want}.service");
        let mut found = None;
        'pass: for pass in 0..3 {
            for &s in &scopes {
                if let Some(u) = self.units[idx(s)].iter().find(|u| match pass {
                    0 => u.name == want,
                    1 => u.name == svc,
                    _ => u.name.starts_with(&want),
                }) {
                    found = Some((s, u.name.clone()));
                    break 'pass;
                }
            }
        }
        if let Some((s, name)) = found {
            self.pending_open = None;
            self.type_f = TYPES.iter().position(|t| name.ends_with(&format!(".{t}"))).unwrap_or(TYPES.len() - 1);
            self.rebuild();
            if let Some(i) = self.rows.iter().position(|&(rs, k)| rs == s && self.units[idx(rs)][k].name == name) {
                self.sel = i;
                self.selection_changed();
            }
            self.open_journal(s, &name);
        } else if scopes.iter().all(|&s| self.files_ready[idx(s)]) {
            self.pending_open = None;
            self.toast(format!("no unit matches '{want}'"), true);
        }
    }

    // ---------------------------------------------------------------- journal

    fn open_journal(&mut self, scope: Scope, unit: &str) {
        self.jgen += 1;
        self.journal = Some(Journal::open(scope, unit, self.boot_only, self.jgen, self.tx.clone()));
        self.jidx.clear();
        self.jscroll = 0;
        self.jnew = 0;
        self.view = View::Journal;
        self.request_details(true);
    }

    fn close_journal(&mut self) {
        self.journal = None; // Drop kills journalctl.
        self.jidx.clear();
        self.view = View::List;
        self.det = None;
        self.selection_changed();
    }

    fn passes(&self, l: &Line, q: &str) -> bool {
        l.prio <= PRIOS[self.jprio].0 && (q.is_empty() || l.text[l.msg_at..].to_lowercase().contains(q))
    }

    fn jlines(&mut self, gen: u64, lines: Vec<Line>) {
        let Some(j) = self.journal.as_ref().filter(|j| j.gen == gen) else { return };
        let q = self.jfilter.to_lowercase();
        let base = j.dropped + j.lines.len();
        let new: Vec<usize> =
            lines.iter().enumerate().filter(|(_, l)| self.passes(l, &q)).map(|(i, _)| base + i).collect();
        if self.jscroll > 0 {
            // Paused: keep the view where it is.
            self.jscroll += new.len();
            self.jnew += new.len();
        }
        self.jidx.extend(new);
        let j = self.journal.as_mut().expect("checked above");
        j.push(lines);
        let dropped = j.dropped;
        while self.jidx.front().is_some_and(|&a| a < dropped) {
            self.jidx.pop_front();
        }
        self.jscroll = self.jscroll.min(self.jidx.len().saturating_sub(1));
    }

    fn refilter(&mut self) {
        let Some(j) = &self.journal else { return };
        let q = self.jfilter.to_lowercase();
        let idx: VecDeque<usize> =
            j.lines.iter().enumerate().filter(|(_, l)| self.passes(l, &q)).map(|(i, _)| j.dropped + i).collect();
        self.jidx = idx;
        self.jscroll = 0;
        self.jnew = 0;
    }

    pub fn jline(&self, abs: usize) -> Option<&Line> {
        let j = self.journal.as_ref()?;
        j.lines.get(abs.checked_sub(j.dropped)?)
    }

    fn jscroll_by(&mut self, d: isize) {
        let max = self.jidx.len().saturating_sub(1);
        self.jscroll = self.jscroll.saturating_add_signed(-d).min(max);
        if self.jscroll == 0 {
            self.jnew = 0;
        }
    }

    // ---------------------------------------------------------------- actions

    fn ask(&mut self, action: Action) {
        let target = if action == Action::DaemonReload {
            let s = self.target().map(|t| t.0).unwrap_or(match self.scope_f {
                ScopeFilter::User => Scope::User,
                _ => Scope::System,
            });
            Some((s, String::new()))
        } else {
            self.target()
        };
        let Some((scope, unit)) = target else { return };
        let p = Pending { action, scope, unit };
        if matches!(action, Action::Stop | Action::Disable | Action::Mask) {
            self.mode = Mode::Confirm(p);
        } else {
            self.dispatch(p);
        }
    }

    fn dispatch(&mut self, p: Pending) {
        let Some(conn) = self.conn(p.scope).cloned() else {
            self.toast(format!("{} bus is not available", p.scope.word()), true);
            return;
        };
        if p.action.is_job() {
            self.jobs.insert((p.scope, p.unit.clone()), p.action);
        }
        let what = if p.action == Action::DaemonReload { String::new() } else { format!(" {}", p.unit) };
        self.toast(format!("{}{what}…", p.action.ing()), false);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let out = bus::run_action(&conn, p.action, &p.unit);
            let _ = tx.send(Ev::Done(p, out));
        });
    }

    /// Runs an action on this thread; used while a terminal polkit agent is up.
    pub fn dispatch_blocking(&mut self, p: Pending) {
        let Some(conn) = self.conn(p.scope).cloned() else { return };
        if p.action.is_job() {
            self.jobs.insert((p.scope, p.unit.clone()), p.action);
        }
        let out = bus::run_action(&conn, p.action, &p.unit);
        let out = match out {
            Outcome::NeedAuth => Outcome::Denied("no polkit agent could ask for a password".into()),
            o => o,
        };
        self.done(p, out);
    }

    fn done(&mut self, p: Pending, out: Outcome) {
        match out {
            Outcome::Ok(msg) => {
                if !p.action.is_job() {
                    let m = if msg.is_empty() { "done".into() } else { msg };
                    self.toast(format!("{}: {m}", p.label()), false);
                }
            }
            Outcome::Err(e) => {
                self.jobs.remove(&(p.scope, p.unit.clone()));
                self.toast(format!("{}: {e}", p.label()), true);
            }
            Outcome::NeedAuth => {
                self.jobs.remove(&(p.scope, p.unit.clone()));
                self.external = Some(External::Auth(p));
            }
            Outcome::Denied(e) => {
                self.jobs.remove(&(p.scope, p.unit.clone()));
                if p.scope == Scope::System && !self.root {
                    self.mode = Mode::SudoAsk(format!("{}: {e}", p.label()));
                } else {
                    self.toast(format!("{}: {e}", p.label()), true);
                }
            }
        }
    }

    // ---------------------------------------------------------------- keys

    pub fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Help => {} // any key closes help
            Mode::Confirm(p) => {
                if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter) {
                    self.dispatch(p);
                }
            }
            Mode::SudoAsk(m) => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.external = Some(External::Sudo),
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => {}
                _ => self.mode = Mode::SudoAsk(m),
            },
            Mode::Search => self.key_search(k),
            Mode::Normal => self.key_normal(k),
        }
    }

    fn search_buf(&mut self) -> &mut String {
        if self.view == View::Journal {
            &mut self.jfilter
        } else {
            &mut self.search
        }
    }

    fn search_changed(&mut self) {
        if self.view == View::Journal {
            self.refilter();
        } else {
            self.sel = 0;
            self.offset = 0;
            self.rebuild();
        }
    }

    fn key_search(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Enter => return,
            KeyCode::Esc => {
                let before = std::mem::take(&mut self.search_before);
                *self.search_buf() = before;
                self.search_changed();
                return;
            }
            KeyCode::Backspace => {
                self.search_buf().pop();
            }
            KeyCode::Char('u') if ctrl => self.search_buf().clear(),
            KeyCode::Char('w') if ctrl => {
                let b = self.search_buf();
                let t = b.trim_end().rfind(' ').map_or(0, |i| i + 1);
                b.truncate(t);
            }
            KeyCode::Char(c) if !ctrl => self.search_buf().push(c),
            _ => {}
        }
        self.mode = Mode::Search;
        self.search_changed();
    }

    fn key_normal(&mut self, k: KeyEvent) {
        let code = k.code;
        // Shared between views.
        match code {
            KeyCode::Char('?') => {
                self.mode = Mode::Help;
                return;
            }
            KeyCode::Char('/') => {
                self.search_before = self.search_buf().clone();
                self.mode = Mode::Search;
                return;
            }
            KeyCode::Char('s') => return self.ask(Action::Start),
            KeyCode::Char('S') => return self.ask(Action::Stop),
            KeyCode::Char('r') => return self.ask(Action::Restart),
            KeyCode::Char('l') => return self.ask(Action::Reload),
            KeyCode::Char('e') => return self.ask(Action::Enable),
            KeyCode::Char('d') => return self.ask(Action::Disable),
            KeyCode::Char('m') => return self.ask(Action::Mask),
            KeyCode::Char('u') => return self.ask(Action::Unmask),
            KeyCode::Char('D') => return self.ask(Action::DaemonReload),
            KeyCode::Char('E') => {
                if let Some((s, n)) = self.target() {
                    self.external = Some(External::Edit(s, n));
                }
                return;
            }
            KeyCode::Char('L') if self.qlog.is_some() => {
                if let Some((s, n)) = self.target() {
                    self.external = Some(External::Qlog(s, n));
                }
                return;
            }
            _ => {}
        }
        match self.view {
            View::List => self.key_list(code),
            View::Journal => self.key_journal(code),
        }
    }

    fn key_list(&mut self, code: KeyCode) {
        let len = self.rows.len();
        let page = self.list_h.max(1) as isize;
        let mv = |sel: usize, d: isize| (sel as isize + d).clamp(0, len.saturating_sub(1) as isize) as usize;
        let before = self.sel;
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.rebuild();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.sel = mv(self.sel, -1),
            KeyCode::Down | KeyCode::Char('j') => self.sel = mv(self.sel, 1),
            KeyCode::PageUp => self.sel = mv(self.sel, -page),
            KeyCode::PageDown => self.sel = mv(self.sel, page),
            KeyCode::Home | KeyCode::Char('g') => self.sel = 0,
            KeyCode::End | KeyCode::Char('G') => self.sel = len.saturating_sub(1),
            KeyCode::Enter | KeyCode::Right => {
                if let Some(u) = self.selected() {
                    let (s, n) = (u.scope, u.name.clone());
                    self.open_journal(s, &n);
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let order = [ScopeFilter::All, ScopeFilter::System, ScopeFilter::User];
                let i = order.iter().position(|&f| f == self.scope_f).unwrap_or(0);
                let n = if code == KeyCode::Tab { i + 1 } else { i + order.len() - 1 };
                self.scope_f = order[n % order.len()];
                self.rebuild();
            }
            KeyCode::Char('1') => {
                self.scope_f = ScopeFilter::All;
                self.rebuild();
            }
            KeyCode::Char('2') => {
                self.scope_f = ScopeFilter::System;
                self.rebuild();
            }
            KeyCode::Char('3') => {
                self.scope_f = ScopeFilter::User;
                self.rebuild();
            }
            KeyCode::Char('t') => {
                self.type_f = (self.type_f + 1) % TYPES.len();
                self.rebuild();
            }
            KeyCode::Char('T') => {
                self.type_f = (self.type_f + TYPES.len() - 1) % TYPES.len();
                self.rebuild();
            }
            KeyCode::Char('f') => {
                self.failed_only = !self.failed_only;
                self.rebuild();
            }
            KeyCode::Char('a') => {
                self.active_only = !self.active_only;
                self.rebuild();
            }
            _ => {}
        }
        if self.sel != before {
            self.selection_changed();
        }
    }

    fn key_journal(&mut self, code: KeyCode) {
        let page = self.jpage.max(1) as isize;
        match code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Backspace => {
                if code == KeyCode::Esc && !self.jfilter.is_empty() {
                    self.jfilter.clear();
                    self.refilter();
                } else {
                    self.close_journal();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.jscroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.jscroll_by(1),
            KeyCode::PageUp => self.jscroll_by(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.jscroll_by(page),
            KeyCode::Home | KeyCode::Char('g') => self.jscroll = self.jidx.len().saturating_sub(1),
            KeyCode::End | KeyCode::Char('G') | KeyCode::Char('F') => {
                self.jscroll = 0;
                self.jnew = 0;
            }
            KeyCode::Char('w') => self.wrap = !self.wrap,
            KeyCode::Char('p') => {
                self.jprio = (self.jprio + 1) % PRIOS.len();
                self.refilter();
            }
            KeyCode::Char('b') => {
                self.boot_only = !self.boot_only;
                if let Some(j) = &self.journal {
                    let (s, n) = (j.scope, j.unit.clone());
                    self.open_journal(s, &n);
                }
            }
            _ => {}
        }
    }
}
