//! The filtered unit's state at a glance, read-only over D-Bus (the same calls qsvc makes).

use crate::{journal::Scope, Ev};
use std::{
    collections::HashMap,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};
use zbus::{
    blocking::Connection,
    proxy,
    proxy::CacheProperties,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1",
    gen_async = false,
    blocking_name = "Manager"
)]
trait Manager {
    fn get_unit(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(interface = "org.freedesktop.DBus.Properties", default_service = "org.freedesktop.systemd1", gen_async = false, blocking_name = "Props")]
trait Properties {
    fn get_all(&self, interface: &str) -> zbus::Result<HashMap<String, OwnedValue>>;
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub name: String,
    pub scope: Option<Scope>,
    /// False: systemd doesn't have it loaded (or it doesn't exist).
    pub loaded: bool,
    pub active: String,
    pub sub: String,
    pub since_us: u64,
    pub pid: u32,
    pub memory: Option<u64>,
    pub restarts: Option<u32>,
    pub result: String,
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

fn text(map: &HashMap<String, OwnedValue>, k: &str) -> String {
    match map.get(k).map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    }
}

fn query(conn: &Connection, name: &str) -> zbus::Result<Option<State>> {
    let m = Manager::builder(conn).cache_properties(CacheProperties::No).build()?;
    let path = match m.get_unit(name) {
        Ok(p) => p,
        Err(zbus::Error::MethodError(..)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let p = Props::builder(conn).path(path)?.cache_properties(CacheProperties::No).build()?;
    let u = p.get_all("org.freedesktop.systemd1.Unit")?;
    let mut s = State {
        name: name.to_string(),
        loaded: text(&u, "LoadState") == "loaded",
        active: text(&u, "ActiveState"),
        sub: text(&u, "SubState"),
        since_us: num(&u, "StateChangeTimestamp").unwrap_or(0),
        ..Default::default()
    };
    if name.ends_with(".service") {
        let v = p.get_all("org.freedesktop.systemd1.Service")?;
        s.pid = u32::try_from(num(&v, "MainPID").unwrap_or(0)).unwrap_or(0);
        s.memory = num(&v, "MemoryCurrent").filter(|&m| m != u64::MAX);
        s.restarts = num(&v, "NRestarts").and_then(|n| u32::try_from(n).ok());
        s.result = text(&v, "Result");
    }
    Ok(Some(s))
}

/// Polls the unit sent on `rx` every 2 s (None stops). The user bus is tried for user units
/// and for units of unknown scope that the system bus doesn't know.
pub fn spawn(tx: Sender<Ev>, rx: Receiver<Option<(String, Option<Scope>)>>) {
    thread::spawn(move || {
        let mut sys: Option<Connection> = None;
        let mut usr: Option<Connection> = None;
        let mut cur: Option<(String, Option<Scope>)> = None;
        loop {
            let wait = if cur.is_some() { Duration::from_secs(2) } else { Duration::from_secs(3600) };
            match rx.recv_timeout(wait) {
                Ok(u) => cur = u,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            while let Ok(u) = rx.try_recv() {
                cur = u;
            }
            let Some((name, scope)) = &cur else { continue };
            let mut found = None;
            for sc in [Scope::System, Scope::User] {
                if scope.is_some_and(|s| s != sc) {
                    continue;
                }
                let conn = match sc {
                    Scope::System => &mut sys,
                    Scope::User => &mut usr,
                };
                if conn.is_none() {
                    *conn = match sc {
                        Scope::System => Connection::system(),
                        Scope::User => Connection::session(),
                    }
                    .ok();
                }
                let Some(c) = conn.as_ref() else { continue };
                match query(c, name) {
                    Ok(Some(mut s)) => {
                        s.scope = Some(sc);
                        found = Some(s);
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => *conn = None,
                }
            }
            let st = found.unwrap_or_else(|| State { name: name.clone(), scope: *scope, ..Default::default() });
            if tx.send(Ev::Unit(st)).is_err() {
                return;
            }
        }
    });
}
