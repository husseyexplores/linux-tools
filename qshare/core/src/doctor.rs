//! The doctor: walks the whole chain from "is Samba installed" to "can this user reach that
//! folder", and says what's wrong in plain words, with a fix where one is safe.

use crate::{
    client::Health,
    conf::{self, Conf},
    plan::{Op, Plan, Umount, UserAct},
    service::{Action, SvcOp},
    server::{self, PathState, SmbUser},
    sys::{self, Accounts, Distro, Pkg, Unit},
};
use std::{collections::HashMap, fs, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Sev {
    Error,
    Warn,
    Info,
}

#[derive(Clone, Debug)]
pub enum ConfFix {
    Default,
    /// Set (or remove) a [global] option.
    Global(&'static str, Option<String>),
}

#[derive(Clone, Debug)]
pub enum Fix {
    /// Root steps (or your own, for folders you own).
    Plan(Plan),
    /// A service action, over D-Bus with polkit.
    Service(SvcOp),
    /// A Unix user named in a share doesn't exist: add one (then a Samba password).
    AddUser(String),
    Conf(ConfFix, String),
    Password(String),
    LoadUsers,
    CheckFirewall(Vec<String>),
    EditConf,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub sev: Sev,
    pub title: String,
    pub detail: Vec<String>,
    pub fix: Option<(String, Fix)>,
}

#[derive(Clone, Debug, Default)]
pub enum Firewall {
    #[default]
    None,
    Ufw,
    Firewalld { services: Option<String>, ports: Option<String>, zone: String },
    Nft,
    Iptables,
}

pub struct Facts<'a> {
    pub distro: &'a Distro,
    pub conf_path: &'a PathBuf,
    pub conf_exists: bool,
    pub conf: &'a Conf,
    pub live: bool,
    pub units: &'a [Unit],
    pub users: Option<&'a [SmbUser]>,
    pub acc: &'a Accounts,
    pub me: &'a str,
    pub fw: &'a Firewall,
    pub fw_rules: Option<&'a str>,
    pub health: &'a HashMap<String, Health>,
}

pub fn firewall() -> Firewall {
    if sys::which("ufw").is_some() && fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|t| t.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))) {
        return Firewall::Ufw;
    }
    if sys::which("firewall-cmd").is_some() && sys::run(&["firewall-cmd", "--state"], 4).is_some_and(|o| o.stdout.trim() == "running") {
        let zone = sys::run(&["firewall-cmd", "--get-default-zone"], 4).map(|o| o.stdout.trim().to_string()).unwrap_or_default();
        let services = sys::run(&["firewall-cmd", "--list-services"], 4).filter(|o| o.ok).map(|o| o.stdout.trim().to_string());
        let ports = sys::run(&["firewall-cmd", "--list-ports"], 4).filter(|o| o.ok).map(|o| o.stdout.trim().to_string());
        return Firewall::Firewalld { services, ports, zone };
    }
    let active = |u: &str| sys::run(&["systemctl", "is-active", u], 3).is_some_and(|o| o.stdout.trim() == "active");
    if sys::which("nft").is_some() && active("nftables.service") {
        return Firewall::Nft;
    }
    if sys::which("iptables").is_some() && (active("iptables.service") || active("netfilter-persistent.service")) {
        return Firewall::Iptables;
    }
    Firewall::None
}

/// testparm on a file: (errors, warnings), without its chatter.
pub fn testparm(path: &std::path::Path) -> Option<(Vec<String>, Vec<String>)> {
    let p = path.display().to_string();
    let o = sys::run(&["testparm", "-s", "--suppress-prompt", &p], 15)?;
    let mut e = vec![];
    let mut w = vec![];
    for l in o.stderr.lines() {
        let t = l.trim();
        let low = t.to_lowercase();
        if t.is_empty() || low.starts_with("load smb config") || low.starts_with("loaded services file") || low.starts_with("server role") || low.starts_with("rlimit_max") || low.starts_with("weak crypto") || low.starts_with("press enter") || low.starts_with("ignoring unknown parameter") {
            continue;
        }
        if low.contains("unknown parameter") || low.contains("error") || low.contains("ignoring") || low.contains("can't find include") || low.contains("failed") {
            e.push(t.to_string());
        } else if low.starts_with("warning") || low.contains("deprecated") {
            w.push(t.to_string());
        }
    }
    if !o.ok && e.is_empty() {
        e.push(o.stderr.lines().last().unwrap_or("testparm failed").trim().to_string());
    }
    Some((e, w))
}

