use crate::{
    app::{has_smbd, App, FKind, Form, Mode, View, VIEWS},
    theme::Theme,
};
use qshare_core::{client::Health, conf, doctor::Sev, server::PathState, sys};
use ratatui::{
    layout::{Constraint::*, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, Wrap},
    Frame,
};

fn panel<'a>(t: &Theme, title: String, focused: bool) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if focused { t.accent().remove_modifier(Modifier::BOLD) } else { t.border() })
        .title(Span::styled(format!(" {title} "), t.accent()))
}

fn keys_line<'a>(t: &Theme, keys: &[(&'a str, &'a str)]) -> Line<'a> {
    let mut v = vec![];
    for (i, (k, d)) in keys.iter().enumerate() {
        if i > 0 {
            v.push(Span::raw("  "));
        }
        v.push(Span::styled(*k, t.accent()));
        v.push(Span::styled(format!(" {d}"), t.dim()));
    }
    Line::from(v)
}

/// First and visible rows for a list of `n` with `sel` selected, `h` tall.
fn window(sel: usize, n: usize, h: usize) -> std::ops::Range<usize> {
    if h == 0 {
        return 0..0;
    }
    let off = (sel + 1).saturating_sub(h).min(n.saturating_sub(h));
    off..(off + h).min(n)
}

fn sel_row<'a>(r: Row<'a>, sel: bool, focused: bool, t: &Theme) -> Row<'a> {
    if sel && focused {
        r.style(t.sel())
    } else if sel {
        r.style(Style::new().add_modifier(Modifier::BOLD))
    } else {
        r
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let t = Theme { mono: app.mono };
    let [head, body, foot] = Layout::vertical([Length(1), Min(3), Length(1)]).areas(f.area());
    header(f, head, app, &t);
    match app.view {
        View::Shares => shares(f, body, app, &t),
        View::Users => users(f, body, app, &t),
        View::Status => status(f, body, app, &t),
        View::Doctor => doctor(f, body, app, &t),
        View::Network => network(f, body, app, &t),
        View::Mounts => mounts(f, body, app, &t),
    }
    footer(f, foot, app, &t);
    match &app.mode {
        Mode::Help => help(f, &t),
        Mode::Confirm { title, lines, .. } => {
            let mut v: Vec<Line> = lines
                .iter()
                .map(|l| {
                    if let Some(c) = l.strip_prefix("$ ") {
                        Line::from(vec![Span::styled("$ ", t.dim()), Span::styled(c.to_string(), t.warn())])
                    } else if let Some(d) = l.strip_prefix('\t') {
                        let st = if d.starts_with("+ ") { t.ok() } else if d.starts_with("- ") { t.bad().remove_modifier(Modifier::BOLD) } else { t.dim() };
                        Line::from(Span::styled(format!("  {d}"), st))
                    } else if l.starts_with("As root") || l.starts_with("As you") {
                        Line::from(Span::styled(l.clone(), t.dim().add_modifier(Modifier::BOLD)))
                    } else {
                        Line::from(l.clone())
                    }
                })
                .collect();
            // Too long for the screen: keep the start and the end (the commands).
            let room = f.area().height.saturating_sub(6) as usize;
            if v.len() > room && room > 6 {
                let cut = v.len() - room + 1;
                let mid = room / 3;
                v.splice(mid..mid + cut, [Line::from(Span::styled(format!("  … {cut} more lines"), t.dim()))]);
            }
            v.push(Line::from(""));
            v.push(keys_line(&t, &[("y", "yes"), ("n", "no")]));
            dialog(f, &t, title, v);
        }
        Mode::SudoAsk { op, why } => {
            let cmd = sys::shell(&app.el.wrap(&op.action.systemctl(&op.unit)));
            let v = vec![
                Line::from(format!("polkit didn't allow {} {}: {why}", op.action.verb(), op.unit)),
                Line::from(""),
                Line::from(vec![Span::styled("$ ", t.dim()), Span::styled(cmd, t.warn())]),
                Line::from(""),
                keys_line(&t, &[("y", "do it with sudo"), ("S", "restart qshare under sudo (last resort)"), ("n", "cancel")]),
            ];
            dialog(f, &t, "Not allowed", v);
        }
        Mode::Form(fm) => form(f, &t, fm),
        Mode::Check { user, items, sel } => {
            let mut v = vec![Line::from(Span::styled(format!("Shares {user} can open"), t.dim()))];
            for (i, it) in items.iter().enumerate() {
                let mark = if it.on { "[x]" } else { "[ ]" };
                let mut l = vec![Span::styled(format!("{mark} "), if it.on { t.ok() } else { t.dim() }), Span::raw(it.share.clone())];
                if let Some(r) = &it.locked {
                    l.push(Span::styled(format!("   {r}"), t.dim()));
                } else if it.on != it.was {
                    l.push(Span::styled("   changed", t.warn()));
                }
                let mut line = Line::from(l);
                if i == *sel {
                    line = line.style(t.sel());
                }
                v.push(line);
            }
            v.push(Line::from(""));
            v.push(Line::from(Span::styled("A share with no user list is open to every Samba user; unticking one there lists the others.", t.dim())));
            v.push(keys_line(&t, &[("Space", "toggle"), ("⏎", "save"), ("Esc", "cancel")]));
            dialog(f, &t, "access", v);
        }
        Mode::Text { title, lines, off } => {
            let area = centered(f.area(), f.area().width.saturating_sub(6).min(110), f.area().height.saturating_sub(4));
            f.render_widget(Clear, area);
            let v: Vec<Line> = lines.iter().skip(*off).map(|l| Line::from(l.clone())).collect();
            f.render_widget(Paragraph::new(v).block(panel(&t, format!("{title}  (↑↓ scroll · Esc close)"), true)), area);
        }
        Mode::Normal => {}
    }
}

