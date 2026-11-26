use crate::{
    app::{App, Mode, ScopeFilter, View, PRIOS, TYPES},
    bus::{Scope, Unit},
    fmt,
    journal::Line as JLine,
    theme::Theme,
};
use ratatui::{
    layout::{Constraint::*, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, Wrap},
    Frame,
};
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

fn panel<'a>(t: &Theme, title: String) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(t.border())
        .title(Span::styled(format!(" {title} "), t.accent()))
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let t = Theme { mono: app.mono };
    let [head, body, foot] = Layout::vertical([Length(1), Min(3), Length(1)]).areas(f.area());
    match app.view {
        View::List => {
            header(f, head, app, &t);
            let [list, det] = Layout::vertical([Min(3), Length(7)]).areas(body);
            units(f, list, app, &t);
            details(f, det, app, &t);
        }
        View::Journal => {
            jheader(f, head, app, &t);
            let [det, log] = Layout::vertical([Length(7), Min(3)]).areas(body);
            details(f, det, app, &t);
            journal(f, log, app, &t);
        }
    }
    footer(f, foot, app, &t);
    match &app.mode {
        Mode::Help => help(f, app, &t),
        Mode::Confirm(p) => dialog(f, &t, "Confirm", vec![Line::from(format!("{}?", cap(&p.label()))), keys_line(&t, &[("y", "yes"), ("n", "no")])]),
        Mode::SudoAsk(m) => dialog(
            f,
            &t,
            "Not authorized",
            vec![
                Line::from(m.clone()),
                Line::from(""),
                Line::from("Re-run qsvc with sudo?"),
                keys_line(&t, &[("y", "yes"), ("n", "no")]),
            ],
        ),
        _ => {}
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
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

fn header(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let mut v = vec![Span::styled(" qsvc ", t.accent()), Span::raw(" ")];
    for (sf, name) in [(ScopeFilter::All, "all"), (ScopeFilter::System, "system"), (ScopeFilter::User, "user")] {
        let st = if app.scope_f == sf { t.sel().add_modifier(Modifier::BOLD) } else { t.dim() };
        v.push(Span::styled(format!(" {name} "), st));
    }
    v.push(Span::styled("  type ", t.dim()));
    v.push(Span::styled(TYPES[app.type_f], t.accent()));
    if app.failed_only {
        v.push(Span::styled("  failed only", t.bad()));
    }
    if app.active_only {
        v.push(Span::styled("  active only", t.ok()));
    }
    if !app.search.is_empty() {
        v.push(Span::styled("  /", t.dim()));
        v.push(Span::styled(app.search.clone(), t.warn()));
    }
    let failed = app.rows.iter().filter(|&&(s, k)| app.units[s as usize][k].failed()).count();
    let n = app.rows.len();
    let mut right = vec![Span::styled(format!("{n} unit{}", if n == 1 { "" } else { "s" }), t.dim())];
    if failed > 0 {
        right.push(Span::styled(format!(" · {failed} failed"), t.bad()));
    }
    for s in [Scope::System, Scope::User] {
        if app.scope_f.allows(s) && !app.loaded[s as usize] {
            right.push(Span::styled(format!(" · loading {}…", s.word()), t.warn()));
        } else if app.scope_f.allows(s) && !app.files_ready[s as usize] {
            right.push(Span::styled(format!(" · reading {} unit files…", s.word()), t.dim()));
        }
    }
    right.push(Span::raw(" "));
    f.render_widget(Paragraph::new(Line::from(v)), area);
    f.render_widget(Paragraph::new(Line::from(right).right_aligned()), area);
}

fn units(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let block = panel(t, "units".into());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let h = inner.height.saturating_sub(1) as usize; // minus header row
    app.list_h = h;
    if app.rows.is_empty() {
        let msg = [Scope::System, Scope::User]
            .into_iter()
            .filter(|&s| app.scope_f.allows(s))
            .find_map(|s| app.down[s as usize].clone().map(|e| format!("{} bus: {e}", s.word())))
            .unwrap_or_else(|| if app.loaded.iter().all(|&l| l) { "no units match".into() } else { "loading…".into() });
        f.render_widget(Paragraph::new(Span::styled(msg, t.dim())), inner);
        return;
    }
    if app.sel < app.offset {
        app.offset = app.sel;
    } else if h > 0 && app.sel >= app.offset + h {
        app.offset = app.sel + 1 - h;
    }
    app.offset = app.offset.min(app.rows.len().saturating_sub(h));
    let show_scope = app.scope_f == ScopeFilter::All;
    let w = inner.width as usize;
    let longest = (app.offset..(app.offset + h).min(app.rows.len()))
        .filter_map(|i| app.row_unit(i))
        .map(|u| u.name.chars().count())
        .max()
        .unwrap_or(10);
    let name_w = longest.clamp(12, (w * 2 / 5).clamp(12, 48)) as u16;
    let mut widths = vec![Length(1), Length(name_w)];
    let mut hdr = vec!["", "unit"];
    if show_scope {
        widths.push(Length(3));
        hdr.push("");
    }
    widths.extend([Length(20), Length(15), Fill(1)]);
    hdr.extend(["state", "file", "description"]);
    let rows: Vec<Row> = (app.offset..(app.offset + h).min(app.rows.len()))
        .filter_map(|i| app.row_unit(i).map(|u| (i, u)))
        .map(|(i, u)| unit_row(t, u, show_scope, i == app.sel))
        .collect();
    let table = Table::new(rows, widths)
        .header(Row::new(hdr).style(t.dim().add_modifier(Modifier::BOLD)))
        .column_spacing(1);
    f.render_widget(table, inner);
}

fn unit_row<'a>(t: &Theme, u: &'a Unit, show_scope: bool, sel: bool) -> Row<'a> {
    let plain = |s: Style| if sel { Style::new() } else { s };
    let state = if u.sub.is_empty() || u.sub == u.active { u.active.clone() } else { format!("{} {}", u.active, u.sub) };
    let mut cells = vec![Cell::from(Span::styled("●", t.active(&u.active))), Cell::from(u.name.as_str())];
    if show_scope {
        cells.push(Cell::from(Span::styled(u.scope.short(), plain(t.dim()))));
    }
    cells.push(Cell::from(Span::styled(state, plain(t.active(&u.active)))));
    cells.push(Cell::from(Span::styled(u.file_state.as_str(), plain(t.file_state(&u.file_state)))));
    cells.push(Cell::from(Span::styled(u.desc.as_str(), plain(t.dim()))));
    let row = Row::new(cells);
    if sel {
        row.style(t.sel())
    } else {
        row
    }
}

