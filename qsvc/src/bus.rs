//! Talking to systemd over D-Bus: unit lists, live change signals, actions, unit details.

use crate::Ev;
use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{Connection, MessageIterator},
    message::Type as MsgType,
    proxy,
    proxy::CacheProperties,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
    MatchRule,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Scope {
    System,
    User,
}

impl Scope {
    pub fn short(self) -> &'static str {
        match self {
            Scope::System => "sys",
            Scope::User => "usr",
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            Scope::System => "system",
            Scope::User => "user",
        }
    }
}

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1",
    gen_async = false,
    blocking_name = "Manager"
)]
trait Manager {
    fn subscribe(&self) -> zbus::Result<()>;
    #[allow(clippy::type_complexity)]
    fn list_units(
        &self,
    ) -> zbus::Result<Vec<(String, String, String, String, String, String, OwnedObjectPath, u32, String, OwnedObjectPath)>>;
    fn list_unit_files(&self) -> zbus::Result<Vec<(String, String)>>;
    #[zbus(allow_interactive_auth)]
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn reload_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn enable_unit_files(
        &self,
        files: &[&str],
        runtime: bool,
        force: bool,
    ) -> zbus::Result<(bool, Vec<(String, String, String)>)>;
    #[zbus(allow_interactive_auth)]
    fn disable_unit_files(&self, files: &[&str], runtime: bool) -> zbus::Result<Vec<(String, String, String)>>;
    #[zbus(allow_interactive_auth)]
    fn mask_unit_files(&self, files: &[&str], runtime: bool, force: bool) -> zbus::Result<Vec<(String, String, String)>>;
    #[zbus(allow_interactive_auth)]
    fn unmask_unit_files(&self, files: &[&str], runtime: bool) -> zbus::Result<Vec<(String, String, String)>>;
    #[zbus(allow_interactive_auth)]
    fn reload(&self) -> zbus::Result<()>;
}

#[proxy(interface = "org.freedesktop.DBus.Properties", default_service = "org.freedesktop.systemd1", gen_async = false, blocking_name = "Props")]
trait Props {
    fn get_all(&self, interface: &str) -> zbus::Result<HashMap<String, OwnedValue>>;
}

fn manager(conn: &Connection) -> zbus::Result<Manager<'static>> {
    Manager::builder(conn).cache_properties(CacheProperties::No).build()
}

pub fn connect(scope: Scope) -> zbus::Result<Connection> {
    match scope {
        Scope::System => Connection::system(),
        Scope::User => Connection::session(),
    }
}

#[derive(Clone, Debug)]
pub struct Unit {
    pub name: String,
    pub scope: Scope,
    pub desc: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    /// enabled / disabled / static / masked / ... ("" when unknown)
    pub file_state: String,
    /// D-Bus object path; None when the unit is not loaded.
    pub path: Option<OwnedObjectPath>,
}

impl Unit {
    pub fn failed(&self) -> bool {
        self.active == "failed"
    }
    pub fn kind(&self) -> &str {
        self.name.rsplit_once('.').map_or("", |(_, k)| k)
    }
}

/// `foo@bar.service` -> `foo@.service`
fn template_of(name: &str) -> Option<String> {
    let (pre, rest) = name.split_once('@')?;
    let (_, kind) = rest.rsplit_once('.')?;
    Some(format!("{pre}@.{kind}"))
}

fn file_states(m: &Manager) -> zbus::Result<HashMap<String, String>> {
    Ok(m
        .list_unit_files()?
        .into_iter()
        .filter_map(|(p, s)| p.rsplit('/').next().map(|n| (n.to_string(), s)))
        .collect())
}

