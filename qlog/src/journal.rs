//! Reading the journal through sd-journal (libsystemd), the same library journalctl uses.
//!
//! sd-journal handles are not thread-safe, so each thread opens its own: the reader thread
//! (the view), and a short-lived meta thread (unit and boot lists). The reader never holds
//! more than the entries it was asked for; the UI keeps a bounded window and asks for more
//! at its edges by cursor. Long scans (text filters, search) run in small time slices so new
//! commands and live lines never wait behind them.

use crate::{fmt, Ev};
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};
use systemd::journal::{Journal, OpenOptions};

/// One scan slice; after it the reader checks for commands again.
const SLICE: Duration = Duration::from_millis(25);
/// How often the reader checks for new entries.
const LIVE_EVERY: Duration = Duration::from_millis(100);
/// Fields longer than this may come back truncated (saves decompressing huge blobs).
const DATA_LIMIT: usize = 64 << 10;
/// Most live entries decoded per check; beyond that only the count is reported.
const LIVE_BATCH: usize = 5_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    System,
    User,
}

/// Which journal files to open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Files {
    All,
    System,
    User,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitSel {
    pub name: String,
    /// None: match it as a system unit or a user unit.
    pub scope: Option<Scope>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootSel {
    /// 0 is the current boot, -1 the one before, ...
    Offset(i32),
    Id(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub unit: Option<UnitSel>,
    /// Show entries with PRIORITY <= this.
    pub prio: Option<u8>,
    pub boot: Option<BootSel>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub kernel: bool,
    /// Only entries whose message or identifier contain this.
    pub grep: Option<Pat>,
}

/// A plain-text pattern. Smart case: case-insensitive (ASCII) unless it has a capital.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pat {
    pub text: String,
    needle: Vec<u8>,
    exact: bool,
}

impl Pat {
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let exact = text.chars().any(char::is_uppercase);
        let needle = if exact { text.as_bytes().to_vec() } else { text.as_bytes().to_ascii_lowercase() };
        Some(Pat { text: text.to_string(), needle, exact })
    }

    /// Byte ranges of all matches in `hay`.
    pub fn find_all(&self, hay: &str, buf: &mut Vec<u8>) -> Vec<(usize, usize)> {
        let h = self.prep(hay, buf);
        memchr::memmem::find_iter(h, &self.needle).map(|i| (i, i + self.needle.len())).collect()
    }

    pub fn is_match_bytes(&self, hay: &[u8], buf: &mut Vec<u8>) -> bool {
        if self.exact {
            return memchr::memmem::find(hay, &self.needle).is_some();
        }
        buf.clear();
        buf.extend(hay.iter().map(u8::to_ascii_lowercase));
        memchr::memmem::find(buf, &self.needle).is_some()
    }

    pub fn is_match(&self, hay: &str, buf: &mut Vec<u8>) -> bool {
        let h = self.prep(hay, buf);
        memchr::memmem::find(h, &self.needle).is_some()
    }

    fn prep<'a>(&self, hay: &'a str, buf: &'a mut Vec<u8>) -> &'a [u8] {
        if self.exact {
            hay.as_bytes()
        } else {
            // ASCII lowercasing keeps byte offsets identical to `hay`.
            buf.clear();
            buf.extend(hay.bytes().map(|b| b.to_ascii_lowercase()));
            buf
        }
    }
}

pub struct Entry {
    pub ts: u64,
    /// "Nov 26 09:14:02"
    pub time: String,
    pub prio: u8,
    /// "nginx[812]"
    pub ident: String,
    /// Printable text; lines separated by '\n'.
    pub msg: String,
    /// First 64 bits of _BOOT_ID, to draw boot boundaries.
    pub boot: u64,
    pub unit: Option<(Scope, String)>,
    pub cursor: String,
}

impl Entry {
    pub fn lines(&self) -> std::str::Split<'_, char> {
        self.msg.split('\n')
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Older,
    Newer,
}

#[derive(Clone, Debug)]
pub enum Anchor {
    Head,
    Tail,
    Time(u64),
    Cursor(String),
}

