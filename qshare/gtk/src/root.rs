//! Carrying out core's plans from a window: your own steps directly, root steps through
//! `pkexec qshare-helper` (one request, so one password per change).

use qshare_core::{
    plan::{Op, Plan, Read, Request},
    sys::{self, Distro},
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const HELPER: &str = "/usr/local/libexec/qshare/qshare-helper";

pub fn helper_installed() -> bool {
    Path::new(HELPER).is_file()
}

/// Runs a plan: files of yours first (credentials), your own steps, then the root ones.
/// Blocking: call it off the main thread.
pub fn run(plan: &Plan, private: &[(PathBuf, String)], password: Option<String>, d: &Distro) -> Result<String, String> {
    for (p, text) in private {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            let _ = sys::set_mode(dir, 0o700);
        }
        sys::write_private(p, text).map_err(|e| format!("can't write {}: {e}", p.display()))?;
    }
    for op in plan.ops.iter().filter(|o| !o.root()) {
        for a in op.argvs(d).unwrap_or_default() {
            let refs: Vec<&str> = a.iter().map(|s| s.as_str()).collect();
            match sys::run(&refs, 60) {
                Some(o) if o.ok => {}
                Some(o) => return Err(format!("{}: {}", sys::shell(&a), o.stderr.trim())),
                None => return Err(format!("{} didn't run", a[0])),
            }
        }
    }
    let ops: Vec<Op> = plan.ops.iter().filter(|o| o.root()).cloned().collect();
    if ops.is_empty() {
        return Ok(String::new());
    }
    helper(&Request { ops, read: None, password })
}

pub fn read(r: Read) -> Result<String, String> {
    helper(&Request { ops: vec![], read: Some(r), password: None })
}

fn helper(req: &Request) -> Result<String, String> {
    if !helper_installed() {
        return Err(format!("{HELPER} isn't installed: run qshare's install.sh (it asks for sudo once to install it)"));
    }
    let json = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let mut cmd = if sys::is_root() { Command::new(HELPER) } else {
        let mut c = Command::new("pkexec");
        c.arg(HELPER);
        c
    };
    let mut ch = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("can't start pkexec: {e}"))?;
    if let Some(mut i) = ch.stdin.take() {
        i.write_all(json.as_bytes()).map_err(|e| e.to_string())?;
    }
    let o = ch.wait_with_output().map_err(|e| e.to_string())?;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    let err = String::from_utf8_lossy(&o.stderr);
    match o.status.code() {
        Some(0) => Ok(out),
        Some(126) => Err("cancelled: the password dialog was closed".into()),
        Some(127) if err.trim().is_empty() || err.contains("Not authorized") => Err("not allowed: polkit refused (is a polkit agent running? qshare in a terminal works without one)".into()),
        _ => Err(err.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("the helper failed").trim().trim_start_matches("qshare-helper: ").to_string()),
    }
}