fn merge(scope: Scope, m: &Manager, files: &HashMap<String, String>) -> zbus::Result<Vec<Unit>> {
    let mut out: Vec<Unit> = Vec::with_capacity(files.len() + 64);
    let mut seen = std::collections::HashSet::new();
    for (name, desc, load, active, sub, _follow, path, ..) in m.list_units()? {
        let file_state = files
            .get(&name)
            .or_else(|| template_of(&name).and_then(|t| files.get(&t)))
            .cloned()
            .unwrap_or_default();
        seen.insert(name.clone());
        out.push(Unit { name, scope, desc, load, active, sub, file_state, path: Some(path) });
    }
    for (name, st) in files {
        // Templates (foo@.service) cannot run by themselves; their instances show up above.
        // A transient unit that is not loaded no longer exists.
        if seen.contains(name) || name.contains("@.") || st == "transient" {
            continue;
        }
        out.push(Unit {
            name: name.clone(),
            scope,
            desc: String::new(),
            load: "not-loaded".into(),
            active: "inactive".into(),
            sub: "dead".into(),
            file_state: st.clone(),
            path: None,
        });
    }
    out.sort_unstable_by(|a, b| b.failed().cmp(&a.failed()).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Starts the threads that keep one scope's unit list current; the connection is sent
/// back as `Ev::Bus`. Idle cost is zero: nothing runs until systemd sends a signal.
pub fn watch(scope: Scope, tx: Sender<Ev>) {
    thread::spawn(move || {
        let conn = match connect(scope) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Ev::BusDown(scope, e.to_string()));
                return;
            }
        };
        let _ = tx.send(Ev::Bus(scope, conn.clone()));
        let (rtx, rrx) = mpsc::channel::<bool>();
        let c2 = conn.clone();
        let tx2 = tx.clone();
        thread::spawn(move || refresher(scope, &c2, rrx, &tx2));
        let _ = rtx.send(true); // initial load, with unit files
        let rule = MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender("org.freedesktop.systemd1")
            .map(|b| b.build());
        let it = match rule.and_then(|r| MessageIterator::for_match_rule(r, &conn, Some(256))) {
            Ok(it) => it,
            Err(e) => {
                let _ = tx.send(Ev::Toast(format!("{}: cannot watch for changes: {e}", scope.word()), true));
                return;
            }
        };
        if let Ok(m) = manager(&conn) {
            let _ = m.subscribe();
        }
        for msg in it {
            let Ok(msg) = msg else { continue };
            let h = msg.header();
            let Some(member) = h.member() else { continue };
            match member.as_str() {
                "JobRemoved" => {
                    if let Ok((_, _, unit, result)) = msg.body().deserialize::<(u32, OwnedObjectPath, String, String)>() {
                        let _ = tx.send(Ev::JobDone(scope, unit, result));
                    }
                    let _ = rtx.send(false);
                }
                "UnitFilesChanged" | "Reloading" => {
                    let _ = rtx.send(true);
                }
                "UnitNew" | "UnitRemoved" | "PropertiesChanged" | "JobNew" | "StartupFinished" => {
                    let _ = rtx.send(false);
                }
                _ => {}
            }
        }
    });
}

/// Coalesces bursts of signals (a restart emits dozens) into one ListUnits call.
fn refresher(scope: Scope, conn: &Connection, rx: Receiver<bool>, tx: &Sender<Ev>) {
    let m = match manager(conn) {
        Ok(m) => m,
        Err(e) => {
            let _ = tx.send(Ev::BusDown(scope, e.to_string()));
            return;
        }
    };
    let mut files = HashMap::new();
    let mut first = true;
    while let Ok(mut want_files) = rx.recv() {
        if !first {
            let until = Instant::now() + Duration::from_millis(80);
            loop {
                match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(f) => want_files |= f,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
        if want_files {
            // ListUnitFiles walks every unit directory (~1 s on some systems), while
            // ListUnits takes a few ms: show the units first, then fill in file states.
            match merge(scope, &m, &files) {
                Ok(units) => {
                    if tx.send(Ev::Units(scope, units, !first)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Ev::Toast(format!("{}: listing units failed: {e}", scope.word()), true));
                }
            }
            match file_states(&m) {
                Ok(f) => files = f,
                Err(e) => {
                    let _ = tx.send(Ev::Toast(format!("{}: listing unit files failed: {e}", scope.word()), true));
                }
            }
        }
        match merge(scope, &m, &files) {
            Ok(units) => {
                if tx.send(Ev::Units(scope, units, true)).is_err() {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(Ev::Toast(format!("{}: listing units failed: {e}", scope.word()), true));
            }
        }
        first = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Reload,
    Enable,
    Disable,
    Mask,
    Unmask,
    DaemonReload,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Restart => "restart",
            Action::Reload => "reload",
            Action::Enable => "enable",
            Action::Disable => "disable",
            Action::Mask => "mask",
            Action::Unmask => "unmask",
            Action::DaemonReload => "daemon-reload",
        }
    }
    pub fn ing(self) -> &'static str {
        match self {
            Action::Start => "Starting",
            Action::Stop => "Stopping",
            Action::Restart => "Restarting",
            Action::Reload => "Reloading",
            Action::Enable => "Enabling",
            Action::Disable => "Disabling",
            Action::Mask => "Masking",
            Action::Unmask => "Unmasking",
            Action::DaemonReload => "Reloading systemd",
        }
    }
    /// Actions that create a job; their outcome arrives later as JobRemoved.
    pub fn is_job(self) -> bool {
        matches!(self, Action::Start | Action::Stop | Action::Restart | Action::Reload)
    }
}

pub enum Outcome {
    Ok(String),
    Err(String),
    /// polkit wants a password but no agent is listening (e.g. over SSH).
    NeedAuth,
    /// polkit refused (cancelled, wrong password, or not allowed at all).
    Denied(String),
}

const AUTH_REQUIRED: &str = "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired";
const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";

fn changes_msg(ch: &[(String, String, String)]) -> String {
    match ch.len() {
        0 => "no changes".into(),
        1 => format!("{} {}", ch[0].0, ch[0].1),
        n => format!("{n} changes"),
    }
}

/// Runs one action synchronously. Calls carry ALLOW_INTERACTIVE_AUTHORIZATION, so a
/// graphical polkit agent (or a pkttyagent we started) can ask for a password.
pub fn run_action(conn: &Connection, action: Action, unit: &str) -> Outcome {
    let res = (|| -> zbus::Result<String> {
        let m = manager(conn)?;
        let files = [unit];
        Ok(match action {
            Action::Start => m.start_unit(unit, "replace").map(|_| String::new())?,
            Action::Stop => m.stop_unit(unit, "replace").map(|_| String::new())?,
            Action::Restart => m.restart_unit(unit, "replace").map(|_| String::new())?,
            Action::Reload => m.reload_unit(unit, "replace").map(|_| String::new())?,
            Action::Enable => {
                let (has_install, ch) = m.enable_unit_files(&files, false, false)?;
                m.reload()?;
                if !has_install && ch.is_empty() {
                    "has no [Install] section, nothing to enable".into()
                } else {
                    changes_msg(&ch)
                }
            }
            Action::Disable => {
                let ch = m.disable_unit_files(&files, false)?;
                m.reload()?;
                changes_msg(&ch)
            }
            Action::Mask => {
                let ch = m.mask_unit_files(&files, false, false)?;
                m.reload()?;
                changes_msg(&ch)
            }
            Action::Unmask => {
                let ch = m.unmask_unit_files(&files, false)?;
                m.reload()?;
                changes_msg(&ch)
            }
            Action::DaemonReload => m.reload().map(|_| String::new())?,
        })
    })();
    match res {
        Ok(s) => Outcome::Ok(s),
        Err(zbus::Error::MethodError(name, msg, _)) => {
            let msg = msg.unwrap_or_else(|| name.to_string());
            match name.as_str() {
                AUTH_REQUIRED => Outcome::NeedAuth,
                ACCESS_DENIED => Outcome::Denied(msg),
                _ => Outcome::Err(msg),
            }
        }
        Err(e) => Outcome::Err(e.to_string()),
    }
}

/// What the details pane shows for one loaded unit.
#[derive(Default, Clone, Debug)]
pub struct Details {
    pub fragment: String,
    pub since_us: u64,
    pub main_pid: u32,
    pub memory: Option<u64>,
    pub cpu_ns: Option<u64>,
    pub tasks: Option<u64>,
    pub result: String,
    pub exit_status: Option<i32>,
    pub restarts: Option<u32>,
    pub triggered_by: Vec<String>,
    pub triggers: Vec<String>,
    pub next_elapse_us: u64,
    pub last_trigger_us: u64,
}

fn num(map: &HashMap<String, OwnedValue>, k: &str) -> Option<u64> {
    match &**map.get(k)? {
        Value::U64(v) => Some(*v),
        Value::U32(v) => Some(u64::from(*v)),
        Value::I32(v) => u64::try_from(*v).ok(),
        Value::I64(v) => u64::try_from(*v).ok(),
        _ => None,
    }
}

/// systemd uses u64::MAX for "not tracked".
fn tracked(v: Option<u64>) -> Option<u64> {
    v.filter(|&x| x != u64::MAX)
}

fn text(map: &HashMap<String, OwnedValue>, k: &str) -> String {
    match map.get(k).map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    }
}