pub enum Cmd {
    Reset { gen: u64, filter: Filter, anchor: Anchor, page: usize },
    /// Load up to `n` entries past cursor `from` (exclusive).
    Fetch { gen: u64, side: Side, seq: u64, from: String, n: usize },
    Cancel { side: Side },
    /// Find the nearest entry past `from` whose text contains `pat`.
    Find { gen: u64, side: Side, from: String, pat: Pat },
    CancelFind,
    Detail { cursor: String },
}

pub enum Out {
    /// A new view started. `first`/`last`: the whole journal's time span.
    Reset { gen: u64, span: Option<(u64, u64)> },
    /// Entries for one side, chronological. `resume`: cursor of the last entry scanned
    /// (to continue from); `end`: nothing more on this side; `done`: request finished.
    Fetched { gen: u64, side: Side, seq: u64, entries: Vec<Entry>, resume: Option<String>, end: bool, done: bool },
    /// New entries at the end of the journal. `more` counts ones not decoded.
    Live { gen: u64, entries: Vec<Entry>, more: usize },
    /// Search progress: the time reached so far.
    Scanning { gen: u64, ts: u64 },
    Found { gen: u64, cursor: Option<String> },
    Detail(Vec<(String, String)>),
    Note(String),
}

pub fn open(files: Files) -> systemd::Result<Journal> {
    let mut o = OpenOptions::default();
    o.local_only(false);
    match files {
        Files::All => {}
        Files::System => {
            o.system(true);
        }
        Files::User => {
            o.current_user(true);
        }
    }
    let mut j = o.open()?;
    j.set_data_threshold(DATA_LIMIT)?;
    Ok(j)
}

fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(u32::MAX)
}

/// The current boot's id as journal stores it (32 hex digits).
pub fn current_boot() -> Option<String> {
    let s = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(s.trim().replace('-', ""))
}

/// Matches like `journalctl -u`: the unit's own output, systemd's messages about it,
/// its coredumps, and messages other trusted daemons log about it.
fn add_unit(j: &mut Journal, u: &UnitSel) -> systemd::Result<()> {
    let name = u.name.as_str();
    let uid = uid().to_string();
    let mut first = true;
    let mut or = |j: &mut Journal| -> systemd::Result<()> {
        if !first {
            j.match_or()?;
        }
        first = false;
        Ok(())
    };
    if u.scope != Some(Scope::User) {
        or(j)?;
        j.match_add("_SYSTEMD_UNIT", name)?;
        or(j)?;
        j.match_add("MESSAGE_ID", "fc2e22bc6ee647b6b90729ab34a250b1")?;
        j.match_add("_UID", "0")?;
        j.match_add("COREDUMP_UNIT", name)?;
        or(j)?;
        j.match_add("_PID", "1")?;
        j.match_add("UNIT", name)?;
        or(j)?;
        j.match_add("_UID", "0")?;
        j.match_add("OBJECT_SYSTEMD_UNIT", name)?;
        if name.ends_with(".slice") {
            or(j)?;
            j.match_add("_SYSTEMD_SLICE", name)?;
        }
    }
    if u.scope != Some(Scope::System) {
        or(j)?;
        j.match_add("_SYSTEMD_USER_UNIT", name)?;
        j.match_add("_UID", uid.as_str())?;
        or(j)?;
        j.match_add("USER_UNIT", name)?;
        j.match_add("_UID", uid.as_str())?;
        or(j)?;
        j.match_add("COREDUMP_USER_UNIT", name)?;
        j.match_add("_UID", uid.as_str())?;
        j.match_add("_UID", "0")?;
        or(j)?;
        j.match_add("OBJECT_SYSTEMD_USER_UNIT", name)?;
        j.match_add("_UID", uid.as_str())?;
        j.match_add("_UID", "0")?;
        if name.ends_with(".slice") {
            or(j)?;
            j.match_add("_SYSTEMD_USER_SLICE", name)?;
            j.match_add("_UID", uid.as_str())?;
        }
    }
    Ok(())
}