fn header(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let mut v = vec![Span::styled(" qshare ", t.accent()), Span::raw(" ")];
    for (i, vw) in VIEWS.iter().enumerate() {
        if i == 4 {
            v.push(Span::styled("│", t.dim()));
        }
        let on = *vw == app.view;
        v.push(Span::styled(format!(" {} {} ", i + 1, vw.name()), if on { t.sel().add_modifier(Modifier::BOLD) } else { t.dim() }));
    }
    let left = Line::from(v);
    let lw = left.width() as u16;
    f.render_widget(Paragraph::new(left), area);
    let mut r = vec![];
    if let Some(u) = app.units.first() {
        if !has_smbd() {
            r.push(Span::styled("Samba not installed", t.warn()));
        } else if u.running() {
            r.push(Span::styled("● ", t.ok()));
            r.push(Span::styled(format!("{} running", u.name.trim_end_matches(".service")), t.dim()));
        } else {
            r.push(Span::styled("● ", t.bad()));
            r.push(Span::styled(format!("{} {}", u.name.trim_end_matches(".service"), if u.active.is_empty() { "?" } else { &u.active }), t.dim()));
        }
    }
    if sys::is_root() {
        r.push(Span::styled(" · running as root: mounts belong to root, ~ is /root", t.warn()));
    }
    r.push(Span::styled(format!(" · {} · {} ", app.distro.label(), app.me), t.dim()));
    if !app.live {
        r.push(Span::styled("· test config ", t.warn()));
    }
    let line = Line::from(r).right_aligned();
    if area.width >= lw + line.width() as u16 + 2 {
        f.render_widget(Paragraph::new(line), area);
    }
}

fn split(body: Rect, wide: u16) -> (Rect, Rect) {
    if body.width >= wide {
        let [a, b] = Layout::horizontal([Percentage(55), Percentage(45)]).areas(body);
        (a, b)
    } else {
        let [a, b] = Layout::vertical([Percentage(55), Percentage(45)]).areas(body);
        (a, b)
    }
}

fn pmark(t: &Theme, p: &PathState) -> Span<'static> {
    match p {
        PathState::Ok => Span::styled("✓", t.ok()),
        PathState::Missing | PathState::Unmounted(_) | PathState::NotDir => Span::styled("✗", t.bad()),
        PathState::Denied(..) => Span::styled("!", t.warn()),
    }
}

fn pwords(p: &PathState) -> String {
    match p {
        PathState::Ok => "folder reachable".into(),
        PathState::Missing => "folder doesn't exist".into(),
        PathState::Unmounted(at) => format!("folder doesn't exist: drive not mounted (nothing below {at})"),
        PathState::NotDir => "not a folder".into(),
        PathState::Denied(d, w, need) => format!("{w} lacks {need} on {d}"),
    }
}

fn who(s: &conf::Share) -> String {
    let mut w = vec![];
    if s.guest {
        w.push("guests".to_string());
    }
    if s.users.is_empty() {
        if !s.guest {
            w.push("all users".into());
        }
    } else {
        w.push(s.users.join(", "));
    }
    w.join(" + ")
}

