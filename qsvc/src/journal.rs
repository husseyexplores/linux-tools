//! Live journal for one unit: a `journalctl -f -o json` child, parsed line by line on a thread.
//!
//! systemd has no D-Bus API for the journal; journalctl already handles rotation,
//! access rules (systemd-journal group) and user-unit matching, and it streams.

use crate::{bus::Scope, Ev};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read},
    process::{Child, Command, Stdio},
    sync::mpsc::Sender,
    thread,
};

/// Lines kept in memory per open journal.
pub const CAP: usize = 50_000;
/// History loaded when a journal opens.
pub const BACKLOG: usize = 2_000;

pub struct Line {
    pub prio: u8,
    /// Byte offset where the message starts (the prefix is time + identifier).
    pub msg_at: usize,
    pub text: String,
}

#[derive(Deserialize)]
struct Raw {
    #[serde(rename = "MESSAGE", default)]
    message: Value,
    #[serde(rename = "PRIORITY", default)]
    priority: Value,
    #[serde(rename = "__REALTIME_TIMESTAMP", default)]
    ts: Value,
    #[serde(rename = "SYSLOG_IDENTIFIER", default)]
    ident: Value,
    #[serde(rename = "_COMM", default)]
    comm: Value,
    #[serde(rename = "_PID", default)]
    pid: Value,
}

/// journalctl prints a field as a string, an array of bytes (binary data), or an
/// array of values (field set more than once). Take the first value as text.
fn field(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.iter().all(Value::is_u64) => {
            let bytes: Vec<u8> = a.iter().filter_map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok())).collect();
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        Value::Array(a) => a.first().and_then(field),
        _ => None,
    }
}

pub fn parse(json: &str, tz: &jiff::tz::TimeZone, out: &mut Vec<Line>) {
    let Ok(r) = serde_json::from_str::<Raw>(json) else { return };
    let prio = field(&r.priority).and_then(|p| p.parse().ok()).unwrap_or(6u8);
    let time = field(&r.ts)
        .and_then(|t| t.parse::<i64>().ok())
        .map(|us| crate::fmt::clock(us, tz))
        .unwrap_or_default();
    let ident = field(&r.ident).or_else(|| field(&r.comm)).unwrap_or_default();
    let prefix = match field(&r.pid) {
        Some(pid) => format!("{time} {ident}[{pid}]: "),
        None => format!("{time} {ident}: "),
    };
    let msg = field(&r.message).unwrap_or_default();
    let msg = msg.trim_end_matches('\n');
    for (i, part) in msg.split('\n').enumerate() {
        // Continuation lines are indented under the first one.
        let pre = if i == 0 { prefix.clone() } else { " ".repeat(prefix.chars().count()) };
        let msg_at = pre.len();
        let mut text = pre;
        // Tabs and control characters would corrupt the terminal grid.
        for c in part.chars() {
            match c {
                '\t' => text.push_str("    "),
                c if c.is_control() => text.push('�'),
                c => text.push(c),
            }
        }
        out.push(Line { prio, msg_at, text });
    }
}

pub struct Journal {
    pub scope: Scope,
    pub unit: String,
    pub lines: VecDeque<Line>,
    /// Lines dropped from the front so far (keeps filter indexes valid).
    pub dropped: usize,
    pub notes: Vec<String>,
    pub ended: bool,
    pub boot_only: bool,
    child: Option<Child>,
    pub gen: u64,
}

impl Journal {
    pub fn open(scope: Scope, unit: &str, boot_only: bool, gen: u64, tx: Sender<Ev>) -> Self {
        let mut j = Journal {
            scope,
            unit: unit.to_string(),
            lines: VecDeque::new(),
            dropped: 0,
            notes: vec![],
            ended: false,
            boot_only,
            child: None,
            gen,
        };
        let mut cmd = Command::new("journalctl");
        cmd.args(["--follow", "--output=json", "--no-pager", "--quiet"]);
        cmd.arg(format!("--lines={BACKLOG}"));
        if boot_only {
            cmd.arg("--boot");
        }
        match scope {
            Scope::System => cmd.arg(format!("--unit={unit}")),
            Scope::User => cmd.arg(format!("--user-unit={unit}")),
        };
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(out) = child.stdout.take() {
                    let tx = tx.clone();
                    thread::spawn(move || reader(out, gen, tx));
                }
                if let Some(mut err) = child.stderr.take() {
                    thread::spawn(move || {
                        let mut s = String::new();
                        let _ = err.read_to_string(&mut s);
                        let notes: Vec<String> = s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
                        if !notes.is_empty() {
                            let _ = tx.send(Ev::JNotes(gen, notes));
                        }
                    });
                }
                j.child = Some(child);
            }
            Err(e) => j.notes.push(format!("cannot run journalctl: {e}")),
        }
        j
    }

    pub fn push(&mut self, new: Vec<Line>) {
        self.lines.extend(new);
        while self.lines.len() > CAP {
            self.lines.pop_front();
            self.dropped += 1;
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.stop();
    }
}

fn reader(out: impl Read, gen: u64, tx: Sender<Ev>) {
    let tz = jiff::tz::TimeZone::system();
    let mut rd = BufReader::with_capacity(64 << 10, out);
    let mut buf = String::new();
    loop {
        // Batch whatever is already buffered into one event to keep redraws cheap.
        let mut batch = Vec::new();
        loop {
            buf.clear();
            match rd.read_line(&mut buf) {
                Ok(0) | Err(_) => {
                    if !batch.is_empty() {
                        let _ = tx.send(Ev::JLines(gen, batch));
                    }
                    let _ = tx.send(Ev::JEnd(gen));
                    return;
                }
                Ok(_) => parse(buf.trim_end(), &tz, &mut batch),
            }
            if rd.buffer().is_empty() || batch.len() >= 4096 {
                break;
            }
        }
        if tx.send(Ev::JLines(gen, batch)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fields() {
        let tz = jiff::tz::TimeZone::UTC;
        let mut out = vec![];
        parse(
            r#"{"MESSAGE":"hello\nworld","PRIORITY":"3","__REALTIME_TIMESTAMP":"1700000000000000","SYSLOG_IDENTIFIER":"sshd","_PID":"42"}"#,
            &tz,
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].prio, 3);
        assert_eq!(out[0].text, "Nov 14 22:13:20 sshd[42]: hello");
        assert_eq!(&out[0].text[out[0].msg_at..], "hello");
        assert!(out[1].text.ends_with("world"));
        assert_eq!(out[1].text.len(), out[0].msg_at + 5);
    }

    #[test]
    fn binary_and_control() {
        let tz = jiff::tz::TimeZone::UTC;
        let mut out = vec![];
        parse(r#"{"MESSAGE":[104,105,27,9,33],"_COMM":"x"}"#, &tz, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0].text[out[0].msg_at..], "hi�    !");
        parse("not json", &tz, &mut out);
        parse(r#"{"MESSAGE":null}"#, &tz, &mut out);
        assert_eq!(out.len(), 2);
    }
}