/// Installs the filter's journal matches. Returns false if the boot can't be found.
fn apply(j: &mut Journal, f: &Filter) -> systemd::Result<bool> {
    j.match_flush()?;
    if let Some(b) = &f.boot {
        let id = match b {
            BootSel::Id(id) => Some(id.clone()),
            BootSel::Offset(0) => current_boot(),
            BootSel::Offset(n) => {
                let boots = boots(j)?;
                usize::try_from(boots.len() as i64 - 1 + i64::from(*n)).ok().and_then(|i| boots.get(i)).map(|b| b.id.clone())
            }
        };
        let Some(id) = id else { return Ok(false) };
        j.match_add("_BOOT_ID", id)?;
        j.match_and()?;
    }
    if f.kernel {
        j.match_add("_TRANSPORT", "kernel")?;
        j.match_and()?;
    }
    if let Some(p) = f.prio {
        for i in 0..=p.min(7) {
            j.match_add("PRIORITY", i.to_string())?;
        }
        j.match_and()?;
    }
    if let Some(u) = &f.unit {
        add_unit(j, u)?;
        j.match_and()?;
    }
    Ok(true)
}

fn text(j: &mut Journal, field: &str) -> Option<String> {
    let f = j.get_data(field).ok()??;
    f.value().map(|v| String::from_utf8_lossy(v).into_owned())
}

/// Tabs and control characters would corrupt the terminal grid.
fn clean(s: &str) -> String {
    let s = s.trim_end_matches(['\n', '\r']);
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\r' => {}
            c if c.is_control() => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

fn ident(j: &mut Journal) -> String {
    let name = if text(j, "_TRANSPORT").as_deref() == Some("kernel") {
        "kernel".to_string()
    } else {
        text(j, "SYSLOG_IDENTIFIER").or_else(|| text(j, "_COMM")).unwrap_or_else(|| "?".into())
    };
    let name = clean(&name).replace('\n', " ");
    match text(j, "_PID") {
        Some(pid) if name != "kernel" => format!("{name}[{}]", pid.trim()),
        _ => name,
    }
}

/// Does the current entry's message or identifier contain `p`? Reads only those fields,
/// as raw bytes: scanning the whole journal for text is mostly this.
fn raw_hit(j: &mut Journal, p: &Pat, buf: &mut Vec<u8>) -> bool {
    for field in ["MESSAGE", "SYSLOG_IDENTIFIER", "_COMM"] {
        if let Ok(Some(f)) = j.get_data(field) {
            if f.value().is_some_and(|v| p.is_match_bytes(v, buf)) {
                return true;
            }
        }
    }
    false
}

/// Decodes the current entry; None if the text filter rejects it.
fn decode(j: &mut Journal, grep: Option<&Pat>, buf: &mut Vec<u8>, tz: &jiff::tz::TimeZone) -> Option<Entry> {
    if grep.is_some_and(|p| !raw_hit(j, p, buf)) {
        return None;
    }
    let msg = clean(&text(j, "MESSAGE").unwrap_or_default());
    let ident = ident(j);
    let ts = j.timestamp_usec().unwrap_or(0);
    // Like journalctl, show when the program logged it if that's plausible (journald may
    // store it a little later), but order and filter by journald's own time.
    let shown = text(j, "_SOURCE_REALTIME_TIMESTAMP")
        .and_then(|t| t.trim().parse::<u64>().ok())
        .filter(|&t| t <= ts && ts - t < 3_600_000_000)
        .unwrap_or(ts);
    let prio = text(j, "PRIORITY").and_then(|p| p.trim().parse().ok()).unwrap_or(6u8).min(7);
    let boot = text(j, "_BOOT_ID").and_then(|b| b.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok())).unwrap_or(0);
    let unit = match text(j, "_SYSTEMD_USER_UNIT") {
        Some(u) => Some((Scope::User, u)),
        None => text(j, "_SYSTEMD_UNIT").map(|u| (Scope::System, u)),
    };
    let cursor = j.cursor().ok()?;
    Some(Entry { ts, time: fmt::clock(shown, tz), prio, ident, msg, boot, unit, cursor })
}

fn step(j: &mut Journal, side: Side) -> systemd::Result<bool> {
    Ok(match side {
        Side::Older => j.previous()? > 0,
        Side::Newer => j.next()? > 0,
    })
}

#[derive(Clone, Debug)]
enum Start {
    Head,
    Tail,
    Time(u64),
    /// The entry at this cursor, included.
    At(String),
    /// Entries past this cursor.
    After(String),
}

