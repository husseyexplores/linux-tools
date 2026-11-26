#![forbid(unsafe_code)]

mod app;
mod doctor;
mod edit;
mod mime;
mod theme;
mod ui;
mod xdg;

use anyhow::{bail, Result};
use app::App;
use clap::Parser;
use crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, text::Line, Terminal};
use std::{io, time::Instant};
use xdg::{Cat, Db, Env};

/// Which app opens which file type or link: see it, change it with one key, and find out why.
#[derive(Parser)]
#[command(name = "qopenwith", version)]
struct Cli {
    /// A file, folder, .ext, MIME type (image/png) or URL (https://, mailto:) to jump to
    target: Option<String>,
    /// Print TARGET's default app, why it's the default, and the other apps that open it
    #[arg(short, long, requires = "target")]
    query: bool,
    /// Make APP (desktop ID or name) the default for TARGET
    #[arg(long, value_name = "APP", requires = "target")]
    set: Option<String>,
    /// Print what the doctor finds (broken entries, missing apps, stale caches)
    #[arg(long)]
    doctor: bool,
    /// Print every type and its default, optionally of one category (documents, images, video, audio, archives, web, text, folders, other)
    #[arg(long, value_name = "CATEGORY", num_args = 0..=1, default_missing_value = "all")]
    list: Option<String>,
    /// Restore the last backup of ~/.config/mimeapps.list
    #[arg(long)]
    undo: bool,
    /// Print type and xdg-mime's predicted answer (for testing against xdg-mime)
    #[arg(long, hide = true)]
    debug_xdg_mime: bool,
    /// Disable colors (also honors NO_COLOR)
    #[arg(long)]
    no_color: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mono = cli.no_color || std::env::var_os("NO_COLOR").is_some();
    let env = Env::from_env();
    let mut store = edit::Store::new(&env.state_home);
    if cli.undo {
        let target = env.target();
        let b = store.restore_latest(&target)?;
        println!("restored {} from {}", env.short(&target), store.dir.join("backups").join(b).display());
        return Ok(());
    }
    let mut db = Db::load(env);

    if cli.doctor {
        let f = doctor::run(&db);
        if f.is_empty() {
            println!("All good: nothing to fix.");
        }
        for x in f {
            let m = match x.sev {
                doctor::Sev::Error => "✗",
                doctor::Sev::Warn => "!",
                doctor::Sev::Info => "i",
            };
            println!("{m} {}", x.title);
            for d in &x.detail {
                println!("    {d}");
            }
            if let Some((l, _)) = &x.fix {
                println!("    fix (in qopenwith, D): {l}");
            }
        }
        return Ok(());
    }
    if cli.debug_xdg_mime {
        for r in &db.types {
            println!("{}\t{}", r.name, r.res.xdg_mime.as_deref().unwrap_or("-"));
        }
        return Ok(());
    }
    if let Some(c) = &cli.list {
        let cat = if c == "all" { None } else { Some(Cat::parse(c).ok_or_else(|| anyhow::anyhow!("unknown category {c}"))?) };
        for r in db.types.iter().filter(|r| cat.is_none_or(|c| c == r.cat)) {
            let d = r.res.default.as_deref().unwrap_or("-");
            println!("{}\t{}\t{d}", r.cat.name(), r.name);
        }
        return Ok(());
    }

    let ty = match &cli.target {
        Some(t) => match db.target_type(t) {
            Some(ty) => Some(ty),
            None if cli.query || cli.set.is_some() => bail!("can't tell the type of {t}: give a file, .ext, MIME type or URL"),
            None => None,
        },
        None => None,
    };

    if let (Some(app), Some(ty)) = (&cli.set, &ty) {
        let id = find_app(&db, app)?;
        let mut keys = vec![ty.clone()];
        keys.extend(db.mime.aliases_of(ty));
        let ch = [edit::Change::Edit(db.env.target(), vec![edit::Op::SetDefault { keys, app: id.clone(), assoc: true }])];
        store.commit(&format!("{ty} → {id}"), &ch)?;
        let db = db.reloaded();
        let now = db.row(ty).and_then(|r| r.res.default.clone());
        println!("{ty} → {} ({id}), saved to {}", db.app_name(&id), db.env.short(&db.env.target()));
        if now.as_ref() != Some(&id) {
            let r = &db.row(ty).unwrap().res;
            eprintln!("warning: {ty} still opens with {}; this file wins:", now.as_deref().unwrap_or("nothing"));
            for l in ui::why_lines(&db, r, &theme::Theme { mono: true }, ty) {
                eprintln!("  {}", text(&l));
            }
            if !db.user_overrides(ty).is_empty() {
                eprintln!("Run `qopenwith {ty}` and pick the app there to change that file too.");
            }
        }
        return Ok(());
    }
    if cli.query {
        let ty = ty.unwrap();
        db.ensure_type(&ty);
        query(&db, &ty);
        return Ok(());
    }

