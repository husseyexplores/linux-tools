use crate::{
    app::{App, Focus, Mode, Pending, View},
    doctor::{self, Sev},
    theme::Theme,
    xdg::{Db, ListKind, Res, Src, TrKind, Why, CATS},
};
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

pub fn draw(f: &mut Frame, app: &mut App) {
    let t = Theme { mono: app.mono };
    let [head, body, foot] = Layout::vertical([Length(1), Min(3), Length(1)]).areas(f.area());
    match app.view {
        View::Main => {
            header(f, head, app, &t);
            let (list, side) = if body.width >= 120 {
                let [a, b] = Layout::horizontal([Percentage(52), Percentage(48)]).areas(body);
                (a, b)
            } else {
                let [a, b] = Layout::vertical([Percentage(45), Percentage(55)]).areas(body);
                (a, b)
            };
            types(f, list, app, &t);
            details(f, side, app, &t);
        }
        View::Doctor => {
            dheader(f, head, app, &t);
            let [list, det] = Layout::vertical([Min(5), Length(10)]).areas(body);
            findings(f, list, app, &t);
            finding(f, det, app, &t);
        }
    }
    footer(f, foot, app, &t);
    match &app.mode {
        Mode::Help => help(f, app, &t),
        Mode::Pick { q, sel } => pick(f, app, &t, q, *sel),
        Mode::Confirm(p) => confirm(f, app, &t, p),
        _ => {}
    }
}

fn header(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let mut v = vec![Span::styled(" qopenwith ", t.accent()), Span::raw(" ")];
    let tab = |name: &str, on: bool| Span::styled(format!(" {name} "), if on { t.sel().add_modifier(Modifier::BOLD) } else { t.dim() });
    v.push(tab("all", app.cat.is_none()));
    for c in CATS {
        v.push(tab(c.name(), app.cat == Some(c)));
    }
    if !app.search.is_empty() {
        v.push(Span::styled("  /", t.dim()));
        v.push(Span::styled(app.search.clone(), t.warn()));
    }
    let desk = if app.db.env.desktop.is_empty() { "no desktop".to_string() } else { app.db.env.desktop.clone() };
    let desk = if app.db.omarchy { format!("{desk} · Omarchy") } else { desk };
    let right = Line::from(vec![Span::styled(format!("{} type{} · {desk} ", app.rows.len(), if app.rows.len() == 1 { "" } else { "s" }), t.dim())]).right_aligned();
    f.render_widget(Paragraph::new(Line::from(v)), area);
    if area.width > 110 {
        f.render_widget(Paragraph::new(right), area);
    }
}

/// Where a type's default comes from, as one mark: yours, the system's, or a guess.
fn origin(db: &Db, r: &Res) -> (&'static str, &'static str) {
    match r.why {
        Why::Default { file, .. } if matches!(db.lists[file].kind, ListKind::User | ListKind::UserData) => ("◆", "yours"),
        Why::Default { .. } => ("◇", "system"),
        Why::Added { .. } | Why::Declared { .. } => ("·", "first match"),
        Why::Nothing => (" ", ""),
    }
}