/// Moves onto the first entry of a scan. False: there is none.
fn position(j: &mut Journal, start: &Start, side: Side) -> systemd::Result<bool> {
    match start {
        Start::Head => {
            j.seek_head()?;
            step(j, Side::Newer)
        }
        Start::Tail => {
            j.seek_tail()?;
            step(j, Side::Older)
        }
        Start::Time(us) => {
            j.seek_realtime_usec(*us)?;
            step(j, side)
        }
        Start::At(c) => {
            j.seek_cursor(c.as_str())?;
            step(j, side)
        }
        Start::After(c) => {
            j.seek_cursor(c.as_str())?;
            // The first step lands on the cursor's entry if it still exists.
            if !step(j, side)? {
                return Ok(false);
            }
            if j.test_cursor(c.as_str())? {
                step(j, side)
            } else {
                Ok(true)
            }
        }
    }
}

enum Range {
    In,
    Skip,
    End,
}

fn range(f: &Filter, side: Side, ts: u64) -> Range {
    let before = f.since.is_some_and(|s| ts < s);
    let after = f.until.is_some_and(|u| ts > u);
    match side {
        Side::Older if before => Range::End,
        Side::Newer if after => Range::End,
        _ if before || after => Range::Skip,
        _ => Range::In,
    }
}

struct Fetch {
    side: Side,
    seq: u64,
    start: Start,
    want: usize,
}

struct FindJob {
    side: Side,
    start: Start,
    pat: Pat,
    last_note: Instant,
}

struct Reader {
    j: Journal,
    tx: Sender<Ev>,
    gen: u64,
    filter: Filter,
    /// The matches are valid (a missing boot leaves the view empty).
    valid: bool,
    /// Newest entry seen, for live updates. None with nothing seen yet.
    live: Option<String>,
    live_on: bool,
    fetches: VecDeque<Fetch>,
    find: Option<FindJob>,
    tz: jiff::tz::TimeZone,
    buf: Vec<u8>,
}

pub fn spawn(files: Files, tx: Sender<Ev>, rx: Receiver<Cmd>) {
    thread::spawn(move || {
        let j = match open(files) {
            Ok(j) => j,
            Err(e) => {
                let _ = tx.send(Ev::J(Out::Note(format!("cannot open the journal: {e}"))));
                return;
            }
        };
        let mut r = Reader {
            j,
            tx,
            gen: 0,
            filter: Filter::default(),
            valid: false,
            live: None,
            live_on: false,
            fetches: VecDeque::new(),
            find: None,
            tz: jiff::tz::TimeZone::system(),
            buf: Vec::new(),
        };
        // sd_journal_process() needs the inotify watch that get_fd() sets up.
        let _ = r.j.fd();
        r.run(&rx);
    });
}

impl Reader {
    fn send(&self, o: Out) -> bool {
        self.tx.send(Ev::J(o)).is_ok()
    }

    fn note(&self, what: &str, e: impl std::fmt::Display) {
        self.send(Out::Note(format!("{what}: {e}")));
    }

    fn run(&mut self, rx: &Receiver<Cmd>) {
        let mut last_live = Instant::now();
        loop {
            let busy = !self.fetches.is_empty() || self.find.is_some();
            let wait = if busy { Duration::ZERO } else { LIVE_EVERY.saturating_sub(last_live.elapsed()) };
            match rx.recv_timeout(wait) {
                Ok(c) => self.cmd(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            while let Ok(c) = rx.try_recv() {
                self.cmd(c);
            }
            if last_live.elapsed() >= LIVE_EVERY {
                last_live = Instant::now();
                if let Err(e) = self.live() {
                    self.note("reading new entries", e);
                }
            }
            if let Some(f) = self.fetches.pop_front() {
                match self.fetch(f) {
                    Ok(Some(f)) => self.fetches.push_back(f),
                    Ok(None) => {}
                    Err(e) => self.note("reading the journal", e),
                }
            } else if let Some(f) = self.find.take() {
                match self.find_slice(f) {
                    Ok(f) => self.find = f,
                    Err(e) => self.note("searching", e),
                }
            }
        }
    }

    fn cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Reset { gen, filter, anchor, page } => {
                if let Err(e) = self.reset(gen, filter, anchor, page) {
                    self.note("reading the journal", e);
                }
            }
            Cmd::Fetch { gen, side, seq, from, n } if gen == self.gen => {
                self.fetches.retain(|f| f.side != side);
                self.fetches.push_back(Fetch { side, seq, start: Start::After(from), want: n });
            }
            Cmd::Fetch { .. } => {}
            Cmd::Cancel { side } => self.fetches.retain(|f| f.side != side),
            Cmd::Find { gen, side, from, pat } if gen == self.gen => {
                self.find = Some(FindJob { side, start: Start::After(from), pat, last_note: Instant::now() });
            }
            Cmd::Find { .. } => {}
            Cmd::CancelFind => self.find = None,
            Cmd::Detail { cursor } => {
                let fields = self.detail(&cursor).unwrap_or_else(|e| vec![("error".into(), e.to_string())]);
                self.send(Out::Detail(fields));
            }
        }
    }