/// The current unit: the journal's in the journal view, else the selected row.
fn current(app: &App) -> Option<&Unit> {
    match (&app.view, &app.journal) {
        (View::Journal, Some(j)) => app.find(j.scope, &j.unit),
        _ => app.selected(),
    }
}

fn kv<'a>(t: &Theme, k: &'a str, v: String, st: Style) -> Vec<Span<'a>> {
    vec![Span::styled(format!("{k} "), t.dim()), Span::styled(v, st), Span::raw("   ")]
}

fn details(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let Some(u) = current(app) else {
        f.render_widget(panel(t, "details".into()), area);
        return;
    };
    let block = panel(t, format!("{} · {}", u.name, u.scope.word()));
    let mut lines = vec![];
    lines.push(Line::from(vec![
        Span::styled("● ", t.active(&u.active)),
        Span::styled(if u.desc.is_empty() { "(not loaded)".to_string() } else { u.desc.clone() }, Style::new().add_modifier(Modifier::BOLD)),
    ]));
    let det = app.det.as_ref().filter(|(s, n, _)| *s == u.scope && *n == u.name).map(|(_, _, d)| d);
    let mut active = vec![Span::styled("Active  ", t.dim()), Span::styled(format!("{} ({})", u.active, u.sub), t.active(&u.active))];
    if let Some(d) = det {
        if d.since_us > 0 {
            active.push(Span::styled(format!("  since {}", fmt::when(d.since_us, &app.tz)), t.dim()));
        }
        if !d.result.is_empty() && d.result != "success" {
            active.push(Span::styled(format!("  result: {}", d.result), t.bad()));
        }
        if let Some(s) = d.exit_status.filter(|&s| s != 0) {
            active.push(Span::styled(format!("  status={s}"), t.bad()));
        }
    }
    lines.push(Line::from(active));
    let mut file = vec![Span::styled("File    ", t.dim())];
    if !u.file_state.is_empty() {
        file.push(Span::styled(u.file_state.clone(), t.file_state(&u.file_state)));
        file.push(Span::raw("  "));
    }
    match det.map(|d| d.fragment.as_str()).filter(|p| !p.is_empty()) {
        Some(p) => file.push(Span::styled(p.to_string(), t.dim())),
        None if u.load != "loaded" => file.push(Span::styled(u.load.clone(), t.dim())),
        None => {}
    }
    lines.push(Line::from(file));
    if let Some(d) = det {
        let mut m = vec![];
        if d.main_pid > 0 {
            let comm = std::fs::read_to_string(format!("/proc/{}/comm", d.main_pid)).unwrap_or_default();
            m.extend(kv(t, "PID", format!("{} ({})", d.main_pid, comm.trim()), Style::new()));
        }
        if let Some(x) = d.tasks.filter(|&x| x > 0) {
            m.extend(kv(t, "Tasks", x.to_string(), Style::new()));
        }
        if let Some(x) = d.memory.filter(|&x| x > 0) {
            m.extend(kv(t, "Memory", fmt::bytes(x), t.warn()));
        }
        if let Some(x) = d.cpu_ns.filter(|&x| x > 0) {
            m.extend(kv(t, "CPU", fmt::cpu(x), t.info()));
        }
        if let Some(x) = d.restarts.filter(|&x| x > 0) {
            m.extend(kv(t, "Restarts", x.to_string(), t.warn()));
        }
        if !m.is_empty() {
            lines.push(Line::from(m));
        }
        let mut x = vec![];
        if d.next_elapse_us > 0 {
            x.extend(kv(t, "Next", fmt::when(d.next_elapse_us, &app.tz), t.magenta()));
        }
        if d.last_trigger_us > 0 {
            x.extend(kv(t, "Last", fmt::when(d.last_trigger_us, &app.tz), Style::new()));
        }
        if !d.triggered_by.is_empty() {
            x.extend(kv(t, "Triggered by", d.triggered_by.join(" "), t.magenta()));
        }
        if !d.triggers.is_empty() && u.kind() != "target" {
            x.extend(kv(t, "Triggers", d.triggers.join(" "), t.magenta()));
        }
        if !x.is_empty() {
            lines.push(Line::from(x));
        }
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn jheader(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    let Some(j) = &app.journal else { return };
    let mut v = vec![Span::styled(" qsvc ", t.accent()), Span::styled(" journal ", t.dim())];
    v.push(Span::styled(j.unit.clone(), Style::new().add_modifier(Modifier::BOLD)));
    v.push(Span::styled(format!(" ({})", j.scope.word()), t.dim()));
    if j.boot_only {
        v.push(Span::styled("  this boot", t.accent()));
    }
    if app.jprio > 0 {
        v.push(Span::styled(format!("  {}", PRIOS[app.jprio].1), t.warn()));
    }
    if !app.jfilter.is_empty() {
        v.push(Span::styled("  /", t.dim()));
        v.push(Span::styled(app.jfilter.clone(), t.warn()));
    }
    let state = if app.jscroll > 0 {
        let new = if app.jnew > 0 { format!(" · {} new", app.jnew) } else { String::new() };
        Span::styled(format!("paused{new} (G follows) "), t.warn())
    } else if j.ended {
        Span::styled("ended ", t.dim())
    } else {
        Span::styled("following ", t.ok())
    };
    f.render_widget(Paragraph::new(Line::from(v)), area);
    f.render_widget(Paragraph::new(Line::from(vec![Span::styled(format!("{} lines · ", app.jidx.len()), t.dim()), state]).right_aligned()), area);
}

/// Byte ranges of `s` that fit in `w` terminal columns each.
fn wrap_ranges(s: &str, w: usize) -> Vec<(usize, usize)> {
    let w = w.max(1);
    let mut out = vec![];
    let (mut start, mut col) = (0, 0);
    for (i, c) in s.char_indices() {
        let cw = c.width().unwrap_or(0);
        if col + cw > w && i > start {
            out.push((start, i));
            start = i;
            col = 0;
        }
        col += cw;
    }
    out.push((start, s.len()));
    out
}

fn styled_range<'a>(t: &Theme, l: &'a JLine, a: usize, b: usize) -> Line<'a> {
    let mut v = vec![];
    if a < l.msg_at {
        v.push(Span::styled(&l.text[a..b.min(l.msg_at)], t.dim()));
    }
    if b > l.msg_at {
        v.push(Span::styled(&l.text[a.max(l.msg_at)..b], t.prio(l.prio)));
    }
    Line::from(v)
}