fn types(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let block = panel(t, "file types".into(), app.focus == Focus::Types);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let h = inner.height.saturating_sub(1) as usize;
    app.list_h = h;
    if app.rows.is_empty() {
        let msg = if app.search.is_empty() { "no types".to_string() } else { format!("nothing matches \"{}\"", app.search) };
        f.render_widget(Paragraph::new(Span::styled(msg, t.dim())), inner);
        return;
    }
    if app.sel < app.off {
        app.off = app.sel;
    } else if h > 0 && app.sel >= app.off + h {
        app.off = app.sel + 1 - h;
    }
    app.off = app.off.min(app.rows.len().saturating_sub(h));
    let db = &app.db;
    let w = inner.width as usize;
    let vis = app.off..(app.off + h).min(app.rows.len());
    let longest = vis.clone().map(|i| db.types[app.rows[i]].name.chars().count()).max().unwrap_or(10);
    let name_w = longest.clamp(14, (w * 9 / 20).max(14)) as u16;
    let rows: Vec<Row> = vis
        .map(|i| {
            let r = &db.types[app.rows[i]];
            let sel = i == app.sel;
            let plain = |s: Style| if sel { Style::new() } else { s };
            let (mark, _) = origin(db, &r.res);
            let (def, st) = match &r.res.default {
                None => ("—".to_string(), t.dim()),
                Some(d) => {
                    let n = db.app_name(d);
                    (if r.res.via.is_some() { format!("{n} ↑") } else { n }, Style::new())
                }
            };
            let mark_st = match mark {
                "◆" => t.ok(),
                "◇" => t.info(),
                _ => t.dim(),
            };
            let row = Row::new(vec![
                Cell::from(Span::styled(mark, plain(mark_st))),
                Cell::from(r.name.as_str()),
                Cell::from(Span::styled(r.exts.as_str(), plain(t.dim()))),
                Cell::from(Span::styled(def, plain(st))),
            ]);
            if sel && app.focus == Focus::Types {
                row.style(t.sel())
            } else if sel {
                row.style(Style::new().add_modifier(Modifier::BOLD))
            } else {
                row
            }
        })
        .collect();
    let table = Table::new(rows, [Length(1), Length(name_w), Length(14), Fill(1)])
        .header(Row::new(vec!["", "type", "files", "opens with"]).style(t.dim().add_modifier(Modifier::BOLD)))
        .column_spacing(1);
    f.render_widget(table, inner);
}

/// The "why" lines for a type: which file and line decided, and what was skipped.
pub fn why_lines<'a>(db: &Db, r: &Res, t: &Theme, ty: &str) -> Vec<Line<'a>> {
    let mut v = vec![];
    let dim = t.dim();
    let via = r.via.as_ref().map(|p| format!(" for its parent type {p}")).unwrap_or_default();
    match &r.why {
        Why::Default { file, line } => v.push(Line::from(vec![
            Span::styled("✓ ", t.ok()),
            Span::raw(format!("{}:{line}", db.list_label(*file))),
            Span::styled(format!("  [Default Applications]{via}"), dim),
        ])),
        Why::Added { file, line } => v.push(Line::from(vec![
            Span::styled("· ", dim),
            Span::raw(format!("no default set; first in [Added Associations]{via} of {}:{line}", db.list_label(*file))),
        ])),
        Why::Declared { dir } => v.push(Line::from(vec![
            Span::styled("· ", dim),
            Span::raw(format!("no default set; first app for it{via} in {}/mimeinfo.cache", db.env.short(&db.dirs[*dir].path))),
        ])),
        Why::Nothing => v.push(Line::from(Span::styled("✗ nothing installed opens this type (o picks any app)", t.warn()))),
    }
    for tr in &r.trace {
        let at = format!("{}:{}", db.list_label(tr.file), tr.line);
        let for_ty = if tr.ty != ty { format!(" (for {})", tr.ty) } else { String::new() };
        match tr.kind {
            TrKind::Win => {}
            TrKind::Missing => v.push(Line::from(vec![
                Span::styled("✗ ", t.bad()),
                Span::raw(at),
                Span::styled(
                    if db.app(&tr.app).is_some_and(|a| a.broken()) { format!("  {}{for_ty} can't start (program missing), skipped", tr.app) } else { format!("  {}{for_ty} isn't installed, skipped", tr.app) },
                    dim,
                ),
            ])),
            TrKind::Lower => v.push(Line::from(vec![Span::styled("  ", dim), Span::styled(format!("{at}  says {}, lower precedence", tr.app), dim)])),
        }
    }
    for (fi, a) in &r.removed {
        v.push(Line::from(Span::styled(format!("− {a} removed by [Removed Associations] in {}", db.list_label(*fi)), dim)));
    }
    v
}