    fn reset(&mut self, gen: u64, filter: Filter, anchor: Anchor, page: usize) -> systemd::Result<()> {
        self.gen = gen;
        self.fetches.clear();
        self.find = None;
        self.filter = filter;
        self.live = None;
        self.live_on = false;
        let span = self.j.cutoff_realtime_usec().ok().flatten();
        self.send(Out::Reset { gen, span });
        self.valid = apply(&mut self.j, &self.filter)?;
        if !self.valid {
            self.send(Out::Note("no such boot".into()));
            for side in [Side::Older, Side::Newer] {
                self.send(Out::Fetched { gen, side, seq: 0, entries: vec![], resume: None, end: true, done: true });
            }
            return Ok(());
        }
        // Live updates continue from the newest matching entry (the text filter applies
        // when they are read). An end time in the past means nothing new can show up.
        self.live_on = self.filter.until.is_none_or(|u| u > fmt::now_us());
        if self.live_on {
            self.j.seek_tail()?;
            if self.j.previous()? > 0 {
                self.live = Some(self.j.cursor()?);
            }
        }
        let tail = match self.filter.until {
            Some(u) => Start::Time(u),
            None => Start::Tail,
        };
        let head = match self.filter.since {
            Some(s) => Start::Time(s),
            None => Start::Head,
        };
        let (older, newer) = match anchor {
            Anchor::Tail => (Some(tail), None),
            Anchor::Head => (None, Some(head)),
            Anchor::Time(us) => self.around(Start::Time(us), tail)?,
            Anchor::Cursor(c) => self.around(Start::At(c), tail)?,
        };
        // seq 0 is the initial request of each side; a side with nothing to scan ends now.
        for (side, start) in [(Side::Newer, newer), (Side::Older, older)] {
            match start {
                Some(start) => self.fetches.push_back(Fetch { side, seq: 0, start, want: page }),
                None => {
                    self.send(Out::Fetched { gen, side, seq: 0, entries: vec![], resume: None, end: true, done: true });
                }
            }
        }
        Ok(())
    }

    /// Scan starts for both sides of an anchor: newer from the anchor's entry on, older
    /// before it. Past the end, it's the same as the tail.
    fn around(&mut self, at: Start, tail: Start) -> systemd::Result<(Option<Start>, Option<Start>)> {
        if position(&mut self.j, &at, Side::Newer)? {
            let c = self.j.cursor()?;
            Ok((Some(Start::After(c.clone())), Some(Start::At(c))))
        } else {
            Ok((Some(tail), None))
        }
    }

    /// One time slice of a fetch. Returns the fetch if it isn't finished.
    fn fetch(&mut self, mut f: Fetch) -> systemd::Result<Option<Fetch>> {
        let t0 = Instant::now();
        let mut out = Vec::new();
        let mut resume = None;
        let mut end = !position(&mut self.j, &f.start, f.side)?;
        let grep = self.filter.grep.clone();
        while !end {
            let ts = self.j.timestamp_usec()?;
            match range(&self.filter, f.side, ts) {
                Range::End => {
                    end = true;
                    break;
                }
                Range::Skip => {}
                Range::In => {
                    if let Some(e) = decode(&mut self.j, grep.as_ref(), &mut self.buf, &self.tz) {
                        out.push(e);
                    }
                }
            }
            if out.len() >= f.want || t0.elapsed() >= SLICE {
                resume = Some(self.j.cursor()?);
                break;
            }
            end = !step(&mut self.j, f.side)?;
        }
        if f.side == Side::Older {
            out.reverse();
        }
        f.want -= out.len().min(f.want);
        let done = end || f.want == 0;
        if end && f.side == Side::Newer {
            // The view now reaches the end: live updates continue after what it holds.
            if let Some(e) = out.last() {
                self.live = Some(e.cursor.clone());
            }
        }
        let cont = resume.clone();
        let more = self.send(Out::Fetched { gen: self.gen, side: f.side, seq: f.seq, entries: out, resume, end, done });
        if done || !more {
            return Ok(None);
        }
        f.start = Start::After(cont.unwrap_or_default());
        Ok(Some(f))
    }