fn shares(f: &mut Frame, body: Rect, app: &mut App, t: &Theme) {
    let (la, ra) = split(body, 120);
    let block = panel(t, format!("shares in {}", sys::short(&app.conf_path.display().to_string())), true);
    let inner = block.inner(la);
    f.render_widget(block, la);
    if let Some(e) = &app.conf_err {
        let mut v = vec![Line::from(Span::styled(e.clone(), t.warn()))];
        if !has_smbd() {
            v.push(Line::from(Span::styled(format!("Samba isn't installed: {}", app.distro.install_hint(sys::Pkg::Server)), t.dim())));
        }
        f.render_widget(Paragraph::new(v).wrap(Wrap { trim: false }), inner);
    } else if app.shares.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("No shares yet: a adds one.", t.dim())), inner);
    }
    let h = inner.height.saturating_sub(1) as usize;
    app.list_h = h;
    let sel = app.cur();
    let rows: Vec<Row> = window(sel, app.shares.len(), h)
        .map(|i| {
            let s = &app.shares[i];
            let special = conf::is_special(&s.name) || s.printable;
            let ps = app.pstate.get(i).cloned().unwrap_or(PathState::Ok);
            let name_st = if special { t.dim() } else { Style::new() };
            let r = Row::new(vec![
                Cell::from(if special { Span::raw(" ") } else { pmark(t, &ps) }),
                Cell::from(Span::styled(format!("{}{}", s.name, if s.browseable { "" } else { " ⁻" }), name_st)),
                Cell::from(Span::styled(s.path.as_deref().map(sys::short).unwrap_or_else(|| "—".into()), if i == sel { Style::new() } else { t.dim() })),
                Cell::from(Span::styled(if s.printable { "print" } else if s.writable { "rw" } else { "ro" }, if s.writable { t.warn() } else { t.dim() })),
                Cell::from(Span::styled(who(s), if s.guest { t.magenta() } else { Style::new() })),
            ]);
            sel_row(r, i == sel, true, t)
        })
        .collect();
    if !app.shares.is_empty() {
        let tb = Table::new(rows, [Length(1), Percentage(25), Percentage(42), Length(5), Fill(1)]).header(Row::new(vec!["", "share", "folder", "", "who"]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1);
        f.render_widget(tb, inner);
    }

    // Details
    let Some(s) = app.shares.get(sel).cloned() else {
        f.render_widget(panel(t, "details".into(), false), ra);
        return;
    };
    let block = panel(t, format!("[{}]", s.name), false);
    let inner = block.inner(ra);
    f.render_widget(block, ra);
    let mut v = vec![];
    if !s.comment.is_empty() {
        v.push(Line::from(Span::styled(s.comment.clone(), Style::new().add_modifier(Modifier::ITALIC))));
    }
    let ps = app.pstate.get(sel).cloned().unwrap_or(PathState::Ok);
    if !conf::is_special(&s.name) && !s.printable {
        v.push(Line::from(vec![pmark(t, &ps), Span::raw(" "), Span::raw(s.path.clone().unwrap_or_default()), Span::styled(format!("  {}", pwords(&ps)), if ps == PathState::Ok { t.dim() } else { t.warn() })]));
    }
    let lines = [
        ("access", if s.writable { "read and write".to_string() } else { "read only".to_string() }),
        ("who", who(&s)),
        ("listed", if s.browseable { "yes".to_string() } else { "no (hidden, reachable by name)".to_string() }),
    ];
    for (k, val) in lines {
        v.push(Line::from(vec![Span::styled(format!("{k:<8}"), t.dim()), Span::raw(val)]));
    }
    if let Some(st) = &app.status {
        let n = st.sessions.iter().filter(|x| x.shares.iter().any(|y| y.eq_ignore_ascii_case(&s.name))).count();
        if n > 0 {
            v.push(Line::from(vec![Span::styled("open by ", t.dim()), Span::styled(format!("{n} client{}", if n == 1 { "" } else { "s" }), t.info())]));
        }
    }
    let host = nix::unistd::gethostname().ok().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    v.push(Line::from(vec![Span::styled("from    ", t.dim()), Span::raw(format!("\\\\{host}\\{}   smb://{}/{}", s.name, host.to_lowercase(), s.name))]));
    v.push(Line::from(""));
    v.push(Line::from(Span::styled(format!("smb.conf, line {}", app.conf.secs[s.sec].head + 1), t.dim().add_modifier(Modifier::BOLD))));
    let others: Vec<String> = app.conf.others(s.sec).iter().map(|p| p.norm.clone()).collect();
    for p in &app.conf.secs[s.sec].params {
        let other = others.contains(&p.norm);
        v.push(Line::from(vec![Span::styled(format!("  {} = ", p.key), t.dim()), Span::styled(p.value.clone(), if other { t.info() } else { Style::new() })]));
    }
    if !others.is_empty() {
        v.push(Line::from(Span::styled("  (blue: options qshare keeps as they are)", t.dim())));
    }
    f.render_widget(Paragraph::new(v).wrap(Wrap { trim: false }), inner);
}

