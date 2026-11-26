//! Finds what makes "open with" misbehave, and how to fix each one without root.

use crate::{
    edit::{Change, Op},
    xdg::{Db, DirKind, ListKind, ADDED, DEFAULT, REMOVED, SECTIONS},
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Sev {
    Error,
    Warn,
    Info,
}

#[derive(Clone, Debug)]
pub enum Fix {
    Files(Vec<Change>),
    /// Run a program (a desktop's own settings tool).
    Launch(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub sev: Sev,
    pub title: String,
    pub detail: Vec<String>,
    /// What the fix does, and the fix.
    pub fix: Option<(String, Fix)>,
}

fn owner_cmd(path: &str) -> Option<String> {
    let has = |c: &str| std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| d.join(c).is_file());
    if has("dpkg") {
        Some(format!("dpkg -S {path}"))
    } else if has("pacman") {
        Some(format!("pacman -Qo {path}"))
    } else if has("rpm") {
        Some(format!("rpm -qf {path}"))
    } else {
        None
    }
}

/// mimeinfo.cache as update-desktop-database writes it, for one applications dir.
pub fn cache_text(db: &Db, di: usize) -> String {
    let mut m: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for f in &db.dirs[di].files {
        for t in &f.mime {
            m.entry(t).or_default().insert(&f.id);
        }
    }
    let mut s = String::from("[MIME Cache]\n");
    for (t, ids) in m {
        s.push_str(&format!("{t}={};\n", ids.into_iter().collect::<Vec<_>>().join(";")));
    }
    s
}

pub fn run(db: &Db) -> Vec<Finding> {
    let mut out = vec![];
    let short = |p: &std::path::Path| db.env.short(p);
    let target = db.env.target();

    // 1. mimeapps.list entries naming apps that aren't installed.
    for (fi, f) in db.lists.iter().enumerate() {
        let mut missing: BTreeMap<&str, Vec<(usize, &str, usize)>> = BTreeMap::new();
        for s in [DEFAULT, ADDED] {
            for (ty, e) in &f.sec[s] {
                for a in &e.apps {
                    if !db.installed(a) {
                        missing.entry(a).or_default().push((s, ty, e.line));
                    }
                }
            }
        }
        for (app, mut uses) in missing {
            uses.sort_by_key(|u| (u.0, u.2));
            let defaults: Vec<&str> = uses.iter().filter(|u| u.0 == DEFAULT).map(|u| u.1).collect();
            let why = match db.app(app) {
                None => "isn't installed".to_string(),
                Some(a) if a.hidden => format!("is hidden (Hidden=true in {})", short(&a.path)),
                Some(a) if !a.try_exec_ok => format!("is unavailable (its TryExec program isn't installed: {})", short(&a.path)),
                Some(a) if a.broken() => format!("can't start ({} is missing)", a.program),
                Some(_) => "isn't an application".to_string(),
            };
            let mut detail: Vec<String> = uses.iter().take(8).map(|(s, ty, l)| format!("line {l}  [{}]  {ty}", SECTIONS[*s])).collect();
            if uses.len() > 8 {
                detail.push(format!("… and {} more", uses.len() - 8));
            }
            let user = matches!(f.kind, ListKind::User | ListKind::UserData);
            if user && !defaults.is_empty() {
                detail.push("Every program skips it and falls through to the next choice, so these types may open in something you didn't pick.".into());
            }
            let fix = user.then(|| (format!("remove {app} from {}", short(&f.path)), Fix::Files(vec![Change::Edit(f.path.clone(), vec![Op::DropApp { app: app.to_string() }])])));
            if !user {
                detail.push("A system file: harmless, programs skip the entry. Your own defaults override it.".into());
            }
            out.push(Finding {
                sev: if !user { Sev::Info } else if defaults.is_empty() { Sev::Warn } else { Sev::Error },
                title: format!("{} names {app}, which {why}", short(&f.path)),
                detail,
                fix,
            });
        }
        let _ = fi;
    }

    // 2. Desktop entries whose program is gone.
    // Types whose [Default Applications] name it (such a default is skipped now).
    let mut used: HashMap<&str, Vec<&str>> = HashMap::new();
    for f in &db.lists {
        for (ty, e) in &f.sec[DEFAULT] {
            for a in &e.apps {
                let v = used.entry(a.as_str()).or_default();
                if !v.contains(&ty.as_str()) {
                    v.push(ty);
                }
            }
        }
    }
    // An Exec-less entry that's hidden from menus and handles nothing is just an icon holder (qemu.desktop).
    for a in db.apps.iter().filter(|a| a.broken() && !(a.exec.is_empty() && a.no_display && a.mime.is_empty() && !used.contains_key(a.id.as_str()))) {
        let mut detail = if a.exec.is_empty() {
            vec![format!("{} has no Exec= line", short(&a.path))]
        } else {
            vec![format!("Exec={}", a.exec), format!("{} isn't on your PATH or doesn't exist", a.program)]
        };
        if let Some(ts) = used.get(a.id.as_str()) {
            detail.push(format!("It's set as the default for {} type{}, so those fall through to another app: {}", ts.len(), if ts.len() == 1 { "" } else { "s" }, ts.iter().take(4).copied().collect::<Vec<_>>().join(", ")));
        }
        let user = db.dirs[a.dir].kind == DirKind::User;
        let fix = if user {
            let mut ch = vec![Change::Remove(a.path.clone())];
            if db.lists.iter().any(|f| f.path == target) {
                ch.push(Change::Edit(target.clone(), vec![Op::DropApp { app: a.id.clone() }]));
            }
            Some((format!("move {} to the backup folder and drop it from your mimeapps.list", short(&a.path)), Fix::Files(ch)))
        } else {
            if let Some(c) = owner_cmd(&a.path.display().to_string()) {
                detail.push(format!("Likely left over by a package; see which: {c}"));
            }
            if used.contains_key(a.id.as_str()) {
                detail.push("Pick another default for those types in the main view.".into());
            }
            None
        };
        out.push(Finding {
            sev: if used.contains_key(a.id.as_str()) { Sev::Error } else { Sev::Warn },
            title: if a.exec.is_empty() { format!("{} ({}) can't start: no Exec= line", a.name, a.id) } else { format!("{} ({}) can't start: {} is missing", a.name, a.id, a.program) },
            detail,
            fix,
        });
    }

    // 3. Keys written twice: xdg-mime reads the first, GLib the last.
    for f in &db.lists {
        if f.dups.is_empty() {
            continue;
        }
        let user = matches!(f.kind, ListKind::User | ListKind::UserData);
        let mut detail: Vec<String> = f.dups.iter().take(8).map(|(s, k, ls)| format!("[{}] {k}  lines {}", SECTIONS[*s], ls.iter().map(|l| l.to_string()).collect::<Vec<_>>().join(", "))).collect();
        detail.push("xdg-open without a desktop (xdg-mime) uses the first line, GTK/GLib programs the last, so they can disagree.".into());
        out.push(Finding {
            sev: if user { Sev::Warn } else { Sev::Info },
            title: format!("{} sets {} type{} more than once", short(&f.path), f.dups.len(), if f.dups.len() == 1 { "" } else { "s" }),
            detail,
            fix: user.then(|| ("keep only the last line of each (the one qopenwith shows)".into(), Fix::Files(vec![Change::Edit(f.path.clone(), vec![Op::Dedupe])]))),
        });
    }

    // 4. Your default for a type is also in your [Removed Associations] for it.
    for f in db.lists.iter().filter(|f| matches!(f.kind, ListKind::User)) {
        for (ty, e) in &f.sec[DEFAULT] {
            let Some(r) = f.sec[REMOVED].get(ty) else { continue };
            let clash: Vec<&String> = e.apps.iter().filter(|a| r.apps.contains(a)).collect();
            if clash.is_empty() {
                continue;
            }
            let app = clash[0].clone();
            out.push(Finding {
                sev: Sev::Warn,
                title: format!("{ty}: {app} is both your default and removed, in {}", short(&f.path)),
                detail: vec![
                    format!("line {} [Default Applications], line {} [Removed Associations]", e.line, r.line),
                    "It still opens by default, but \"Open With\" menus hide it.".into(),
                ],
                fix: Some((format!("make {app} the default cleanly"), Fix::Files(vec![Change::Edit(f.path.clone(), vec![Op::SetDefault { keys: vec![e.key.clone()], app, assoc: true }])]))),
            });
        }
    }

    // 5. The same program installed twice (shows twice in "Open With").
    let mut by_name: BTreeMap<(String, String), Vec<&str>> = BTreeMap::new();
    for a in db.apps.iter().filter(|a| a.installed() && !a.no_display && !a.mime.is_empty()) {
        let prog = a.program.rsplit('/').next().unwrap_or("").to_string();
        by_name.entry((a.name.to_lowercase(), prog)).or_default().push(&a.id);
    }
    for ((_, _), ids) in by_name.into_iter().filter(|(_, v)| v.len() > 1) {
        let paths: Vec<String> = ids.iter().filter_map(|i| db.app(i)).map(|a| short(&a.path)).collect();
        out.push(Finding {
            sev: Sev::Info,
            title: format!("{} is installed as {} entries: {}", db.app_name(ids[0]), ids.len(), ids.join(", ")),
            detail: paths,
            fix: None,
        });
    }
    if let Some(n) = Some(db.shadowed.iter().filter(|(id, _)| db.app(id).is_some_and(|a| db.dirs[a.dir].kind == DirKind::User)).count()).filter(|&n| n > 0) {
        let list: Vec<String> = db
            .shadowed
            .iter()
            .filter(|(id, _)| db.app(id).is_some_and(|a| db.dirs[a.dir].kind == DirKind::User))
            .take(8)
            .map(|(id, p)| format!("{id}: yours hides {}", short(p)))
            .collect();
        out.push(Finding { sev: Sev::Info, title: format!("{n} of your own desktop entries override system ones"), detail: list, fix: None });
    }

    // 6. Stale mimeinfo.cache: GLib takes associations only from it, xdg-mime falls back to it.
    // Flatpak and Snap keep their own export caches; dirs outside XDG_DATA_DIRS aren't read.
    for (di, d) in db.dirs.iter().enumerate().filter(|(_, d)| d.in_env && matches!(d.kind, DirKind::User | DirKind::System)) {
        let has_mime = d.files.iter().any(|f| !f.mime.is_empty());
        let stale = match &d.cache {
            None => has_mime,
            Some(c) => {
                let missing = d.files.iter().any(|f| f.mime.iter().any(|t| !c.get(t).is_some_and(|v| v.contains(&f.id))));
                let extra = c.values().flatten().any(|id| !d.files.iter().any(|f| f.id == *id && !f.mime.is_empty()));
                missing || extra
            }
        };
        if !stale {
            continue;
        }
        let cache = d.path.join("mimeinfo.cache");
        let mut detail = vec![
            if d.cache.is_none() { "There's no mimeinfo.cache, but entries here declare file types.".into() } else { "It lists apps that are gone, or misses ones that were added.".into() },
            "GTK/GLib programs (file managers, gio, exo-open) learn which apps open what only from this cache, and xdg-mime falls back to it when no default is set. Apps missing from it don't show in \"Open With\".".into(),
        ];
        let fix = if d.kind == DirKind::User {
            Some((format!("rebuild {}", short(&cache)), Fix::Files(vec![Change::Write(cache.clone(), cache_text(db, di))])))
        } else {
            detail.push(format!("Rebuild it with: sudo update-desktop-database {}", d.path.display()));
            None
        };
        out.push(Finding { sev: if d.kind == DirKind::User { Sev::Warn } else { Sev::Info }, title: format!("{} is out of date", short(&cache)), detail, fix });
    }

    // 7. Flatpak/Snap apps the session doesn't know about.
    for d in db.dirs.iter().filter(|d| !d.in_env && !d.files.is_empty()) {
        let what = if d.kind == DirKind::Snap { "Snap" } else { "Flatpak" };
        out.push(Finding {
            sev: Sev::Warn,
            title: format!("{} {what} app{} visible to other programs", d.files.len(), if d.files.len() == 1 { " isn't" } else { "s aren't" }),
            detail: vec![
                format!("{} isn't in XDG_DATA_DIRS, so file managers and xdg-open don't see these apps.", short(d.path.parent().unwrap_or(&d.path))),
                format!("{what} adds it at login (/etc/profile.d); log out and back in after installing {what}."),
            ],
            fix: None,
        });
    }

    // 8. ~/.config/<desktop>-mimeapps.list beats ~/.config/mimeapps.list.
    for f in db.lists.iter().filter(|f| f.kind == ListKind::User && f.desktop.is_some()) {
        let n = f.sec[DEFAULT].len();
        if n == 0 {
            continue;
        }
        out.push(Finding {
            sev: Sev::Info,
            title: format!("{} overrides {} default{} for {}", short(&f.path), n, if n == 1 { "" } else { "s" }, db.env.desktop),
            detail: vec![
                "It comes before ~/.config/mimeapps.list for this desktop. When you change one of these types, qopenwith asks whether to change it there too.".into(),
            ],
            fix: None,
        });
    }

    // 9. Deprecated ~/.local/share/applications/mimeapps.list.
    for f in db.lists.iter().filter(|f| f.kind == ListKind::UserData) {
        let n: usize = f.sec.iter().map(|s| s.len()).sum();
        if n > 0 {
            out.push(Finding {
                sev: Sev::Info,
                title: format!("{} is a deprecated location ({n} entries)", short(&f.path)),
                detail: vec!["Old programs wrote here. ~/.config/mimeapps.list comes first, so its entries win; the rest still apply.".into()],
                fix: None,
            });
        }
    }

    // 10. XFCE: exo-open sends links to the Preferred Applications, not mimeapps.list.
    for (key, ty) in [("WebBrowser", "x-scheme-handler/https"), ("MailReader", "x-scheme-handler/mailto")] {
        let Some(h) = db.xfce.iter().find(|h| h.key == key) else { continue };
        let Some(def) = db.row(ty).and_then(|r| r.res.default.clone()) else { continue };
        if helper_matches(&h.value, &h.name, &def, &db.app_name(&def)) {
            continue;
        }
        out.push(Finding {
            sev: Sev::Warn,
            title: format!("XFCE opens {} with {}, not {}", if key == "WebBrowser" { "web links" } else { "mailto: links" }, h.name, db.app_name(&def)),
            detail: vec![
                format!("exo-open (what xdg-open runs on XFCE) uses {key}={} from XFCE's Default Applications, not {ty} from mimeapps.list.", h.value),
                "Pick the same app in XFCE's Default Applications (the fix opens it).".into(),
            ],
            fix: Some(("open XFCE's Default Applications".into(), Fix::Launch(vec!["xfce4-mime-settings".into()]))),
        });
    }

    out.sort_by_key(|f| f.sev);
    out
}

/// Does an XFCE helper ("firefox", "debian-sensible-browser") stand for this desktop app?
pub fn helper_matches(value: &str, name: &str, app_id: &str, app_name: &str) -> bool {
    let id = app_id.trim_end_matches(".desktop").to_lowercase();
    let v = value.to_lowercase();
    let n = name.to_lowercase();
    let an = app_name.to_lowercase();
    id == v || id.contains(&v) || v.contains(&id) || (!n.is_empty() && (an.contains(&n) || n.contains(&an))) || id.rsplit('.').next().is_some_and(|last| v.contains(last))
}