    let mut app = App::new(db, store, mono);
    if let Some(ty) = &ty {
        app.jump(ty);
    } else if let Some(t) = &cli.target {
        app.search = t.clone();
        app.refilter();
    }
    run(&mut app)
}

fn text(l: &Line) -> String {
    l.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// An app from a desktop ID, a name, or an unambiguous part of either.
fn find_app(db: &Db, s: &str) -> Result<String> {
    let inst: Vec<&xdg::App> = db.apps.iter().filter(|a| db.installed(&a.id)).collect();
    let l = s.to_lowercase();
    let id = if l.ends_with(".desktop") { l.clone() } else { format!("{l}.desktop") };
    if let Some(a) = inst.iter().find(|a| a.id.to_lowercase() == id) {
        return Ok(a.id.clone());
    }
    let exact: Vec<_> = inst.iter().filter(|a| a.name.to_lowercase() == l).collect();
    if exact.len() == 1 {
        return Ok(exact[0].id.clone());
    }
    let part: Vec<_> = inst.iter().filter(|a| a.id.to_lowercase().contains(&l) || a.name.to_lowercase().contains(&l)).collect();
    match part.len() {
        1 => Ok(part[0].id.clone()),
        0 => bail!("no installed app matches {s}"),
        _ => bail!("{s} matches {} apps: {}", part.len(), part.iter().take(8).map(|a| a.id.as_str()).collect::<Vec<_>>().join(", ")),
    }
}

fn query(db: &Db, ty: &str) {
    let r = db.row(ty).unwrap();
    let c = db.mime.comment(ty);
    let exts = db.mime.exts(ty).iter().take(6).cloned().collect::<Vec<_>>().join(" ");
    println!("{ty}{}{}", if c.is_empty() { String::new() } else { format!("  {c}") }, if exts.is_empty() { String::new() } else { format!("  ({exts})") });
    match &r.res.default {
        Some(d) => println!("default: {} ({d})", db.app_name(d)),
        None => println!("default: none"),
    }
    let t = theme::Theme { mono: true };
    for (i, l) in ui::why_lines(db, &r.res, &t, ty).iter().enumerate() {
        println!("{} {}", if i == 0 { "why:    " } else { "        " }, text(l));
    }
    for n in ui::notes(db, &r.res, ty) {
        println!("note:    {n}");
    }
    for (i, c) in r.res.cands.iter().enumerate() {
        let mark = if r.res.default.as_ref() == Some(&c.id) { "*" } else { " " };
        let mut via = c.via.as_ref().map(|v| format!("  (via {v})")).unwrap_or_default();
        if c.src == xdg::Src::Uncached {
            via.push_str(if db.app(&c.id).is_some_and(|a| !db.visible(a)) { "  (its folder isn't in XDG_DATA_DIRS)" } else { "  (not in mimeinfo.cache)" });
        }
        println!("{} {mark} {}  {}{via}", if i == 0 { "apps:   " } else { "        " }, db.app_name(&c.id), c.id);
    }
}

fn setup() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)
}

fn restore() {
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    let _ = disable_raw_mode();
}

fn run(app: &mut App) -> Result<()> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info)
    }));
    setup()?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    term.clear()?;
    let res = (|| -> Result<()> {
        loop {
            app.tick();
            term.draw(|f| ui::draw(f, app))?;
            // Sleep until a key comes (or a message times out); nothing polls while idle.
            let ready = match app.deadline() {
                Some(d) => event::poll(d.saturating_duration_since(Instant::now()))?,
                None => true,
            };
            if !ready {
                continue;
            }
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
                _ => {}
            }
            if app.quit {
                return Ok(());
            }
        }
    })();
    restore();
    res
}
