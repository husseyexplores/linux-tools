use crate::{
    app::{App, Mode, Prompt},
    fmt,
    journal::{BootSel, Entry, Scope, Side},
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const PRIO: [&str; 8] = ["emerg", "alert", "crit", "err", "warning", "notice", "info", "debug"];

/// One screen row of an entry's message: line number and byte range within that line.
struct Seg {
    line: usize,
    start: usize,
    end: usize,
}

fn prefix_w(e: &Entry) -> usize {
    e.time.width() + 1 + e.ident.width() + 2
}

/// Continuation rows line up under the message, unless the prefix is very wide.
fn indent(e: &Entry, w: usize) -> usize {
    let p = prefix_w(e);
    if p * 2 <= w {
        p
    } else {
        2
    }
}

/// Splits `s` into pieces of at most `first` then `rest` columns.
fn split(s: &str, first: usize, rest: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut start, mut cols) = (0, 0);
    let mut avail = first.max(1);
    for (i, c) in s.char_indices() {
        let cw = c.width().unwrap_or(0);
        if cols + cw > avail && i > start {
            out.push((start, i));
            start = i;
            cols = 0;
            avail = rest.max(1);
        }
        cols += cw;
    }
    out.push((start, s.len()));
    out
}

fn segs(e: &Entry, w: usize, wrap: bool) -> Vec<Seg> {
    let ind = indent(e, w);
    let mut v = Vec::new();
    for (k, line) in e.lines().enumerate() {
        if !wrap {
            v.push(Seg { line: k, start: 0, end: line.len() });
            continue;
        }
        let first = if k == 0 { w.saturating_sub(prefix_w(e)) } else { w.saturating_sub(ind) };
        for (s, t) in split(line, first, w.saturating_sub(ind)) {
            v.push(Seg { line: k, start: s, end: t });
        }
    }
    v
}

fn msg_rows(e: &Entry, w: usize, wrap: bool) -> usize {
    if wrap {
        segs(e, w, true).len()
    } else {
        e.lines().count()
    }
}

fn has_sep(app: &App, i: usize) -> bool {
    i > 0 && app.entries[i - 1].boot != app.entries[i].boot
}

fn rows_of(app: &App, i: usize, w: usize) -> usize {
    usize::from(has_sep(app, i)) + msg_rows(&app.entries[i], w, app.wrap)
}

/// The top row that shows entry `sel` as the last thing on screen.
fn bottom_aligned(app: &App, sel: usize, w: usize, h: usize) -> (usize, usize) {
    let mut need = h;
    let mut i = sel;
    loop {
        let r = rows_of(app, i, w);
        if r >= need {
            return (i, r - need);
        }
        need -= r;
        if i == 0 {
            return (0, 0);
        }
        i -= 1;
    }
}

/// Keeps the selection on screen, moving the view as little as possible.
fn viewport(app: &mut App, w: usize, h: usize) {
    let len = app.entries.len();
    if len == 0 || h == 0 {
        app.top = (0, 0);
        return;
    }
    let sel = app.sel.min(len - 1);
    let top = (app.top.0.min(len - 1), app.top.1);
    if app.follow {
        app.top = bottom_aligned(app, sel, w, h);
        return;
    }
    if sel < top.0 || (sel == top.0 && top.1 > 0) {
        app.top = (sel, 0);
        return;
    }
    let mut used = rows_of(app, top.0, w).saturating_sub(top.1);
    for i in top.0 + 1..=sel {
        used += rows_of(app, i, w);
        if used > h {
            break;
        }
    }
    app.top = if used > h { bottom_aligned(app, sel, w, h) } else { top };
    // Never leave empty rows at the bottom while there are entries above the view.
    if app.top.0 > 0 || app.top.1 > 0 {
        let mut rows = rows_of(app, app.top.0, w).saturating_sub(app.top.1);
        for i in app.top.0 + 1..len {
            rows += rows_of(app, i, w);
            if rows >= h {
                return;
            }
        }
        if rows < h {
            app.top = bottom_aligned(app, len - 1, w, h);
        }
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let banner = app.banner;
    let unit = app.filter.unit.is_some();
    let [head, ban, body, ubar, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(u16::from(banner)),
        Constraint::Min(1),
        Constraint::Length(u16::from(unit)),
        Constraint::Length(1),
    ])
    .areas(area);
    app.view_h = body.height as usize;
    viewport(app, body.width as usize, body.height as usize);

    f.render_widget(Paragraph::new(header(app, head.width as usize)), head);
    if banner {
        let t = &app.theme;
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" Only your own logs are visible. ", t.warn().add_modifier(Modifier::BOLD)),
                Span::styled("To see system services: sudo usermod -aG systemd-journal $USER, then log in again.", t.warn()),
                Span::styled("  x hides", t.dim()),
            ])),
            ban,
        );
    }
    draw_log(f, app, body);
    if unit {
        f.render_widget(Paragraph::new(unit_bar(app)), ubar);
    }
    f.render_widget(Paragraph::new(footer(app, foot.width as usize)), foot);

    match &app.mode {
        Mode::Picker(_) => draw_picker(f, app, area),
        Mode::Detail { .. } => draw_detail(f, app, area),
        Mode::Help => draw_help(f, app, area),
        _ => {}
    }
}

