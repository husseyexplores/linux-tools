//! Samba's services through systemd over D-Bus, as qsvc does it: polkit decides, and a
//! graphical polkit agent (or a terminal one the frontend starts) asks for the password.

pub use zbus::blocking::Connection;
use zbus::{proxy, proxy::CacheProperties, zvariant::OwnedObjectPath};

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1",
    gen_async = false,
    blocking_name = "Manager"
)]
trait Manager {
    #[zbus(allow_interactive_auth)]
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(allow_interactive_auth)]
    fn enable_unit_files(&self, files: &[&str], runtime: bool, force: bool) -> zbus::Result<(bool, Vec<(String, String, String)>)>;
    #[zbus(allow_interactive_auth)]
    fn disable_unit_files(&self, files: &[&str], runtime: bool) -> zbus::Result<Vec<(String, String, String)>>;
    #[zbus(allow_interactive_auth)]
    fn reload(&self) -> zbus::Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    /// Enable and start now (systemctl enable --now).
    Enable,
    /// Disable and stop now.
    Disable,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Restart => "restart",
            Action::Enable => "enable",
            Action::Disable => "disable",
        }
    }
    /// The same thing as a systemctl command (for the sudo fallback, and to show).
    pub fn systemctl(self, unit: &str) -> Vec<String> {
        let mut v = vec!["systemctl".to_string()];
        match self {
            Action::Enable => v.extend(["enable".into(), "--now".into()]),
            Action::Disable => v.extend(["disable".into(), "--now".into()]),
            a => v.push(a.verb().into()),
        }
        v.push(unit.into());
        v
    }
}

/// A service action, described as data like `plan::Op`.
#[derive(Clone, Debug, PartialEq)]
pub struct SvcOp {
    pub unit: String,
    pub action: Action,
}

pub enum Outcome {
    Ok,
    Err(String),
    /// polkit wants a password but no agent is listening (SSH, bare Hyprland).
    NeedAuth,
    /// polkit refused (cancelled, wrong password, or not allowed).
    Denied(String),
}

const AUTH_REQUIRED: &str = "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired";
const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";

pub fn connect() -> zbus::Result<Connection> {
    Connection::system()
}

/// Runs one action synchronously (the call may wait for a polkit password dialog).
pub fn run(conn: &Connection, op: &SvcOp) -> Outcome {
    let res = (|| -> zbus::Result<()> {
        let m = Manager::builder(conn).cache_properties(CacheProperties::No).build()?;
        let u = op.unit.as_str();
        match op.action {
            Action::Start => m.start_unit(u, "replace").map(|_| ())?,
            Action::Stop => m.stop_unit(u, "replace").map(|_| ())?,
            Action::Restart => m.restart_unit(u, "replace").map(|_| ())?,
            Action::Enable => {
                m.enable_unit_files(&[u], false, false)?;
                m.reload()?;
                m.start_unit(u, "replace")?;
            }
            Action::Disable => {
                m.disable_unit_files(&[u], false)?;
                m.reload()?;
                m.stop_unit(u, "replace")?;
            }
        }
        Ok(())
    })();
    match res {
        Ok(()) => Outcome::Ok,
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

/// Is a polkit authentication agent running (so a window can ask for passwords)?
/// Bare Hyprland or a minimal window manager may have none.
pub fn agent_running() -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else { return false };
    rd.flatten().any(|e| {
        if !e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let Ok(c) = std::fs::read(e.path().join("cmdline")) else { return false };
        let a0 = String::from_utf8_lossy(c.split(|b| *b == 0).next().unwrap_or_default()).to_lowercase();
        let n = a0.rsplit('/').next().unwrap_or("");
        n != "pkttyagent" && ((n.contains("polkit") && (n.contains("agent") || n.contains("auth"))) || n.contains("policykit") || ["soteria", "xfce-polkit", "lxpolkit", "mate-polkit"].contains(&n))
    })
}
