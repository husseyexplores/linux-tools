use crate::job::{self, After, Done, Job, Work};
pub use qshare_core::sys::{safe, unit_escape, write_with_backup};
use qshare_core::{
    client::{self, Ev, Found, Health, Host, Mounted, RShare},
    conf::{self, Conf, Share, Spec},
    doctor::{self, ConfFix, Finding, Firewall, Fix},
    fstab::{self, Fstab},
    plan::{self, FileKind, Op, Plan, Read, Umount, UserAct},
    server::{self, PathState, SmbUser, Status},
    service::{self, Action, Outcome, SvcOp},
    sys::{self, Accounts, Distro, Elevate, Unit},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{channel, Receiver, Sender},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Shares,
    Users,
    Status,
    Doctor,
    Network,
    Mounts,
}

pub const VIEWS: [View; 6] = [View::Shares, View::Users, View::Status, View::Doctor, View::Network, View::Mounts];

impl View {
    pub fn name(self) -> &'static str {
        match self {
            View::Shares => "shares",
            View::Users => "users",
            View::Status => "status",
            View::Doctor => "doctor",
            View::Network => "network",
            View::Mounts => "mounts",
        }
    }
    fn idx(self) -> usize {
        VIEWS.iter().position(|v| *v == self).unwrap()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FKind {
    Text,
    Path,
    Secret,
    Bool,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub label: &'static str,
    pub kind: FKind,
    pub val: String,
    pub on: bool,
    pub hint: String,
}

impl Field {
    pub fn text(label: &'static str, val: impl Into<String>, hint: impl Into<String>) -> Field {
        Field { label, kind: FKind::Text, val: val.into(), on: false, hint: hint.into() }
    }
    pub fn path(label: &'static str, val: impl Into<String>, hint: impl Into<String>) -> Field {
        Field { label, kind: FKind::Path, val: val.into(), on: false, hint: hint.into() }
    }
    pub fn secret(label: &'static str, hint: impl Into<String>) -> Field {
        Field { label, kind: FKind::Secret, val: String::new(), on: false, hint: hint.into() }
    }
    pub fn flag(label: &'static str, on: bool, hint: impl Into<String>) -> Field {
        Field { label, kind: FKind::Bool, val: String::new(), on, hint: hint.into() }
    }
}

#[derive(Clone, Debug)]
pub enum FormKind {
    Share { old: Option<String> },
    Mount { host: String, line: Option<usize>, creds: Option<String> },
    AddUser,
    Host,
    Creds { host: String },
}

#[derive(Clone, Debug)]
pub struct Form {
    pub title: String,
    pub fields: Vec<Field>,
    pub sel: usize,
    pub kind: FormKind,
    pub err: Option<String>,
    pub note: Vec<String>,
}

impl Form {
    pub fn v(&self, i: usize) -> &str {
        self.fields[i].val.trim()
    }
    pub fn on(&self, i: usize) -> bool {
        self.fields[i].on
    }
}

#[derive(Clone, Debug)]
pub struct CItem {
    pub share: String,
    pub on: bool,
    pub was: bool,
    pub locked: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Act {
    Job(Job),
    /// Write a file the user owns: (path, text, label).
    /// Write a file the user owns: (path, text, label, then, files to delete after).
    Direct(PathBuf, String, String, After, Vec<PathBuf>),
    /// A service action over D-Bus (polkit asks).
    Svc(SvcOp),
}

/// Work that needs the real terminal: the TUI steps aside for it.
pub enum External {
    Job(Job),
    /// polkit wants a password and no graphical agent answered: run it with pkttyagent.
    Auth(SvcOp),
    /// Last resort: start qshare again under sudo.
    Reexec,
}

pub enum Mode {
    Normal,
    Help,
    Confirm { title: String, lines: Vec<String>, act: Act },
    Form(Form),
    Check { user: String, items: Vec<CItem>, sel: usize },
    Text { title: String, lines: Vec<String>, off: usize },
    /// polkit refused a service action: offer sudo for it, or qshare under sudo.
    SudoAsk { op: SvcOp, why: String },
}


#[derive(Clone, Debug)]
pub struct MRow {
    pub src: String,
    pub mp: String,
    pub mounted: Option<Mounted>,
    pub auto: bool,
    pub entry: Option<fstab::Entry>,
}

pub struct App {
    pub mono: bool,
    pub quit: bool,
    pub toast: Option<(String, bool, Instant)>,
    pub distro: Distro,
    pub el: Elevate,
    pub me: String,
    pub acc: Accounts,
    pub conf_path: PathBuf,
    pub live: bool,
    pub conf_exists: bool,
    pub conf: Conf,
    pub conf_text: String,
    pub conf_err: Option<String>,
    pub shares: Vec<Share>,
    pub pstate: Vec<PathState>,
    pub fstab_path: PathBuf,
    pub live_fstab: bool,
    pub fstab: Fstab,
    pub fstab_text: String,
    pub units: Vec<Unit>,
    pub view: View,
    pub mode: Mode,
    pub sel: [usize; 6],
    pub users: Option<Vec<SmbUser>>,
    pub users_note: String,
    pub status: Option<Status>,
    pub status_note: String,
    pub status_at: Option<Instant>,
    pub status_busy: bool,
    pub findings: Vec<Finding>,
    pub doctor_due: bool,
    pub fw: Option<Firewall>,
    pub fw_rules: Option<String>,
    pub hosts: Vec<Host>,
    pub scanning: HashSet<&'static str>,
    pub scanned: bool,
    pub listing: HashSet<String>,
    pub rshares: HashMap<String, Result<Vec<RShare>, String>>,
    pub creds: HashMap<String, (String, PathBuf)>,
    pub hfocus: bool,
    pub hsel: usize,
    pub vers: HashMap<String, Option<String>>,
    pub mrows: Vec<MRow>,
    pub health: HashMap<String, Health>,
    pub tx: Sender<Ev>,
    pub rx: Receiver<Ev>,
    pub external: Option<External>,
    pub conn: Option<service::Connection>,
    pub svc_tx: Sender<(SvcOp, Outcome)>,
    pub svc_rx: Receiver<(SvcOp, Outcome)>,
    pub svc_busy: usize,
    pub list_h: usize,
    /// Background checks (version probes, mount checks) still to report.
    pub pending: usize,
}

pub fn has_smbd() -> bool {
    sys::which("smbd").is_some()
}

impl App {
    pub fn new(mono: bool, conf_path: PathBuf, live: bool, fstab_path: PathBuf, live_fstab: bool) -> App {
        let (tx, rx) = channel();
        let (svc_tx, svc_rx) = channel();
        let distro = Distro::detect();
        let units = sys::units(&distro);
        let mut a = App {
            mono,
            quit: false,
            toast: None,
            el: Elevate::detect(),
            me: sys::me(),
            acc: Accounts::load(),
            conf_path,
            live,
            conf_exists: false,
            conf: Conf::default(),
            conf_text: String::new(),
            conf_err: None,
            shares: vec![],
            pstate: vec![],
            fstab_path,
            live_fstab,
            fstab: Fstab::default(),
            fstab_text: String::new(),
            units,
            distro,
            view: View::Shares,
            mode: Mode::Normal,
            sel: [0; 6],
            users: None,
            users_note: String::new(),
            status: None,
            status_note: String::new(),
            status_at: None,
            status_busy: false,
            findings: vec![],
            doctor_due: false,
            fw: None,
            fw_rules: None,
            hosts: vec![],
            scanning: HashSet::new(),
            scanned: false,
            listing: HashSet::new(),
            rshares: HashMap::new(),
            creds: HashMap::new(),
            hfocus: false,
            hsel: 0,
            vers: HashMap::new(),
            mrows: vec![],
            health: HashMap::new(),
            tx,
            rx,
            external: None,
            conn: service::connect().ok(),
            svc_tx,
            svc_rx,
            svc_busy: 0,
            list_h: 10,
            pending: 0,
        };
        a.load_conf();
        a.load_fstab();
        a
    }

    // ---- loading ----

    pub fn load_conf(&mut self) {
        match fs::read_to_string(&self.conf_path) {
            Ok(t) => {
                self.conf_exists = true;
                self.conf = Conf::parse(&t);
                self.conf_text = t;
                self.conf_err = None;
            }
            Err(e) => {
                self.conf_exists = self.conf_path.exists();
                self.conf = Conf::default();
                self.conf_text.clear();
                self.conf_err = Some(if e.kind() == std::io::ErrorKind::NotFound { format!("{} doesn't exist (D: doctor writes a default)", self.conf_path.display()) } else { format!("can't read {}: {e}", self.conf_path.display()) });
            }
        }
        self.shares = self.conf.shares();
        let g = self.conf.global();
        let guest = g.and_then(|g| self.conf.get(g, "guestaccount")).unwrap_or("nobody").to_string();
        self.pstate = self
            .shares
            .iter()
            .map(|s| match &s.path {
                _ if s.printable || !s.available => PathState::Ok,
                None => PathState::Missing,
                Some(p) if p.contains('%') => PathState::Ok,
                Some(p) => server::check_path(p, &server::who_for(s, &self.acc, &guest, &self.me), s.writable),
            })
            .collect();
        self.clamp();
    }

    pub fn load_fstab(&mut self) {
        self.fstab_text = fs::read_to_string(&self.fstab_path).unwrap_or_default();
        self.fstab = Fstab::parse(&self.fstab_text);
        let live = client::mounts();
        let mut rows: Vec<MRow> = vec![];
        for e in self.fstab.entries() {
            let m = live.iter().find(|m| m.mp == e.mp && fstab::is_smb(&m.fstype)).cloned();
            let auto = live.iter().any(|m| m.mp == e.mp && m.fstype == "autofs");
            rows.push(MRow { src: e.src.clone(), mp: e.mp.clone(), mounted: m, auto, entry: Some(e) });
        }
        for m in live.iter().filter(|m| fstab::is_smb(&m.fstype)) {
            if !rows.iter().any(|r| r.mp == m.mp) {
                rows.push(MRow { src: m.src.clone(), mp: m.mp.clone(), mounted: Some(m.clone()), auto: false, entry: None });
            }
        }
        self.mrows = rows;
        self.health.retain(|mp, _| live.iter().any(|m| &m.mp == mp));
        self.clamp();
    }

    pub fn check_mounts(&mut self) {
        for r in &self.mrows {
            if r.mounted.is_some() {
                let (h, _) = fstab::split_unc(&r.src);
                client::health(self.tx.clone(), r.mp.clone(), h);
                self.pending += 1;
            }
        }
    }

    pub fn refresh_units(&mut self) {
        sys::refresh_units(&mut self.units);
    }

    /// Samba's users need root to read; quietly when sudo wouldn't ask, else on request.
    pub fn load_users(&mut self, ask: bool) {
        if !has_smbd() {
            self.users_note = "Samba isn't installed".into();
            return;
        }
        let job = Job::new("read Samba's users", Work::Read(Read::SambaUsers), After::UsersLoaded);
        if self.el.ready() {
            let d = job::run_quiet(&job, self.el);
            self.finish(&job, d);
        } else if ask {
            self.external = Some(External::Job(job));
        } else {
            self.users_note = format!("Reading Samba's users needs root:  {}   ⏎ load", sys::shell(&self.el.wrap(&Read::SambaUsers.argv())));
        }
    }

    pub fn load_status(&mut self, ask: bool) {
        if !has_smbd() {
            self.status_note = "Samba isn't installed".into();
            return;
        }
        if self.el.ready_cached() || self.el.ready() {
            if self.status_busy {
                return;
            }
            self.status_busy = true;
            let tx = self.tx.clone();
            let el = self.el;
            std::thread::spawn(move || {
                let mut d = job::run_quiet(&Job::new("smbstatus", Work::Read(Read::Connections), After::Nothing), el);
                if !d.ok {
                    // Samba before 4.16 has no --json.
                    d = job::run_quiet(&Job::new("smbstatus", Work::Read(Read::ConnectionsText), After::Nothing), el);
                }
                let _ = tx.send(Ev::Status(d.ok.then_some(d.out)));
            });
        } else if ask {
            self.external = Some(External::Job(Job::new("read connections", Work::Read(Read::Connections), After::Status)));
        } else {
            self.status_note = format!("Connections need root to read:  {}   ⏎ load", sys::shell(&self.el.wrap(&Read::Connections.argv())));
        }
    }

    pub fn set_status(&mut self, out: &str) {
        self.status = Some(server::parse_status_json(out).unwrap_or_else(|| server::parse_status_text(out)));
        self.status_at = Some(Instant::now());
        self.status_note.clear();
    }

    pub fn run_doctor(&mut self) {
        self.doctor_due = false;
        self.refresh_units();
        if self.fw.is_none() {
            self.fw = Some(doctor::firewall());
        }
        if self.users.is_none() && self.live && has_smbd() && self.el.ready() {
            self.load_users(false);
        }
        let fw = self.fw.clone().unwrap_or_default();
        let f = doctor::Facts {
            distro: &self.distro,
            conf_path: &self.conf_path,
            conf_exists: self.conf_exists,
            conf: &self.conf,
            live: self.live,
            units: &self.units,
            users: self.users.as_deref(),
            acc: &self.acc,
            me: &self.me,
            fw: &fw,
            fw_rules: self.fw_rules.as_deref(),
            health: &self.health,
        };
        self.findings = doctor::run(&f);
        self.clamp();
    }

    pub fn scan(&mut self) {
        self.scanned = true;
        for (name, f) in [("wsd", client::wsd as fn(Sender<Ev>)), ("netbios", client::netbios), ("mdns", client::mdns)] {
            self.scanning.insert(name);
            let tx = self.tx.clone();
            std::thread::spawn(move || f(tx));
        }
        // Servers this machine already uses.
        let known: Vec<String> = self.mrows.iter().map(|r| fstab::split_unc(&r.src).0).collect();
        for h in known {
            self.found(Found { name: h.clone(), addr: h, via: "saved" });
        }
    }

    fn found(&mut self, f: Found) {
        client::merge(&mut self.hosts, f);
    }

    pub fn event(&mut self, ev: Ev) {
        match ev {
            Ev::Found(f) => self.found(f),
            Ev::ScanDone(n) => {
                self.scanning.remove(n);
            }
            Ev::Shares { host, res } => {
                self.listing.remove(&host);
                self.rshares.insert(host, res);
            }
            Ev::Vers { host, vers } => {
                self.pending = self.pending.saturating_sub(1);
                if let Mode::Form(f) = &mut self.mode {
                    if let FormKind::Mount { host: h, .. } = &f.kind {
                        if *h == host && f.fields[4].val.is_empty() {
                            f.fields[4].val = vers.clone().unwrap_or_default();
                            f.fields[4].hint = match &vers {
                                Some(v) => format!("the server speaks SMB {v}"),
                                None => "couldn't ask the server; empty lets the kernel pick".into(),
                            };
                        }
                    }
                }
                self.vers.insert(host, vers);
            }
            Ev::Health { mp, h } => {
                self.pending = self.pending.saturating_sub(1);
                self.health.insert(mp, h);
                // An automount that just mounted shows up now.
                self.load_fstab();
            }
            Ev::Status(out) => {
                self.status_busy = false;
                match out {
                    Some(o) => self.set_status(&o),
                    None => self.status_note = "smbstatus failed (is Samba running?)".into(),
                }
            }
        }
    }

    // ---- small things ----

    pub fn toast(&mut self, m: impl Into<String>, err: bool) {
        self.toast = Some((m.into(), err, Instant::now()));
    }

    pub fn deadline(&self) -> Option<Instant> {
        let t = self.toast.as_ref().map(|t| t.2 + Duration::from_secs(if t.1 { 8 } else { 4 }));
        let s = (self.view == View::Status && matches!(self.mode, Mode::Normal) && self.el.ready_cached()).then(|| self.status_at.map(|a| a + Duration::from_secs(3)).unwrap_or_else(Instant::now));
        let busy = (!self.scanning.is_empty() || !self.listing.is_empty() || self.status_busy || self.pending > 0 || self.svc_busy > 0).then(|| Instant::now() + Duration::from_millis(100));
        [t, s, busy].into_iter().flatten().min()
    }

    pub fn tick(&mut self) {
        if self.toast.as_ref().is_some_and(|t| Instant::now() >= t.2 + Duration::from_secs(if t.1 { 8 } else { 4 })) {
            self.toast = None;
        }
        if self.view == View::Status && matches!(self.mode, Mode::Normal) && self.el.ready_cached() && self.status_at.is_none_or(|a| a.elapsed() >= Duration::from_secs(3)) && !self.status_busy {
            self.status_at = Some(Instant::now());
            self.load_status(false);
            self.refresh_units();
        }
        if self.doctor_due {
            self.run_doctor();
        }
    }

    pub fn n_rows(&self) -> usize {
        match self.view {
            View::Shares => self.shares.len(),
            View::Users => self.users.as_ref().map(|u| u.len()).unwrap_or(0),
            View::Status => self.units.iter().filter(|u| u.exists).count() + self.status.as_ref().map(|s| s.sessions.len()).unwrap_or(0),
            View::Doctor => self.findings.len(),
            View::Network => self.hosts.len(),
            View::Mounts => self.mrows.len(),
        }
    }

    pub fn cur(&self) -> usize {
        self.sel[self.view.idx()]
    }

    fn clamp(&mut self) {
        let n = self.n_rows();
        let i = self.view.idx();
        self.sel[i] = self.sel[i].min(n.saturating_sub(1));
    }

    pub fn host(&self) -> Option<&Host> {
        self.hosts.get(self.sel[View::Network.idx()])
    }

    pub fn host_shares(&self) -> Vec<&RShare> {
        match self.host().and_then(|h| self.rshares.get(&h.addr)) {
            Some(Ok(v)) => v.iter().filter(|s| s.kind == "Disk").collect(),
            _ => vec![],
        }
    }

    pub fn go(&mut self, v: View) {
        self.view = v;
        self.clamp();
        match v {
            View::Users if self.users.is_none() => self.load_users(false),
            View::Status => {
                self.refresh_units();
                if self.status.is_none() {
                    self.load_status(false);
                }
            }
            View::Doctor => self.doctor_due = true,
            View::Network if !self.scanned => self.scan(),
            View::Mounts => {
                self.load_fstab();
                self.check_mounts();
            }
            _ => {}
        }
        self.clamp();
    }

    fn reload(&mut self) {
        self.acc = Accounts::load();
        self.load_conf();
        self.load_fstab();
        self.refresh_units();
        match self.view {
            View::Users => self.load_users(false),
            View::Status => self.load_status(false),
            View::Doctor => {
                self.fw = None;
                self.doctor_due = true;
            }
            View::Network => {
                self.hosts.clear();
                self.rshares.clear();
                self.scan();
            }
            View::Mounts => self.check_mounts(),
            _ => {}
        }
        self.toast("reloaded", false);
    }

    // ---- running things ----

    /// Asks before something runs: the diff of the file it changes, then every command,
    /// exactly as it will run (root ones as one `sudo sh -c`).
    pub fn confirm(&mut self, title: impl Into<String>, mut lines: Vec<String>, act: Act) {
        let act = match act {
            Act::Job(j) => match j.prepare(&self.distro) {
                Ok(j) => {
                    if let Work::Plan(p) = &j.work {
                        lines.extend(p.note.iter().cloned());
                        if !p.diff.is_empty() {
                            lines.push(String::new());
                            lines.extend(p.diff.iter().map(|d| format!("\t{d}")));
                        }
                    }
                    lines.push(String::new());
                    lines.extend(j.shown(self.el));
                    Act::Job(j)
                }
                Err(e) => return self.toast(format!("can't stage the change: {e}"), true),
            },
            Act::Svc(op) => {
                lines.push(String::new());
                lines.push(format!("$ {}   (through polkit)", sys::shell(&op.action.systemctl(&op.unit))));
                Act::Svc(op)
            }
            a => a,
        };
        self.mode = Mode::Confirm { title: title.into(), lines, act };
    }

    /// Runs a confirmed job: inside the TUI when sudo won't ask for anything, else on the
    /// real terminal (one sudo prompt for the whole change).
    pub fn start(&mut self, job: Job) {
        if job.tty() || (job.needs_root() && !self.el.ready()) {
            self.external = Some(External::Job(job));
        } else {
            let d = job::run_quiet(&job, self.el);
            self.finish(&job, d);
        }
    }

    /// A service action over D-Bus; polkit asks for the password (on a thread: its dialog may wait).
    pub fn service(&mut self, op: SvcOp) {
        let Some(conn) = self.conn.clone() else {
            // No system bus: the sudo way.
            return self.mode_sudo(op, "can't reach systemd over D-Bus".into());
        };
        self.toast(format!("{} {}…", op.action.verb(), op.unit), false);
        self.svc_busy += 1;
        let tx = self.svc_tx.clone();
        std::thread::spawn(move || {
            let out = service::run(&conn, &op);
            let _ = tx.send((op, out));
        });
    }

    fn mode_sudo(&mut self, op: SvcOp, why: String) {
        if sys::is_root() {
            return self.toast(format!("{} {}: {why}", op.action.verb(), op.unit), true);
        }
        self.mode = Mode::SudoAsk { op, why };
    }

    pub fn service_done(&mut self, op: SvcOp, out: Outcome) {
        self.svc_busy = self.svc_busy.saturating_sub(1);
        match out {
            Outcome::Ok => {
                self.toast(format!("{} {}: done", op.action.verb(), op.unit), false);
                self.after(&After::Services, "");
            }
            Outcome::Err(e) => self.toast(format!("{} {}: {e}", op.action.verb(), op.unit), true),
            Outcome::NeedAuth => self.external = Some(External::Auth(op)),
            Outcome::Denied(e) => self.mode_sudo(op, e),
        }
    }

    pub fn act(&mut self, a: Act) {
        match a {
            Act::Job(j) => self.start(j),
            Act::Svc(op) => self.service(op),
            Act::Direct(path, text, label, after, drop) => match write_with_backup(&path, &text) {
                Ok(bak) => {
                    for p in &drop {
                        let _ = fs::remove_file(p);
                    }
                    self.toast(format!("{label}   (backup: {})", sys::short(&bak.display().to_string())), false);
                    self.after(&after, "");
                }
                Err(e) => self.toast(format!("not saved: {e}"), true),
            },
        }
    }

    /// Called once a job ran (in the TUI or on the terminal).
    pub fn finish(&mut self, job: &Job, d: Done) {
        for p in &job.cleanup {
            let _ = fs::remove_file(p);
        }
        if d.ok {
            for p in &job.drop_after {
                let _ = fs::remove_file(p);
            }
        }
        if !d.ok {
            match job.after {
                After::UsersLoaded => self.users_note = format!("couldn't read Samba's users: {}", d.err),
                After::Status => self.status_note = format!("couldn't read connections: {}", d.err),
                _ => {}
            }
            self.toast(if d.err.is_empty() { format!("{}: failed", job.label) } else { d.err.clone() }, true);
            // Show what is true now.
            self.after_quiet(&job.after);
            return;
        }
        if !matches!(job.after, After::UsersLoaded | After::Status | After::FwRules) {
            self.toast(format!("{}: done", job.label), false);
        }
        self.after(&job.after, &d.out);
    }

    fn after_quiet(&mut self, a: &After) {
        match a {
            After::Conf => self.load_conf(),
            After::Fstab | After::Mounts => self.load_fstab(),
            After::Services => self.refresh_units(),
            _ => {}
        }
    }

    fn after(&mut self, a: &After, out: &str) {
        match a {
            After::Nothing => {}
            After::Conf => {
                self.load_conf();
                if self.view == View::Doctor {
                    self.doctor_due = true;
                }
            }
            After::Users => {
                self.load_users(false);
                if self.view == View::Doctor {
                    self.doctor_due = true;
                }
            }
            After::UsersLoaded => {
                let mut u = server::parse_pdbedit(out);
                u.sort_by(|a, b| a.name.cmp(&b.name));
                self.users = Some(u);
                self.users_note.clear();
                self.el.mark_ready();
                if self.view == View::Doctor {
                    self.doctor_due = true;
                }
            }
            After::Status => {
                self.set_status(out);
                self.el.mark_ready();
            }
            After::Fstab | After::Mounts => {
                self.load_fstab();
                self.check_mounts();
                if self.view == View::Doctor {
                    self.doctor_due = true;
                }
            }
            After::FwRules => {
                self.fw_rules = Some(out.to_string());
                self.doctor_due = true;
            }
            After::Services => {
                self.refresh_units();
                if self.view == View::Doctor {
                    self.doctor_due = true;
                }
            }
            After::Doctor => {
                self.fw = None;
                self.load_conf();
                self.doctor_due = true;
            }
        }
        self.clamp();
    }

    // ---- smb.conf writes ----

    /// Checks a new smb.conf with testparm and returns how to write it: directly for a
    /// file you own, else a plan for root (backup, install, testparm, restore, reload).
    pub fn prepare_conf(&mut self, new: &Conf, label: &str) -> Result<Act, String> {
        let text = new.text();
        if text == self.conf_text && self.conf_exists {
            return Err("nothing changed".into());
        }
        let on_disk = fs::read_to_string(&self.conf_path).unwrap_or_default();
        if on_disk != self.conf_text {
            self.load_conf();
            return Err("smb.conf changed on disk meanwhile: reloaded it, try again".into());
        }
        plan::check_conf(&self.conf_path, self.conf_exists, &text)?;
        let path = self.conf_path.clone();
        if sys::writable(&path) {
            return Ok(Act::Direct(path, text, label.to_string(), After::Conf, vec![]));
        }
        let reload = if self.live { self.units.first().filter(|u| u.running()).map(|u| u.name.clone()) } else { None };
        let mut plan = Plan::new(label, vec![Op::InstallFile { kind: FileKind::SmbConf { reload }, path, contents: text.clone() }]);
        plan.diff = plan::diff(&self.conf_text, &text);
        Ok(Act::Job(Job::plan(plan, After::Conf)))
    }

    pub fn save_conf(&mut self, new: Conf, label: &str, question: Option<Vec<String>>) {
        match self.prepare_conf(&new, label) {
            Err(e) => self.toast(e, true),
            Ok(Act::Direct(p, t, l, a, d)) if question.is_none() => self.act(Act::Direct(p, t, l, a, d)),
            Ok(act) => {
                let mut lines = question.unwrap_or_default();
                if let Act::Job(_) = act {
                    lines.push(format!("Writes {} (the old one is kept as a timestamped backup) and reloads Samba:", self.conf_path.display()));
                }
                self.confirm(label.to_string(), lines, act);
            }
        }
    }

    // ---- fstab writes ----

    /// The same for fstab: checked with findmnt --verify, then written (directly for a test
    /// file you own, else by root with a backup, validation, rollback and daemon-reload).
    fn prepare_fstab(&mut self, new: &Fstab, label: &str, mut pre: Vec<Op>, umount: Option<String>, restart: Vec<String>, stop: Vec<String>) -> Result<Act, String> {
        let text = new.text();
        if fs::read_to_string(&self.fstab_path).unwrap_or_default() != self.fstab_text {
            self.load_fstab();
            return Err("fstab changed on disk meanwhile: reloaded it, try again".into());
        }
        plan::check_fstab(&self.fstab_path, &text)?;
        if !self.live_fstab && sys::writable(&self.fstab_path) {
            return Ok(Act::Direct(self.fstab_path.clone(), text, label.to_string(), After::Fstab, vec![]));
        }
        pre.push(Op::InstallFile { kind: FileKind::Fstab { daemon_reload: self.live_fstab, umount, restart, stop }, path: self.fstab_path.clone(), contents: text.clone() });
        let mut plan = Plan::new(label, pre);
        plan.diff = plan::diff(&self.fstab_text, &text);
        Ok(Act::Job(Job::plan(plan, After::Fstab)))
    }

    // ---- keys ----

    pub fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.key_normal(k.code),
            Mode::Help => {}
            Mode::Confirm { title, lines, act } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.act(act),
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => {
                    if let Act::Job(j) = act {
                        for p in &j.cleanup {
                            let _ = fs::remove_file(p);
                        }
                    }
                }
                _ => self.mode = Mode::Confirm { title, lines, act },
            },
            Mode::Text { title, lines, mut off } => match k.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    off = (off + 1).min(lines.len().saturating_sub(1));
                    self.mode = Mode::Text { title, lines, off };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    off = off.saturating_sub(1);
                    self.mode = Mode::Text { title, lines, off };
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    off = (off + 20).min(lines.len().saturating_sub(1));
                    self.mode = Mode::Text { title, lines, off };
                }
                KeyCode::PageUp => {
                    off = off.saturating_sub(20);
                    self.mode = Mode::Text { title, lines, off };
                }
                _ => {}
            },
            Mode::Form(f) => self.key_form(k, ctrl, f),
            Mode::SudoAsk { op, why } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.external = Some(External::Job(Job::new(format!("{} {}", op.action.verb(), op.unit), Work::SudoSvc(op), After::Services))),
                KeyCode::Char('S') => self.external = Some(External::Reexec),
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => {}
                _ => self.mode = Mode::SudoAsk { op, why },
            },
            Mode::Check { user, mut items, mut sel } => match k.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    sel = (sel + 1).min(items.len().saturating_sub(1));
                    self.mode = Mode::Check { user, items, sel };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    sel = sel.saturating_sub(1);
                    self.mode = Mode::Check { user, items, sel };
                }
                KeyCode::Char(' ') | KeyCode::Char('x') => {
                    if let Some(it) = items.get_mut(sel) {
                        if it.locked.is_none() {
                            it.on = !it.on;
                        }
                    }
                    self.mode = Mode::Check { user, items, sel };
                }
                KeyCode::Enter => self.save_access(&user, &items),
                _ => self.mode = Mode::Check { user, items, sel },
            },
        }
    }

    fn mv(&mut self, code: KeyCode) -> bool {
        let n = self.n_rows();
        let i = self.view.idx();
        let page = self.list_h.max(1);
        let s = &mut self.sel[i];
        match code {
            KeyCode::Down | KeyCode::Char('j') => *s = (*s + 1).min(n.saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => *s = s.saturating_sub(1),
            KeyCode::PageDown => *s = (*s + page).min(n.saturating_sub(1)),
            KeyCode::PageUp => *s = s.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => *s = 0,
            KeyCode::End | KeyCode::Char('G') => *s = n.saturating_sub(1),
            _ => return false,
        }
        true
    }

    fn key_normal(&mut self, code: KeyCode) {
        let global = matches!(code, KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('1'..='6') | KeyCode::Char('D'));
        if self.view == View::Network && self.hfocus && !global {
            return self.key_host_shares(code);
        }
        match code {
            KeyCode::Char('q') => {
                self.quit = true;
                return;
            }
            KeyCode::Char('?') => {
                self.mode = Mode::Help;
                return;
            }
            KeyCode::Tab => return self.go(VIEWS[(self.view.idx() + 1) % VIEWS.len()]),
            KeyCode::BackTab => return self.go(VIEWS[(self.view.idx() + VIEWS.len() - 1) % VIEWS.len()]),
            KeyCode::Char(c @ '1'..='6') => return self.go(VIEWS[c as usize - '1' as usize]),
            KeyCode::Char('D') => return self.go(View::Doctor),
            KeyCode::Char('r') | KeyCode::F(5) => return self.reload(),
            _ => {}
        }
        if self.mv(code) {
            if self.view == View::Network {
                self.hsel = 0;
            }
            return;
        }
        match self.view {
            View::Shares => self.key_shares(code),
            View::Users => self.key_users(code),
            View::Status => self.key_status(code),
            View::Doctor => {
                if code == KeyCode::Enter {
                    self.apply_fix(self.cur());
                }
            }
            View::Network => self.key_network(code),
            View::Mounts => self.key_mounts(code),
        }
    }

    // ---- shares ----

    fn share(&self) -> Option<&Share> {
        self.shares.get(self.sel[0])
    }

    pub fn share_form(&mut self, s: Option<Share>) {
        let me = self.me.clone();
        let (title, sp) = match &s {
            Some(s) => (format!("edit [{}]", s.name), Spec { name: s.name.clone(), path: s.path.clone().unwrap_or_default(), comment: s.comment.clone(), writable: s.writable, guest: s.guest, users: s.users.clone(), browseable: s.browseable }),
            None => ("add a share".to_string(), Spec { path: sys::home().display().to_string() + "/", writable: false, guest: false, users: vec![me.clone()], browseable: true, ..Default::default() }),
        };
        let mut note = vec![];
        if let Some(s) = &s {
            let n = self.conf.others(s.sec).len();
            if n > 0 {
                note.push(format!("{n} other option{} of this share stay as they are.", if n == 1 { "" } else { "s" }));
            }
        }
        let f = Form {
            title,
            fields: vec![
                Field::path("Folder", sys::short(&sp.path), "Tab completes"),
                Field::text("Name", sp.name, "what other machines see: \\\\host\\name"),
                Field::text("Comment", sp.comment, "optional description"),
                Field::flag("Writable", sp.writable, "off: read only"),
                Field::flag("Guests", sp.guest, "anyone on the network, no password (Users is then ignored)"),
                Field::text("Users", conf::join_list(&sp.users), "who may log in (empty: every Samba user); @group for a group"),
                Field::flag("Visible", sp.browseable, "listed when browsing; off: only by name"),
            ],
            sel: if s.is_some() { 1 } else { 0 },
            kind: FormKind::Share { old: s.map(|s| s.name) },
            err: None,
            note,
        };
        self.mode = Mode::Form(f);
    }

    fn key_shares(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('a') => self.share_form(None),
            KeyCode::Enter | KeyCode::Char('e') => {
                if let Some(s) = self.share().cloned() {
                    self.share_form(Some(s));
                }
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                let Some(s) = self.share().cloned() else { return };
                let mut new = self.conf.clone();
                if let Err(e) = new.remove(&s.name) {
                    return self.toast(e, true);
                }
                let q = vec![format!("Stop sharing [{}]?", s.name), format!("The folder {} itself stays untouched.", s.path.as_deref().map(sys::short).unwrap_or_default())];
                // Always ask, even for a file qshare may write directly.
                match self.prepare_conf(&new, &format!("removed [{}]", s.name)) {
                    Err(e) => self.toast(e, true),
                    Ok(act) => {
                        let mut lines = q;
                        if let Act::Job(_) = act {
                            lines.push(format!("Writes {} (old one kept as a backup):", self.conf_path.display()));
                        }
                        self.confirm("Remove share", lines, act);
                    }
                }
            }
            KeyCode::Char('w') | KeyCode::Char('p') | KeyCode::Char('h') => {
                let Some(s) = self.share().cloned() else { return };
                let mut sp = Spec { name: s.name.clone(), path: s.path.clone().unwrap_or_default(), comment: s.comment.clone(), writable: s.writable, guest: s.guest, users: s.users.clone(), browseable: s.browseable };
                let what = match code {
                    KeyCode::Char('w') => {
                        sp.writable = !sp.writable;
                        format!("[{}] {}", s.name, if sp.writable { "writable" } else { "read only" })
                    }
                    KeyCode::Char('p') => {
                        sp.guest = !sp.guest;
                        format!("[{}] guests {}", s.name, if sp.guest { "allowed" } else { "not allowed" })
                    }
                    _ => {
                        sp.browseable = !sp.browseable;
                        format!("[{}] {}", s.name, if sp.browseable { "visible" } else { "hidden" })
                    }
                };
                let mut new = self.conf.clone();
                match new.apply(Some(&s.name), &sp) {
                    Err(e) => self.toast(e, true),
                    Ok(()) => self.save_conf(new, &what, None),
                }
            }
            KeyCode::Char('E') => self.edit_conf(),
            KeyCode::Char('t') => {
                if sys::which("testparm").is_none() {
                    return self.toast("testparm isn't installed (it comes with Samba)", true);
                }
                let p = self.conf_path.display().to_string();
                let o = sys::run(&["testparm", "-s", "--suppress-prompt", &p], 15);
                let lines = o.map(|o| o.stderr.lines().chain(o.stdout.lines()).map(String::from).collect()).unwrap_or_default();
                self.mode = Mode::Text { title: format!("testparm {p}"), lines, off: 0 };
            }
            _ => {}
        }
    }

    pub fn edit_conf(&mut self) {
        let p = self.conf_path.display().to_string();
        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "nano".into());
        let mut steps = vec![];
        if sys::writable(&self.conf_path) || sys::is_root() {
            let mut a: Vec<String> = editor.split_whitespace().map(String::from).collect();
            a.push(p.clone());
            steps.push(a);
        } else {
            let mut wrap = self.el.wrap(&[]);
            if self.conf_exists {
                wrap.extend(sys::sv(&["cp", "-p", &p, &sys::backup_name(&self.conf_path).display().to_string()]));
                steps.push(wrap);
            }
            // sudoedit: your editor on a copy, written back by sudo.
            steps.push(sys::sv(&["sudo", "-e", &p]));
        }
        self.start(Job::new(format!("edit {p}"), Work::Edit(steps), After::Doctor));
    }

    fn submit_share(&mut self, f: &mut Form, old: Option<String>) -> bool {
        let path = sys::expand(f.v(0)).trim_end_matches('/').to_string();
        let path = if path.is_empty() { "/".into() } else { path };
        let name = if f.v(1).is_empty() { Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { f.v(1).to_string() };
        let sp = Spec { name: name.clone(), path: path.clone(), comment: f.v(2).into(), writable: f.on(3), guest: f.on(4), users: conf::split_list(f.v(5)), browseable: f.on(6) };
        if sp.users.is_empty() && !sp.guest && old.is_none() {
            // Fine: every Samba user may log in.
        }
        let is_special = old.as_deref().is_some_and(conf::is_special);
        if !is_special && !Path::new(&path).is_dir() {
            if f.err.as_deref() != Some("missing") {
                f.err = Some("missing".into());
                f.note = vec![format!("{} doesn't exist. ⏎ again to share it anyway (create it or plug in the drive first).", sys::short(&path))];
                return false;
            }
        }
        let mut new = self.conf.clone();
        if let Err(e) = new.apply(old.as_deref(), &sp) {
            f.err = Some(e);
            return false;
        }
        if let Some(g) = new.global() {
            // Guest shares need map to guest, or Windows and macOS clients are refused.
            if sp.guest && !matches!(new.get(g, "maptoguest").map(|s| s.to_lowercase()).as_deref(), Some("bad user" | "bad password")) {
                new.set(g, "maptoguest", Some("bad user"));
            }
        }
        let label = match &old {
            None => format!("added [{name}]"),
            Some(o) if *o != name => format!("[{o}] renamed to [{name}]"),
            Some(_) => format!("[{name}] saved"),
        };
        if new.text() == self.conf_text {
            self.toast("nothing changed", false);
            return true;
        }
        match self.prepare_conf(&new, &label) {
            Err(e) => {
                f.err = Some(e);
                false
            }
            Ok(Act::Direct(p, t, l, a, d)) => {
                self.act(Act::Direct(p, t, l, a, d));
                self.select_share(&name);
                true
            }
            Ok(act) => {
                let mut lines = vec![format!("{} — {}", cap(&label), sys::short(&path))];
                lines.push(format!("Writes {} (the old one is kept as a timestamped backup):", self.conf_path.display()));
                self.confirm("Save share", lines, act);
                self.select_share(&name);
                true
            }
        }
    }

    fn select_share(&mut self, name: &str) {
        let n = self.conf.shares();
        if let Some(i) = n.iter().position(|s| s.name.eq_ignore_ascii_case(name)) {
            self.sel[0] = i;
        }
    }

    // ---- users ----

    fn user(&self) -> Option<&SmbUser> {
        self.users.as_ref().and_then(|u| u.get(self.sel[1]))
    }

    /// Sets a Samba password: smbpasswd asks for it on the terminal (qshare never sees it).
    pub fn set_password(&mut self, user: &str) {
        let exists = self.users.as_ref().is_some_and(|v| v.iter().any(|u| u.name == user));
        let mut ops = vec![];
        let mut q = vec![format!("{} {user}'s Samba password?", if exists { "Change" } else { "Set" }), "smbpasswd asks for it in the terminal.".into()];
        if self.acc.user(user).is_none() {
            ops.push(Op::AddUnixUser { user: user.into() });
            q[0] = format!("Create the Unix user {user} (no home folder, can't log in to this machine) and give it a Samba password?");
        }
        ops.push(Op::SetSambaPassword { user: user.into(), add: !exists });
        let plan = Plan::new(format!("Samba password for {user}"), ops);
        self.confirm("Samba password", q, Act::Job(Job::plan(plan, After::Users)));
    }

    pub fn add_user_form(&mut self, user: &str) {
        self.mode = Mode::Form(Form {
            title: "add a Samba user".into(),
            fields: vec![Field::text("User", user, "a Unix user (one that can't log in is created if missing)")],
            sel: 0,
            kind: FormKind::AddUser,
            err: None,
            note: vec!["Then smbpasswd asks for the password in the terminal.".into()],
        });
    }

    fn key_users(&mut self, code: KeyCode) {
        if self.users.is_none() {
            if code == KeyCode::Enter {
                self.load_users(true);
            }
            if code == KeyCode::Char('a') {
                self.add_user_form("");
            }
            return;
        }
        let u = self.user().cloned();
        match code {
            KeyCode::Char('a') => {
                let me = self.me.clone();
                let has_me = self.users.as_ref().is_some_and(|v| v.iter().any(|x| x.name == me));
                self.add_user_form(if has_me { "" } else { &me });
            }
            KeyCode::Char('p') => {
                if let Some(u) = u {
                    self.set_password(&u.name);
                }
            }
            KeyCode::Char('e') | KeyCode::Char('d') => {
                let Some(u) = u else { return };
                let (act, word) = if code == KeyCode::Char('e') { (UserAct::Enable, "enable") } else { (UserAct::Disable, "disable") };
                let plan = Plan::new(format!("{word} {}", u.name), vec![Op::SambaUser { user: u.name.clone(), act }]);
                self.confirm(format!("{} user", cap(word)), vec![format!("{} {}'s Samba account?", cap(word), u.name)], Act::Job(Job::plan(plan, After::Users)));
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                let Some(u) = u else { return };
                let plan = Plan::new(format!("remove {}", u.name), vec![Op::SambaUser { user: u.name.clone(), act: UserAct::Remove }]);
                self.confirm("Remove user", vec![format!("Remove {} from Samba?", u.name), "Their Unix account and files stay; they just can't log in to shares.".into()], Act::Job(Job::plan(plan, After::Users)));
            }
            KeyCode::Enter => {
                if let Some(u) = u {
                    self.access(&u.name);
                }
            }
            _ => {}
        }
    }

    fn submit_add_user(&mut self, f: &mut Form) -> bool {
        let user = f.v(0).to_string();
        if user.is_empty() || user.contains([' ', ':', '/']) {
            f.err = Some("a user name, without spaces".into());
            return false;
        }
        self.set_password(&user);
        true
    }

    fn access(&mut self, user: &str) {
        let items: Vec<CItem> = self
            .shares
            .iter()
            .filter(|s| !s.printable && !s.name.eq_ignore_ascii_case("print$"))
            .map(|s| {
                let direct = s.users.iter().any(|u| u == user);
                let via = s.users.iter().find_map(|u| u.strip_prefix('@').or_else(|| u.strip_prefix('+')).filter(|g| self.acc.in_group(user, g)).map(|g| format!("via @{g}")));
                let homes = s.name.eq_ignore_ascii_case("homes");
                let (on, locked) = if homes {
                    (true, Some("everyone gets their own home".to_string()))
                } else if let Some(v) = via.filter(|_| !direct) {
                    (true, Some(v))
                } else {
                    (s.users.is_empty() || direct, None)
                };
                CItem { share: s.name.clone(), on, was: on, locked }
            })
            .collect();
        if items.is_empty() {
            return self.toast("no shares yet (a in the shares view)", true);
        }
        self.mode = Mode::Check { user: user.into(), items, sel: 0 };
    }

    fn save_access(&mut self, user: &str, items: &[CItem]) {
        let mut new = self.conf.clone();
        let all: Vec<String> = self.users.as_ref().map(|v| v.iter().map(|u| u.name.clone()).collect()).unwrap_or_default();
        let mut changed = vec![];
        for it in items.iter().filter(|i| i.on != i.was && i.locked.is_none()) {
            let Some(i) = new.find(&it.share) else { continue };
            let mut list = new.get(i, "validusers").map(conf::split_list).unwrap_or_default();
            if it.on {
                list.push(user.to_string());
            } else if list.is_empty() {
                // Open to every user: list everyone else instead.
                list = all.iter().filter(|u| *u != user).cloned().collect();
                if list.is_empty() {
                    self.toast(format!("{user} is the only Samba user; remove the share or add another user first"), true);
                    return;
                }
            } else {
                list.retain(|u| u != user);
                if list.is_empty() {
                    self.toast(format!("[{}] would have no users left: edit it (e) or remove it (x) instead", it.share), true);
                    return;
                }
            }
            new.set(i, "validusers", Some(&conf::join_list(&list)));
            changed.push(format!("{}{}", if it.on { "+" } else { "−" }, it.share));
        }
        if changed.is_empty() {
            return;
        }
        self.save_conf(new, &format!("{user}: {}", changed.join(" ")), None);
    }

    // ---- status ----

    pub fn svc_rows(&self) -> Vec<&Unit> {
        self.units.iter().filter(|u| u.exists).collect()
    }

    fn key_status(&mut self, code: KeyCode) {
        let i = self.cur();
        let svcs: Vec<Unit> = self.svc_rows().into_iter().cloned().collect();
        if code == KeyCode::Enter && self.status.is_none() {
            return self.load_status(true);
        }
        if let Some(u) = svcs.get(i) {
            let action = match code {
                KeyCode::Char('s') => Action::Start,
                KeyCode::Char('S') => Action::Stop,
                KeyCode::Char('R') => Action::Restart,
                KeyCode::Char('e') => Action::Enable,
                KeyCode::Char('d') => Action::Disable,
                _ => return,
            };
            let op = SvcOp { unit: u.name.clone(), action };
            match action {
                Action::Stop => self.confirm("Stop service", vec![format!("Stop {}? Connected clients lose their open files.", u.name)], Act::Svc(op)),
                Action::Disable => self.confirm("Disable service", vec![format!("Stop {} and keep it from starting at boot?", u.name)], Act::Svc(op)),
                // Start, restart, enable: nothing is lost; polkit still asks if it must.
                _ => self.service(op),
            }
            return;
        }
        let si = i - svcs.len();
        let Some(s) = self.status.as_ref().and_then(|st| st.sessions.get(si)).cloned() else { return };
        if code == KeyCode::Char('k') || code == KeyCode::Delete {
            let Ok(pid) = s.pid.parse::<u32>() else { return };
            let plan = Plan::new(format!("disconnect {}", if s.machine.is_empty() { &s.ip } else { &s.machine }), vec![Op::Kill { pid }]);
            self.confirm(
                "Disconnect",
                vec![format!("Disconnect {} ({}) as {}?", if s.machine.is_empty() { "this client" } else { &s.machine }, s.ip, s.user), "Its smbd process ends; unsaved writes may be lost. Most clients reconnect on their own.".into()],
                Act::Job(Job::plan(plan, After::Status)),
            );
        }
    }

    // ---- doctor ----

    pub fn apply_fix(&mut self, i: usize) {
        let Some(f) = self.findings.get(i).cloned() else { return };
        let Some((label, fix)) = f.fix else { return self.toast("no automatic fix for this one", true) };
        match fix {
            Fix::Plan(p) => {
                self.fw_rules = None;
                self.confirm("Fix", vec![format!("{}?", cap(&label))], Act::Job(Job::plan(p, After::Doctor)));
            }
            Fix::Service(op) => self.confirm("Fix", vec![format!("{}?", cap(&label))], Act::Svc(op)),
            Fix::Conf(cf, l) => {
                let new = match cf {
                    ConfFix::Default => Conf::parse(conf::DEFAULT_CONF),
                    ConfFix::Global(k, v) => {
                        let mut c = self.conf.clone();
                        if c.global().is_none() {
                            c.lines.insert(0, "[global]".into());
                            c = Conf::parse(&c.text());
                        }
                        let g = c.global().unwrap();
                        c.set(g, k, v.as_deref());
                        c
                    }
                };
                self.save_conf(new, &l, Some(vec![format!("{}?", cap(&label))]));
            }
            Fix::Password(u) | Fix::AddUser(u) => self.set_password(&u),
            Fix::LoadUsers => self.load_users(true),
            Fix::CheckFirewall(cmd) => self.start(Job::new("read the firewall rules", Work::Read(Read::Firewall(cmd)), After::FwRules)),
            Fix::EditConf => self.edit_conf(),
        }
    }

    // ---- network ----

    fn list_host(&mut self, addr: &str) {
        if self.listing.contains(addr) {
            return;
        }
        self.listing.insert(addr.to_string());
        self.rshares.remove(addr);
        let tx = self.tx.clone();
        let host = addr.to_string();
        let cred = self.creds.get(addr).map(|c| c.1.clone());
        std::thread::spawn(move || {
            let res = client::list_shares(&host, cred.as_deref());
            let _ = tx.send(Ev::Shares { host, res });
        });
    }

    fn key_network(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('s') => {
                self.hosts.retain(|h| h.via.contains(&"manual"));
                self.scan();
            }
            KeyCode::Char('a') => {
                self.mode = Mode::Form(Form { title: "add a server".into(), fields: vec![Field::text("Host", "", "name or IP address")], sel: 0, kind: FormKind::Host, err: None, note: vec![] });
            }
            KeyCode::Char('c') => {
                if let Some(h) = self.host().cloned() {
                    self.creds_form(&h.addr);
                }
            }
            KeyCode::Char('m') => {
                if let Some(h) = self.host().cloned() {
                    self.mount_form(&h.addr, "", None);
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                let Some(h) = self.host().cloned() else { return };
                if !matches!(self.rshares.get(&h.addr), Some(Ok(_))) {
                    self.list_host(&h.addr);
                }
                self.hfocus = true;
                self.hsel = 0;
            }
            _ => {}
        }
    }

    fn key_host_shares(&mut self, code: KeyCode) {
        let n = self.host_shares().len();
        let Some(h) = self.host().cloned() else {
            self.hfocus = false;
            return;
        };
        match code {
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => self.hfocus = false,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Down | KeyCode::Char('j') => self.hsel = (self.hsel + 1).min(n.saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => self.hsel = self.hsel.saturating_sub(1),
            KeyCode::Char('c') => self.creds_form(&h.addr),
            KeyCode::Char('r') => self.list_host(&h.addr),
            KeyCode::Char('m') if n == 0 => self.mount_form(&h.addr, "", None),
            KeyCode::Enter | KeyCode::Char('m') => {
                if let Some(s) = self.host_shares().get(self.hsel).map(|s| s.name.clone()) {
                    self.mount_form(&h.addr, &s, None);
                } else if matches!(self.rshares.get(&h.addr), Some(Err(_))) {
                    self.creds_form(&h.addr);
                }
            }
            _ => {}
        }
    }

    fn creds_form(&mut self, host: &str) {
        let user = self.creds.get(host).map(|c| c.0.clone()).unwrap_or_else(|| self.me.clone());
        self.mode = Mode::Form(Form {
            title: format!("log in to {host}"),
            fields: vec![Field::text("User", user, "the account on that machine"), Field::secret("Password", ""), Field::text("Domain", "", "optional (WORKGROUP is fine)")],
            sel: 1,
            kind: FormKind::Creds { host: host.into() },
            err: None,
            note: vec!["Kept in memory only, in a temporary file qshare removes when it exits.".into()],
        });
    }

    /// Mount form for //host/share, or for an fstab entry (`line`).
    pub fn mount_form(&mut self, host: &str, share: &str, line: Option<usize>) {
        if sys::which("mount.cifs").is_none() {
            self.toast(format!("cifs-utils isn't installed, mounting won't work: {}", self.distro.install_hint(sys::Pkg::Cifs)), true);
        }
        let entry = line.and_then(|l| self.fstab.entries().into_iter().find(|e| e.line == l));
        let hname = self.hosts.iter().find(|h| h.addr == host).map(|h| if h.name.is_empty() || h.local { h.addr.clone() } else { h.name.clone() }).unwrap_or_else(|| host.to_string());
        let mut user = self.creds.get(host).map(|c| c.0.clone()).unwrap_or_default();
        let mut domain = String::new();
        let mut creds_file = None;
        let mut vers = self.vers.get(host).cloned().flatten().unwrap_or_default();
        let mut ro = false;
        let mut boot = false;
        let mut mp = format!("~/mnt/{}/{}", safe(&hname.to_lowercase()), safe(share));
        if let Some(e) = &entry {
            mp = sys::short(&e.mp);
            boot = true;
            ro = e.has("ro");
            vers = e.opt("vers").unwrap_or("").to_string();
            user = e.opt("username").or(e.opt("user")).unwrap_or("").to_string();
            domain = e.opt("domain").unwrap_or("").to_string();
            if let Some(c) = e.opt("credentials") {
                creds_file = Some(c.to_string());
                if let Ok(t) = fs::read_to_string(c) {
                    for l in t.lines() {
                        if let Some(v) = l.strip_prefix("username=").or(l.strip_prefix("user=")) {
                            user = v.trim().to_string();
                        }
                        if let Some(v) = l.strip_prefix("domain=") {
                            domain = v.trim().to_string();
                        }
                    }
                }
            }
        }
        let (h, s) = match &entry {
            Some(e) => e.host_share(),
            None => (hname.clone(), share.to_string()),
        };
        if vers.is_empty() && !self.vers.contains_key(host) {
            let tx = self.tx.clone();
            let hs = host.to_string();
            std::thread::spawn(move || {
                let v = client::probe_vers(&hs);
                let _ = tx.send(Ev::Vers { host: hs, vers: v });
            });
            self.pending += 1;
        }
        let mut note = vec![];
        if creds_file.is_some() {
            note.push("Leave the password empty to keep the saved one.".into());
        }
        self.mode = Mode::Form(Form {
            title: if entry.is_some() { format!("edit //{h}/{s}") } else if s.is_empty() { format!("mount a share of {h}") } else { format!("mount //{h}/{s}") },
            fields: vec![
                Field::text("Share", s, "the share's name on the server"),
                Field::path("Mount at", mp, "a folder; created if missing"),
                Field::text("User", user, "empty: as guest"),
                Field::secret("Password", "saved for you only (mode 600); empty: mount asks in the terminal"),
                Field::text("SMB version", vers.clone(), if vers.is_empty() { "asking the server…" } else { "" }),
                Field::text("Domain", domain, "optional"),
                Field::flag("Read only", ro, ""),
                Field::flag("At boot", boot, "save to fstab: mounts on first use after boot (nofail, automount)"),
            ],
            sel: if share.is_empty() && entry.is_none() { 0 } else { 2 },
            kind: FormKind::Mount { host: h, line, creds: creds_file },
            err: None,
            note,
        });
    }

    fn submit_mount(&mut self, f: &mut Form, host: String, line: Option<usize>, old_creds: Option<String>) -> bool {
        let share = f.v(0).trim_matches(['/', '\\']).to_string();
        if share.is_empty() {
            f.err = Some("which share?".into());
            f.sel = 0;
            return false;
        }
        let mp = sys::expand(f.v(1)).trim_end_matches('/').to_string();
        if !mp.starts_with('/') || mp == "/" {
            f.err = Some("mount at a full path, like ~/mnt/nas/media".into());
            return false;
        }
        let user = f.v(2).to_string();
        let pass = f.fields[3].val.clone();
        let vers = f.v(4).to_string();
        let domain = f.v(5).to_string();
        let ro = f.on(6);
        let boot = f.on(7);
        let src = format!("//{host}/{share}");
        if line.is_some() && !boot {
            f.err = Some("this edits the boot entry: keep At boot on (x in the mounts view removes it from fstab)".into());
            f.sel = 7;
            return false;
        }
        if let Some(l) = self.fstab.line_for_mp(&mp) {
            if Some(l) != line && boot {
                f.err = Some(format!("fstab already mounts something on {} (line {})", sys::short(&mp), l + 1));
                return false;
            }
        }
        if !boot && self.mrows.iter().any(|r| r.mp == mp && r.mounted.is_some()) {
            f.err = Some(format!("something is already mounted on {}", sys::short(&mp)));
            return false;
        }
        let me = self.acc.user(&self.me).cloned();
        let (uid, gid) = me.map(|u| (u.uid, u.gid)).unwrap_or((nix::unistd::getuid().as_raw(), nix::unistd::getgid().as_raw()));
        // The password lives in a credentials file of yours (mode 600), never on a command line.
        // Without one, mount.cifs asks for it on the terminal.
        let saved = sys::home().join(".config/qshare/credentials").join(format!("{}-{}", safe(&host.to_lowercase()), safe(&user)));
        let mut private: Vec<(PathBuf, String)> = vec![];
        let mut new_creds = false;
        let creds: Option<String> = if pass.is_empty() && old_creds.is_some() && line.is_some() {
            old_creds.clone()
        } else if user.is_empty() {
            None
        } else if !pass.is_empty() {
            private.push((saved.clone(), client::creds_text(&user, &pass, &domain)));
            new_creds = true;
            Some(saved.display().to_string())
        } else if saved.exists() {
            Some(saved.display().to_string())
        } else if boot {
            f.err = Some("mounting at boot needs the password saved: type it".into());
            f.sel = 3;
            return false;
        } else {
            None
        };
        let managed = ["guest", "credentials", "username", "user", "password", "pass", "uid", "gid", "vers", "ro", "rw", "nofail", "_netdev", "x-systemd.automount", "domain"];
        let mut opts: Vec<String> = vec![];
        match (&creds, user.is_empty()) {
            (Some(c), _) => opts.push(format!("credentials={c}")),
            (None, true) => opts.push("guest".into()),
            (None, false) => {
                opts.push(format!("username={user}"));
                if !domain.is_empty() {
                    opts.push(format!("domain={domain}"));
                }
            }
        }
        opts.push(format!("uid={uid}"));
        opts.push(format!("gid={gid}"));
        if !vers.is_empty() {
            opts.push(format!("vers={vers}"));
        }
        if ro {
            opts.push("ro".into());
        }
        if let Some(e) = line.and_then(|l| self.fstab.entries().into_iter().find(|e| e.line == l)) {
            opts.extend(e.opts.iter().filter(|o| !managed.contains(&o.split('=').next().unwrap_or(""))).cloned());
        }
        // The mount point: made by you when it's in your folders, else by root.
        let mut pre = vec![];
        if !Path::new(&mp).exists() {
            let parent_ok = Path::new(&mp).ancestors().skip(1).find(|p| p.exists()).is_some_and(|p| sys::writable(&p.join("x")));
            pre.push(Op::Mkdir { path: mp.clone(), root: !parent_ok });
        }
        let mut lines = vec![];
        if new_creds {
            lines.push(format!("The password is saved in {} (mode 600).", sys::short(&saved.display().to_string())));
        } else if creds.is_none() && !user.is_empty() {
            lines.push("mount asks for the password in the terminal.".into());
        }
        if !boot {
            let mut ops = pre;
            ops.push(Op::Mount { src: src.clone(), mp: mp.clone(), opts });
            let mut j = Job::plan(Plan::new(format!("mount {src}"), ops), After::Mounts);
            j.private = private;
            lines.insert(0, format!("Mount {src} on {}?", sys::short(&mp)));
            self.confirm("Mount", lines, Act::Job(j));
            return true;
        }
        let mut bo = opts;
        bo.extend(sys::sv(&["nofail", "_netdev", "x-systemd.automount"]));
        let l = fstab::build(&src, &mp, &bo);
        let mut new = self.fstab.clone();
        match line {
            Some(i) => new.set_line(i, l.clone()),
            None => {
                new.add(format!("# qshare: {src}"));
                new.add(l.clone());
            }
        }
        let mounted = self.mrows.iter().any(|r| r.mp == mp && r.mounted.is_some());
        let restart = if self.live_fstab { vec![format!("{}.automount", unit_escape(&mp))] } else { vec![] };
        let umount = (self.live_fstab && mounted).then(|| mp.clone());
        match self.prepare_fstab(&new, &format!("{src} at boot"), pre.clone(), umount, restart, vec![]) {
            Err(e) => {
                f.err = Some(e);
                false
            }
            Ok(Act::Direct(p, t, lb, a, d)) => {
                // A test fstab you own: do your part (password file, folder) right away.
                let mut prep = Job::plan(Plan::new("prepare", pre.into_iter().filter(|o| !o.root()).collect()), After::Nothing);
                prep.private = private;
                let done = match prep.prepare(&self.distro) {
                    Ok(j) => job::run_quiet(&j, self.el),
                    Err(e) => job::Done { ok: false, out: String::new(), err: e.to_string() },
                };
                if !done.ok {
                    f.err = Some(done.err);
                    return false;
                }
                self.act(Act::Direct(p, t, lb, a, d));
                true
            }
            Ok(Act::Job(mut j)) => {
                j.private = private;
                if let Work::Plan(p) = &mut j.work {
                    p.note = vec!["fstab line:".into(), format!("  {l}")];
                }
                lines.insert(0, format!("{} {src} on {} at boot?", if line.is_some() { "Update" } else { "Mount" }, sys::short(&mp)));
                lines.push("It mounts on first use, so a missing server never stalls the boot.".into());
                self.confirm("Mount at boot", lines, Act::Job(j));
                true
            }
            Ok(a) => {
                self.act(a);
                true
            }
        }
    }

    // ---- mounts ----

    fn mrow(&self) -> Option<&MRow> {
        self.mrows.get(self.sel[5])
    }

    fn key_mounts(&mut self, code: KeyCode) {
        let Some(r) = self.mrow().cloned() else {
            return;
        };
        let mp = r.mp.clone();
        match code {
            KeyCode::Enter | KeyCode::Char('m') => {
                if r.mounted.is_some() {
                    return self.toast(format!("{} is mounted", sys::short(&mp)), false);
                }
                if r.auto {
                    // Touching it makes systemd mount it: no root needed.
                    let (h, _) = fstab::split_unc(&r.src);
                    client::health(self.tx.clone(), mp.clone(), h);
                    self.pending += 1;
                    return self.toast(format!("opening {} (automount)…", sys::short(&mp)), false);
                }
                if r.entry.is_some() {
                    let plan = Plan::new(format!("mount {}", r.src), vec![Op::MountFstab { mp: mp.clone() }]);
                    self.confirm("Mount", vec![format!("Mount {} on {} (from fstab)?", r.src, sys::short(&mp))], Act::Job(Job::plan(plan, After::Mounts)));
                }
            }
            KeyCode::Char('u') | KeyCode::Char('l') | KeyCode::Char('f') => {
                if r.mounted.is_none() && !r.auto {
                    return self.toast("not mounted", true);
                }
                let (how, q) = match code {
                    KeyCode::Char('u') => (Umount::Normal, format!("Unmount {}?", sys::short(&mp))),
                    KeyCode::Char('l') => (Umount::Lazy, format!("Lazy unmount {}? It detaches now; open files keep working until closed.", sys::short(&mp))),
                    _ => (Umount::Force, format!("Force unmount {}? For a server that's gone: pending writes are lost.", sys::short(&mp))),
                };
                let plan = Plan::new(format!("unmount {}", sys::short(&mp)), vec![Op::Unmount { mp: mp.clone(), how }]);
                self.confirm("Unmount", vec![q], Act::Job(Job::plan(plan, After::Mounts)));
            }
            KeyCode::Char('b') | KeyCode::Char('e') => {
                let (h, s) = fstab::split_unc(&r.src);
                match &r.entry {
                    Some(e) => self.mount_form(&h, &s, Some(e.line)),
                    None => {
                        self.mount_form(&h, &s, None);
                        if let Mode::Form(f) = &mut self.mode {
                            f.fields[1].val = sys::short(&mp);
                            f.fields[7].on = true;
                            if let Some(m) = &r.mounted {
                                for o in m.opts.split(',') {
                                    if let Some(u) = o.strip_prefix("username=") {
                                        f.fields[2].val = u.to_string();
                                    }
                                    if let Some(v) = o.strip_prefix("vers=") {
                                        f.fields[4].val = v.to_string();
                                    }
                                }
                            }
                            f.sel = 3;
                        }
                    }
                }
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                let Some(e) = r.entry.clone() else { return self.toast("not in fstab: nothing to remove (u unmounts)", true) };
                let mut new = self.fstab.clone();
                new.remove(e.line);
                let stop = if self.live_fstab && r.auto { vec![format!("{}.automount", unit_escape(&mp))] } else { vec![] };
                match self.prepare_fstab(&new, &format!("removed {} from fstab", e.src), vec![], None, vec![], stop) {
                    Err(er) => self.toast(er, true),
                    Ok(mut act) => {
                        // Our own credentials file goes too, unless another entry uses it.
                        let ours = e.opt("credentials").filter(|c| c.starts_with(&sys::home().join(".config/qshare").display().to_string())).map(String::from);
                        let shared = ours.as_ref().is_some_and(|c| self.fstab.entries().iter().any(|o| o.line != e.line && o.opt("credentials") == Some(c)));
                        let mut lines = vec![format!("Remove {} from fstab?", e.src)];
                        if r.mounted.is_some() {
                            lines.push("It stays mounted until you unmount it or reboot.".into());
                        }
                        if let (Some(c), false) = (&ours, shared) {
                            lines.push(format!("Its saved password {} is deleted too.", sys::short(c)));
                            match &mut act {
                                Act::Job(j) => j.drop_after.push(PathBuf::from(c)),
                                Act::Direct(.., d) => d.push(PathBuf::from(c)),
                                Act::Svc(_) => {}
                            }
                        }
                        if matches!(act, Act::Direct(..)) {
                            lines.push(format!("  {}", self.fstab.lines[e.line]));
                        }
                        self.confirm("Remove from fstab", lines, act);
                    }
                }
            }
            _ => {}
        }
    }

    // ---- forms ----

    fn key_form(&mut self, k: KeyEvent, ctrl: bool, mut f: Form) {
        let n = f.fields.len();
        let kind = f.fields[f.sel].kind;
        match k.code {
            KeyCode::Esc => return,
            KeyCode::Down => f.sel = (f.sel + 1) % n,
            KeyCode::Up => f.sel = (f.sel + n - 1) % n,
            KeyCode::BackTab => f.sel = (f.sel + n - 1) % n,
            KeyCode::Tab if kind == FKind::Path => complete(&mut f.fields[f.sel], &mut f.note),
            KeyCode::Tab => f.sel = (f.sel + 1) % n,
            KeyCode::Enter => {
                if self.submit(&mut f) {
                    return;
                }
            }
            KeyCode::Char(' ') if kind == FKind::Bool => f.fields[f.sel].on = !f.fields[f.sel].on,
            KeyCode::Char('y') if kind == FKind::Bool => f.fields[f.sel].on = true,
            KeyCode::Char('n') if kind == FKind::Bool => f.fields[f.sel].on = false,
            KeyCode::Backspace if kind != FKind::Bool => {
                f.fields[f.sel].val.pop();
            }
            KeyCode::Char('u') if ctrl && kind != FKind::Bool => f.fields[f.sel].val.clear(),
            KeyCode::Char('w') if ctrl && kind != FKind::Bool => {
                let v = &mut f.fields[f.sel].val;
                let t = v.trim_end_matches('/').rfind(['/', ' ']).map(|i| i + 1).unwrap_or(0);
                v.truncate(t);
            }
            KeyCode::Char(c) if !ctrl && kind != FKind::Bool => {
                f.fields[f.sel].val.push(c);
                if f.err.as_deref() == Some("missing") || f.err.as_deref() == Some("nounix") {
                    f.err = None;
                    f.note.clear();
                }
            }
            _ => {}
        }
        if f.err.as_deref().is_some_and(|e| e != "missing" && e != "nounix") && !matches!(k.code, KeyCode::Enter) {
            f.err = None;
        }
        self.mode = Mode::Form(f);
    }

    /// True when the form is done (closed); false keeps it open with `err`.
    fn submit(&mut self, f: &mut Form) -> bool {
        match f.kind.clone() {
            FormKind::Share { old } => self.submit_share(f, old),
            FormKind::AddUser => self.submit_add_user(f),
            FormKind::Host => {
                let h = f.v(0).trim_start_matches('\\').trim_start_matches('/').to_string();
                if h.is_empty() {
                    return true;
                }
                let tx = self.tx.clone();
                let hh = h.clone();
                std::thread::spawn(move || client::manual(tx, hh));
                self.scanning.insert("manual");
                self.toast(format!("added {h}"), false);
                true
            }
            FormKind::Creds { host } => {
                let p = sys::scratch().join(format!("creds-{}", safe(&host)));
                if let Err(e) = sys::write_private(&p, &client::creds_text(f.v(0), &f.fields[1].val, f.v(2))) {
                    f.err = Some(e.to_string());
                    return false;
                }
                self.creds.insert(host.clone(), (f.v(0).to_string(), p));
                self.list_host(&host);
                self.hfocus = true;
                true
            }
            FormKind::Mount { host, line, creds } => self.submit_mount(f, host, line, creds),
        }
    }

    pub fn cleanup(&self) {
        for (_, p) in self.creds.values() {
            let _ = fs::remove_file(p);
        }
    }
}


pub fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}



/// Tab completion of a folder path.
fn complete(fld: &mut Field, note: &mut Vec<String>) {
    let full = sys::expand(&fld.val);
    let (dir, pre) = match full.rfind('/') {
        Some(i) => (full[..=i].to_string(), full[i + 1..].to_string()),
        None => return,
    };
    let Ok(rd) = fs::read_dir(&dir) else { return };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) || e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&pre) && (pre.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort();
    note.clear();
    match names.len() {
        0 => {}
        1 => fld.val = sys::short(&format!("{dir}{}/", names[0])),
        _ => {
            let mut common = names[0].clone();
            for n in &names[1..] {
                while !n.starts_with(&common) {
                    common.pop();
                }
            }
            fld.val = sys::short(&format!("{dir}{common}"));
            let mut s = names.iter().take(12).cloned().collect::<Vec<_>>().join("  ");
            if names.len() > 12 {
                s.push_str(&format!("  … +{}", names.len() - 12));
            }
            note.push(s);
        }
    }
}