fn boot_label(app: &App, b: &BootSel) -> String {
    match b {
        BootSel::Offset(n) => format!("boot {n}"),
        BootSel::Id(id) => match app.boots.as_ref().and_then(|bs| bs.iter().position(|x| &x.id == id).map(|i| i as i64 - (bs.len() as i64 - 1))) {
            Some(off) => format!("boot {off}"),
            None => format!("boot {}", id.get(..8).unwrap_or(id)),
        },
    }
}

fn header(app: &App, w: usize) -> Line<'static> {
    let t = &app.theme;
    let mut chips: Vec<String> = Vec::new();
    if let Some(b) = &app.filter.boot {
        chips.push(boot_label(app, b));
    }
    if let Some(u) = &app.filter.unit {
        chips.push(if u.scope == Some(Scope::User) { format!("{} (user)", u.name) } else { u.name.clone() });
    }
    if let Some(p) = app.filter.prio {
        chips.push(format!("{}+", PRIO[p as usize]));
    }
    if app.filter.kernel {
        chips.push("kernel".into());
    }
    match (app.filter.since, app.filter.until) {
        (Some(s), Some(u)) => chips.push(format!("{} → {}", fmt::short(s, &app.tz), fmt::short(u, &app.tz))),
        (Some(s), None) => chips.push(format!("since {}", fmt::short(s, &app.tz))),
        (None, Some(u)) => chips.push(format!("until {}", fmt::short(u, &app.tz))),
        _ => {}
    }
    if let Some(g) = &app.filter.grep {
        chips.push(format!("only \"{}\"", g.text));
    } else if let Some(s) = &app.search {
        chips.push(format!("/{}", s.text));
    }

    let (status, style) = if let Some((side, ts)) = app.finding {
        let dir = if side == Side::Older { "back" } else { "forward" };
        let at = ts.map(|ts| format!(", at {}", fmt::short(ts, &app.tz))).unwrap_or_default();
        (format!("searching {dir}{at}…  Esc stops"), t.info())
    } else if app.loading() {
        ("loading…".to_string(), t.info())
    } else if app.follow {
        ("● LIVE".to_string(), t.ok().add_modifier(Modifier::BOLD))
    } else if app.new_count > 0 {
        (format!("❚❚ FROZEN · {} new  Space resumes", app.new_count), t.warn().add_modifier(Modifier::BOLD))
    } else if app.filter.until.is_some_and(|u| u <= fmt::now_us()) {
        ("past range".to_string(), t.dim())
    } else {
        ("❚❚ FROZEN".to_string(), t.warn())
    };

    let mut spans = vec![Span::styled(" qlog ", t.accent())];
    let mut used = 6;
    if chips.is_empty() {
        spans.push(Span::styled("all entries", t.dim()));
        used += 11;
    }
    for c in chips {
        let s = format!(" {c} ");
        used += s.width() + 1;
        spans.push(Span::styled(s, t.chip().add_modifier(Modifier::REVERSED)));
        spans.push(Span::raw(" "));
    }
    let sw = status.width() + 1;
    if used + sw < w {
        spans.push(Span::raw(" ".repeat(w - used - sw)));
    }
    spans.push(Span::styled(status, style));
    Line::from(spans)
}