fn strs(map: &HashMap<String, OwnedValue>, k: &str) -> Vec<String> {
    match map.get(k).map(|v| &**v) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| if let Value::Str(s) = v { Some(s.to_string()) } else { None })
            .collect(),
        _ => vec![],
    }
}

pub fn details(conn: &Connection, path: &OwnedObjectPath, kind: &str) -> zbus::Result<Details> {
    let p = Props::builder(conn).path(path.clone())?.cache_properties(CacheProperties::No).build()?;
    let u = p.get_all("org.freedesktop.systemd1.Unit")?;
    let mut d = Details {
        fragment: text(&u, "FragmentPath"),
        since_us: num(&u, "StateChangeTimestamp").unwrap_or(0),
        triggered_by: strs(&u, "TriggeredBy"),
        triggers: strs(&u, "Triggers"),
        ..Default::default()
    };
    let iface = match kind {
        "service" => "Service",
        "socket" => "Socket",
        "mount" => "Mount",
        "swap" => "Swap",
        "scope" => "Scope",
        "slice" => "Slice",
        "timer" => "Timer",
        _ => return Ok(d),
    };
    let s = p.get_all(&format!("org.freedesktop.systemd1.{iface}"))?;
    d.main_pid = num(&s, "MainPID").unwrap_or(0) as u32;
    d.memory = tracked(num(&s, "MemoryCurrent"));
    d.cpu_ns = tracked(num(&s, "CPUUsageNSec"));
    d.tasks = tracked(num(&s, "TasksCurrent"));
    d.result = text(&s, "Result");
    d.restarts = num(&s, "NRestarts").map(|n| n as u32);
    if let Some(Value::I32(st)) = s.get("ExecMainStatus").map(|v| &**v) {
        if num(&s, "ExecMainExitTimestamp").unwrap_or(0) > 0 {
            d.exit_status = Some(*st);
        }
    }
    d.next_elapse_us = tracked(num(&s, "NextElapseUSecRealtime")).unwrap_or(0);
    d.last_trigger_us = tracked(num(&s, "LastTriggerUSec")).unwrap_or(0);
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates() {
        assert_eq!(template_of("getty@tty1.service").as_deref(), Some("getty@.service"));
        assert_eq!(template_of("sshd.service"), None);
    }
}