fn users(f: &mut Frame, body: Rect, app: &mut App, t: &Theme) {
    let (la, ra) = split(body, 120);
    let block = panel(t, "Samba users".into(), true);
    let inner = block.inner(la);
    f.render_widget(block, la);
    let Some(us) = app.users.clone() else {
        let mut v = vec![Line::from(Span::styled(if app.users_note.is_empty() { "…".to_string() } else { app.users_note.clone() }, t.warn()))];
        v.push(Line::from(""));
        v.push(Line::from(Span::styled("Samba keeps its own passwords, apart from the login password: a user needs one (a) to open shares from another machine.", t.dim())));
        f.render_widget(Paragraph::new(v).wrap(Wrap { trim: false }), inner);
        return;
    };
    if us.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("No Samba users: a adds one (you, most likely).", t.dim())), inner);
    }
    let h = inner.height.saturating_sub(1) as usize;
    app.list_h = h;
    let sel = app.cur();
    let rows: Vec<Row> = window(sel, us.len(), h)
        .map(|i| {
            let u = &us[i];
            let unix = app.acc.user(&u.name).is_some();
            let n = app.shares.iter().filter(|s| !s.printable && !conf::is_special(&s.name) && (s.users.is_empty() && !s.guest || s.users.contains(&u.name))).count();
            let state = if u.disabled { Span::styled("disabled", t.bad()) } else if u.no_password { Span::styled("no password", t.warn()) } else if !unix { Span::styled("no Unix user", t.warn()) } else { Span::styled("enabled", t.ok()) };
            sel_row(Row::new(vec![Cell::from(u.name.clone()), Cell::from(Span::styled(u.uid.clone(), t.dim())), Cell::from(state), Cell::from(Span::styled(format!("{n} share{}", if n == 1 { "" } else { "s" }), t.dim()))]), i == sel, true, t)
        })
        .collect();
    if !us.is_empty() {
        f.render_widget(Table::new(rows, [Percentage(35), Length(7), Length(14), Fill(1)]).header(Row::new(vec!["user", "uid", "", "access"]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1), inner);
    }
    let Some(u) = us.get(sel) else {
        f.render_widget(panel(t, "access".into(), false), ra);
        return;
    };
    let block = panel(t, format!("{} can open", u.name), false);
    let inner = block.inner(ra);
    f.render_widget(block, ra);
    let mut v = vec![];
    for s in app.shares.iter().filter(|s| !s.printable && !s.name.eq_ignore_ascii_case("print$")) {
        let (ok, why) = if s.name.eq_ignore_ascii_case("homes") {
            (true, "their own home folder".to_string())
        } else if s.users.iter().any(|x| x == &u.name) {
            (true, "listed".into())
        } else if let Some(g) = s.users.iter().find_map(|x| x.strip_prefix('@').filter(|g| app.acc.in_group(&u.name, g))) {
            (true, format!("via @{g}"))
        } else if s.users.is_empty() {
            (true, "open to every user".into())
        } else {
            (false, String::new())
        };
        v.push(Line::from(vec![Span::styled(if ok { "✓ " } else { "  " }, t.ok()), Span::styled(s.name.clone(), if ok { Style::new() } else { t.dim() }), Span::styled(format!("  {why}"), t.dim())]));
    }
    v.push(Line::from(""));
    v.push(Line::from(Span::styled("⏎ change which shares", t.dim())));
    f.render_widget(Paragraph::new(v), inner);
}