fn svc(unit: &str, action: Action) -> Fix {
    Fix::Service(SvcOp { unit: unit.to_string(), action })
}

fn install_job(d: &Distro, p: Pkg, label: &str) -> Option<(String, Fix)> {
    let pkgs = d.packages(p)?;
    let mut shown = d.install_cmd();
    shown.extend(pkgs.iter().cloned());
    Some((format!("install it ({})", sys::shell(&shown)), Fix::Plan(Plan::new(label, vec![Op::InstallPackages { pkgs }]))))
}

/// A one-op plan with its shell form as the fix label's tail.
fn one(label: &str, what: &str, op: Op) -> Option<(String, Fix)> {
    let d = Distro::detect();
    let shown = op.shell(&d, None).join("; ");
    Some((format!("{what} ({shown})"), Fix::Plan(Plan::new(label, vec![op]))))
}

/// Ports Samba needs open, and wsdd's when it is installed.
fn ports(wsdd: bool) -> &'static str {
    if wsdd {
        "445/tcp (SMB), 139/tcp and 137-138/udp (NetBIOS), 3702/udp and 5357/tcp (wsdd)"
    } else {
        "445/tcp (SMB), 139/tcp and 137-138/udp (NetBIOS)"
    }
}

pub fn run(f: &Facts) -> Vec<Finding> {
    let mut v: Vec<Finding> = vec![];
    let d = f.distro;
    let mut add = |sev, title: String, detail: Vec<String>, fix: Option<(String, Fix)>| v.push(Finding { sev, title, detail, fix });

    // 1. Installed?
    let smbd = sys::which("smbd").is_some();
    if !smbd {
        add(
            Sev::Error,
            "Samba (the server) isn't installed: this machine can't share folders".into(),
            vec![format!("Install it: {}", d.install_hint(Pkg::Server)), "Connecting to other machines' shares (Network, Mounts) works without it.".into()],
            install_job(d, Pkg::Server, "install Samba"),
        );
    }

    // 2. smb.conf
    if !f.conf_exists {
        add(
            Sev::Error,
            format!("{} doesn't exist", f.conf_path.display()),
            vec![
                "Arch and Omarchy ship Samba without a config file, so smbd won't start.".into(),
                "The fix writes a small, safe one: workgroup WORKGROUP, no printers, no SMB1, guests mapped for guest shares only.".into(),
            ],
            Some(("write a default smb.conf".into(), Fix::Conf(ConfFix::Default, "write a default smb.conf".into()))),
        );
    } else if sys::which("testparm").is_some() {
        if let Some((e, w)) = testparm(f.conf_path) {
            if !e.is_empty() {
                let mut det = vec!["testparm, Samba's own checker, reports:".to_string()];
                det.extend(e.iter().take(8).map(|x| format!("  {x}")));
                det.push("Unknown options are ignored by Samba; usually a typo.".into());
                add(Sev::Error, format!("smb.conf has {} error{}", e.len(), if e.len() == 1 { "" } else { "s" }), det, Some(("open smb.conf in your editor".into(), Fix::EditConf)));
            }
            if !w.is_empty() {
                let mut det = vec!["testparm warns:".to_string()];
                det.extend(w.iter().take(8).map(|x| format!("  {x}")));
                add(Sev::Info, format!("testparm has {} warning{}", w.len(), if w.len() == 1 { "" } else { "s" }), det, None);
            }
        }
    }

    let conf = f.conf;
    let g = conf.global();
    let gget = |k: &str| g.and_then(|g| conf.get(g, k)).map(|s| s.to_string());
    let netbios_off = g.and_then(|g| conf.get_bool(g, "disablenetbios")).unwrap_or(false);

    // 3. Services
    if smbd {
        if let Some(u) = f.units.first() {
            if !u.running() {
                add(
                    Sev::Error,
                    format!("The Samba service ({}) isn't running: nobody can connect", u.name),
                    vec![format!("State: {}{}.", if u.active.is_empty() { "unknown" } else { &u.active }, if u.enabled.is_empty() { String::new() } else { format!(", {}", u.enabled) }), "If it fails to start, qlog/journalctl -u says why (often smb.conf).".into()],
                    Some((format!("start it and start it at boot (systemctl enable --now {})", u.name), svc(&u.name, Action::Enable))),
                );
            } else if !u.is_enabled() {
                add(Sev::Warn, format!("{} runs now but won't start after a reboot", u.name), vec![format!("Unit file state: {}.", u.enabled)], Some((format!("enable it (systemctl enable {})", u.name), svc(&u.name, Action::Enable))));
            }
        }
        if let Some(u) = f.units.get(1) {
            if u.exists && !netbios_off && !u.running() {
                add(
                    Sev::Info,
                    format!("{} (NetBIOS names) isn't running", u.name),
                    vec!["Only old Windows and some Linux file managers browse by NetBIOS name; Windows 10/11 use wsdd.".into(), "Or set `disable netbios = yes` to say you don't want it.".into()],
                    Some((format!("start it (systemctl enable --now {})", u.name), svc(&u.name, Action::Enable))),
                );
            }
        }
        // wsdd
        let wsdd_bin = sys::which("wsdd").is_some() || sys::which("wsdd2").is_some();
        if let Some(u) = f.units.get(2) {
            if !wsdd_bin && !u.exists {
                add(
                    Sev::Warn,
                    "wsdd isn't installed: Windows 10/11 won't show this machine under Network".into(),
                    vec!["Windows finds file servers with WS-Discovery; SMB1 browsing is gone. You can still type \\\\host or the IP in Explorer.".into(), format!("Install: {}", d.install_hint(Pkg::Wsdd))],
                    install_job(d, Pkg::Wsdd, "install wsdd"),
                );
            } else if !u.running() {
                add(
                    Sev::Warn,
                    format!("{} isn't running: Windows 10/11 won't show this machine under Network", u.name),
                    vec![format!("State: {}.", if u.active.is_empty() { "unknown" } else { &u.active })],
                    Some((format!("start it (systemctl enable --now {})", u.name), svc(&u.name, Action::Enable))),
                );
            }
        }
    }

    // polkit agent: without one, service actions can't ask for a password in a window.
    let graphical = std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    if smbd && graphical && !crate::service::agent_running() {
        let how = if d.omarchy || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|x| x.to_lowercase().contains("hyprland")) {
            "Hyprland: install hyprpolkitagent and run `systemctl --user enable --now hyprpolkitagent` (or exec-once it)."
        } else {
            "Start your desktop's agent at login: polkit-gnome, mate-polkit, xfce-polkit or lxqt-policykit."
        };
        add(
            Sev::Warn,
            "No polkit agent is running: services can't ask for your password in a window".into(),
            vec![how.into(), "In the terminal qshare still works: it starts pkttyagent and asks there.".into()],
            None,
        );
    }

    // 4. Firewall
    if smbd {
        let wsdd = f.units.get(2).is_some_and(|u| u.exists);
        let p = ports(wsdd);
        match f.fw {
            Firewall::None => {}
            Firewall::Ufw => match f.fw_rules {
                None => add(Sev::Info, "ufw is on; its rules can only be read as root".into(), vec![format!("Samba needs {p}.")], Some(("check it (sudo ufw status verbose)".into(), Fix::CheckFirewall(sys::sv(&["ufw", "status", "verbose"]))))),
                Some(r) => {
                    let low = r.to_lowercase();
                    let open = low.contains("status: inactive") || low.contains("default: allow (incoming)") || r.lines().any(|l| (l.contains("445") || l.contains("Samba") || l.contains("CIFS")) && l.contains("ALLOW"));
                    if !open {
                        add(
                            Sev::Error,
                            "ufw blocks Samba: other machines can't connect".into(),
                            vec![format!("ufw denies incoming connections and has no rule for {p}."), "Omarchy turns ufw on by default.".into()],
                            Some(("open the Samba ports in ufw".into(), Fix::Plan(Plan::new("open Samba in ufw", vec![Op::UfwAllowSamba { wsdd }])))),
                        );
                    }
                }
            },
            Firewall::Firewalld { services, ports: fp, zone } => {
                let has = services.as_deref().is_some_and(|s| s.split_whitespace().any(|x| x == "samba")) || fp.as_deref().is_some_and(|s| s.contains("445/tcp"));
                if services.is_none() {
                    add(Sev::Info, "firewalld is running; its zone couldn't be read".into(), vec![format!("Samba needs {p}.")], Some(("check it (sudo firewall-cmd --list-all)".into(), Fix::CheckFirewall(sys::sv(&["firewall-cmd", "--list-all"])))));
                } else if !has && !f.fw_rules.is_some_and(|r| r.contains(" samba")) {
                    add(
                        Sev::Error,
                        format!("firewalld blocks Samba (zone {zone})"),
                        vec![format!("The zone doesn't allow the samba service ({p}). Fedora's default zone opens high ports but not 445.")],
                        Some(("allow Samba in firewalld".into(), Fix::Plan(Plan::new("allow Samba in firewalld", vec![Op::FirewalldAllowSamba { wsdd }])))),
                    );
                }
            }
            Firewall::Nft | Firewall::Iptables => {
                let nft = matches!(f.fw, Firewall::Nft);
                let cmd = if nft { sys::sv(&["nft", "list", "ruleset"]) } else { sys::sv(&["iptables", "-S", "INPUT"]) };
                match f.fw_rules {
                    None => add(Sev::Info, format!("{} rules are active; they can only be read as root", if nft { "nftables" } else { "iptables" }), vec![format!("Samba needs {p}.")], Some((format!("check them (sudo {})", sys::shell(&cmd)), Fix::CheckFirewall(cmd)))),
                    Some(r) => {
                        let drops = if nft { r.contains("hook input") && r.contains("policy drop") } else { r.contains("-P INPUT DROP") || r.lines().any(|l| l.starts_with("-A INPUT") && (l.ends_with("-j DROP") || l.contains("-j REJECT"))) };
                        if drops && !r.contains("445") {
                            add(
                                Sev::Error,
                                "The firewall drops incoming connections and has no rule for Samba".into(),
                                vec![
                                    format!("Allow {p}, for example:"),
                                    if nft { "  nft add rule inet filter input tcp dport { 139, 445 } accept   (and add it to /etc/nftables.conf)".into() } else { "  iptables -I INPUT -p tcp -m multiport --dports 139,445 -j ACCEPT   (and save the rules)".into() },
                                    "qshare doesn't change hand-written firewall rules.".into(),
                                ],
                                None,
                            );
                        }
                    }
                }
            }
        }
    }

    // 5. Protocols, hosts allow, guests
    if let Some(min) = gget("serverminprotocol") {
        let m = min.to_uppercase();
        if ["NT1", "LANMAN1", "LANMAN2", "CORE", "COREPLUS"].contains(&m.as_str()) {
            add(
                Sev::Warn,
                format!("SMB1 is allowed (server min protocol = {min})"),
                vec!["SMB1 is insecure (WannaCry) and slow; Windows 10/11 and current Linux don't use it.".into(), "Only very old devices (XP, old printers, some TVs) need it.".into()],
                Some(("remove the line (back to SMB2 and up)".into(), Fix::Conf(ConfFix::Global("serverminprotocol", None), "remove server min protocol".into()))),
            );
        }
    }
    if let Some(max) = gget("servermaxprotocol") {
        if !max.to_uppercase().starts_with("SMB") {
            add(Sev::Error, format!("server max protocol = {max}: modern clients can't connect"), vec!["Windows 10/11, macOS and Linux need SMB2 or newer.".into()], Some(("remove the line".into(), Fix::Conf(ConfFix::Global("servermaxprotocol", None), "remove server max protocol".into()))));
        }
    }
    let nets = sys::nets();
    let check_allow = |scope: &str, list: &str, add: &mut dyn FnMut(Sev, String, Vec<String>, Option<(String, Fix)>)| {
        for (a, pfx) in &nets {
            if !sys::allowed_by(list, *a) {
                let ip = std::net::Ipv4Addr::from(*a);
                let netw = std::net::Ipv4Addr::from(u32::from(ip) & if *pfx == 0 { 0 } else { u32::MAX << (32 - *pfx as u32) });
                let lan = format!("{netw}/{pfx}");
                let fix = (scope == "global").then(|| (format!("add {lan} to hosts allow"), Fix::Conf(ConfFix::Global("hostsallow", Some(format!("{list} {lan}"))), format!("allow {lan}"))));
                add(Sev::Error, format!("hosts allow ({scope}) shuts out your network {lan}"), vec![format!("hosts allow = {list}"), format!("This machine is {ip}; machines next to it on {lan} are refused.")], fix);
                break;
            }
        }
    };
    if let Some(h) = gget("hostsallow") {
        check_allow("global", &h, &mut add);
    }
    let shares = conf.shares();
    for s in &shares {
        if let Some(h) = conf.get(s.sec, "hostsallow") {
            check_allow(&format!("[{}]", s.name), h, &mut add);
        }
    }
    let map = gget("maptoguest").unwrap_or_default().to_lowercase();
    if shares.iter().any(|s| s.guest && !s.printable) && !(map == "bad user" || map == "bad password") {
        add(
            Sev::Warn,
            "Guest shares, but map to guest isn't set".into(),
            vec!["Windows and macOS always send a user name; without `map to guest = bad user` Samba refuses them instead of letting them in as guest.".into()],
            Some(("set map to guest = bad user".into(), Fix::Conf(ConfFix::Global("maptoguest", Some("bad user".into())), "set map to guest = bad user".into()))),
        );
    }
    let guest_account = gget("guestaccount").unwrap_or_else(|| "nobody".into());
    for s in shares.iter().filter(|s| s.guest && !s.users.is_empty() && !s.users.contains(&guest_account)) {
        add(Sev::Warn, format!("[{}] allows guests, but its user list shuts them out", s.name), vec![format!("valid users = {}: guests connect as {guest_account}, who isn't on it. Edit the share (e) and choose guests or users.", s.users.join(" "))], None);
    }
    if shares.iter().any(|s| s.guest) && f.acc.user(&guest_account).is_none() {
        add(Sev::Error, format!("The guest account {guest_account} doesn't exist"), vec!["Guest connections run as this Unix user. Set `guest account` to an existing user.".into()], None);
    }

    // 6. Share folders
    let mut has_se = None;
    let se_enforce = fs::read_to_string("/sys/fs/selinux/enforce").ok().map(|s| s.trim() == "1");
    for s in &shares {
        if s.printable || conf::is_special(&s.name) || !s.available {
            continue;
        }
        let Some(path) = &s.path else {
            add(Sev::Error, format!("[{}] has no path", s.name), vec!["A share without `path =` shares /tmp. Edit it (e) and pick a folder.".into()], None);
            continue;
        };
        let path = path.replace("%U", f.me).replace("%u", f.me).replace("%S", &s.name);
        let who = server::who_for(s, f.acc, &guest_account, f.me);
        match server::check_path(&path, &who, s.writable) {
            PathState::Ok => {}
            PathState::Missing => {
                let parent_mine = std::path::Path::new(&path).ancestors().skip(1).find(|p| p.exists()).is_some_and(|p| sys::writable(&p.join("x")));
                let op = Op::Mkdir { path: path.clone(), root: !parent_mine };
                add(Sev::Error, format!("[{}]: the folder {path} doesn't exist", s.name), vec!["Clients get \"network name not found\" or an empty error.".into()], one("create the share folder", "create it", op));
            }
            PathState::Unmounted(at) => add(Sev::Error, format!("[{}]: the folder {path} doesn't exist: its drive isn't mounted", s.name), vec![format!("Nothing exists below {at}. Plug in or mount the drive (or fix the path if the drive's name changed), then check again."), "qshare won't create the folder there: it would land on the system disk.".into()], None),
            PathState::NotDir => add(Sev::Error, format!("[{}]: {path} is a file, not a folder", s.name), vec![], None),
            PathState::Denied(dir, w, need) => {
                let is_guest = w.starts_with("guests");
                let last = dir == path.trim_end_matches('/');
                let uname = w.split_whitespace().next().unwrap_or("").to_string();
                let owner_mine = fs::metadata(&dir).is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == nix::unistd::getuid().as_raw());
                let root = !owner_mine;
                let fix = if !last {
                    let op = if is_guest || sys::which("setfacl").is_none() { Op::Chmod { path: dir.clone(), mode: "o+x".into(), root } } else { Op::SetFacl { path: dir.clone(), user: uname.clone(), perms: "x".into(), root } };
                    one("fix folder permissions", &format!("let {w} pass through"), op)
                } else if !is_guest && sys::which("setfacl").is_some() {
                    one("fix folder permissions", &format!("give {uname} access"), Op::SetFacl { path: dir.clone(), user: uname.clone(), perms: if s.writable { "rwx" } else { "rx" }.into(), root })
                } else if is_guest && !s.writable {
                    one("fix folder permissions", "let everyone read it", Op::Chmod { path: dir.clone(), mode: "o+rx".into(), root })
                } else {
                    None
                };
                add(
                    Sev::Error,
                    format!("[{}]: {w} can't {} {dir}", s.name, if last { if s.writable { "write to" } else { "read" } } else { "get through" }),
                    vec![
                        format!("Samba runs as the connecting user, so plain file permissions apply. {dir} needs {need} for {w}."),
                        if last { "A share folder needs r and x (and w if writable) for everyone who uses it.".into() } else { "Every folder on the way to the share needs x (enter) for them; home folders are often 700 or 750.".into() },
                        "Checked from the permission bits and ACLs (getfacl).".into(),
                    ],
                    fix,
                );
            }
        }
        // SELinux labels (Fedora)
        if se_enforce == Some(true) && std::path::Path::new(&path).exists() {
            let ctx = sys::run(&["stat", "-c", "%C", &path], 3).map(|o| o.stdout.trim().to_string()).unwrap_or_default();
            let ty = ctx.split(':').nth(2).unwrap_or("").to_string();
            let bools = has_se.get_or_insert_with(|| sys::run(&["getsebool", "samba_enable_home_dirs", "samba_export_all_ro", "samba_export_all_rw"], 3).map(|o| o.stdout).unwrap_or_default());
            let on = |b: &str| bools.lines().any(|l| l.starts_with(b) && l.trim_end().ends_with("on"));
            let ok = on("samba_export_all_rw") || (!s.writable && on("samba_export_all_ro")) || ty == "samba_share_t" || ty == "public_content_rw_t" || (!s.writable && ty == "public_content_t") || (ty.starts_with("user_home") && on("samba_enable_home_dirs"));
            if !ok && !ty.is_empty() {
                let home_root = f.acc.users.iter().any(|u| u.home == path.trim_end_matches('/'));
                let fix = if home_root {
                    one("allow home shares", "allow sharing home folders", Op::SetSebool { name: "samba_enable_home_dirs".into() })
                } else if sys::which("semanage").is_some() {
                    one("fix the SELinux label", "label it samba_share_t", Op::SeLabel { path: path.clone() })
                } else {
                    one("fix the SELinux label", "label it samba_share_t (lost on a full relabel)", Op::SeLabel { path: path.clone() })
                };
                add(
                    Sev::Error,
                    format!("[{}]: SELinux keeps Samba out of {path}", s.name),
                    vec![format!("Its label is {ty}. SELinux lets smbd use only folders labeled samba_share_t (or home folders with samba_enable_home_dirs on)."), "Clients see the share but get \"access denied\" inside.".into()],
                    fix,
                );
            }
        }
    }
    if se_enforce == Some(true) && conf.find("homes").is_some() {
        let b = sys::run(&["getsebool", "samba_enable_home_dirs"], 3).map(|o| o.stdout).unwrap_or_default();
        if b.contains("off") {
            add(Sev::Warn, "SELinux blocks [homes]: samba_enable_home_dirs is off".into(), vec!["Users connecting to their home share get access denied.".into()], one("allow home shares", "turn it on", Op::SetSebool { name: "samba_enable_home_dirs".into() }));
        }
    }
    // AppArmor (Ubuntu, openSUSE)
    if fs::read_to_string("/sys/module/apparmor/parameters/enabled").is_ok_and(|s| s.trim() == "Y") {
        let prof = PathBuf::from("/etc/apparmor.d/usr.sbin.smbd");
        if prof.exists() && !PathBuf::from("/etc/apparmor.d/disable/usr.sbin.smbd").exists() {
            let txt = fs::read_to_string(&prof).unwrap_or_default();
            let complain = txt.contains("complain");
            add(
                Sev::Info,
                format!("AppArmor has a profile for smbd{}", if complain { " (complain mode: it only logs)" } else { "" }),
                vec![
                    "When enforced, smbd may only open folders the profile lists; Ubuntu adds share paths to /etc/apparmor.d/samba/smbd-shares when smbd starts.".into(),
                    "If a share gives \"access denied\" for no visible reason, look for apparmor=\"DENIED\" in `journalctl -k`.".into(),
                ],
                None,
            );
        }
    }

    // 7. Samba users: Unix accounts first (no root needed), then Samba passwords.
    let mut no_unix = std::collections::HashSet::new();
    for s in &shares {
        for u in &s.users {
            if u.starts_with(['@', '+', '&', '%']) || f.acc.user(u).is_some() || !no_unix.insert(u.clone()) {
                continue;
            }
            add(Sev::Error, format!("[{}] lets in {u}, but there's no Unix user {u}", s.name), vec!["Samba users must be Unix users first; add them in the users view (a), which can create one that can't log in to this machine.".into()], Some((format!("add {u}"), Fix::AddUser(u.clone()))));
        }
    }
    match f.users {
        None if smbd && f.live => add(Sev::Info, "Samba users weren't checked (reading them needs root)".into(), vec!["Samba keeps its own passwords: a Unix user without one can't log in.".into()], Some(("check them (sudo pdbedit -L -w)".into(), Fix::LoadUsers))),
        None => {}
        Some(us) => {
            let known = |n: &str| us.iter().any(|u| u.name == n);
            let mut asked = std::collections::HashSet::new();
            for s in &shares {
                for u in &s.users {
                    if u.starts_with(['@', '+', '&', '%']) || no_unix.contains(u) || !asked.insert(u.clone()) {
                        continue;
                    }
                    if !known(u) {
                        add(Sev::Error, format!("{u} has no Samba password: they can't open [{}]", s.name), vec!["Samba doesn't use the login password; each user needs `smbpasswd -a`.".into()], Some((format!("set a Samba password for {u}"), Fix::Password(u.clone()))));
                    } else if us.iter().any(|x| x.name == *u && x.disabled) {
                        add(Sev::Warn, format!("{u}'s Samba account is disabled: they can't open [{}]", s.name), vec![], one(&format!("enable {u}"), &format!("enable {u}"), Op::SambaUser { user: u.clone(), act: UserAct::Enable }));
                    }
                }
            }
            let needs_me = shares.iter().any(|s| !s.guest && s.users.is_empty() && !s.printable && !conf::is_special(&s.name));
            if needs_me && !known(f.me) && !asked.contains(f.me) {
                add(Sev::Warn, format!("You ({}) have no Samba password", f.me), vec!["Shares open to all users need one to log in from another machine.".into()], Some(("set your Samba password".into(), Fix::Password(f.me.to_string()))));
            }
        }
    }

    // 8. Client side
    if sys::which("mount.cifs").is_none() {
        add(Sev::Warn, "cifs-utils isn't installed: other machines' shares can't be mounted".into(), vec![format!("Install: {}", d.install_hint(Pkg::Cifs))], install_job(d, Pkg::Cifs, "install cifs-utils"));
    }
    if sys::which("smbclient").is_none() {
        add(Sev::Warn, "smbclient isn't installed: qshare can't list other machines' shares".into(), vec![format!("Install: {}", d.install_hint(Pkg::Client)), "You can still mount a share by typing its name.".into()], install_job(d, Pkg::Client, "install smbclient"));
    }
    for (mp, h) in f.health {
        let what = match h {
            Health::Hung => "doesn't answer (the server is up but the mount is stuck)",
            Health::Unreachable => "doesn't answer: its server is unreachable",
            _ => continue,
        };
        add(
            Sev::Error,
            format!("The mount {} {what}", sys::short(mp)),
            vec!["Programs that touch it (file managers, ls, df) hang. A lazy unmount detaches it now and cleans up when nothing uses it.".into()],
            one("lazy unmount", "lazy unmount", Op::Unmount { mp: mp.clone(), how: Umount::Lazy }),
        );
    }
    v.sort_by_key(|x| x.sev);
    v
}