fn sep_line(app: &App, e: &Entry, w: usize) -> Line<'static> {
    let t = &app.theme;
    let label = app
        .boots
        .as_ref()
        .and_then(|bs| {
            let n = bs.len() as i64;
            bs.iter().enumerate().find(|(_, b)| b.id.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()) == Some(e.boot)).map(|(i, b)| {
                format!(" boot {} · {} · {} ", i as i64 - (n - 1), b.id.get(..8).unwrap_or(""), fmt::short(b.first, &app.tz))
            })
        })
        .unwrap_or_else(|| " new boot ".to_string());
    let side = w.saturating_sub(label.width()) / 2;
    let rest = w.saturating_sub(side + label.width());
    Line::from(vec![
        Span::styled("─".repeat(side), t.dim()),
        Span::styled(label, t.accent()),
        Span::styled("─".repeat(rest), t.dim()),
    ])
}

/// The message part of one row, with search matches highlighted.
fn msg_spans(app: &App, line: &str, start: usize, end: usize, style: Style, buf: &mut Vec<u8>) -> Vec<Span<'static>> {
    let piece = &line[start..end];
    let Some(p) = &app.search else { return vec![Span::styled(piece.to_string(), style)] };
    let mut out = Vec::new();
    let mut at = start;
    for (a, b) in p.find_all(line, buf) {
        let (a, b) = (a.max(start), b.min(end));
        if a >= b || a < at {
            continue;
        }
        if a > at {
            out.push(Span::styled(line[at..a].to_string(), style));
        }
        out.push(Span::styled(line[a..b].to_string(), app.theme.hit()));
        at = b;
    }
    if at < end {
        out.push(Span::styled(line[at..end].to_string(), style));
    }
    out
}

fn draw_log(f: &mut Frame, app: &App, area: Rect) {
    let t = &app.theme;
    let (w, h) = (area.width as usize, area.height as usize);
    if app.entries.is_empty() {
        let msg = if app.loading() || app.finding.is_some() {
            vec![Line::styled("loading…", t.dim())]
        } else {
            vec![
                Line::styled("No entries match.", t.dim()),
                Line::styled("c clears all filters · u picks another unit · ? keys", t.dim()),
            ]
        };
        let y = area.y + area.height / 3;
        f.render_widget(Paragraph::new(msg).centered(), Rect { y, height: area.height.saturating_sub(y - area.y), ..area });
        return;
    }
    let sel = app.sel.min(app.entries.len() - 1);
    let mut lines: Vec<Line> = Vec::with_capacity(h);
    let mut buf = Vec::new();
    let (mut i, mut skip) = app.top;
    while lines.len() < h && i < app.entries.len() {
        let e = &app.entries[i];
        let selected = i == sel;
        let mut rows: Vec<Line> = Vec::new();
        if has_sep(app, i) {
            rows.push(sep_line(app, e, w));
        }
        let msgs: Vec<&str> = e.lines().collect();
        let pstyle = t.prio(e.prio);
        let ind = indent(e, w);
        for s in segs(e, w, app.wrap) {
            let line = msgs[s.line];
            let mut spans = Vec::new();
            if s.line == 0 && s.start == 0 {
                spans.push(Span::styled(e.time.clone(), t.dim()));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(e.ident.clone(), t.ident(&e.ident)));
                spans.push(Span::raw(": "));
            } else {
                spans.push(Span::raw(" ".repeat(ind)));
            }
            spans.extend(msg_spans(app, line, s.start, s.end, pstyle, &mut buf));
            let mut l = Line::from(spans);
            if selected {
                l = l.patch_style(t.sel());
            }
            rows.push(l);
        }
        for r in rows.into_iter().skip(skip) {
            if lines.len() >= h {
                break;
            }
            lines.push(r);
        }
        skip = 0;
        i += 1;
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn unit_bar(app: &App) -> Line<'static> {
    let t = &app.theme;
    let Some(u) = &app.filter.unit else { return Line::default() };
    let Some(s) = &app.unit_state else {
        return Line::from(vec![Span::styled(format!(" … {}", u.name), t.dim())]);
    };
    if !s.loaded && s.active.is_empty() {
        return Line::from(vec![Span::styled(format!(" ○ {}  not loaded right now", u.name), t.dim())]);
    }
    let st = t.active(&s.active);
    let mut v = vec![
        Span::styled(" ● ", st),
        Span::styled(s.name.clone(), Style::new().add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(format!("{} ({})", s.active, s.sub), st),
    ];
    let mut info = Vec::new();
    if s.since_us > 0 {
        info.push(format!("since {} ago", fmt::dur(fmt::now_us().saturating_sub(s.since_us) / 1_000_000)));
    }
    if s.pid > 0 {
        info.push(format!("pid {}", s.pid));
    }
    if let Some(m) = s.memory {
        info.push(format!("mem {}", fmt::bytes(m)));
    }
    if let Some(r) = s.restarts.filter(|&r| r > 0) {
        info.push(format!("{r} restarts"));
    }
    if !s.result.is_empty() && s.result != "success" {
        info.push(format!("result {}", s.result));
    }
    if !info.is_empty() {
        v.push(Span::styled(format!(" · {}", info.join(" · ")), t.dim()));
    }
    if app.qsvc.is_some() {
        v.push(Span::styled("   S manage in qsvc", t.dim()));
    }
    Line::from(v)
}

fn gauge(app: &App, width: usize) -> Vec<Span<'static>> {
    let t = &app.theme;
    let (Some((a, b)), Some(e)) = (app.span, app.selected()) else { return vec![] };
    let b = b.max(fmt::now_us().min(b + 3_600_000_000));
    if b <= a || width < 4 {
        return vec![];
    }
    let pos = ((e.ts.saturating_sub(a)) as f64 / (b - a) as f64 * (width - 1) as f64).round() as usize;
    let pos = pos.min(width - 1);
    vec![
        Span::styled("━".repeat(pos), t.dim()),
        Span::styled("●", t.accent()),
        Span::styled("━".repeat(width - 1 - pos), t.dim()),
    ]
}