fn status(f: &mut Frame, body: Rect, app: &mut App, t: &Theme) {
    let svcs: Vec<_> = app.svc_rows().into_iter().cloned().collect();
    let sel = app.cur();
    let [sa, ca, fa] = Layout::vertical([Length(svcs.len() as u16 + 3), Percentage(50), Fill(1)]).areas(body);
    let block = panel(t, "services".into(), sel < svcs.len());
    let inner = block.inner(sa);
    f.render_widget(block, sa);
    let rows: Vec<Row> = svcs
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let st = if u.running() { t.ok() } else if u.active == "failed" { t.bad() } else { t.dim() };
            sel_row(
                Row::new(vec![
                    Cell::from(Span::styled("●", st)),
                    Cell::from(u.name.clone()),
                    Cell::from(Span::styled(u.active.clone(), st)),
                    Cell::from(Span::styled(u.enabled.clone(), if u.is_enabled() { t.ok() } else { t.dim() })),
                    Cell::from(Span::styled(u.what, t.dim())),
                ]),
                i == sel,
                true,
                t,
            )
        })
        .collect();
    f.render_widget(Table::new(rows, [Length(1), Length(20), Length(10), Length(10), Fill(1)]).header(Row::new(vec!["", "unit", "state", "at boot", ""]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1), inner);
    if svcs.is_empty() {
        f.render_widget(Paragraph::new(Span::styled(format!("No Samba services: {}", app.distro.install_hint(sys::Pkg::Server)), t.warn())), inner);
    }

    let block = panel(t, "connected".into(), sel >= svcs.len());
    let inner = block.inner(ca);
    f.render_widget(block, ca);
    app.list_h = inner.height.saturating_sub(1) as usize;
    match &app.status {
        None => f.render_widget(Paragraph::new(Span::styled(if app.status_note.is_empty() { "…".to_string() } else { app.status_note.clone() }, t.warn())).wrap(Wrap { trim: false }), inner),
        Some(st) if st.sessions.is_empty() => f.render_widget(Paragraph::new(Span::styled("Nobody is connected.", t.dim())), inner),
        Some(st) => {
            let h = inner.height.saturating_sub(1) as usize;
            let si = sel.saturating_sub(svcs.len());
            let rows: Vec<Row> = window(si, st.sessions.len(), h)
                .map(|i| {
                    let s = &st.sessions[i];
                    sel_row(
                        Row::new(vec![
                            Cell::from(s.ip.clone()),
                            Cell::from(Span::styled(if s.machine == s.ip { String::new() } else { s.machine.clone() }, t.dim())),
                            Cell::from(s.user.clone()),
                            Cell::from(s.shares.join(", ")),
                            Cell::from(Span::styled(s.proto.clone(), t.dim())),
                            Cell::from(Span::styled(s.pid.clone(), t.dim())),
                        ]),
                        sel >= svcs.len() && i == si,
                        true,
                        t,
                    )
                })
                .collect();
            f.render_widget(Table::new(rows, [Length(16), Length(16), Length(12), Fill(1), Length(8), Length(8)]).header(Row::new(vec!["client", "name", "user", "shares", "protocol", "pid"]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1), inner);
        }
    }
    let nfiles = app.status.as_ref().map(|s| s.files.len()).unwrap_or(0);
    let block = panel(t, format!("open files ({nfiles})"), false);
    let inner = block.inner(fa);
    f.render_widget(block, fa);
    if let Some(st) = &app.status {
        let rows: Vec<Row> = st
            .files
            .iter()
            .take(inner.height.saturating_sub(1) as usize)
            .map(|x| {
                let who = st.sessions.iter().find(|s| s.pid == x.pid).map(|s| format!("{} {}", s.user, s.ip)).unwrap_or_else(|| x.pid.clone());
                Row::new(vec![Cell::from(format!("{}/{}", sys::short(&x.share), x.name)), Cell::from(Span::styled(x.rw.clone(), t.dim())), Cell::from(Span::styled(x.lock.clone(), t.dim())), Cell::from(Span::styled(who, t.dim()))])
            })
            .collect();
        f.render_widget(Table::new(rows, [Fill(1), Length(6), Length(12), Length(24)]).header(Row::new(vec!["file", "", "lock", "by"]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1), inner);
    }
}

pub fn sev_mark(t: &Theme, s: Sev) -> Span<'static> {
    match s {
        Sev::Error => Span::styled("✗", t.bad()),
        Sev::Warn => Span::styled("!", t.warn()),
        Sev::Info => Span::styled("i", t.info()),
    }
}

fn doctor(f: &mut Frame, body: Rect, app: &mut App, t: &Theme) {
    let n = |s: Sev| app.findings.iter().filter(|f| f.sev == s).count();
    let title = if app.doctor_due { "checking…".to_string() } else { format!("{} problems · {} warnings · {} notes", n(Sev::Error), n(Sev::Warn), n(Sev::Info)) };
    let [la, da] = Layout::vertical([Min(5), Length(12)]).areas(body);
    let block = panel(t, title, true);
    let inner = block.inner(la);
    f.render_widget(block, la);
    if app.findings.is_empty() && !app.doctor_due {
        f.render_widget(Paragraph::new(Span::styled("All good: Samba, its config, the firewall and every share folder check out.", t.ok())), inner);
    }
    let h = inner.height as usize;
    app.list_h = h;
    let sel = app.cur();
    let rows: Vec<Row> = window(sel, app.findings.len(), h)
        .map(|i| {
            let x = &app.findings[i];
            sel_row(Row::new(vec![Cell::from(sev_mark(t, x.sev)), Cell::from(x.title.clone()), Cell::from(Span::styled(if x.fix.is_some() { "fix" } else { "" }, t.ok()))]), i == sel, true, t)
        })
        .collect();
    f.render_widget(Table::new(rows, [Length(1), Fill(1), Length(3)]).column_spacing(1), inner);
    let Some(x) = app.findings.get(sel) else {
        f.render_widget(panel(t, "details".into(), false), da);
        return;
    };
    let mut lines: Vec<Line> = x.detail.iter().map(|d| Line::from(d.clone())).collect();
    match &x.fix {
        Some((l, _)) => lines.push(Line::from(vec![Span::styled("fix: ", t.ok()), Span::raw(l.clone()), Span::styled("   ⏎ apply (shows the commands first)", t.dim())])),
        None => lines.push(Line::from(Span::styled("no automatic fix", t.dim()))),
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(t, "details".into(), false)), da);
}

