// Which address to serve on. Read from /proc (no subprocess, no netlink): local IPv4 addresses
// from /proc/net/fib_trie, mapped to interfaces and prefixes via /proc/net/route. The default
// pick is the address the kernel would use for the default route.

use std::net::{Ipv4Addr, UdpSocket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub virt: bool, // docker, VPN, bridge... not offered by default
}

fn is_virtual(name: &str) -> bool {
    const P: [&str; 14] =
        ["docker", "br-", "veth", "virbr", "vboxnet", "vmnet", "lxc", "lxd", "tailscale", "tun", "tap", "wg", "zt", "podman"];
    P.iter().any(|p| name.starts_with(p)) || name == "lo"
}

fn hex_ip(s: &str) -> Option<Ipv4Addr> {
    let v = u32::from_str_radix(s, 16).ok()?;
    // the kernel prints the address's in-memory u32, so its native bytes are network order
    Some(Ipv4Addr::from(v.to_ne_bytes()))
}

struct Route {
    iface: String,
    dest: u32,
    mask: u32,
}

fn routes() -> Vec<Route> {
    let mut out = Vec::new();
    let Some(t) = crate::config::read_limited(std::path::Path::new("/proc/net/route"), 1 << 20) else { return out };
    for line in t.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 8 {
            continue;
        }
        let (Some(d), Some(g), Some(m)) = (hex_ip(f[1]), hex_ip(f[2]), hex_ip(f[7])) else { continue };
        if g != Ipv4Addr::UNSPECIFIED || m == Ipv4Addr::UNSPECIFIED {
            continue; // only on-link subnets
        }
        out.push(Route { iface: f[0].to_string(), dest: u32::from(d), mask: u32::from(m) });
    }
    out
}

fn local_addrs() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let Some(t) = crate::config::read_limited(std::path::Path::new("/proc/net/fib_trie"), 4 << 20) else { return out };
    let mut last: Option<Ipv4Addr> = None;
    for line in t.lines() {
        let l = line.trim();
        if let Some(ip) = l.strip_prefix("|-- ") {
            last = ip.parse().ok();
        } else if l.starts_with("/32 host LOCAL") {
            if let Some(ip) = last {
                if !ip.is_loopback() && !out.contains(&ip) {
                    out.push(ip);
                }
            }
        }
    }
    out
}

pub fn interfaces() -> Vec<Iface> {
    let rs = routes();
    let mut out = Vec::new();
    for ip in local_addrs() {
        let v = u32::from(ip);
        let best = rs.iter().filter(|r| v & r.mask == r.dest).max_by_key(|r| r.mask.count_ones());
        if let Some(r) = best {
            out.push(Iface { name: r.iface.clone(), ip, prefix: r.mask.count_ones() as u8, virt: is_virtual(&r.iface) });
        }
    }
    out.sort_by_key(|i| i.virt);
    out
}

/// The local address of the default route (a "connected" UDP socket sends nothing).
fn default_ip() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?; // TEST-NET-1, never actually reached
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v) if !v.is_unspecified() => Some(v),
        _ => None,
    }
}

/// `want`: interface name or address from the config (empty = automatic).
pub fn pick(list: &[Iface], want: &str) -> Option<Iface> {
    if !want.is_empty() {
        if let Some(i) = list.iter().find(|i| i.name == want || i.ip.to_string() == want) {
            return Some(i.clone());
        }
    }
    if let Some(d) = default_ip() {
        if let Some(i) = list.iter().find(|i| i.ip == d && !i.virt) {
            return Some(i.clone());
        }
    }
    list.iter().find(|i| !i.virt).or(list.first()).cloned()
}

#[derive(Debug, Clone, Default)]
pub struct Wifi {
    pub ssid: String,
    pub open: Option<bool>, // Some(true) = no encryption
}

pub fn is_wireless(iface: &str) -> bool {
    !iface.contains('/') && std::path::Path::new(&format!("/sys/class/net/{iface}/wireless")).exists()
}

fn run(prog: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Split an nmcli terse line on ':' that isn't escaped as "\:".
fn nm_fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in line.chars() {
        if esc {
            out.last_mut().unwrap().push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == ':' {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    out
}

fn strip_ansi(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            o.push(c);
        }
    }
    o
}

/// Wi-Fi name and whether it's unencrypted: NetworkManager first, then iwd (Omarchy).
/// Slow-ish (tens of ms), so it runs on a background thread.
pub fn wifi_info(iface: &str) -> Option<Wifi> {
    if !is_wireless(iface) {
        return None;
    }
    if let Some(t) = run("nmcli", &["-t", "-f", "ACTIVE,SSID,SECURITY,DEVICE", "device", "wifi", "list", "--rescan", "no"]) {
        for line in t.lines() {
            let f = nm_fields(line);
            if f.len() >= 4 && f[0] == "yes" && f[3] == iface {
                let sec = f[2].trim();
                return Some(Wifi { ssid: f[1].clone(), open: Some(sec.is_empty() || sec == "--") });
            }
        }
    }
    if let Some(t) = run("iwctl", &["station", iface, "show"]) {
        let t = strip_ansi(&t);
        for line in t.lines() {
            let l = line.trim();
            if let Some(rest) = l.strip_prefix("Connected network") {
                let ssid = rest.trim().to_string();
                if ssid.is_empty() {
                    continue;
                }
                let mut open = None;
                if let Some(k) = run("iwctl", &["known-networks", "list"]) {
                    for kl in strip_ansi(&k).lines() {
                        let kl = kl.trim();
                        if let Some(r) = kl.strip_prefix(ssid.as_str()) {
                            let sec = r.split_whitespace().next().unwrap_or("");
                            if !sec.is_empty() {
                                open = Some(sec == "open");
                            }
                        }
                    }
                }
                return Some(Wifi { ssid, open });
            }
        }
    }
    None
}

/// ufw is turned on (Omarchy does this, with incoming connections denied).
pub fn ufw_enabled() -> bool {
    crate::config::read_limited(std::path::Path::new("/etc/ufw/ufw.conf"), 64 << 10)
        .is_some_and(|t| t.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes")))
}

pub fn hostname() -> String {
    crate::config::read_limited(std::path::Path::new("/proc/sys/kernel/hostname"), 256)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "this computer".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hex_ips() {
        assert_eq!(hex_ip("0101A8C0"), Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(hex_ip("00FFFFFF"), Some(Ipv4Addr::new(255, 255, 255, 0)));
    }
    #[test]
    fn nm() {
        assert_eq!(nm_fields(r"yes:My\:Net:WPA2:wlan0"), vec!["yes", "My:Net", "WPA2", "wlan0"]);
    }
}