fn footer(app: &App, w: usize) -> Line<'static> {
    let t = &app.theme;
    if let Mode::Prompt(p, buf) = &app.mode {
        let label = match p {
            Prompt::Search => " / ",
            Prompt::Time => " time (-1h, today, 10:00..11:30, 2026-11-25; empty clears): ",
        };
        return Line::from(vec![
            Span::styled(label, t.accent()),
            Span::raw(buf.clone()),
            Span::styled("█", t.dim()),
        ]);
    }
    let mut v = Vec::new();
    let mut used = 0;
    if let Some(e) = app.selected() {
        let s = format!(" {} ", e.time);
        used += s.width();
        v.push(Span::styled(s, Style::new().add_modifier(Modifier::BOLD)));
        if let Some((a, _)) = app.span {
            let first = format!("{} ", fmt::short(a, &app.tz));
            let gw = (w / 5).clamp(10, 30);
            used += first.width() + gw + 5;
            v.push(Span::styled(first, t.dim()));
            v.extend(gauge(app, gw));
            v.push(Span::styled(" now ", t.dim()));
        }
    }
    let (right, style) = match app.toast_text() {
        Some((m, bad)) => (m.to_string(), if bad { t.bad() } else { t.info() }),
        None => ("Space freeze · / search · u unit · e errors · b boot · t time · ? keys ".to_string(), t.dim()),
    };
    let rw = right.width();
    if used + rw < w {
        v.push(Span::raw(" ".repeat(w - used - rw)));
        v.push(Span::styled(right, style));
    } else if used < w {
        let mut s = String::new();
        let mut cols = 0;
        for c in right.chars() {
            cols += c.width().unwrap_or(0);
            if used + 1 + cols > w {
                break;
            }
            s.push(c);
        }
        v.push(Span::raw(" "));
        v.push(Span::styled(s, style));
    }
    Line::from(v)
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn draw_picker(f: &mut Frame, app: &App, area: Rect) {
    let Mode::Picker(p) = &app.mode else { return };
    let t = &app.theme;
    let r = centered(area, 70, area.height.saturating_sub(4).max(8));
    f.render_widget(Clear, r);
    let block = Block::default().borders(Borders::ALL).border_style(t.dim()).title(Span::styled(format!(" {} ", p.title), t.accent()));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let items = p.visible();
    let h = inner.height.saturating_sub(1) as usize;
    let first = p.sel.saturating_sub(h.saturating_sub(1));
    let mut lines = vec![Line::from(vec![Span::styled("› ", t.accent()), Span::raw(p.query.clone()), Span::styled("█", t.dim())])];
    for (i, it) in items.iter().enumerate().skip(first).take(h) {
        let mut l = Line::from(vec![Span::raw(format!(" {}", it.label)), Span::styled(format!("  {}", it.hint), t.dim())]);
        if i == p.sel {
            l = l.patch_style(t.sel());
        }
        lines.push(l);
    }
    if items.is_empty() {
        lines.push(Line::styled(" no match", t.dim()));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_detail(f: &mut Frame, app: &mut App, area: Rect) {
    let t = &app.theme;
    let r = centered(area, area.width.saturating_sub(6), area.height.saturating_sub(2));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(t.dim())
        .title(Span::styled(" Entry fields ", t.accent()))
        .title_bottom(Span::styled(" ↑↓ scroll · y copy all · Esc close ", t.dim()));
    let inner = block.inner(r);
    let mut lines = Vec::new();
    match &app.mode {
        Mode::Detail { fields: Some(fields), .. } => {
            let kw = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0).min(28);
            for (k, v) in fields {
                for (n, part) in v.split('\n').enumerate() {
                    let key = if n == 0 { format!("{k:>kw$} ") } else { " ".repeat(kw + 1) };
                    let style = if k == "MESSAGE" { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() };
                    lines.push(Line::from(vec![Span::styled(key, t.dim()), Span::styled(part.to_string(), style)]));
                }
            }
        }
        _ => lines.push(Line::styled("loading…", t.dim())),
    }
    let max = lines.len().saturating_sub(inner.height as usize);
    if let Mode::Detail { scroll, .. } = &mut app.mode {
        *scroll = (*scroll).min(max);
        let s = *scroll;
        f.render_widget(Clear, r);
        f.render_widget(block, r);
        f.render_widget(Paragraph::new(lines.into_iter().skip(s).collect::<Vec<_>>()), inner);
    }
}

fn draw_help(f: &mut Frame, app: &App, area: Rect) {
    let t = &app.theme;
    let mut keys: Vec<(&str, &str)> = vec![
        ("↑↓ j k", "move"),
        ("PgUp PgDn ^u ^d", "page / half page"),
        ("g  G", "oldest entry / newest entry, follow live"),
        ("Space", "freeze / resume the live view"),
        ("u  U", "pick a unit / all units"),
        ("e", "errors only (err and worse)"),
        ("p", "cycle priority: notice+, warning+, err+, crit+, all"),
        ("b  B", "pick a boot / all boots"),
        ("t", "time range: -1h, today, 10:00..11:30, 2026-11-25"),
        ("K", "kernel messages only"),
        ("/", "search (case-insensitive unless it has capitals)"),
        ("n  N", "next match older / newer"),
        ("f", "show only lines matching the search"),
        ("c", "clear all filters"),
        ("Enter", "all fields of the entry"),
        ("y", "copy the line"),
    ];
    if app.qsvc.is_some() {
        keys.push(("S", "open the unit in qsvc (start, stop, restart…)"));
    }
    keys.extend([("w", "wrap long lines"), ("x", "hide the permissions banner"), ("q", "quit")]);
    let r = centered(area, 80, keys.len() as u16 + 2);
    f.render_widget(Clear, r);
    let block = Block::default().borders(Borders::ALL).border_style(t.dim()).title(Span::styled(" Keys ", t.accent()));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let lines: Vec<Line> = keys.iter().map(|(k, d)| Line::from(vec![Span::styled(format!(" {k:<16}"), t.accent()), Span::raw(d.to_string())])).collect();
    f.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_by_width() {
        assert_eq!(split("abcdef", 4, 2), vec![(0, 4), (4, 6)]);
        assert_eq!(split("abcdefgh", 3, 2), vec![(0, 3), (3, 5), (5, 7), (7, 8)]);
        assert_eq!(split("", 3, 3), vec![(0, 0)]);
        // Wide characters never split and never overflow.
        assert_eq!(split("日本語", 4, 4), vec![(0, 6), (6, 9)]);
    }
}