fn network(f: &mut Frame, body: Rect, app: &mut App, t: &Theme) {
    let (la, ra) = split(body, 110);
    let scanning = if app.scanning.is_empty() { String::new() } else { format!(" · scanning {}…", app.scanning.iter().copied().collect::<Vec<_>>().join(", ")) };
    let block = panel(t, format!("servers{scanning}"), !app.hfocus);
    let inner = block.inner(la);
    f.render_widget(block, la);
    if app.hosts.is_empty() {
        let msg = if app.scanning.is_empty() { "Nothing answered. a adds a server by name or IP; s scans again." } else { "Looking (WS-Discovery, NetBIOS, mDNS)…" };
        f.render_widget(Paragraph::new(Span::styled(msg, t.dim())), inner);
    }
    let h = inner.height.saturating_sub(1) as usize;
    app.list_h = h;
    let sel = app.cur();
    let rows: Vec<Row> = window(sel, app.hosts.len(), h)
        .map(|i| {
            let x = &app.hosts[i];
            let mut via = x.via.join(" ");
            if x.local {
                via.push_str(" · this computer");
            }
            let n = match app.rshares.get(&x.addr) {
                Some(Ok(v)) => format!("{} shares", v.iter().filter(|s| s.kind == "Disk").count()),
                Some(Err(_)) => "!".into(),
                None if app.listing.contains(&x.addr) => "…".into(),
                None => String::new(),
            };
            sel_row(Row::new(vec![Cell::from(x.display()), Cell::from(Span::styled(if x.name.is_empty() || x.name.eq_ignore_ascii_case(&x.addr) { String::new() } else { x.addr.clone() }, t.dim())), Cell::from(Span::styled(via, t.dim())), Cell::from(Span::styled(n, t.info()))]), i == sel, !app.hfocus, t)
        })
        .collect();
    if !app.hosts.is_empty() {
        f.render_widget(Table::new(rows, [Percentage(30), Length(16), Fill(1), Length(9)]).header(Row::new(vec!["server", "address", "found by", ""]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1), inner);
    }
    let Some(host) = app.host().cloned() else {
        f.render_widget(panel(t, "shares".into(), false), ra);
        return;
    };
    let who = app.creds.get(&host.addr).map(|c| format!(" as {}", c.0)).unwrap_or_else(|| " as guest".into());
    let block = panel(t, format!("shares on {}{who}", host.display()), app.hfocus);
    let inner = block.inner(ra);
    f.render_widget(block, ra);
    match app.rshares.get(&host.addr) {
        None if app.listing.contains(&host.addr) => f.render_widget(Paragraph::new(Span::styled("asking…", t.dim())), inner),
        None => {
            let mut v = vec![Line::from(Span::styled("⏎ list its shares   c log in first   m mount a share by name", t.dim()))];
            if sys::which("smbclient").is_none() {
                v.push(Line::from(Span::styled(format!("smbclient isn't installed, so shares can't be listed: {}", app.distro.install_hint(sys::Pkg::Client)), t.warn())));
            }
            f.render_widget(Paragraph::new(v).wrap(Wrap { trim: false }), inner);
        }
        Some(Err(e)) => f.render_widget(Paragraph::new(vec![Line::from(Span::styled(e.clone(), t.warn())), Line::from(Span::styled("c log in · m mount a share by name · r try again", t.dim()))]).wrap(Wrap { trim: false }), inner),
        Some(Ok(_)) => {
            let list = app.host_shares();
            if list.is_empty() {
                f.render_widget(Paragraph::new(Span::styled("No shared folders visible (hidden ones end in $: m mounts by name).", t.dim())), inner);
            }
            let mounted: Vec<String> = app.mrows.iter().filter(|r| r.mounted.is_some()).map(|r| r.src.to_lowercase()).collect();
            let rows: Vec<Row> = list
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let src = format!("//{}/{}", host.addr, s.name).to_lowercase();
                    let src2 = format!("//{}/{}", host.name, s.name).to_lowercase();
                    let m = mounted.iter().any(|x| *x == src || *x == src2);
                    sel_row(Row::new(vec![Cell::from(Span::styled(if m { "●" } else { " " }, t.ok())), Cell::from(s.name.clone()), Cell::from(Span::styled(s.comment.clone(), t.dim()))]), i == app.hsel, app.hfocus, t)
                })
                .collect();
            f.render_widget(Table::new(rows, [Length(1), Percentage(40), Fill(1)]).column_spacing(1), inner);
        }
    }
}