/// Things that make the answer differ by program or desktop.
pub fn notes(db: &Db, r: &Res, ty: &str) -> Vec<String> {
    let mut v = vec![];
    if let Some(tr) = r.trace.iter().find(|tr| tr.kind == TrKind::Missing && tr.ty == ty && db.app(&tr.app).is_some_and(|a| a.broken())) {
        if let Some(a) = db.app(&tr.app) {
            v.push(format!("{} is your pick but can't start: {} is missing (D)", a.name, a.program));
        }
    }
    if r.xdg_mime != r.default && (r.default.is_some() || r.xdg_mime.is_some()) {
        let x = r.xdg_mime.as_ref().map(|x| db.app_name(x)).unwrap_or_else(|| "nothing".into());
        let gen = if db.env.desktop.is_empty() || db.env.is("hyprland") || db.env.is("sway") || db.env.is("niri") { "xdg-open here" } else { "xdg-open without a desktop" };
        v.push(format!("{gen} (xdg-mime) picks {x} instead: it reads only exact [Default Applications] lines, then mimeinfo.cache. Setting a default here makes them agree."));
    }
    let key = match ty {
        "x-scheme-handler/http" | "x-scheme-handler/https" => Some(("WebBrowser", "links")),
        "x-scheme-handler/mailto" => Some(("MailReader", "mailto: links")),
        _ => None,
    };
    if let (Some((k, what)), Some(d)) = (key, &r.default) {
        if let Some(h) = db.xfce.iter().find(|h| h.key == k) {
            if !doctor::helper_matches(&h.value, &h.name, d, &db.app_name(d)) {
                v.push(format!("XFCE's exo-open opens {what} with {} ({k} in Default Applications); X opens those settings", h.name));
            }
        }
    }
    if ty == "inode/directory" && db.env.is("gnome") {
        v.push("GNOME's own folder windows always use Files; this applies to other programs".into());
    }
    v
}