    fn live(&mut self) -> systemd::Result<()> {
        if !self.live_on || !self.valid {
            return Ok(());
        }
        if matches!(self.j.process()?, systemd::journal::JournalWaitResult::Nop) {
            return Ok(());
        }
        let start = match &self.live {
            Some(c) => Start::After(c.clone()),
            None => match self.filter.since {
                Some(s) => Start::Time(s),
                None => Start::Head,
            },
        };
        let mut ok = position(&mut self.j, &start, Side::Newer)?;
        let (mut entries, mut more) = (Vec::new(), 0);
        let grep = self.filter.grep.clone();
        while ok {
            let ts = self.j.timestamp_usec()?;
            self.live = Some(self.j.cursor()?);
            match range(&self.filter, Side::Newer, ts) {
                Range::End => {
                    self.live_on = false;
                    break;
                }
                Range::Skip => {}
                Range::In if entries.len() < LIVE_BATCH => {
                    if let Some(e) = decode(&mut self.j, grep.as_ref(), &mut self.buf, &self.tz) {
                        entries.push(e);
                    }
                }
                Range::In => more += 1,
            }
            ok = step(&mut self.j, Side::Newer)?;
        }
        if !entries.is_empty() || more > 0 {
            self.send(Out::Live { gen: self.gen, entries, more });
        }
        Ok(())
    }

    fn find_slice(&mut self, mut f: FindJob) -> systemd::Result<Option<FindJob>> {
        let t0 = Instant::now();
        let mut ok = position(&mut self.j, &f.start, f.side)?;
        let grep = self.filter.grep.clone();
        while ok {
            let ts = self.j.timestamp_usec()?;
            match range(&self.filter, f.side, ts) {
                Range::End => break,
                Range::Skip => {}
                Range::In => {
                    if raw_hit(&mut self.j, &f.pat, &mut self.buf) && grep.as_ref().is_none_or(|g| raw_hit(&mut self.j, g, &mut self.buf)) {
                        self.send(Out::Found { gen: self.gen, cursor: Some(self.j.cursor()?) });
                        return Ok(None);
                    }
                }
            }
            if t0.elapsed() >= SLICE {
                f.start = Start::After(self.j.cursor()?);
                if f.last_note.elapsed() >= Duration::from_millis(150) {
                    f.last_note = Instant::now();
                    self.send(Out::Scanning { gen: self.gen, ts });
                }
                return Ok(Some(f));
            }
            ok = step(&mut self.j, f.side)?;
        }
        self.send(Out::Found { gen: self.gen, cursor: None });
        Ok(None)
    }

    fn detail(&mut self, cursor: &str) -> systemd::Result<Vec<(String, String)>> {
        self.j.seek_cursor(cursor)?;
        if !step(&mut self.j, Side::Newer)? || !self.j.test_cursor(cursor)? {
            // The matches may exclude it after a filter change; look it up unfiltered.
            self.j.match_flush()?;
            self.j.seek_cursor(cursor)?;
            let found = step(&mut self.j, Side::Newer)?;
            let r = if found { self.fields() } else { Ok(vec![]) };
            self.valid = apply(&mut self.j, &self.filter)?;
            return r;
        }
        self.fields()
    }

    fn fields(&mut self) -> systemd::Result<Vec<(String, String)>> {
        let mut v = Vec::new();
        self.j.restart_data();
        while let Some(f) = self.j.enumerate_data()? {
            let name = String::from_utf8_lossy(f.name()).into_owned();
            let val = f.value().map(|v| clean(&String::from_utf8_lossy(v))).unwrap_or_default();
            v.push((name, val));
        }
        v.sort_by(|a, b| (a.0 != "MESSAGE", a.0.starts_with('_'), &a.0).cmp(&(b.0 != "MESSAGE", b.0.starts_with('_'), &b.0)));
        Ok(v)
    }
}