fn mounts(f: &mut Frame, body: Rect, app: &mut App, t: &Theme) {
    let [la, da] = Layout::vertical([Min(5), Length(8)]).areas(body);
    let block = panel(t, format!("SMB mounts · fstab: {}", sys::short(&app.fstab_path.display().to_string())), true);
    let inner = block.inner(la);
    f.render_widget(block, la);
    if app.mrows.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("No SMB mounts and none in fstab. Find a server under network (5) and mount one of its shares.", t.dim())), inner);
    }
    let h = inner.height.saturating_sub(1) as usize;
    app.list_h = h;
    let sel = app.cur();
    let rows: Vec<Row> = window(sel, app.mrows.len(), h)
        .map(|i| {
            let r = &app.mrows[i];
            let (mark, st, state) = match (&r.mounted, app.health.get(&r.mp)) {
                (Some(_), Some(Health::Ok)) => ("●", t.ok(), "mounted".to_string()),
                (Some(_), Some(Health::Hung)) => ("●", t.bad(), "not responding".to_string()),
                (Some(_), Some(Health::Unreachable)) => ("●", t.bad(), "server unreachable".to_string()),
                (Some(_), Some(Health::Error(e))) => ("●", t.bad(), e.clone()),
                (Some(_), _) => ("●", t.dim(), "mounted, checking…".to_string()),
                (None, Some(Health::Error(e))) if r.auto => ("○", t.bad(), format!("automount failed: {e}")),
                (None, _) if r.auto => ("○", t.info(), "waits: mounts on first use".to_string()),
                (None, _) => ("○", t.dim(), "not mounted".to_string()),
            };
            let boot = if r.entry.is_some() { "boot" } else { "" };
            sel_row(Row::new(vec![Cell::from(Span::styled(mark, st)), Cell::from(r.src.clone()), Cell::from(sys::short(&r.mp)), Cell::from(Span::styled(boot, t.info())), Cell::from(Span::styled(state, st))]), i == sel, true, t)
        })
        .collect();
    if !app.mrows.is_empty() {
        f.render_widget(Table::new(rows, [Length(1), Percentage(32), Percentage(32), Length(4), Fill(1)]).header(Row::new(vec!["", "share", "mounted at", "", "state"]).style(t.dim().add_modifier(Modifier::BOLD))).column_spacing(1), inner);
    }
    let mut v = vec![];
    if let Some(r) = app.mrows.get(sel) {
        if let Some(e) = &r.entry {
            v.push(Line::from(vec![Span::styled(format!("fstab line {}: ", e.line + 1), t.dim()), Span::raw(app.fstab.lines.get(e.line).cloned().unwrap_or_default())]));
            if let Some(c) = e.opt("credentials") {
                let ok = std::fs::metadata(c).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o077 == 0);
                match ok {
                    Ok(true) => v.push(Line::from(Span::styled(format!("password in {} (600)", sys::short(c)), t.dim()))),
                    Ok(false) => v.push(Line::from(Span::styled(format!("{} can be read by others: chmod 600 it", sys::short(c)), t.warn()))),
                    Err(_) => v.push(Line::from(Span::styled(format!("password in {} (not readable as you)", sys::short(c)), t.dim()))),
                }
            }
        }
        if let Some(m) = &r.mounted {
            let o: Vec<&str> = m.opts.split(',').filter(|o| o.starts_with("vers=") || o.starts_with("username=") || o.starts_with("uid=") || *o == "ro" || *o == "rw" || o.starts_with("addr=")).collect();
            v.push(Line::from(vec![Span::styled("mounted with ", t.dim()), Span::raw(o.join(","))]));
        }
    }
    if sys::which("mount.cifs").is_none() {
        v.push(Line::from(Span::styled(format!("cifs-utils isn't installed, so nothing can be mounted: {}", app.distro.install_hint(sys::Pkg::Cifs)), t.warn())));
    }
    f.render_widget(Paragraph::new(v).wrap(Wrap { trim: false }).block(panel(t, "details".into(), false)), da);
}

fn footer(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    if let Some((msg, err, _)) = &app.toast {
        let st = if *err { t.bad() } else { t.ok() };
        f.render_widget(Paragraph::new(Span::styled(format!(" {msg}"), st)), area);
        return;
    }
    let svcs = app.svc_rows().len();
    let keys: &[(&str, &str)] = match app.view {
        View::Shares => &[("a", "add"), ("⏎", "edit"), ("x", "remove"), ("w", "writable"), ("p", "guests"), ("h", "hide"), ("E", "edit file"), ("Tab", "view"), ("?", "help"), ("q", "quit")],
        View::Users if app.users.is_none() => &[("⏎", "load"), ("a", "add"), ("Tab", "view"), ("?", "help"), ("q", "quit")],
        View::Users => &[("a", "add"), ("p", "password"), ("⏎", "shares"), ("e", "enable"), ("d", "disable"), ("x", "remove"), ("Tab", "view"), ("?", "help")],
        View::Status if app.cur() < svcs => &[("s", "start"), ("S", "stop"), ("R", "restart"), ("e", "enable"), ("d", "disable"), ("Tab", "view"), ("?", "help"), ("q", "quit")],
        View::Status => &[("k", "disconnect"), ("r", "refresh"), ("Tab", "view"), ("?", "help"), ("q", "quit")],
        View::Doctor => &[("⏎", "fix"), ("r", "check again"), ("Tab", "view"), ("?", "help"), ("q", "quit")],
        View::Network if app.hfocus => &[("⏎", "mount"), ("c", "log in"), ("r", "list again"), ("Esc", "back")],
        View::Network => &[("⏎", "shares"), ("a", "add server"), ("c", "log in"), ("m", "mount by name"), ("s", "scan"), ("Tab", "view"), ("?", "help")],
        View::Mounts => &[("m", "mount"), ("u", "unmount"), ("l", "lazy"), ("f", "force"), ("b", "at boot / edit"), ("x", "remove from fstab"), ("Tab", "view"), ("?", "help")],
    };
    let mut l = keys_line(t, keys);
    l.spans.insert(0, Span::raw(" "));
    f.render_widget(Paragraph::new(l), area);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn dialog(f: &mut Frame, t: &Theme, title: &str, lines: Vec<Line>) {
    let w = lines.iter().map(|l| l.width()).max().unwrap_or(20).clamp(40, 110) as u16 + 4;
    let w = w.min(f.area().width);
    let h = lines.iter().map(|l| l.width().max(1).div_ceil((w as usize).saturating_sub(2).max(1))).sum::<usize>() as u16 + 3;
    let r = centered(f.area(), w, h);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(t, title.into(), true)), r);
}