fn details(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let Some(ti) = app.current() else {
        f.render_widget(panel(t, "details".into(), false), area);
        return;
    };
    let db = &app.db;
    let r = &db.types[ti];
    let comment = db.mime.comment(&r.name);
    let title = if comment.is_empty() { r.name.clone() } else { format!("{} · {comment}", r.name) };
    let block = panel(t, title, app.focus == Focus::Apps);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines = vec![];
    let exts = db.mime.exts(&r.name).iter().take(8).cloned().collect::<Vec<_>>().join(" ");
    let mut l1 = vec![Span::styled(r.cat.name(), t.magenta())];
    if !exts.is_empty() {
        l1.push(Span::styled(format!("  {exts}"), t.dim()));
    }
    let parents = db.mime.parents(&r.name);
    if !parents.is_empty() {
        l1.push(Span::styled(format!("  is a {}", parents.join(", ")), t.dim()));
    }
    lines.push(Line::from(l1));
    let (_, origin_word) = origin(db, &r.res);
    match &r.res.default {
        Some(d) => lines.push(Line::from(vec![
            Span::styled("opens with ", t.dim()),
            Span::styled(db.app_name(d), Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {d}  ({origin_word})"), t.dim()),
        ])),
        None => lines.push(Line::from(Span::styled("opens with nothing", t.warn()))),
    }
    lines.extend(why_lines(db, &r.res, t, &r.name));
    for n in notes(db, &r.res, &r.name) {
        lines.push(Line::from(Span::styled(format!("! {n}"), t.warn())));
    }
    let wrap_w = inner.width.max(1) as usize;
    let used: usize = lines.iter().map(|l| l.width().max(1).div_ceil(wrap_w)).sum();
    let top_h = (used as u16).min(inner.height.saturating_sub(4));
    let [top, _, bottom] = Layout::vertical([Length(top_h), Length(1), Min(2)]).areas(inner);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), top);

    // Apps that open it.
    let cands = &r.res.cands;
    let [hdr, list] = Layout::vertical([Length(1), Min(1)]).areas(bottom);
    let direct = cands.iter().filter(|c| c.via.is_none()).count();
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("apps ({direct}"), t.dim().add_modifier(Modifier::BOLD)),
            Span::styled(if cands.len() > direct { format!(", +{} for parent types)", cands.len() - direct) } else { ")".into() }, t.dim().add_modifier(Modifier::BOLD)),
            Span::styled("   ⏎ make default  a all of this category  o other app", t.dim()),
        ])),
        hdr,
    );
    let h = list.height as usize;
    app.apps_h = h;
    if cands.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("no app declares this type; o picks any app", t.dim())), list);
        return;
    }
    if app.asel < app.aoff {
        app.aoff = app.asel;
    } else if h > 0 && app.asel >= app.aoff + h {
        app.aoff = app.asel + 1 - h;
    }
    let db = &app.db;
    let name_w = cands.iter().map(|c| db.app_name(&c.id).chars().count()).max().unwrap_or(10).clamp(10, 30) as u16;
    let rows: Vec<Row> = cands
        .iter()
        .enumerate()
        .skip(app.aoff)
        .take(h)
        .map(|(i, c)| {
            let is_def = r.res.default.as_ref() == Some(&c.id);
            let a = db.app(&c.id);
            let sel = i == app.asel && app.focus == Focus::Apps;
            let plain = |s: Style| if sel { Style::new() } else { s };
            let mut note = vec![];
            if let Some(a) = a {
                let tag = db.dirs[a.dir].kind.tag();
                if !tag.is_empty() {
                    note.push(tag.to_string());
                }
                if a.broken() {
                    note.push(format!("{} missing", a.program));
                }
            }
            if let Some(p) = &c.via {
                note.push(format!("via {p}"));
            }
            if c.src == Src::Uncached {
                if a.is_some_and(|a| !db.visible(a)) {
                    note.push("its folder isn't in XDG_DATA_DIRS (D)".into());
                } else {
                    note.push("not in mimeinfo.cache, menus skip it (D)".into());
                }
            }
            if c.src == Src::Default {
                note.push("set as default, doesn't list the type".into());
            }
            let st = if a.is_some_and(|a| a.broken()) { t.bad() } else if c.via.is_some() { t.dim() } else { Style::new() };
            let row = Row::new(vec![
                Cell::from(Span::styled(if is_def { "●" } else { " " }, t.ok())),
                Cell::from(Span::styled(db.app_name(&c.id), plain(st))),
                Cell::from(Span::styled(c.id.clone(), plain(t.dim()))),
                Cell::from(Span::styled(note.join(" · "), plain(t.warn()))),
            ]);
            if sel {
                row.style(t.sel())
            } else {
                row
            }
        })
        .collect();
    f.render_widget(Table::new(rows, [Length(1), Length(name_w), Fill(2), Fill(1)]).column_spacing(1), list);
}

fn dheader(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let n = |s: Sev| app.findings.iter().filter(|f| f.sev == s).count();
    let mut v = vec![Span::styled(" qopenwith ", t.accent()), Span::styled(" doctor ", t.sel().add_modifier(Modifier::BOLD)), Span::raw("  ")];
    v.push(Span::styled(format!("{} problems", n(Sev::Error)), if n(Sev::Error) > 0 { t.bad() } else { t.dim() }));
    v.push(Span::styled(format!(" · {} warnings", n(Sev::Warn)), if n(Sev::Warn) > 0 { t.warn() } else { t.dim() }));
    v.push(Span::styled(format!(" · {} notes", n(Sev::Info)), t.dim()));
    f.render_widget(Paragraph::new(Line::from(v)), area);
}

pub fn sev_mark(t: &Theme, s: Sev) -> Span<'static> {
    match s {
        Sev::Error => Span::styled("✗", t.bad()),
        Sev::Warn => Span::styled("!", t.warn()),
        Sev::Info => Span::styled("i", t.info()),
    }
}