fn entry_rows<'a>(t: &Theme, l: &'a JLine, w: usize, wrap: bool) -> Vec<Line<'a>> {
    if wrap {
        wrap_ranges(&l.text, w).into_iter().map(|(a, b)| styled_range(t, l, a, b)).collect()
    } else {
        vec![styled_range(t, l, 0, l.text.len())]
    }
}

fn journal(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let block = panel(t, "journal".into());
    let mut inner = block.inner(area);
    f.render_widget(block, area);
    let notes: Vec<String> = app.journal.as_ref().map(|j| j.notes.clone()).unwrap_or_default();
    if let Some(n) = notes.first() {
        f.render_widget(Paragraph::new(Span::styled(n.clone(), t.warn())), Rect { height: 1, ..inner });
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
    }
    let (h, w) = (inner.height as usize, inner.width as usize);
    app.jpage = h.max(1);
    let n = app.jidx.len();
    if n == 0 {
        let msg = match &app.journal {
            Some(j) if j.ended => "no journal entries",
            _ => "waiting for entries…",
        };
        f.render_widget(Paragraph::new(Span::styled(msg, t.dim())), inner);
        return;
    }
    app.jscroll = app.jscroll.min(n - 1);
    let end = n - 1 - app.jscroll;
    let mut rows: VecDeque<Line> = VecDeque::with_capacity(h + 4);
    let mut i = end as isize;
    while i >= 0 && rows.len() < h {
        if let Some(l) = app.jline(app.jidx[i as usize]) {
            for r in entry_rows(t, l, w, app.wrap).into_iter().rev() {
                if rows.len() == h {
                    break;
                }
                rows.push_front(r);
            }
        }
        i -= 1;
    }
    // Scrolled past the top: fill the rest of the screen from below instead.
    let mut last = end;
    while i < 0 && rows.len() < h && last + 1 < n {
        last += 1;
        if let Some(l) = app.jline(app.jidx[last]) {
            rows.extend(entry_rows(t, l, w, app.wrap));
        }
    }
    rows.truncate(h);
    f.render_widget(Paragraph::new(Vec::from(rows)), inner);
    app.jscroll = n - 1 - last;
}