fn form(f: &mut Frame, t: &Theme, fm: &Form) {
    let lw = fm.fields.iter().map(|x| x.label.len()).max().unwrap_or(8) + 2;
    let mut v = vec![];
    for (i, x) in fm.fields.iter().enumerate() {
        let on = i == fm.sel;
        let label = Span::styled(format!("{:>lw$} ", x.label), if on { t.accent() } else { t.dim() });
        let val = match x.kind {
            FKind::Bool => Span::styled(if x.on { "[x] yes" } else { "[ ] no" }, if x.on { t.ok() } else { t.dim() }),
            FKind::Secret => Span::raw("•".repeat(x.val.chars().count())),
            _ => Span::raw(x.val.clone()),
        };
        let mut l = vec![label, val];
        if on && x.kind != FKind::Bool {
            l.push(Span::styled("█", t.dim()));
        }
        if !x.hint.is_empty() {
            l.push(Span::styled(format!("   {}", x.hint), t.dim()));
        }
        v.push(Line::from(l));
    }
    v.push(Line::from(""));
    for n in &fm.note {
        v.push(Line::from(Span::styled(n.clone(), t.warn())));
    }
    if let Some(e) = fm.err.as_ref().filter(|e| *e != "missing" && *e != "nounix") {
        v.push(Line::from(Span::styled(e.clone(), t.bad())));
    }
    v.push(keys_line(t, &[("↑↓", "field"), ("Space", "toggle"), ("Tab", "complete folder"), ("⏎", "save"), ("Esc", "cancel")]));
    dialog(f, t, &fm.title, v);
}

fn help(f: &mut Frame, t: &Theme) {
    let sect = |s: &'static str| Line::from(Span::styled(s, t.accent()));
    let k = |key: &'static str, d: &'static str| Line::from(vec![Span::styled(format!("  {key:<14}"), Style::new().add_modifier(Modifier::BOLD)), Span::styled(d, t.dim())]);
    let lines = vec![
        sect("Everywhere"),
        k("Tab  1-6", "views: shares users status doctor │ network mounts"),
        k("↑↓ j k g G", "move     PgUp PgDn  page"),
        k("r", "reload from disk / check again          D  doctor"),
        k("?  q  Ctrl-c", "this help / quit"),
        Line::from(""),
        sect("Shares (this machine's folders)"),
        k("a  ⏎ e  x", "add / edit / remove (the folder itself is never deleted)"),
        k("w  p  h", "toggle writable / guests / hidden"),
        k("E  t", "edit smb.conf in $EDITOR (sudoedit) / testparm's view of it"),
        sect("Users"),
        k("a  p", "add a Samba user / set the password"),
        k("e  d  x", "enable / disable / remove      ⏎  which shares they can open"),
        sect("Status"),
        k("s S R e d", "start / stop / restart / enable / disable the selected service"),
        k("k", "disconnect the selected client"),
        sect("Doctor"),
        k("⏎", "fix the selected problem (shows the commands, asks first)"),
        Line::from(""),
        sect("Network (other machines)"),
        k("⏎  →", "list a server's shares; on a share: mount it"),
        k("c  a  m  s", "log in / add a server by name or IP / mount by name / scan again"),
        sect("Mounts"),
        k("m  u", "mount / unmount"),
        k("l  f", "lazy unmount (detach now) / force unmount (server gone)"),
        k("b  x", "mount at boot (fstab) or edit that entry / remove it from fstab"),
        Line::from(""),
        Line::from(Span::styled("Root steps run through sudo (or pkexec); each command is shown before it runs.", t.dim())),
    ];
    let r = centered(f.area(), 92, lines.len() as u16 + 2);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).block(panel(t, "keys".into(), true)), r);
}