fn findings(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let block = panel(t, "findings".into(), true);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if app.findings.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("All good: nothing to fix.", t.ok())), inner);
        return;
    }
    let h = inner.height as usize;
    let off = (app.dsel + 1).saturating_sub(h);
    let rows: Vec<Row> = app
        .findings
        .iter()
        .enumerate()
        .skip(off)
        .take(h)
        .map(|(i, x)| {
            let row = Row::new(vec![
                Cell::from(sev_mark(t, x.sev)),
                Cell::from(x.title.clone()),
                Cell::from(Span::styled(if x.fix.is_some() { "fix" } else { "" }, t.ok())),
            ]);
            if i == app.dsel {
                row.style(t.sel())
            } else {
                row
            }
        })
        .collect();
    f.render_widget(Table::new(rows, [Length(1), Fill(1), Length(3)]).column_spacing(1), inner);
}

fn finding(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let Some(x) = app.findings.get(app.dsel) else {
        f.render_widget(panel(t, "details".into(), false), area);
        return;
    };
    let mut lines: Vec<Line> = x.detail.iter().map(|d| Line::from(Span::raw(d.clone()))).collect();
    match &x.fix {
        Some((l, _)) => lines.push(Line::from(vec![Span::styled("fix: ", t.ok()), Span::raw(l.clone()), Span::styled("   ⏎ apply · u undo", t.dim())])),
        None => lines.push(Line::from(Span::styled("no automatic fix", t.dim()))),
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(t, "details".into(), false)), area);
}