fn footer(f: &mut Frame, area: Rect, app: &App, t: &Theme) {
    if matches!(app.mode, Mode::Search) {
        let (label, q) = if app.view == View::Journal { ("filter log", &app.jfilter) } else { ("search", &app.search) };
        let line = Line::from(vec![
            Span::styled(format!(" {label} /"), t.accent()),
            Span::raw(q.clone()),
            Span::styled("█", t.dim()),
            Span::styled("   Enter keep · Esc cancel", t.dim()),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if let Some((msg, err, _)) = &app.toast {
        let st = if *err { t.bad() } else { t.ok() };
        f.render_widget(Paragraph::new(Span::styled(format!(" {msg}"), st)), area);
        return;
    }
    let keys: &[(&str, &str)] = match app.view {
        View::List => &[
            ("⏎", "journal"),
            ("s/S/r", "start/stop/restart"),
            ("e/d", "enable/disable"),
            ("/", "search"),
            ("Tab", "scope"),
            ("t", "type"),
            ("f", "failed"),
            ("?", "help"),
            ("q", "quit"),
        ],
        View::Journal => &[
            ("Esc", "back"),
            ("s/S/r", "start/stop/restart"),
            ("/", "filter"),
            ("p", "priority"),
            ("b", "boot"),
            ("w", "wrap"),
            ("G", "follow"),
            ("?", "help"),
        ],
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
    let w = lines.iter().map(|l| l.width()).max().unwrap_or(20).clamp(30, 90) as u16 + 4;
    let r = centered(f.area(), w, lines.len() as u16 + 2);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel(t, title.into())), r);
}

fn help(f: &mut Frame, app: &App, t: &Theme) {
    let sect = |s: &'static str| Line::from(Span::styled(s, t.accent()));
    let k = |key: &'static str, d: &'static str| {
        Line::from(vec![Span::styled(format!("  {key:<14}"), Style::new().add_modifier(Modifier::BOLD)), Span::styled(d, t.dim())])
    };
    let mut lines = vec![
        sect("Actions (selected unit, or the journal's unit)"),
        k("s  S", "start / stop (stop asks first)"),
        k("r  l", "restart / reload"),
        k("e  d", "enable / disable (disable asks first)"),
        k("m  u", "mask / unmask (mask asks first)"),
        k("E", "edit: systemctl edit (drop-in override)"),
        k("D", "daemon-reload"),
    ];
    if app.qlog.is_some() {
        lines.push(k("L", "open in qlog: full journal, history, boots, search"));
    }
    lines.push(Line::from(""));
    if app.view == View::List {
        lines.extend([
            sect("Unit list"),
            k("↑↓ j k", "move    PgUp PgDn  g G  page / top / bottom"),
            k("⏎  →", "open the unit's live journal"),
            k("Tab  1 2 3", "all / system / user units"),
            k("t  T", "unit type: service timer socket target path mount all"),
            k("f  a", "failed only / active only"),
            k("/  Esc", "search name and description / clear"),
        ]);
    } else {
        lines.extend([
            sect("Journal"),
            k("↑↓ PgUp PgDn", "scroll (pauses following)"),
            k("G  End", "follow new lines again     g  Home  oldest"),
            k("/", "filter messages     p  priority: all notice+ warning+ error+"),
            k("b", "this boot only      w  wrap long lines"),
            k("Esc  q  ←", "back to the unit list"),
        ]);
    }
    lines.extend([Line::from(""), k("?", "this help     q quit (in list)     Ctrl-c quit")]);
    let r = centered(f.area(), 80, lines.len() as u16 + 2);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).block(panel(t, "keys".into())), r);
}

#[cfg(test)]
mod tests {
    use super::wrap_ranges;

    #[test]
    fn wraps_by_columns() {
        assert_eq!(wrap_ranges("abcdef", 4), vec![(0, 4), (4, 6)]);
        assert_eq!(wrap_ranges("", 4), vec![(0, 0)]);
        // Wide chars take two columns and are never split.
        assert_eq!(wrap_ranges("日本語", 4), vec![(0, 6), (6, 9)]);
        assert_eq!(wrap_ranges("日", 1), vec![(0, 3)]);
    }
}