#[derive(Clone, Debug)]
pub struct Boot {
    pub id: String,
    pub first: u64,
    pub last: u64,
}

/// All boots in the journal, oldest first. Leaves the journal's matches flushed.
pub fn boots(j: &mut Journal) -> systemd::Result<Vec<Boot>> {
    j.match_flush()?;
    let mut ids = Vec::new();
    j.query_unique("_BOOT_ID")?;
    while let Some(f) = j.enumerate_unique()? {
        if let Some(v) = f.value() {
            ids.push(String::from_utf8_lossy(v).into_owned());
        }
    }
    let mut out = Vec::new();
    for id in ids {
        j.match_flush()?;
        j.match_add("_BOOT_ID", id.as_str())?;
        j.seek_head()?;
        if j.next()? == 0 {
            continue;
        }
        let first = j.timestamp_usec()?;
        j.seek_tail()?;
        if j.previous()? == 0 {
            continue;
        }
        let last = j.timestamp_usec()?;
        out.push(Boot { id, first, last });
    }
    j.match_flush()?;
    out.sort_by_key(|b| b.first);
    Ok(out)
}

fn unique(j: &mut Journal, field: &str) -> systemd::Result<Vec<String>> {
    let mut v = Vec::new();
    j.query_unique(field)?;
    while let Some(f) = j.enumerate_unique()? {
        if let Some(x) = f.value() {
            v.push(String::from_utf8_lossy(x).into_owned());
        }
    }
    v.sort();
    v.dedup();
    Ok(v)
}

/// Unit and boot lists for the pickers, from a handle of its own.
pub fn meta(files: Files, tx: Sender<Ev>) {
    thread::spawn(move || {
        let Ok(mut j) = open(files) else { return };
        let mut units = Vec::new();
        if files != Files::User {
            units.extend(unique(&mut j, "_SYSTEMD_UNIT").unwrap_or_default().into_iter().map(|u| (Scope::System, u)));
        }
        units.extend(unique(&mut j, "_SYSTEMD_USER_UNIT").unwrap_or_default().into_iter().map(|u| (Scope::User, u)));
        if tx.send(Ev::Units(units)).is_err() {
            return;
        }
        match boots(&mut j) {
            Ok(b) => {
                let _ = tx.send(Ev::Boots(b));
            }
            Err(e) => {
                let _ = tx.send(Ev::J(Out::Note(format!("listing boots: {e}"))));
            }
        }
    });
}

/// The system journal exists but this user can't read it.
pub fn system_hidden() -> bool {
    let Ok(mid) = std::fs::read_to_string("/etc/machine-id") else { return false };
    let mid = mid.trim();
    ["/var/log/journal", "/run/log/journal"].iter().any(|d| {
        let p = format!("{d}/{mid}/system.journal");
        matches!(std::fs::File::open(p), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_smart_case() {
        let mut b = vec![];
        let p = Pat::new("time").unwrap();
        assert!(p.is_match("Connection TIMED out", &mut b));
        assert_eq!(p.find_all("a time, TIME", &mut b), vec![(2, 6), (8, 12)]);
        let p = Pat::new("Time").unwrap();
        assert!(!p.is_match("time", &mut b));
        assert!(Pat::new("").is_none());
        // Non-ASCII text keeps offsets aligned.
        let p = Pat::new("é").unwrap();
        assert_eq!(p.find_all("café é", &mut b), vec![(3, 5), (6, 8)]);
    }

    #[test]
    fn cleans_text() {
        assert_eq!(clean("a\tb\x1b[0m\r\n"), "a    b\u{FFFD}[0m");
        assert_eq!(clean("one\ntwo\n"), "one\ntwo");
    }

    #[test]
    fn ranges() {
        let f = Filter { since: Some(10), until: Some(20), ..Default::default() };
        assert!(matches!(range(&f, Side::Older, 5), Range::End));
        assert!(matches!(range(&f, Side::Older, 25), Range::Skip));
        assert!(matches!(range(&f, Side::Newer, 25), Range::End));
        assert!(matches!(range(&f, Side::Newer, 5), Range::Skip));
        assert!(matches!(range(&f, Side::Newer, 15), Range::In));
    }
}