fn footer(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    if matches!(app.mode, Mode::Search) {
        let line = Line::from(vec![
            Span::styled(" search /", t.accent()),
            Span::raw(app.search.clone()),
            Span::styled("█", t.dim()),
            Span::styled("   type, .ext or app name · Enter keep · Esc clear", t.dim()),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if let Some((msg, err, _)) = &app.toast {
        let st = if *err { t.bad() } else { t.ok() };
        f.render_widget(Paragraph::new(Span::styled(format!(" {msg}"), st)), area);
        return;
    }
    let keys: &[(&str, &str)] = match (app.view, app.focus) {
        (View::Doctor, _) => &[("⏎", "fix"), ("u", "undo"), ("r", "check again"), ("Esc", "back"), ("?", "help")],
        (View::Main, Focus::Types) => &[("⏎", "apps"), ("/", "search"), ("Tab", "category"), ("x", "reset"), ("o", "other app"), ("D", "doctor"), ("u", "undo"), ("?", "help"), ("q", "quit")],
        (View::Main, Focus::Apps) => &[("⏎", "make default"), ("a", "default for whole category"), ("o", "other app"), ("x", "reset"), ("u", "undo"), ("Esc", "back")],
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
    let w = lines.iter().map(|l| l.width()).max().unwrap_or(20).clamp(30, 96) as u16 + 4;
    let h = lines.iter().map(|l| l.width().max(1).div_ceil(w as usize - 4)).sum::<usize>() as u16 + 2;
    let r = centered(f.area(), w, h);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(t, title.into(), true)), r);
}

fn confirm(f: &mut Frame, app: &App, t: &Theme, p: &Pending) {
    let db = &app.db;
    match p {
        Pending::Override { types, app: a, files } => {
            let mut lines = vec![Line::from(format!("Make {} the default for {}?", db.app_name(a), if types.len() == 1 { types[0].clone() } else { format!("{} types", types.len()) })), Line::from("")];
            for fp in files {
                lines.push(Line::from(Span::styled(format!("{} sets {} differently, and wins over ~/.config/mimeapps.list on {}.", db.env.short(fp), if types.len() == 1 { "it" } else { "some" }, db.env.desktop), t.warn())));
            }
            lines.push(Line::from(""));
            lines.push(keys_line(t, &[("y", "change it there too"), ("n", "only ~/.config/mimeapps.list"), ("Esc", "cancel")]));
            dialog(f, t, "Override", lines);
        }
        Pending::Many { types, app: a, cat } => {
            let mut lines = vec![Line::from(format!(
                "Make {} the default for {} {} type{} it opens?",
                db.app_name(a),
                types.len(),
                cat.map(|c| c.name()).unwrap_or(""),
                if types.len() == 1 { "" } else { "s" }
            ))];
            let mut s = types.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
            if types.len() > 6 {
                s.push_str(&format!(", … +{}", types.len() - 6));
            }
            lines.push(Line::from(Span::styled(s, t.dim())));
            lines.push(Line::from(""));
            lines.push(keys_line(t, &[("y", "yes"), ("n", "no")]));
            dialog(f, t, "Whole category", lines);
        }
        Pending::Fix(i) => {
            let Some(x) = app.findings.get(*i) else { return };
            let label = x.fix.as_ref().map(|(l, _)| l.clone()).unwrap_or_default();
            dialog(f, t, "Fix", vec![Line::from(format!("{}?", cap(&label))), Line::from(Span::styled("A backup is kept; u undoes it.", t.dim())), keys_line(t, &[("y", "yes"), ("n", "no")])]);
        }
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn pick(f: &mut Frame, app: &App, t: &Theme, q: &str, sel: usize) {
    let Some(ti) = app.current() else { return };
    let list = app.pick_list(q);
    let area = centered(f.area(), 80, f.area().height.saturating_sub(4).min(30));
    f.render_widget(Clear, area);
    let block = panel(t, format!("open {} with…", app.db.types[ti].name), true);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [qa, la] = Layout::vertical([Length(1), Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(Line::from(vec![Span::styled("/", t.accent()), Span::raw(q.to_string()), Span::styled("█", t.dim()), Span::styled(format!("   {} app{} · ⏎ make default · Esc cancel", list.len(), if list.len() == 1 { "" } else { "s" }), t.dim())])), qa);
    let h = la.height as usize;
    let off = (sel + 1).saturating_sub(h);
    let rows: Vec<Row> = list
        .iter()
        .enumerate()
        .skip(off)
        .take(h)
        .map(|(i, &ai)| {
            let a = &app.db.apps[ai];
            let row = Row::new(vec![Cell::from(a.name.clone()), Cell::from(Span::styled(a.id.clone(), if i == sel { Style::new() } else { t.dim() }))]);
            if i == sel {
                row.style(t.sel())
            } else {
                row
            }
        })
        .collect();
    f.render_widget(Table::new(rows, [Percentage(45), Fill(1)]).column_spacing(1), la);
}

fn help(f: &mut Frame, app: &App, t: &Theme) {
    let sect = |s: &'static str| Line::from(Span::styled(s, t.accent()));
    let k = |key: &'static str, d: &'static str| Line::from(vec![Span::styled(format!("  {key:<14}"), Style::new().add_modifier(Modifier::BOLD)), Span::styled(d, t.dim())]);
    let mut lines = vec![
        sect("File types"),
        k("↑↓ j k", "move     PgUp PgDn  g G  page / top / bottom"),
        k("⏎  →  Space", "go to the apps that open it"),
        k("Tab  0-9", "category: all documents images video audio archives web text folders other"),
        k("/", "search: a type, .ext, an app name or a description"),
        k("x", "drop your own default: the system's choice applies again"),
        k("o", "open it with any installed app, even one that doesn't list it"),
        Line::from(""),
        sect("Apps (right panel)"),
        k("⏎  Space", "make it the default"),
        k("a", "make it the default for every type of this category it opens"),
        k("Esc  ←", "back to the types"),
        Line::from(""),
        sect("Everywhere"),
        k("u", "undo the last change (every change is backed up first)"),
        k("D", "doctor: broken entries, missing apps, stale caches, with fixes"),
        k("r", "reload from disk"),
    ];
    if app.db.env.is("xfce") {
        lines.push(k("X", "XFCE's Default Applications (web browser and mail for exo-open)"));
    }
    lines.extend([
        k("?  q  Ctrl-c", "this help / quit"),
        Line::from(""),
        sect("Marks"),
        k("◆  ◇  ·", "your default / the system's default / no default set, first match"),
        k("↑", "comes from a parent type (text/plain for scripts)"),
    ]);
    let r = centered(f.area(), 92, lines.len() as u16 + 2);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).block(panel(t, "keys".into(), true)), r);
}
