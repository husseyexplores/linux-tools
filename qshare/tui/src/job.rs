//! Carries out core's plans in a terminal: every root step of a change becomes ONE
//! `sudo sh -c` (pkexec without sudo), run in the real terminal so sudo, smbpasswd and
//! mount.cifs ask for passwords themselves. qshare never sees them.

use qshare_core::{
    plan::{Plan, Read},
    service::SvcOp,
    sys::{self, Distro, Elevate},
};
use std::{
    fs,
    io::{self, BufRead, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

#[derive(Clone, Debug)]
pub enum After {
    Nothing,
    Conf,
    Users,
    UsersLoaded,
    Status,
    Fstab,
    Mounts,
    FwRules,
    Services,
    Doctor,
}

#[derive(Clone, Debug)]
pub enum Work {
    Plan(Plan),
    /// A root-only read; its output lands in `Done::out`.
    Read(Read),
    /// Commands on the terminal, one after the other (a root backup, then `sudo -e`).
    Edit(Vec<Vec<String>>),
    /// polkit refused a service action: the same as `sudo systemctl …`.
    SudoSvc(SvcOp),
}

#[derive(Clone, Debug)]
pub struct Job {
    pub label: String,
    pub work: Work,
    pub after: After,
    /// Temporary files (staged configs, credentials) removed once it ran or was cancelled.
    pub cleanup: Vec<PathBuf>,
    /// Files removed only when it worked (a removed entry's saved password).
    pub drop_after: Vec<PathBuf>,
    /// Lines run as you first (your own folders, your credentials file).
    pub user: String,
    /// The root part: one shell script.
    pub script: String,
    /// Files of yours written (mode 600, folder 700) right before it runs: a credentials
    /// file for mounting. Never written if you cancel.
    pub private: Vec<(PathBuf, String)>,
}

pub struct Done {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

impl Job {
    pub fn new(label: impl Into<String>, work: Work, after: After) -> Job {
        Job { label: label.into(), work, after, cleanup: vec![], drop_after: vec![], user: String::new(), script: String::new(), private: vec![] }
    }

    pub fn plan(p: Plan, after: After) -> Job {
        Job::new(p.label.clone(), Work::Plan(p), after)
    }

    /// Stages new files' contents and builds the scripts, so what's shown is exactly what runs.
    pub fn prepare(mut self, d: &Distro) -> io::Result<Job> {
        let Work::Plan(p) = &self.work else { return Ok(self) };
        let mut user = vec![];
        let mut root = vec![];
        for op in &p.ops {
            let staged = match op.contents() {
                Some(c) => {
                    let f = sys::scratch().join(format!("staged-{}-{}", sys::stamp(), self.cleanup.len()));
                    fs::write(&f, c)?;
                    // Root reads it from your private folder; nobody else can.
                    sys::set_mode(&f, 0o644)?;
                    self.cleanup.push(f.clone());
                    Some(f)
                }
                None => None,
            };
            let lines = op.shell(d, staged.as_deref());
            if op.root() {
                root.extend(lines);
            } else {
                user.extend(lines);
            }
        }
        if !user.is_empty() {
            self.user = format!("set -e\n{}", user.join("\n"));
        }
        if !root.is_empty() {
            self.script = format!("set -e\n{}", root.join("\n"));
        }
        Ok(self)
    }

    pub fn needs_root(&self) -> bool {
        !self.script.is_empty() || matches!(self.work, Work::Read(_) | Work::SudoSvc(_))
    }

    /// Must run on the terminal even when sudo wouldn't ask: something prompts itself.
    pub fn tty(&self) -> bool {
        match &self.work {
            Work::Plan(p) => p.interactive(),
            Work::Edit(_) => true,
            _ => false,
        }
    }

    /// The root command line.
    fn root_argv(&self, el: Elevate, quiet: bool) -> Vec<String> {
        let base = match &self.work {
            Work::Read(r) => r.argv(),
            Work::SudoSvc(s) => s.action.systemctl(&s.unit),
            _ => vec!["sh".into(), "-c".into(), self.script.clone()],
        };
        if quiet {
            el.quiet(&base)
        } else {
            el.wrap(&base)
        }
    }

    /// What the confirmation shows: every command, exactly.
    pub fn shown(&self, el: Elevate) -> Vec<String> {
        let mut v = vec![];
        for (p, _) in &self.private {
            v.push(format!("Writes {} (mode 600, only you can read it).", sys::short(&p.display().to_string())));
        }
        if !self.user.is_empty() {
            v.push("As you:".into());
            v.extend(self.user.lines().skip(1).map(|l| format!("$ {l}")));
        }
        match &self.work {
            Work::Plan(_) if !self.script.is_empty() => {
                let pre = el.wrap(&[]).join(" ");
                v.push(format!("As root, in one command ({} sh -c '…'):", if pre.is_empty() { "as root:" } else { &pre }));
                v.extend(self.script.lines().skip(1).map(|l| format!("$ {l}")));
            }
            Work::Read(_) | Work::SudoSvc(_) => v.push(format!("$ {}", sys::shell(&self.root_argv(el, false)))),
            Work::Edit(a) => v.extend(a.iter().map(|x| format!("$ {}", sys::shell(x)))),
            _ => {}
        }
        v
    }

    fn user_part(&self) -> Option<Done> {
        for (p, text) in &self.private {
            if let Some(d) = p.parent() {
                let _ = fs::create_dir_all(d);
                let _ = sys::set_mode(d, 0o700);
            }
            if let Err(e) = sys::write_private(p, text) {
                return Some(Done { ok: false, out: String::new(), err: format!("can't write {}: {e}", p.display()) });
            }
        }
        if self.user.is_empty() {
            return None;
        }
        match sys::run(&["sh", "-c", &self.user], 60) {
            Some(o) if o.ok => None,
            Some(o) => Some(Done { ok: false, out: String::new(), err: first(&o.stderr, "a step failed") }),
            None => Some(Done { ok: false, out: String::new(), err: "sh didn't run".into() }),
        }
    }
}

fn first(s: &str, or: &str) -> String {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(or).trim().to_string()
}

/// Runs inside the TUI, without a terminal: only when no password will be asked.
pub fn run_quiet(job: &Job, el: Elevate) -> Done {
    if let Some(d) = job.user_part() {
        return d;
    }
    if !job.needs_root() {
        return Done { ok: true, out: String::new(), err: String::new() };
    }
    let argv = job.root_argv(el, true);
    let refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
    match sys::run(&refs, 300) {
        Some(o) if o.ok => Done { ok: true, out: o.stdout, err: String::new() },
        Some(o) => Done { ok: false, out: o.stdout, err: format!("{}: {}", job.label, first(&o.stderr, &format!("exit {}", o.code.unwrap_or(-1)))) },
        None => Done { ok: false, out: String::new(), err: format!("{}: didn't finish", job.label) },
    }
}

/// Runs on the real terminal (the TUI is suspended): sudo, smbpasswd or mount.cifs may ask.
pub fn run_tty(job: &Job, el: Elevate) -> Done {
    println!("\x1b[1mqshare\x1b[0m: {}", job.label);
    for l in job.shown(el) {
        println!("\x1b[2m{l}\x1b[0m");
    }
    let _ = io::stdout().flush();
    if let Some(d) = job.user_part() {
        pause(&d.err);
        return d;
    }
    let argv = match &job.work {
        Work::Edit(a) => {
            for x in &a[..a.len().saturating_sub(1)] {
                if !Command::new(&x[0]).args(&x[1..]).status().is_ok_and(|s| s.success()) {
                    let err = format!("{} failed", sys::shell(x));
                    pause(&err);
                    return Done { ok: false, out: String::new(), err };
                }
            }
            a.last().cloned().unwrap_or_default()
        }
        _ if !job.needs_root() => return Done { ok: true, out: String::new(), err: String::new() },
        _ => job.root_argv(el, false),
    };
    let capture = matches!(job.work, Work::Read(_));
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]).stdin(Stdio::inherit()).stderr(Stdio::inherit());
    c.stdout(if capture { Stdio::piped() } else { Stdio::inherit() });
    match c.spawn().and_then(|ch| ch.wait_with_output()) {
        Ok(o) if o.status.success() => Done { ok: true, out: String::from_utf8_lossy(&o.stdout).into_owned(), err: String::new() },
        Ok(o) => {
            let err = format!("{}: failed (exit {})", job.label, o.status.code().unwrap_or(-1));
            pause(&err);
            Done { ok: false, out: String::new(), err }
        }
        Err(e) => {
            let err = format!("cannot run {}: {e}", argv[0]);
            pause(&err);
            Done { ok: false, out: String::new(), err }
        }
    }
}

fn pause(msg: &str) {
    println!("\x1b[31m{msg}\x1b[0m\nPress Enter to go back to qshare.");
    let _ = io::stdin().lock().read_line(&mut String::new());
}
