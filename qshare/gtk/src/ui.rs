use crate::root;
use gtk::{gio, glib, prelude::*};
use qshare_core::{
    client::{self, Ev, Found, Health, Host, RShare},
    conf::{self, Conf, Spec},
    doctor::{self, ConfFix, Finding, Firewall, Fix, Sev},
    fstab::{self, Fstab},
    plan::{self, FileKind, Op, Plan, Read, Umount, UserAct},
    server::{self, PathState, SmbUser, Status},
    service::{self, Action, Outcome, SvcOp},
    sys::{self, Accounts, Distro, Pkg, Unit},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{channel, Receiver, Sender},
    time::Duration,
};

// ---------------------------------------------------------------- state

pub struct St {
    pub me: String,
    pub acc: Accounts,
    pub conf_path: PathBuf,
    pub live: bool,
    pub conf: Conf,
    pub conf_text: String,
    pub conf_exists: bool,
    pub conf_err: Option<String>,
    pub fstab_path: PathBuf,
    pub live_fstab: bool,
    pub fstab: Fstab,
    pub fstab_text: String,
    pub units: Vec<Unit>,
    pub users: Option<Vec<SmbUser>>,
    pub status: Option<Status>,
    pub findings: Vec<Finding>,
    pub fw: Option<Firewall>,
    pub fw_rules: Option<String>,
    pub hosts: Vec<Host>,
    pub rshares: HashMap<String, Result<Vec<RShare>, String>>,
    pub creds: HashMap<String, (String, PathBuf)>,
    pub vers: HashMap<String, Option<String>>,
    pub mrows: Vec<MRow>,
    pub health: HashMap<String, Health>,
    pub scanning: usize,
}

#[derive(Clone)]
pub struct MRow {
    pub src: String,
    pub mp: String,
    pub mounted: bool,
    pub auto: bool,
    pub entry: Option<fstab::Entry>,
}

pub struct Ui {
    win: gtk::ApplicationWindow,
    st: RefCell<St>,
    d: Distro,
    bar: gtk::Label,
    shares: gtk::ListBox,
    share_info: gtk::Label,
    users: gtk::ListBox,
    user_info: gtk::Label,
    svcs: gtk::ListBox,
    conns: gtk::ListBox,
    status_info: gtk::Label,
    findings: gtk::ListBox,
    finding_info: gtk::Label,
    fix_btn: gtk::Button,
    hosts: gtk::ListBox,
    rshares: gtk::ListBox,
    host_info: gtk::Label,
    mounts: gtk::ListBox,
    mount_info: gtk::Label,
    vers_entry: RefCell<Option<(String, gtk::Entry)>>,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
}

type U = Rc<Ui>;

#[derive(Clone, Copy)]
enum Then {
    Conf,
    Users,
    Fstab,
    Doctor,
    Services,
}

// ---------------------------------------------------------------- small widgets

fn label(t: &str) -> gtk::Label {
    gtk::Label::builder().label(t).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).selectable(true).build()
}

fn dim(t: &str) -> gtk::Label {
    let l = label(t);
    l.add_css_class("dim-label");
    l
}

fn cell(t: &str, width: i32, class: Option<&str>) -> gtk::Label {
    let l = gtk::Label::builder().label(t).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
    if width > 0 {
        l.set_width_chars(width);
        l.set_max_width_chars(width);
    } else {
        l.set_hexpand(true);
    }
    if let Some(c) = class {
        l.add_css_class(c);
    }
    l
}

fn row(cells: &[gtk::Label]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.set_margin_top(4);
    b.set_margin_bottom(4);
    b.set_margin_start(6);
    b.set_margin_end(6);
    for c in cells {
        b.append(c);
    }
    b
}

fn header(cols: &[(&str, i32)]) -> gtk::Box {
    // Same font as the rows, so fixed-width columns line up.
    let cells: Vec<gtk::Label> = cols.iter().map(|(t, w)| cell(t, *w, Some("dim-label"))).collect();
    row(&cells)
}

fn clear(l: &gtk::ListBox) {
    while let Some(c) = l.first_child() {
        l.remove(&c);
    }
}

fn sel(l: &gtk::ListBox) -> Option<usize> {
    l.selected_row().map(|r| r.index() as usize)
}

fn reselect(l: &gtk::ListBox, i: Option<usize>) {
    if let Some(r) = i.and_then(|i| l.row_at_index(i as i32)).or_else(|| l.row_at_index(0)) {
        l.select_row(Some(&r));
    }
}

fn btn(t: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::with_label(t);
    if !tip.is_empty() {
        b.set_tooltip_text(Some(tip));
    }
    b
}

fn on(b: &gtk::Button, u: &U, f: fn(&U)) {
    let u = u.clone();
    b.connect_clicked(move |_| f(&u));
}

fn scrolled(w: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(w).vexpand(true).hexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build()
}

/// A page: buttons on top, a list with its column header on the left, details on the right.
fn page(buttons: &[&gtk::Button], head: Option<gtk::Box>, list: &gtk::ListBox, info: &gtk::Label, extra: Option<&gtk::Widget>) -> gtk::Box {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    outer.set_margin_top(8);
    outer.set_margin_bottom(4);
    outer.set_margin_start(8);
    outer.set_margin_end(8);
    let tb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for b in buttons {
        tb.append(*b);
    }
    outer.append(&tb);
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_vexpand(true);
    let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
    if let Some(h) = head {
        left.append(&h);
    }
    list.set_selection_mode(gtk::SelectionMode::Browse);
    // A click selects; a double click (or Enter) opens.
    list.set_activate_on_single_click(false);
    left.append(&scrolled(list));
    let frame = gtk::Frame::new(None);
    frame.set_child(Some(&left));
    paned.set_start_child(Some(&frame));
    paned.set_resize_start_child(true);
    let rb = gtk::Box::new(gtk::Orientation::Vertical, 6);
    rb.set_margin_start(10);
    info.set_valign(gtk::Align::Start);
    let isc = scrolled(info);
    if let Some(e) = extra {
        // A second list below: the details take only what they need.
        isc.set_vexpand(false);
        isc.set_propagate_natural_height(true);
        isc.set_max_content_height(140);
        rb.append(&isc);
        rb.append(e);
    } else {
        rb.append(&isc);
    }
    paned.set_end_child(Some(&rb));
    paned.set_position(560);
    outer.append(&paned);
    outer
}

// ---------------------------------------------------------------- build

pub fn build(app: &gtk::Application, conf_path: PathBuf, fstab_path: PathBuf) {
    follow_dark_preference();
    let css = gtk::CssProvider::new();
    #[allow(deprecated)]
    css.load_from_data(".ok { color: #2e9a4e; } .bad { color: #d03b3b; } .warn { color: #c88a00; } .heading { font-weight: bold; opacity: 0.7; } .mono { font-family: monospace; }");
    if let Some(d) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    let win = gtk::ApplicationWindow::builder().application(app).title("qshare — file sharing").default_width(1100).default_height(700).build();
    let (tx, rx) = channel();
    let d = Distro::detect();
    let live = fs::canonicalize(&conf_path).ok() == fs::canonicalize("/etc/samba/smb.conf").ok() || conf_path == Path::new("/etc/samba/smb.conf");
    let live_fstab = fs::canonicalize(&fstab_path).ok() == fs::canonicalize("/etc/fstab").ok();
    let st = St {
        me: sys::me(),
        acc: Accounts::load(),
        conf_path,
        live,
        conf: Conf::default(),
        conf_text: String::new(),
        conf_exists: false,
        conf_err: None,
        fstab_path,
        live_fstab,
        fstab: Fstab::default(),
        fstab_text: String::new(),
        units: sys::units(&d),
        users: None,
        status: None,
        findings: vec![],
        fw: None,
        fw_rules: None,
        hosts: vec![],
        rshares: HashMap::new(),
        creds: HashMap::new(),
        vers: HashMap::new(),
        mrows: vec![],
        health: HashMap::new(),
        scanning: 0,
    };
    let u: U = Rc::new(Ui {
        win: win.clone(),
        st: RefCell::new(st),
        d,
        bar: dim(""),
        shares: gtk::ListBox::new(),
        share_info: label(""),
        users: gtk::ListBox::new(),
        user_info: label(""),
        svcs: gtk::ListBox::new(),
        conns: gtk::ListBox::new(),
        status_info: label(""),
        findings: gtk::ListBox::new(),
        finding_info: label(""),
        fix_btn: btn("Fix…", "Shows what it will do, then asks"),
        hosts: gtk::ListBox::new(),
        rshares: gtk::ListBox::new(),
        host_info: label(""),
        mounts: gtk::ListBox::new(),
        mount_info: label(""),
        vers_entry: RefCell::new(None),
        tx,
        rx,
    });

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.add_titled(&shares_page(&u), Some("shares"), "Shares");
    stack.add_titled(&users_page(&u), Some("users"), "Users");
    stack.add_titled(&status_page(&u), Some("status"), "Status");
    stack.add_titled(&doctor_page(&u), Some("doctor"), "Doctor");
    stack.add_titled(&network_page(&u), Some("network"), "Network");
    stack.add_titled(&mounts_page(&u), Some("mounts"), "Mounts");
    let sw = gtk::StackSwitcher::new();
    sw.set_stack(Some(&stack));
    let hb = gtk::HeaderBar::new();
    hb.set_title_widget(Some(&sw));
    let reload = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload.set_tooltip_text(Some("Read everything again"));
    on(&reload, &u, |u| {
        u.st.borrow_mut().acc = Accounts::load();
        load_conf(u);
        load_fstab(u);
        refresh_units(u);
        say(u, "reloaded", false);
    });
    hb.pack_start(&reload);
    win.set_titlebar(Some(&hb));

    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&stack);
    u.bar.set_margin_start(10);
    u.bar.set_margin_end(10);
    u.bar.set_margin_bottom(6);
    u.bar.set_margin_top(4);
    body.append(&u.bar);
    win.set_child(Some(&body));

    {
        let u = u.clone();
        stack.connect_visible_child_name_notify(move |s| match s.visible_child_name().as_deref() {
            Some("doctor") => run_doctor(&u),
            Some("network") if u.st.borrow().hosts.is_empty() && u.st.borrow().scanning == 0 => scan(&u),
            Some("mounts") => {
                load_fstab(&u);
                check_mounts(&u);
            }
            Some("status") => refresh_units(&u),
            _ => {}
        });
    }
    // Background results (discovery, share lists, mount checks).
    {
        let u = u.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            while let Ok(ev) = u.rx.try_recv() {
                event(&u, ev);
            }
            glib::ControlFlow::Continue
        });
    }
    {
        // Login files for listing shares are temporary: gone when the window closes.
        let u3 = u.clone();
        win.connect_close_request(move |_| {
            for (_, p) in u3.st.borrow().creds.values() {
                let _ = fs::remove_file(p);
            }
            glib::Propagation::Proceed
        });
    }
    load_conf(&u);
    load_fstab(&u);
    fill_users(&u);
    fill_status(&u);
    if sys::is_root() {
        say(&u, "Running as root: mounts will belong to root and ~ is /root. qshare-gtk is meant to run as you.", true);
    } else if !root::helper_installed() {
        say(&u, &format!("The root helper isn't installed ({}): changes to system files won't work until you run install.sh.", root::HELPER), true);
    }
    win.present();
}

/// Plain GTK 4.20+ follows the desktop's light/dark setting by itself; older ones get it here.
fn follow_dark_preference() {
    if gtk::minor_version() >= 20 {
        return;
    }
    let dark = sys::run(&["gsettings", "get", "org.gnome.desktop.interface", "color-scheme"], 2).is_some_and(|o| o.stdout.contains("dark"));
    if dark {
        if let Some(s) = gtk::Settings::default() {
            s.set_gtk_application_prefer_dark_theme(true);
        }
    }
}

fn say(u: &U, msg: &str, err: bool) {
    u.bar.set_text(msg);
    if err {
        u.bar.remove_css_class("dim-label");
        u.bar.add_css_class("bad");
    } else {
        u.bar.remove_css_class("bad");
        u.bar.add_css_class("dim-label");
    }
}

// ---------------------------------------------------------------- dialogs

fn dialog(u: &U, title: &str, width: i32) -> (gtk::Window, gtk::Box) {
    let w = gtk::Window::builder().title(title).transient_for(&u.win).modal(true).default_width(width).build();
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.set_margin_top(14);
    b.set_margin_bottom(14);
    b.set_margin_start(14);
    b.set_margin_end(14);
    w.set_child(Some(&b));
    (w, b)
}

fn buttons(b: &gtk::Box, w: &gtk::Window, ok: &str) -> gtk::Button {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let okb = gtk::Button::with_label(ok);
    okb.add_css_class("suggested-action");
    row.append(&cancel);
    row.append(&okb);
    b.append(&row);
    let w2 = w.clone();
    cancel.connect_clicked(move |_| w2.close());
    w.set_default_widget(Some(&okb));
    okb
}

fn text(t: &str) -> gtk::Label {
    gtk::Label::builder().label(t).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build()
}

fn message(u: &U, title: &str, text_: &str) {
    let (w, b) = dialog(u, title, 520);
    b.append(&text(text_));
    let ok = gtk::Button::with_label("OK");
    ok.set_halign(gtk::Align::End);
    let w2 = w.clone();
    ok.connect_clicked(move |_| w2.close());
    b.append(&ok);
    w.present();
}

/// Asks before a change: the question, the diff of the file, and every step as a command.
fn confirm(u: &U, title: &str, lines: &[String], plan: Option<&Plan>, yes: &str, on_yes: impl Fn() + 'static) {
    let (w, b) = dialog(u, title, 760);
    for l in lines {
        b.append(&text(l));
    }
    if let Some(p) = plan {
        let tv = gtk::TextView::builder().editable(false).monospace(true).cursor_visible(false).wrap_mode(gtk::WrapMode::WordChar).build();
        let buf = tv.buffer();
        let tags = [("add", "#2e9a4e"), ("del", "#d03b3b"), ("cmd", "#c88a00")];
        for (n, c) in tags {
            let t = gtk::TextTag::builder().name(n).foreground(c).build();
            buf.tag_table().add(&t);
        }
        let put = |text: &str, tag: Option<&str>| {
            let mut end = buf.end_iter();
            match tag.and_then(|n| buf.tag_table().lookup(n)) {
                Some(t) => buf.insert_with_tags(&mut end, text, &[&t]),
                None => buf.insert(&mut end, text),
            }
        };
        for n in &p.note {
            put(&format!("{n}\n"), None);
        }
        if !p.diff.is_empty() {
            let file = p.ops.iter().find_map(|o| match o {
                Op::InstallFile { path, .. } => Some(path.display().to_string()),
                _ => None,
            });
            put(&format!("What changes in {}  (red lines go, green lines are added, the rest stays):\n", file.as_deref().unwrap_or("the file")), None);
            for l in &p.diff {
                put(&format!("{l}\n"), if l.starts_with("+ ") { Some("add") } else if l.starts_with("- ") { Some("del") } else { None });
            }
            put("\n", None);
        }
        let mine: Vec<&Op> = p.ops.iter().filter(|o| !o.root()).collect();
        if !mine.is_empty() {
            put("First, as you:\n", None);
            for o in mine {
                for l in o.shell(&u.d, None) {
                    put(&format!("$ {l}\n"), Some("cmd"));
                }
            }
        }
        let rootops: Vec<&Op> = p.ops.iter().filter(|o| o.root()).collect();
        if !rootops.is_empty() {
            put("After you enter your password, qshare's helper does this as root:\n", None);
            for o in rootops {
                match o {
                    Op::InstallFile { path, kind, .. } => {
                        let smb = matches!(kind, FileKind::SmbConf { .. });
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let steps = [
                            format!("1. Saves the current {name} as a backup ({name}.qshare-<date>-<time>, next to it)"),
                            format!("2. Writes the new {name}"),
                            format!("3. Checks it with {}; if that finds a new error, the backup is put back and nothing changes", if smb { "testparm" } else { "findmnt --verify" }),
                            if smb { "4. Reloads Samba, so other devices see the change right away".to_string() } else { "4. Tells systemd about the change".to_string() },
                        ];
                        for l in steps {
                            put(&format!("  {l}\n"), Some("cmd"));
                        }
                    }
                    Op::SetSambaPassword { user, add } => put(&format!("  {} {user}'s Samba password (smbpasswd; the password goes to it directly, never to a file or log)\n", if *add { "Sets" } else { "Changes" }), Some("cmd")),
                    o => {
                        for l in o.shell(&u.d, None) {
                            put(&format!("$ {l}\n"), Some("cmd"));
                        }
                    }
                }
            }
        }
        // Tall enough to read without scrolling, up to most of the screen.
        let rows = buf.line_count() + 4; // room for wrapped lines
        let sc = gtk::ScrolledWindow::builder().child(&tv).min_content_height((rows * 20).clamp(60, 420)).max_content_height(460).build();
        b.append(&sc);
    }
    let ok = buttons(&b, &w, yes);
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        w2.close();
        on_yes();
    });
    w.present();
}

/// Runs a plan off the main thread, then refreshes what it changed.
fn exec(u: &U, plan: Plan, private: Vec<(PathBuf, String)>, password: Option<String>, then: Then) {
    let u = u.clone();
    say(&u, &format!("{}…", plan.label), false);
    glib::spawn_future_local(async move {
        let d = u.d.clone();
        let label = plan.label.clone();
        let r = gio::spawn_blocking(move || root::run(&plan, &private, password, &d)).await;
        match r {
            Ok(Ok(out)) => {
                let extra = out.lines().next().map(|l| format!("   ({l})")).unwrap_or_default();
                say(&u, &format!("{label}: done{extra}"), false);
                after(&u, then);
            }
            Ok(Err(e)) => {
                say(&u, &format!("{label}: {e}"), true);
                after(&u, then);
            }
            Err(_) => say(&u, &format!("{label}: crashed"), true),
        }
    });
}

fn after(u: &U, then: Then) {
    match then {
        Then::Conf => load_conf(u),
        Then::Users => load_users(u),
        Then::Fstab => {
            load_fstab(u);
            check_mounts(u);
        }
        Then::Doctor => {
            load_conf(u);
            u.st.borrow_mut().fw = None;
            u.st.borrow_mut().fw_rules = None;
            run_doctor(u);
        }
        Then::Services => refresh_units(u),
    }
}

/// A service action through polkit: the desktop's agent asks for the password.
fn service_action(u: &U, op: SvcOp) {
    let u = u.clone();
    say(&u, &format!("{} {}…", op.action.verb(), op.unit), false);
    glib::spawn_future_local(async move {
        let op2 = op.clone();
        let r = gio::spawn_blocking(move || match service::connect() {
            Ok(c) => service::run(&c, &op2),
            Err(e) => Outcome::Err(e.to_string()),
        })
        .await;
        let what = format!("{} {}", op.action.verb(), op.unit);
        match r {
            Ok(Outcome::Ok) => say(&u, &format!("{what}: done"), false),
            Ok(Outcome::Err(e)) => say(&u, &format!("{what}: {e}"), true),
            Ok(Outcome::NeedAuth) => message(&u, "No polkit agent", &format!("{what} needs your password, but no polkit agent is running to ask for it.\n\n{}\n\nOr use qshare in a terminal: it asks there.", agent_hint(&u))),
            Ok(Outcome::Denied(e)) => say(&u, &format!("{what}: not allowed ({e})"), true),
            Err(_) => say(&u, &format!("{what}: crashed"), true),
        }
        refresh_units(&u);
    });
}

fn agent_hint(u: &U) -> &'static str {
    if u.d.omarchy || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|x| x.to_lowercase().contains("hyprland")) {
        "On Hyprland: install hyprpolkitagent, then `systemctl --user enable --now hyprpolkitagent`."
    } else {
        "Start your desktop's polkit agent (polkit-gnome, mate-polkit, xfce-polkit, lxqt-policykit) at login."
    }
}

/// Writes a changed smb.conf: checked first, then directly (a file you own) or through the helper.
fn save_conf(u: &U, new: Conf, label: &str, question: Vec<String>) {
    let (path, old, exists, live, reload) = {
        let s = u.st.borrow();
        (s.conf_path.clone(), s.conf_text.clone(), s.conf_exists, s.live, s.units.first().filter(|x| x.running()).map(|x| x.name.clone()))
    };
    let text = new.text();
    if text == old && exists {
        return say(u, "nothing changed", false);
    }
    if fs::read_to_string(&path).unwrap_or_default() != old {
        load_conf(u);
        return say(u, "smb.conf changed on disk meanwhile: read it again, try once more", true);
    }
    if let Err(e) = plan::check_conf(&path, exists, &text) {
        return message(u, "Not saved", &e);
    }
    if sys::writable(&path) {
        let u2 = u.clone();
        let label2 = label.to_string();
        let mut plan = Plan::new(label, vec![]);
        plan.diff = plan::diff(&old, &text);
        return confirm(u, label, &question, Some(&plan), "Save", move || match sys::write_with_backup(&path, &text) {
            Ok(b) => {
                say(&u2, &format!("{label2}   (backup: {})", b.display()), false);
                load_conf(&u2);
            }
            Err(e) => say(&u2, &format!("not saved: {e}"), true),
        });
    }
    let mut plan = Plan::new(label, vec![Op::InstallFile { kind: FileKind::SmbConf { reload: if live { reload } else { None } }, path, contents: text.clone() }]);
    plan.diff = plan::diff(&old, &text);
    let u2 = u.clone();
    let p2 = plan.clone();
    confirm(u, label, &question, Some(&plan), "Save", move || exec(&u2, p2.clone(), vec![], None, Then::Conf));
}

/// The same for fstab, with the steps before (mount point) and after (systemd units).
#[allow(clippy::too_many_arguments)]
fn save_fstab(u: &U, new: Fstab, label: &str, question: Vec<String>, mut pre: Vec<Op>, umount: Option<String>, restart: Vec<String>, stop: Vec<String>, private: Vec<(PathBuf, String)>, drop_after: Option<PathBuf>) {
    let (path, old, live) = {
        let s = u.st.borrow();
        (s.fstab_path.clone(), s.fstab_text.clone(), s.live_fstab)
    };
    let text = new.text();
    if fs::read_to_string(&path).unwrap_or_default() != old {
        load_fstab(u);
        return say(u, "fstab changed on disk meanwhile: read it again, try once more", true);
    }
    if let Err(e) = plan::check_fstab(&path, &text) {
        return message(u, "Not saved", &e);
    }
    let mut plan = Plan::new(label, vec![]);
    plan.diff = plan::diff(&old, &text);
    if !live && sys::writable(&path) {
        // A test copy you own: your steps, then the file, directly.
        plan.ops = pre.into_iter().filter(|o| !o.root()).collect();
        let u2 = u.clone();
        let p2 = plan.clone();
        return confirm(u, label, &question, Some(&plan), "Save", move || {
            if let Err(e) = root::run(&p2, &private, None, &u2.d).and_then(|_| sys::write_with_backup(&path, &text).map_err(|e| e.to_string())) {
                return say(&u2, &format!("not saved: {e}"), true);
            }
            if let Some(d) = &drop_after {
                let _ = fs::remove_file(d);
            }
            say(&u2, "saved (a backup is next to it)", false);
            load_fstab(&u2);
        });
    }
    pre.push(Op::InstallFile { kind: FileKind::Fstab { daemon_reload: live, umount, restart, stop }, path, contents: text });
    plan.ops = pre;
    let u2 = u.clone();
    let p2 = plan.clone();
    confirm(u, label, &question, Some(&plan), "Save", move || {
        let u3 = u2.clone();
        let drop = drop_after.clone();
        // Drop our credentials file only once the entry is really gone.
        exec(&u3, p2.clone(), private.clone(), None, Then::Fstab);
        if let Some(d) = drop {
            let u4 = u2.clone();
            glib::timeout_add_local_once(Duration::from_millis(400), move || {
                if !u4.st.borrow().fstab_text.contains(&d.display().to_string()) {
                    let _ = fs::remove_file(&d);
                }
            });
        }
    });
}

// ---------------------------------------------------------------- shares

fn shares_page(u: &U) -> gtk::Box {
    let add = btn("Add…", "Share a folder");
    let edit = btn("Edit…", "");
    let rm = btn("Remove…", "Stop sharing (the folder itself stays)");
    let editf = btn("Edit smb.conf…", "The whole file, checked with testparm before it's saved");
    on(&add, u, |u| share_dialog(u, None));
    on(&edit, u, |u| {
        let s = sel(&u.shares).and_then(|i| u.st.borrow().conf.shares().get(i).cloned());
        if let Some(s) = s {
            share_dialog(u, Some(s));
        }
    });
    on(&rm, u, remove_share);
    on(&editf, u, edit_conf_dialog);
    {
        let u2 = u.clone();
        u.shares.connect_row_selected(move |_, _| share_details(&u2));
        let u3 = u.clone();
        u.shares.connect_row_activated(move |_, r| {
            let s = u3.st.borrow().conf.shares().get(r.index() as usize).cloned();
            if let Some(s) = s {
                share_dialog(&u3, Some(s));
            }
        });
    }
    page(&[&add, &edit, &rm, &editf], Some(header(&[("", 2), ("share", 18), ("folder", 0), ("access", 6), ("who", 16)])), &u.shares, &u.share_info, None)
}

fn load_conf(u: &U) {
    {
        let mut s = u.st.borrow_mut();
        match fs::read_to_string(&s.conf_path) {
            Ok(t) => {
                s.conf_exists = true;
                s.conf = Conf::parse(&t);
                s.conf_text = t;
                s.conf_err = None;
            }
            Err(e) => {
                s.conf_exists = s.conf_path.exists();
                s.conf = Conf::default();
                s.conf_text.clear();
                s.conf_err = Some(if e.kind() == std::io::ErrorKind::NotFound { format!("{} doesn't exist. The doctor can write a sensible default.", s.conf_path.display()) } else { format!("can't read {}: {e}", s.conf_path.display()) });
            }
        }
    }
    fill_shares(u);
}

fn path_state(s: &St, sh: &conf::Share) -> PathState {
    let g = s.conf.global();
    let guest = g.and_then(|g| s.conf.get(g, "guestaccount")).unwrap_or("nobody").to_string();
    match &sh.path {
        _ if sh.printable || !sh.available || conf::is_special(&sh.name) => PathState::Ok,
        None => PathState::Missing,
        Some(p) if p.contains('%') => PathState::Ok,
        Some(p) => server::check_path(p, &server::who_for(sh, &s.acc, &guest, &s.me), sh.writable),
    }
}

fn who(sh: &conf::Share) -> String {
    if sh.guest {
        "guests".into()
    } else if sh.users.is_empty() {
        "all users".into()
    } else {
        sh.users.join(", ")
    }
}

fn fill_shares(u: &U) {
    let keep = sel(&u.shares);
    clear(&u.shares);
    let s = u.st.borrow();
    for sh in s.conf.shares() {
        let special = conf::is_special(&sh.name) || sh.printable;
        let (mark, class) = match path_state(&s, &sh) {
            _ if special => (" ", None),
            PathState::Ok => ("✓", Some("ok")),
            PathState::Denied(..) => ("!", Some("warn")),
            _ => ("✗", Some("bad")),
        };
        let r = row(&[
            cell(mark, 2, class),
            cell(&format!("{}{}", sh.name, if sh.browseable { "" } else { " (hidden)" }), 18, if special { Some("dim-label") } else { None }),
            cell(&sh.path.as_deref().map(sys::short).unwrap_or_else(|| "—".into()), 0, Some("dim-label")),
            cell(if sh.printable { "print" } else if sh.writable { "rw" } else { "ro" }, 6, if sh.writable { Some("warn") } else { None }),
            cell(&who(&sh), 16, None),
        ]);
        u.shares.append(&r);
    }
    drop(s);
    reselect(&u.shares, keep);
    share_details(u);
    if let Some(e) = u.st.borrow().conf_err.clone() {
        u.share_info.set_text(&e);
    }
}

fn share_details(u: &U) {
    let s = u.st.borrow();
    let Some(sh) = sel(&u.shares).and_then(|i| s.conf.shares().get(i).cloned()) else {
        u.share_info.set_text(if s.conf_err.is_none() { "No shares yet: Add… shares a folder." } else { "" });
        return;
    };
    let mut t = String::new();
    if !sh.comment.is_empty() {
        t.push_str(&format!("{}\n\n", sh.comment));
    }
    if !conf::is_special(&sh.name) && !sh.printable {
        let st = match path_state(&s, &sh) {
            PathState::Ok => "folder reachable".to_string(),
            PathState::Missing => "the folder doesn't exist".into(),
            PathState::Unmounted(at) => format!("the folder doesn't exist: its drive isn't mounted (nothing below {at})"),
            PathState::NotDir => "not a folder".into(),
            PathState::Denied(d, w, need) => format!("{w} lacks {need} on {d}"),
        };
        t.push_str(&format!("{}\n{st}\n\n", sh.path.clone().unwrap_or_default()));
    }
    t.push_str(&format!("access: {}\nwho: {}\nlisted: {}\n", if sh.writable { "read and write" } else { "read only" }, who(&sh), if sh.browseable { "yes" } else { "no (reachable by name)" }));
    let host = nix::unistd::gethostname().ok().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    t.push_str(&format!("from other machines: \\\\{host}\\{0}   smb://{1}/{0}\n\n", sh.name, host.to_lowercase()));
    t.push_str(&format!("In {} at line {}:\n", s.conf_path.display(), s.conf.secs[sh.sec].head + 1));
    for p in &s.conf.secs[sh.sec].params {
        t.push_str(&format!("   {} = {}\n", p.key, p.value));
    }
    let n = s.conf.others(sh.sec).len();
    if n > 0 {
        t.push_str(&format!("\n{n} option{} qshare doesn't edit; kept as they are.", if n == 1 { "" } else { "s" }));
    }
    u.share_info.set_text(&t);
}

fn share_dialog(u: &U, old: Option<conf::Share>) {
    let me = u.st.borrow().me.clone();
    let sp = match &old {
        Some(s) => Spec { name: s.name.clone(), path: s.path.clone().unwrap_or_default(), comment: s.comment.clone(), writable: s.writable, guest: s.guest, users: s.users.clone(), browseable: s.browseable },
        None => Spec { users: vec![me], browseable: true, ..Default::default() },
    };
    let (w, b) = dialog(u, if old.is_some() { "Edit share" } else { "Share a folder" }, 560);
    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(10).build();
    let path = gtk::Entry::builder().text(&sp.path).hexpand(true).placeholder_text("/home/you/Videos").build();
    let choose = gtk::Button::with_label("Choose…");
    let name = gtk::Entry::builder().text(&sp.name).placeholder_text("the folder's name").build();
    let comment = gtk::Entry::builder().text(&sp.comment).placeholder_text("optional").build();
    let writable = gtk::CheckButton::with_label("Others can change files (writable)");
    writable.set_active(sp.writable);
    let guests = gtk::CheckButton::with_label("Guests: anyone on the network, no password");
    guests.set_active(sp.guest);
    let users = gtk::Entry::builder().text(conf::join_list(&sp.users)).placeholder_text("empty: every Samba user · @group for a group").build();
    let visible = gtk::CheckButton::with_label("Listed when browsing the network");
    visible.set_active(sp.browseable);
    let pb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    pb.append(&path);
    pb.append(&choose);
    let rows: [(&str, &gtk::Widget); 4] = [("Folder", pb.upcast_ref()), ("Name", name.upcast_ref()), ("Comment", comment.upcast_ref()), ("Users", users.upcast_ref())];
    for (i, (l, wdg)) in rows.iter().enumerate() {
        let lb = gtk::Label::builder().label(*l).xalign(1.0).build();
        grid.attach(&lb, 0, i as i32, 1, 1);
        grid.attach(*wdg, 1, i as i32, 1, 1);
    }
    grid.attach(&writable, 1, 4, 1, 1);
    grid.attach(&guests, 1, 5, 1, 1);
    grid.attach(&visible, 1, 6, 1, 1);
    b.append(&grid);
    if let Some(o) = &old {
        let n = u.st.borrow().conf.others(o.sec).len();
        if n > 0 {
            b.append(&dim(&format!("{n} other option{} of this share stay as they are.", if n == 1 { "" } else { "s" })));
        }
    }
    let err = label("");
    err.add_css_class("bad");
    b.append(&err);
    users.set_sensitive(!sp.guest);
    {
        let users = users.clone();
        guests.connect_toggled(move |g| users.set_sensitive(!g.is_active()));
    }
    {
        let w2 = w.clone();
        let path = path.clone();
        let name = name.clone();
        choose.connect_clicked(move |_| {
            let fd = gtk::FileDialog::builder().title("Folder to share").modal(true).build();
            let cur = PathBuf::from(path.text().as_str());
            if cur.is_dir() {
                fd.set_initial_folder(Some(&gio::File::for_path(&cur)));
            }
            let (path, name) = (path.clone(), name.clone());
            fd.select_folder(Some(&w2), gio::Cancellable::NONE, move |r| {
                if let Err(e) = &r {
                    if !e.matches(gtk::DialogError::Dismissed) && !e.matches(gtk::DialogError::Cancelled) {
                        path.set_placeholder_text(Some(&format!("the folder chooser failed ({e}): type the path")));
                    }
                }
                if let Some(p) = r.ok().and_then(|f| f.path()) {
                    path.set_text(&p.display().to_string());
                    if name.text().is_empty() {
                        name.set_text(&p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                    }
                }
            });
        });
    }
    let ok = buttons(&b, &w, "Save…");
    let u2 = u.clone();
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        let p = sys::expand(path.text().trim()).trim_end_matches('/').to_string();
        let nm = if name.text().trim().is_empty() { Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { name.text().trim().to_string() };
        let spec = Spec { name: nm.clone(), path: p.clone(), comment: comment.text().to_string(), writable: writable.is_active(), guest: guests.is_active(), users: conf::split_list(&users.text()), browseable: visible.is_active() };
        let oldn = old.as_ref().map(|o| o.name.clone());
        let mut new = u2.st.borrow().conf.clone();
        if let Err(e) = new.apply(oldn.as_deref(), &spec) {
            return err.set_text(&e);
        }
        if spec.guest {
            if let Some(g) = new.global() {
                if !matches!(new.get(g, "maptoguest").map(|x| x.to_lowercase()).as_deref(), Some("bad user" | "bad password")) {
                    new.set(g, "maptoguest", Some("bad user"));
                }
            }
        }
        let mut q = vec![];
        if !oldn.as_deref().is_some_and(conf::is_special) && !Path::new(&p).is_dir() {
            q.push(format!("Note: {p} doesn't exist yet (create it, or plug in its drive)."));
        }
        let label = match &oldn {
            None => format!("Share {nm}"),
            Some(o) if *o != nm => format!("Rename [{o}] to [{nm}]"),
            Some(_) => format!("Save [{nm}]"),
        };
        w2.close();
        save_conf(&u2, new, &label, q);
    });
    w.present();
}

fn remove_share(u: &U) {
    let Some(sh) = sel(&u.shares).and_then(|i| u.st.borrow().conf.shares().get(i).cloned()) else { return };
    let mut new = u.st.borrow().conf.clone();
    if let Err(e) = new.remove(&sh.name) {
        return say(u, &e, true);
    }
    let q = vec![format!("Stop sharing [{}]?", sh.name), format!("The folder {} itself stays untouched.", sh.path.as_deref().map(sys::short).unwrap_or_default())];
    save_conf(u, new, &format!("Remove [{}]", sh.name), q);
}

/// The whole smb.conf in an editor; saved through the same checks.
fn edit_conf_dialog(u: &U) {
    let (w, b) = dialog(u, "smb.conf", 820);
    w.set_default_height(620);
    let tv = gtk::TextView::builder().monospace(true).wrap_mode(gtk::WrapMode::None).build();
    tv.buffer().set_text(&u.st.borrow().conf_text);
    let sc = gtk::ScrolledWindow::builder().child(&tv).vexpand(true).build();
    b.append(&sc);
    b.append(&dim("Checked with testparm before it's saved; the old file is kept as a backup."));
    let ok = buttons(&b, &w, "Save…");
    let u2 = u.clone();
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        let buf = tv.buffer();
        let t = buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string();
        w2.close();
        save_conf(&u2, Conf::parse(&t), "Save smb.conf", vec![]);
    });
    w.present();
}

// ---------------------------------------------------------------- users

fn users_page(u: &U) -> gtk::Box {
    let load = btn("Load users", "Reading Samba's user list needs root: asks for your password");
    let add = btn("Add…", "Give a Unix user a Samba password (creates one that can't log in, if needed)");
    let pw = btn("Password…", "");
    let en = btn("Enable", "");
    let dis = btn("Disable", "");
    let rm = btn("Remove…", "Remove from Samba (the Unix account and files stay)");
    let acc = btn("Shares…", "Which shares this user can open");
    on(&load, u, load_users);
    on(&add, u, |u| password_dialog(u, None));
    on(&pw, u, |u| {
        if let Some(n) = selected_user(u) {
            password_dialog(u, Some(n));
        }
    });
    on(&en, u, |u| user_act(u, UserAct::Enable));
    on(&dis, u, |u| user_act(u, UserAct::Disable));
    on(&rm, u, |u| user_act(u, UserAct::Remove));
    on(&acc, u, access_dialog);
    let u2 = u.clone();
    u.users.connect_row_selected(move |_, _| user_details(&u2));
    page(&[&load, &add, &pw, &en, &dis, &rm, &acc], Some(header(&[("user", 18), ("uid", 6), ("state", 0)])), &u.users, &u.user_info, None)
}

fn selected_user(u: &U) -> Option<String> {
    sel(&u.users).and_then(|i| u.st.borrow().users.as_ref().and_then(|v| v.get(i).map(|x| x.name.clone())))
}

fn load_users(u: &U) {
    if sys::which("pdbedit").is_none() {
        return say(u, &format!("Samba isn't installed: {}", u.d.install_hint(Pkg::Server)), true);
    }
    let u = u.clone();
    say(&u, "reading Samba's users…", false);
    glib::spawn_future_local(async move {
        match gio::spawn_blocking(|| root::read(Read::SambaUsers)).await {
            Ok(Ok(out)) => {
                let mut v = server::parse_pdbedit(&out);
                v.sort_by(|a, b| a.name.cmp(&b.name));
                u.st.borrow_mut().users = Some(v);
                say(&u, "", false);
            }
            Ok(Err(e)) => say(&u, &format!("couldn't read Samba's users: {e}"), true),
            Err(_) => {}
        }
        fill_users(&u);
    });
}

fn fill_users(u: &U) {
    let keep = sel(&u.users);
    clear(&u.users);
    let s = u.st.borrow();
    if let Some(us) = &s.users {
        for x in us {
            let (st, c) = if x.disabled {
                ("disabled", Some("bad"))
            } else if s.acc.user(&x.name).is_none() {
                ("no Unix user", Some("warn"))
            } else if x.no_password {
                ("no password", Some("warn"))
            } else {
                ("enabled", Some("ok"))
            };
            u.users.append(&row(&[cell(&x.name, 18, None), cell(&x.uid, 6, Some("dim-label")), cell(st, 0, c)]));
        }
    }
    drop(s);
    reselect(&u.users, keep);
    user_details(u);
}

fn user_details(u: &U) {
    let s = u.st.borrow();
    let Some(us) = &s.users else {
        u.user_info.set_text("Samba keeps its own passwords, apart from the login password; a user needs one to open shares from another machine.\n\nReading the list needs root: Load users asks for your password.");
        return;
    };
    let Some(x) = sel(&u.users).and_then(|i| us.get(i)) else {
        u.user_info.set_text("No Samba users yet: Add… gives you (or someone else) a Samba password.");
        return;
    };
    let mut t = format!("{} can open:\n\n", x.name);
    for sh in s.conf.shares().iter().filter(|s| !s.printable && !s.name.eq_ignore_ascii_case("print$")) {
        let why = if sh.name.eq_ignore_ascii_case("homes") {
            Some("their own home folder".to_string())
        } else if sh.users.iter().any(|y| *y == x.name) {
            Some("listed".into())
        } else if let Some(g) = sh.users.iter().find_map(|y| y.strip_prefix('@').filter(|g| s.acc.in_group(&x.name, g))) {
            Some(format!("via @{g}"))
        } else if sh.users.is_empty() && !sh.guest {
            Some("open to every user".into())
        } else {
            None
        };
        if let Some(w) = why {
            t.push_str(&format!("  ✓ {}   ({w})\n", sh.name));
        }
    }
    u.user_info.set_text(&t);
}

fn user_act(u: &U, act: UserAct) {
    let Some(n) = selected_user(u) else { return };
    let (word, q) = match act {
        UserAct::Enable => ("Enable", format!("Enable {n}'s Samba account?")),
        UserAct::Disable => ("Disable", format!("Disable {n}'s Samba account? They can't open shares until it's enabled again.")),
        UserAct::Remove => ("Remove", format!("Remove {n} from Samba? Their Unix account and files stay.")),
    };
    let plan = Plan::new(format!("{word} {n}"), vec![Op::SambaUser { user: n, act }]);
    let u2 = u.clone();
    let p2 = plan.clone();
    confirm(u, word, &[q], Some(&plan), word, move || exec(&u2, p2.clone(), vec![], None, Then::Users));
}

/// Adds a Samba user or sets a password: typed here, handed to smbpasswd on stdin by the helper.
fn password_dialog(u: &U, user: Option<String>) {
    let (w, b) = dialog(u, if user.is_some() { "Samba password" } else { "Add a Samba user" }, 460);
    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(10).build();
    let name = gtk::Entry::builder().hexpand(true).build();
    let me = u.st.borrow().me.clone();
    let has_me = u.st.borrow().users.as_ref().is_some_and(|v| v.iter().any(|x| x.name == me));
    name.set_text(user.as_deref().unwrap_or(if has_me { "" } else { &me }));
    name.set_sensitive(user.is_none());
    let p1 = gtk::PasswordEntry::builder().show_peek_icon(true).hexpand(true).build();
    let p2 = gtk::PasswordEntry::builder().show_peek_icon(true).hexpand(true).build();
    for (i, (l, wdg)) in [("User", name.upcast_ref::<gtk::Widget>()), ("Password", p1.upcast_ref()), ("Repeat", p2.upcast_ref())].iter().enumerate() {
        grid.attach(&gtk::Label::builder().label(*l).xalign(1.0).build(), 0, i as i32, 1, 1);
        grid.attach(*wdg, 1, i as i32, 1, 1);
    }
    b.append(&grid);
    b.append(&dim("For Samba only: the login password stays as it is."));
    let err = label("");
    err.add_css_class("bad");
    b.append(&err);
    let ok = buttons(&b, &w, "Continue…");
    let u2 = u.clone();
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        let n = name.text().trim().to_string();
        if n.is_empty() || n.contains([' ', ':', '/']) {
            return err.set_text("a user name, without spaces");
        }
        let (a, c) = (p1.text().to_string(), p2.text().to_string());
        if a.is_empty() || a.contains('\n') {
            return err.set_text("type a password");
        }
        if a != c {
            return err.set_text("the two passwords differ");
        }
        let exists = u2.st.borrow().users.as_ref().is_some_and(|v| v.iter().any(|x| x.name == n));
        let mut ops = vec![];
        let mut q = vec![format!("{} {n}'s Samba password?", if exists { "Change" } else { "Set" })];
        if u2.st.borrow().acc.user(&n).is_none() {
            ops.push(Op::AddUnixUser { user: n.clone() });
            q = vec![format!("There's no Unix user {n}. Create one that can't log in to this machine (no home folder), and give it a Samba password?")];
        }
        ops.push(Op::SetSambaPassword { user: n.clone(), add: !exists });
        let plan = Plan::new(format!("Samba password for {n}"), ops);
        w2.close();
        let u3 = u2.clone();
        let p3 = plan.clone();
        confirm(&u2, "Samba password", &q, Some(&plan), "Set", move || {
            exec(&u3, p3.clone(), vec![], Some(a.clone()), Then::Users);
            u3.st.borrow_mut().acc = Accounts::load();
        });
    });
    w.present();
}

/// Ticks which shares a user can open (edits `valid users`).
fn access_dialog(u: &U) {
    let Some(user) = selected_user(u) else { return };
    let (w, b) = dialog(u, &format!("Shares {user} can open"), 480);
    let shares: Vec<conf::Share> = u.st.borrow().conf.shares().into_iter().filter(|s| !s.printable && !conf::is_special(&s.name)).collect();
    let mut checks = vec![];
    for s in &shares {
        let on = s.users.is_empty() && !s.guest || s.users.iter().any(|x| *x == user);
        let via = s.users.iter().find_map(|x| x.strip_prefix('@').filter(|g| u.st.borrow().acc.in_group(&user, g)).map(String::from));
        let c = gtk::CheckButton::with_label(&s.name);
        c.set_active(on || via.is_some());
        if let Some(g) = via {
            c.set_sensitive(false);
            c.set_label(Some(&format!("{}   (via @{g})", s.name)));
        }
        if s.guest {
            c.set_sensitive(false);
            c.set_label(Some(&format!("{}   (guests: everyone)", s.name)));
        }
        b.append(&c);
        checks.push((s.name.clone(), on, c));
    }
    b.append(&dim("A share with no user list is open to every Samba user; unticking one there lists the others."));
    let ok = buttons(&b, &w, "Save…");
    let u2 = u.clone();
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        let mut new = u2.st.borrow().conf.clone();
        let all: Vec<String> = u2.st.borrow().users.as_ref().map(|v| v.iter().map(|x| x.name.clone()).collect()).unwrap_or_default();
        let mut changed = vec![];
        for (name, was, c) in &checks {
            if !c.is_sensitive() || c.is_active() == *was {
                continue;
            }
            let Some(i) = new.find(name) else { continue };
            let mut list = new.get(i, "validusers").map(conf::split_list).unwrap_or_default();
            if c.is_active() {
                list.push(user.clone());
            } else if list.is_empty() {
                list = all.iter().filter(|x| **x != user).cloned().collect();
            } else {
                list.retain(|x| *x != user);
            }
            if list.is_empty() {
                return say(&u2, &format!("[{name}] would have no users left: edit or remove the share instead"), true);
            }
            new.set(i, "validusers", Some(&conf::join_list(&list)));
            changed.push(format!("{}{name}", if c.is_active() { "+" } else { "−" }));
        }
        w2.close();
        if !changed.is_empty() {
            save_conf(&u2, new, &format!("{user}: {}", changed.join(" ")), vec![]);
        }
    });
    w.present();
}

// ---------------------------------------------------------------- status

fn status_page(u: &U) -> gtk::Box {
    let start = btn("Start", "");
    let stop = btn("Stop…", "");
    let restart = btn("Restart", "");
    let enable = btn("Enable", "Start now and at every boot");
    let disable = btn("Disable…", "Stop now and not at boot");
    let load = btn("Load connections", "Reading who is connected needs root: asks for your password");
    let kick = btn("Disconnect…", "");
    on(&start, u, |u| svc(u, Action::Start));
    on(&restart, u, |u| svc(u, Action::Restart));
    on(&enable, u, |u| svc(u, Action::Enable));
    on(&stop, u, |u| svc(u, Action::Stop));
    on(&disable, u, |u| svc(u, Action::Disable));
    on(&load, u, load_status);
    on(&kick, u, disconnect);
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    outer.set_margin_top(8);
    outer.set_margin_start(8);
    outer.set_margin_end(8);
    let tb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for b in [&start, &stop, &restart, &enable, &disable] {
        tb.append(b);
    }
    outer.append(&tb);
    let f1 = gtk::Frame::new(None);
    let v1 = gtk::Box::new(gtk::Orientation::Vertical, 0);
    v1.append(&header(&[("service", 22), ("state", 10), ("at boot", 10), ("", 0)]));
    u.svcs.set_selection_mode(gtk::SelectionMode::Browse);
    v1.append(&u.svcs);
    f1.set_child(Some(&v1));
    outer.append(&f1);
    let tb2 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tb2.append(&load);
    tb2.append(&kick);
    tb2.set_margin_top(8);
    outer.append(&tb2);
    let f2 = gtk::Frame::new(None);
    let v2 = gtk::Box::new(gtk::Orientation::Vertical, 0);
    v2.append(&header(&[("client", 16), ("name", 16), ("user", 12), ("shares", 0), ("protocol", 9)]));
    u.conns.set_selection_mode(gtk::SelectionMode::Browse);
    v2.append(&scrolled(&u.conns));
    f2.set_child(Some(&v2));
    f2.set_vexpand(true);
    outer.append(&f2);
    outer.append(&gtk::ScrolledWindow::builder().child(&u.status_info).min_content_height(120).build());
    outer
}

fn refresh_units(u: &U) {
    sys::refresh_units(&mut u.st.borrow_mut().units);
    fill_status(u);
}

fn fill_status(u: &U) {
    let keep = sel(&u.svcs);
    clear(&u.svcs);
    let s = u.st.borrow();
    for x in s.units.iter().filter(|x| x.exists) {
        let c = if x.running() { Some("ok") } else if x.active == "failed" { Some("bad") } else { Some("dim-label") };
        u.svcs.append(&row(&[cell(&x.name, 22, None), cell(&x.active, 10, c), cell(&x.enabled, 10, if x.is_enabled() { Some("ok") } else { Some("dim-label") }), cell(x.what, 0, Some("dim-label"))]));
    }
    reselect(&u.svcs, keep);
    let keepc = sel(&u.conns);
    clear(&u.conns);
    let mut info = String::new();
    match &s.status {
        None => info.push_str("Who is connected: Load connections (reading them needs root)."),
        Some(st) => {
            for x in &st.sessions {
                u.conns.append(&row(&[cell(&x.ip, 16, None), cell(if x.machine == x.ip { "" } else { &x.machine }, 16, Some("dim-label")), cell(&x.user, 12, None), cell(&x.shares.join(", "), 0, None), cell(&x.proto, 9, Some("dim-label"))]));
            }
            if st.sessions.is_empty() {
                info.push_str("Nobody is connected.\n");
            }
            info.push_str(&format!("\nOpen files ({}):\n", st.files.len()));
            for f in st.files.iter().take(200) {
                info.push_str(&format!("  {}/{}  {}  {}\n", sys::short(&f.share), f.name, f.rw, f.lock));
            }
        }
    }
    u.status_info.set_text(&info);
    reselect(&u.conns, keepc);
}

fn svc(u: &U, action: Action) {
    let Some(unit) = sel(&u.svcs).and_then(|i| u.st.borrow().units.iter().filter(|x| x.exists).nth(i).map(|x| x.name.clone())) else {
        return say(u, "pick a service first", true);
    };
    let op = SvcOp { unit: unit.clone(), action };
    match action {
        Action::Stop | Action::Disable => {
            let q = if action == Action::Stop { format!("Stop {unit}? Connected clients lose their open files.") } else { format!("Stop {unit} and keep it from starting at boot?") };
            let u2 = u.clone();
            confirm(u, "Service", &[q, format!("$ {}   (through polkit)", sys::shell(&action.systemctl(&unit)))], None, if action == Action::Stop { "Stop" } else { "Disable" }, move || service_action(&u2, op.clone()));
        }
        _ => service_action(u, op),
    }
}

fn load_status(u: &U) {
    let u = u.clone();
    say(&u, "reading connections…", false);
    glib::spawn_future_local(async move {
        let r = gio::spawn_blocking(|| root::read(Read::Connections).or_else(|_| root::read(Read::ConnectionsText))).await;
        match r {
            Ok(Ok(out)) => {
                u.st.borrow_mut().status = Some(server::parse_status_json(&out).unwrap_or_else(|| server::parse_status_text(&out)));
                say(&u, "", false);
            }
            Ok(Err(e)) => say(&u, &format!("couldn't read connections: {e}"), true),
            Err(_) => {}
        }
        fill_status(&u);
    });
}

fn disconnect(u: &U) {
    let Some(x) = sel(&u.conns).and_then(|i| u.st.borrow().status.as_ref().and_then(|s| s.sessions.get(i).cloned())) else { return };
    let Ok(pid) = x.pid.parse::<u32>() else { return };
    let plan = Plan::new(format!("Disconnect {}", x.ip), vec![Op::Kill { pid }]);
    let u2 = u.clone();
    let p2 = plan.clone();
    confirm(u, "Disconnect", &[format!("Disconnect {} ({}) as {}?", if x.machine.is_empty() { "this client" } else { &x.machine }, x.ip, x.user), "Its smbd process ends; unsaved writes may be lost. Most clients reconnect on their own.".into()], Some(&plan), "Disconnect", move || {
        exec(&u2, p2.clone(), vec![], None, Then::Services);
        u2.st.borrow_mut().status = None;
    });
}

// ---------------------------------------------------------------- doctor

fn doctor_page(u: &U) -> gtk::Box {
    let again = btn("Check again", "");
    on(&again, u, |u| {
        u.st.borrow_mut().fw = None;
        run_doctor(u);
    });
    on(&u.fix_btn, u, apply_fix);
    let u2 = u.clone();
    u.findings.connect_row_selected(move |_, _| finding_details(&u2));
    let u3 = u.clone();
    u.findings.connect_row_activated(move |_, _| apply_fix(&u3));
    page(&[&again, &u.fix_btn], None, &u.findings, &u.finding_info, None)
}

fn run_doctor(u: &U) {
    say(u, "checking…", false);
    let (distro, conf_path, exists, conf, live, units, users, acc, me, fw, rules, health) = {
        let s = u.st.borrow();
        (u.d.clone(), s.conf_path.clone(), s.conf_exists, s.conf.clone(), s.live, s.units.clone(), s.users.clone(), s.acc.clone(), s.me.clone(), s.fw.clone(), s.fw_rules.clone(), s.health.clone())
    };
    let u = u.clone();
    glib::spawn_future_local(async move {
        let r = gio::spawn_blocking(move || {
            let mut units = units;
            sys::refresh_units(&mut units);
            let fw = fw.unwrap_or_else(doctor::firewall);
            let f = doctor::Facts { distro: &distro, conf_path: &conf_path, conf_exists: exists, conf: &conf, live, units: &units, users: users.as_deref(), acc: &acc, me: &me, fw: &fw, fw_rules: rules.as_deref(), health: &health };
            (doctor::run(&f), fw, units)
        })
        .await;
        if let Ok((mut f, fw, units)) = r {
            // The GUI asks through polkit: say when nothing can show that dialog.
            let graphical = std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
            if graphical && !service::agent_running() && !f.iter().any(|x| x.title.contains("polkit agent")) {
                f.insert(0, Finding { sev: Sev::Error, title: "No polkit agent is running: this window can't ask for your password".into(), detail: vec![agent_hint(&u).into(), "Until then, use qshare in a terminal: it asks there.".into()], fix: None });
            }
            if !root::helper_installed() {
                f.insert(0, Finding { sev: Sev::Error, title: "The root helper isn't installed: changes to system files won't work".into(), detail: vec![format!("Run qshare's install.sh; it installs {} and its polkit rule with sudo, once.", root::HELPER)], fix: None });
            }
            let mut s = u.st.borrow_mut();
            s.findings = f;
            s.fw = Some(fw);
            s.units = units;
        }
        let n = u.st.borrow().findings.len();
        say(&u, &format!("{n} finding{}", if n == 1 { "" } else { "s" }), false);
        fill_doctor(&u);
        fill_status(&u);
    });
}

fn fill_doctor(u: &U) {
    let keep = sel(&u.findings);
    clear(&u.findings);
    let s = u.st.borrow();
    if s.findings.is_empty() {
        u.findings.append(&row(&[cell("✓", 2, Some("ok")), cell("All good: Samba, its config, the firewall and every share folder check out.", 0, None)]));
    }
    for x in &s.findings {
        let (m, c) = match x.sev {
            Sev::Error => ("✗", "bad"),
            Sev::Warn => ("!", "warn"),
            Sev::Info => ("i", "dim-label"),
        };
        u.findings.append(&row(&[cell(m, 2, Some(c)), cell(&x.title, 0, None), cell(if x.fix.is_some() { "fix" } else { "" }, 4, Some("ok"))]));
    }
    drop(s);
    reselect(&u.findings, keep);
    finding_details(u);
}

fn finding_details(u: &U) {
    let s = u.st.borrow();
    let Some(x) = sel(&u.findings).and_then(|i| s.findings.get(i)) else {
        u.finding_info.set_text("");
        u.fix_btn.set_sensitive(false);
        return;
    };
    let mut t = format!("{}\n\n{}", x.title, x.detail.join("\n"));
    match &x.fix {
        Some((l, _)) => t.push_str(&format!("\n\nFix: {l}")),
        None => t.push_str("\n\nNo automatic fix."),
    }
    u.finding_info.set_text(&t);
    u.fix_btn.set_sensitive(x.fix.is_some());
}

fn apply_fix(u: &U) {
    let Some(f) = sel(&u.findings).and_then(|i| u.st.borrow().findings.get(i).cloned()) else { return };
    let Some((label, fix)) = f.fix else { return };
    let q = vec![format!("{}?", cap(&label))];
    match fix {
        Fix::Plan(p) => {
            let u2 = u.clone();
            let p2 = p.clone();
            confirm(u, "Fix", &q, Some(&p), "Fix", move || exec(&u2, p2.clone(), vec![], None, Then::Doctor));
        }
        Fix::Service(op) => {
            let u2 = u.clone();
            confirm(u, "Fix", &[q[0].clone(), format!("$ {}   (through polkit)", sys::shell(&op.action.systemctl(&op.unit)))], None, "Fix", move || {
                service_action(&u2, op.clone());
                let u3 = u2.clone();
                glib::timeout_add_local_once(Duration::from_secs(2), move || run_doctor(&u3));
            });
        }
        Fix::Conf(cf, l) => {
            let new = match cf {
                ConfFix::Default => Conf::parse(conf::DEFAULT_CONF),
                ConfFix::Global(k, v) => {
                    let mut c = u.st.borrow().conf.clone();
                    if c.global().is_none() {
                        c.lines.insert(0, "[global]".into());
                        c = Conf::parse(&c.text());
                    }
                    let g = c.global().unwrap();
                    c.set(g, k, v.as_deref());
                    c
                }
            };
            save_conf(u, new, &l, q);
        }
        Fix::Password(n) | Fix::AddUser(n) => password_dialog(u, Some(n)),
        Fix::LoadUsers => {
            load_users(u);
            let u2 = u.clone();
            glib::timeout_add_local_once(Duration::from_secs(3), move || run_doctor(&u2));
        }
        Fix::CheckFirewall(cmd) => {
            let u2 = u.clone();
            glib::spawn_future_local(async move {
                match gio::spawn_blocking(move || root::read(Read::Firewall(cmd))).await {
                    Ok(Ok(out)) => {
                        u2.st.borrow_mut().fw_rules = Some(out);
                        run_doctor(&u2);
                    }
                    Ok(Err(e)) => say(&u2, &format!("couldn't read the firewall: {e}"), true),
                    Err(_) => {}
                }
            });
        }
        Fix::EditConf => edit_conf_dialog(u),
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- network

fn network_page(u: &U) -> gtk::Box {
    let scan_b = btn("Scan", "Look for SMB servers: WS-Discovery, NetBIOS, mDNS");
    let add = btn("Add server…", "By name or IP address");
    let list = btn("List shares", "");
    let login = btn("Log in…", "List shares as a user instead of guest");
    let mount = btn("Mount…", "Mount the selected share");
    on(&scan_b, u, scan);
    on(&add, u, add_host_dialog);
    on(&list, u, list_selected);
    on(&login, u, login_dialog);
    on(&mount, u, mount_selected);
    let u2 = u.clone();
    u.hosts.connect_row_selected(move |_, _| fill_rshares(&u2));
    let u3 = u.clone();
    u.hosts.connect_row_activated(move |_, _| list_selected(&u3));
    let u4 = u.clone();
    u.rshares.connect_row_activated(move |_, _| mount_selected(&u4));
    let right = gtk::Box::new(gtk::Orientation::Vertical, 6);
    u.rshares.set_selection_mode(gtk::SelectionMode::Browse);
    u.rshares.set_activate_on_single_click(false);
    let fr = gtk::Frame::new(None);
    fr.set_child(Some(&scrolled(&u.rshares)));
    fr.set_vexpand(true);
    right.append(&fr);
    page(&[&scan_b, &add, &list, &login, &mount], Some(header(&[("server", 20), ("address", 15), ("found by", 0)])), &u.hosts, &u.host_info, Some(right.upcast_ref()))
}

fn scan(u: &U) {
    {
        let mut s = u.st.borrow_mut();
        s.hosts.retain(|h| h.via.contains(&"manual"));
        s.scanning = 3;
        let known: Vec<String> = s.mrows.iter().map(|r| fstab::split_unc(&r.src).0).collect();
        for h in known {
            client::merge(&mut s.hosts, Found { name: h.clone(), addr: h, via: "saved" });
        }
    }
    for f in [client::wsd as fn(Sender<Ev>), client::netbios, client::mdns] {
        let tx = u.tx.clone();
        std::thread::spawn(move || f(tx));
    }
    say(u, "looking for servers (WS-Discovery, NetBIOS, mDNS)…", false);
    fill_hosts(u);
}

fn event(u: &U, ev: Ev) {
    match ev {
        Ev::Found(f) => {
            client::merge(&mut u.st.borrow_mut().hosts, f);
            fill_hosts(u);
        }
        Ev::ScanDone(_) => {
            let left = {
                let mut s = u.st.borrow_mut();
                s.scanning = s.scanning.saturating_sub(1);
                s.scanning
            };
            if left == 0 {
                let n = u.st.borrow().hosts.len();
                say(u, &format!("{n} server{} found", if n == 1 { "" } else { "s" }), false);
            }
        }
        Ev::Shares { host, res } => {
            u.st.borrow_mut().rshares.insert(host, res);
            fill_hosts(u);
            fill_rshares(u);
        }
        Ev::Vers { host, vers } => {
            if let Some((h, e)) = u.vers_entry.borrow().as_ref() {
                if *h == host && e.text().is_empty() {
                    e.set_text(vers.as_deref().unwrap_or(""));
                }
            }
            u.st.borrow_mut().vers.insert(host, vers);
        }
        Ev::Health { mp, h } => {
            u.st.borrow_mut().health.insert(mp, h);
            load_fstab(u);
        }
        Ev::Status(_) => {}
    }
}

fn fill_hosts(u: &U) {
    let keep = sel(&u.hosts);
    clear(&u.hosts);
    let s = u.st.borrow();
    for h in &s.hosts {
        let mut via = h.via.join(" ");
        if h.local {
            via.push_str(" · this computer");
        }
        if let Some(Ok(v)) = s.rshares.get(&h.addr) {
            via.push_str(&format!(" · {} shares", v.iter().filter(|x| x.kind == "Disk").count()));
        }
        u.hosts.append(&row(&[cell(&h.display(), 20, None), cell(if h.name.is_empty() || h.name.eq_ignore_ascii_case(&h.addr) { "" } else { &h.addr }, 15, Some("dim-label")), cell(&via, 0, Some("dim-label"))]));
    }
    drop(s);
    reselect(&u.hosts, keep);
}

fn sel_host(u: &U) -> Option<Host> {
    sel(&u.hosts).and_then(|i| u.st.borrow().hosts.get(i).cloned())
}

fn fill_rshares(u: &U) {
    clear(&u.rshares);
    let Some(h) = sel_host(u) else {
        u.host_info.set_text("Scan finds Windows PCs (WS-Discovery), Linux machines running Samba (NetBIOS, mDNS) and NAS boxes. Add server… for one that doesn't answer.");
        return;
    };
    let s = u.st.borrow();
    let as_who = s.creds.get(&h.addr).map(|c| format!("as {}", c.0)).unwrap_or_else(|| "as guest".into());
    let mut t = format!("{} ({})   {as_who}\n", h.display(), h.addr);
    match s.rshares.get(&h.addr) {
        None => t.push_str(if sys::which("smbclient").is_some() { "List shares to see what it shares." } else { "smbclient isn't installed, so shares can't be listed; Mount… works by typing the share's name." }),
        Some(Err(e)) => t.push_str(e),
        Some(Ok(v)) => {
            let mounted: Vec<String> = s.mrows.iter().filter(|r| r.mounted).map(|r| r.src.to_lowercase()).collect();
            for x in v.iter().filter(|x| x.kind == "Disk") {
                let m = mounted.iter().any(|y| *y == format!("//{}/{}", h.addr, x.name).to_lowercase() || *y == format!("//{}/{}", h.name, x.name).to_lowercase());
                u.rshares.append(&row(&[cell(if m { "●" } else { " " }, 2, Some("ok")), cell(&x.name, 20, None), cell(&x.comment, 0, Some("dim-label"))]));
            }
            t.push_str("Double-click a share to mount it.");
        }
    }
    u.host_info.set_text(&t);
}

fn list_selected(u: &U) {
    let Some(h) = sel_host(u) else { return };
    let tx = u.tx.clone();
    let cred = u.st.borrow().creds.get(&h.addr).map(|c| c.1.clone());
    u.host_info.set_text("asking…");
    std::thread::spawn(move || {
        let res = client::list_shares(&h.addr, cred.as_deref());
        let _ = tx.send(Ev::Shares { host: h.addr, res });
    });
}

fn add_host_dialog(u: &U) {
    let (w, b) = dialog(u, "Add a server", 420);
    let e = gtk::Entry::builder().placeholder_text("name or IP address").activates_default(true).build();
    b.append(&e);
    let ok = buttons(&b, &w, "Add");
    let u2 = u.clone();
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        let h = e.text().trim().trim_start_matches(['\\', '/']).to_string();
        w2.close();
        if h.is_empty() {
            return;
        }
        u2.st.borrow_mut().scanning += 1;
        let tx = u2.tx.clone();
        std::thread::spawn(move || client::manual(tx, h));
    });
    w.present();
}

fn login_dialog(u: &U) {
    let Some(h) = sel_host(u) else { return };
    let (w, b) = dialog(u, &format!("Log in to {}", h.display()), 440);
    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(10).build();
    let user = gtk::Entry::builder().text(u.st.borrow().creds.get(&h.addr).map(|c| c.0.clone()).unwrap_or_else(|| u.st.borrow().me.clone())).hexpand(true).build();
    let pw = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
    let dom = gtk::Entry::builder().placeholder_text("optional").build();
    for (i, (l, wdg)) in [("User", user.upcast_ref::<gtk::Widget>()), ("Password", pw.upcast_ref()), ("Domain", dom.upcast_ref())].iter().enumerate() {
        grid.attach(&gtk::Label::builder().label(*l).xalign(1.0).build(), 0, i as i32, 1, 1);
        grid.attach(*wdg, 1, i as i32, 1, 1);
    }
    b.append(&grid);
    b.append(&dim("Only for listing shares: kept in a private temporary file, removed when qshare closes."));
    let ok = buttons(&b, &w, "Log in");
    let u2 = u.clone();
    let w2 = w.clone();
    ok.connect_clicked(move |_| {
        let p = sys::scratch().join(format!("creds-{}", sys::safe(&h.addr)));
        if let Err(e) = sys::write_private(&p, &client::creds_text(user.text().trim(), &pw.text(), dom.text().trim())) {
            return say(&u2, &e.to_string(), true);
        }
        u2.st.borrow_mut().creds.insert(h.addr.clone(), (user.text().trim().to_string(), p));
        w2.close();
        list_selected(&u2);
    });
    w.present();
}

fn mount_selected(u: &U) {
    let Some(h) = sel_host(u) else { return };
    let share = {
        let s = u.st.borrow();
        match s.rshares.get(&h.addr) {
            Some(Ok(v)) => sel(&u.rshares).and_then(|i| v.iter().filter(|x| x.kind == "Disk").nth(i)).map(|x| x.name.clone()).unwrap_or_default(),
            _ => String::new(),
        }
    };
    mount_dialog(u, &h, &share, None);
}

// ---------------------------------------------------------------- mounts

fn mounts_page(u: &U) -> gtk::Box {
    let mount = btn("Mount", "");
    let umount = btn("Unmount…", "");
    let lazy = btn("Lazy unmount…", "Detach now; open files keep working until closed");
    let force = btn("Force unmount…", "For a server that's gone: pending writes are lost");
    let boot = btn("At boot / Edit…", "Save to fstab, or edit its entry");
    let rm = btn("Remove from fstab…", "");
    on(&mount, u, mount_row);
    on(&umount, u, |u| unmount(u, Umount::Normal));
    on(&lazy, u, |u| unmount(u, Umount::Lazy));
    on(&force, u, |u| unmount(u, Umount::Force));
    on(&boot, u, boot_row);
    on(&rm, u, remove_entry);
    let u2 = u.clone();
    u.mounts.connect_row_selected(move |_, _| mount_details(&u2));
    page(&[&mount, &umount, &lazy, &force, &boot, &rm], Some(header(&[("", 2), ("share", 24), ("mounted at", 0), ("state", 22)])), &u.mounts, &u.mount_info, None)
}

fn load_fstab(u: &U) {
    {
        let mut s = u.st.borrow_mut();
        s.fstab_text = fs::read_to_string(&s.fstab_path).unwrap_or_default();
        s.fstab = Fstab::parse(&s.fstab_text);
        let live = client::mounts();
        let mut rows: Vec<MRow> = vec![];
        for e in s.fstab.entries() {
            let mounted = live.iter().any(|m| m.mp == e.mp && fstab::is_smb(&m.fstype));
            let auto = live.iter().any(|m| m.mp == e.mp && m.fstype == "autofs");
            rows.push(MRow { src: e.src.clone(), mp: e.mp.clone(), mounted, auto, entry: Some(e) });
        }
        for m in live.iter().filter(|m| fstab::is_smb(&m.fstype)) {
            if !rows.iter().any(|r| r.mp == m.mp) {
                rows.push(MRow { src: m.src.clone(), mp: m.mp.clone(), mounted: true, auto: false, entry: None });
            }
        }
        s.mrows = rows;
    }
    fill_mounts(u);
}

fn check_mounts(u: &U) {
    for r in u.st.borrow().mrows.iter().filter(|r| r.mounted) {
        client::health(u.tx.clone(), r.mp.clone(), fstab::split_unc(&r.src).0);
    }
}

fn fill_mounts(u: &U) {
    let keep = sel(&u.mounts);
    clear(&u.mounts);
    let s = u.st.borrow();
    for r in &s.mrows {
        let (m, c, state) = match (r.mounted, s.health.get(&r.mp)) {
            (true, Some(Health::Ok)) => ("●", "ok", "mounted".to_string()),
            (true, Some(Health::Hung)) => ("●", "bad", "not responding".into()),
            (true, Some(Health::Unreachable)) => ("●", "bad", "server unreachable".into()),
            (true, Some(Health::Error(e))) => ("●", "bad", e.clone()),
            (true, None) => ("●", "dim-label", "mounted".into()),
            (false, _) if r.auto => ("○", "dim-label", "mounts on first use".into()),
            (false, _) => ("○", "dim-label", "not mounted".into()),
        };
        let st = if r.entry.is_some() { format!("{state} · at boot") } else { state };
        u.mounts.append(&row(&[cell(m, 2, Some(c)), cell(&r.src, 24, None), cell(&sys::short(&r.mp), 0, Some("dim-label")), cell(&st, 22, Some(c))]));
    }
    drop(s);
    reselect(&u.mounts, keep);
    mount_details(u);
}

fn mount_details(u: &U) {
    let s = u.st.borrow();
    let mut t = String::new();
    match sel(&u.mounts).and_then(|i| s.mrows.get(i)) {
        None => t.push_str("No SMB mounts and none in fstab. Find a server under Network and mount one of its shares."),
        Some(r) => {
            t.push_str(&format!("{}\non {}\n\n", r.src, r.mp));
            if let Some(e) = &r.entry {
                t.push_str(&format!("fstab line {}:\n{}\n", e.line + 1, s.fstab.lines.get(e.line).cloned().unwrap_or_default()));
            }
        }
    }
    if sys::which("mount.cifs").is_none() {
        t.push_str(&format!("\ncifs-utils isn't installed, so nothing can be mounted: {}", u.d.install_hint(Pkg::Cifs)));
    }
    u.mount_info.set_text(&t);
}

fn sel_mrow(u: &U) -> Option<MRow> {
    sel(&u.mounts).and_then(|i| u.st.borrow().mrows.get(i).cloned())
}

fn mount_row(u: &U) {
    let Some(r) = sel_mrow(u) else { return };
    if r.mounted {
        return say(u, "already mounted", false);
    }
    if r.auto {
        client::health(u.tx.clone(), r.mp.clone(), fstab::split_unc(&r.src).0);
        return say(u, "opening it (systemd mounts it on first use)…", false);
    }
    if r.entry.is_some() {
        let plan = Plan::new(format!("Mount {}", r.src), vec![Op::MountFstab { mp: r.mp.clone() }]);
        let u2 = u.clone();
        let p2 = plan.clone();
        confirm(u, "Mount", &[format!("Mount {} on {} (from fstab)?", r.src, sys::short(&r.mp))], Some(&plan), "Mount", move || exec(&u2, p2.clone(), vec![], None, Then::Fstab));
    }
}

fn unmount(u: &U, how: Umount) {
    let Some(r) = sel_mrow(u) else { return };
    if !r.mounted && !r.auto {
        return say(u, "not mounted", true);
    }
    let q = match how {
        Umount::Normal => format!("Unmount {}?", sys::short(&r.mp)),
        Umount::Lazy => format!("Lazy unmount {}? It detaches now; open files keep working until closed.", sys::short(&r.mp)),
        Umount::Force => format!("Force unmount {}? For a server that's gone: pending writes are lost.", sys::short(&r.mp)),
    };
    let plan = Plan::new(format!("Unmount {}", sys::short(&r.mp)), vec![Op::Unmount { mp: r.mp.clone(), how }]);
    let u2 = u.clone();
    let p2 = plan.clone();
    confirm(u, "Unmount", &[q], Some(&plan), "Unmount", move || exec(&u2, p2.clone(), vec![], None, Then::Fstab));
}

fn boot_row(u: &U) {
    let Some(r) = sel_mrow(u) else { return };
    let (h, s) = fstab::split_unc(&r.src);
    let host = u.st.borrow().hosts.iter().find(|x| x.addr == h || x.name.eq_ignore_ascii_case(&h)).cloned().unwrap_or(Host { name: String::new(), addr: h.clone(), via: vec![], local: false });
    mount_dialog(u, &host, &s, Some(r));
}

fn remove_entry(u: &U) {
    let Some(r) = sel_mrow(u) else { return };
    let Some(e) = r.entry.clone() else { return say(u, "not in fstab: nothing to remove (Unmount unmounts it)", true) };
    let mut new = u.st.borrow().fstab.clone();
    new.remove(e.line);
    let live = u.st.borrow().live_fstab;
    let stop = if live && r.auto { vec![format!("{}.automount", sys::unit_escape(&r.mp))] } else { vec![] };
    let ours = e.opt("credentials").filter(|c| c.starts_with(&sys::home().join(".config/qshare").display().to_string())).map(PathBuf::from);
    let shared = ours.as_ref().is_some_and(|c| u.st.borrow().fstab.entries().iter().any(|o| o.line != e.line && o.opt("credentials") == Some(&c.display().to_string())));
    let mut q = vec![format!("Remove {} from fstab?", e.src)];
    if r.mounted {
        q.push("It stays mounted until you unmount it or restart.".into());
    }
    let drop = ours.filter(|_| !shared);
    if let Some(c) = &drop {
        q.push(format!("Its saved password {} is deleted too.", sys::short(&c.display().to_string())));
    }
    save_fstab(u, new, &format!("Remove {} from fstab", e.src), q, vec![], None, vec![], stop, vec![], drop);
}

/// Mount a share now, or at boot (fstab); also edits an fstab entry (`edit`).
fn mount_dialog(u: &U, host: &Host, share: &str, edit: Option<MRow>) {
    let entry = edit.as_ref().and_then(|r| r.entry.clone());
    let hname = if host.name.is_empty() || host.local { host.addr.clone() } else { host.name.clone() };
    let (w, b) = dialog(u, if entry.is_some() { "Edit the boot entry" } else { "Mount a share" }, 560);
    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(10).build();
    let sh = gtk::Entry::builder().text(share).hexpand(true).placeholder_text("the share's name on the server").build();
    let mp = gtk::Entry::builder().text(format!("~/mnt/{}/{}", sys::safe(&hname.to_lowercase()), sys::safe(share))).hexpand(true).build();
    let choose = gtk::Button::with_label("Choose…");
    let user = gtk::Entry::builder().placeholder_text("empty: as guest").build();
    let pw = gtk::PasswordEntry::builder().show_peek_icon(true).build();
    let vers = gtk::Entry::builder().placeholder_text("asking the server…").build();
    let dom = gtk::Entry::builder().placeholder_text("optional").build();
    let ro = gtk::CheckButton::with_label("Read only");
    let boot = gtk::CheckButton::with_label("Mount at boot (fstab): on first use, never stalls the boot");
    if let Some(c) = u.st.borrow().creds.get(&host.addr) {
        user.set_text(&c.0);
    }
    let known = u.st.borrow().vers.get(&host.addr).cloned();
    if let Some(Some(v)) = &known {
        vers.set_text(v);
    }
    let mut old_creds = None;
    if let Some(r) = &edit {
        mp.set_text(&sys::short(&r.mp));
        boot.set_active(true);
    }
    if let Some(e) = &entry {
        sh.set_sensitive(false);
        ro.set_active(e.has("ro"));
        vers.set_text(e.opt("vers").unwrap_or(""));
        user.set_text(e.opt("username").unwrap_or(""));
        dom.set_text(e.opt("domain").unwrap_or(""));
        if let Some(c) = e.opt("credentials") {
            old_creds = Some(c.to_string());
            if let Ok(t) = fs::read_to_string(c) {
                for l in t.lines() {
                    if let Some(v) = l.strip_prefix("username=") {
                        user.set_text(v.trim());
                    }
                    if let Some(v) = l.strip_prefix("domain=") {
                        dom.set_text(v.trim());
                    }
                }
            }
            pw.set_placeholder_text(Some("empty: keep the saved one"));
        }
    }
    if known.is_none() && vers.text().is_empty() {
        *u.vers_entry.borrow_mut() = Some((host.addr.clone(), vers.clone()));
        let tx = u.tx.clone();
        let h = host.addr.clone();
        std::thread::spawn(move || {
            let v = client::probe_vers(&h);
            let _ = tx.send(Ev::Vers { host: h, vers: v });
        });
    }
    let mb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    mb.append(&mp);
    mb.append(&choose);
    for (i, (l, wdg)) in [("Share", sh.upcast_ref::<gtk::Widget>()), ("Mount at", mb.upcast_ref()), ("User", user.upcast_ref()), ("Password", pw.upcast_ref()), ("SMB version", vers.upcast_ref()), ("Domain", dom.upcast_ref())].iter().enumerate() {
        grid.attach(&gtk::Label::builder().label(*l).xalign(1.0).build(), 0, i as i32, 1, 1);
        grid.attach(*wdg, 1, i as i32, 1, 1);
    }
    grid.attach(&ro, 1, 6, 1, 1);
    grid.attach(&boot, 1, 7, 1, 1);
    b.append(&grid);
    b.append(&dim("The password is saved for you only (~/.config/qshare/credentials, mode 600), never put on a command line."));
    let err = label("");
    err.add_css_class("bad");
    b.append(&err);
    {
        let w2 = w.clone();
        let mp = mp.clone();
        choose.connect_clicked(move |_| {
            let fd = gtk::FileDialog::builder().title("Mount it in this folder").modal(true).build();
            let mp = mp.clone();
            fd.select_folder(Some(&w2), gio::Cancellable::NONE, move |r| {
                if let Err(e) = &r {
                    if !e.matches(gtk::DialogError::Dismissed) && !e.matches(gtk::DialogError::Cancelled) {
                        mp.set_text("");
                        mp.set_placeholder_text(Some(&format!("the folder chooser failed ({e}): type the path")));
                    }
                }
                if let Some(p) = r.ok().and_then(|f| f.path()) {
                    mp.set_text(&sys::short(&p.display().to_string()));
                }
            });
        });
    }
    let ok = buttons(&b, &w, "Continue…");
    let u2 = u.clone();
    let w2 = w.clone();
    let host_addr = host.addr.clone();
    ok.connect_clicked(move |_| {
        let share = sh.text().trim().trim_matches(['/', '\\']).to_string();
        let mpath = sys::expand(mp.text().trim()).trim_end_matches('/').to_string();
        let (usr, pass, v, d) = (user.text().trim().to_string(), pw.text().to_string(), vers.text().trim().to_string(), dom.text().trim().to_string());
        let at_boot = boot.is_active();
        if share.is_empty() {
            return err.set_text("which share?");
        }
        if !mpath.starts_with('/') || mpath == "/" {
            return err.set_text("mount at a full path, like ~/mnt/nas/media");
        }
        if entry.is_some() && !at_boot {
            return err.set_text("this edits the boot entry: keep “Mount at boot” on (Remove from fstab removes it)");
        }
        let (src_host, line) = match &entry {
            Some(e) => (e.host_share().0, Some(e.line)),
            None => (host_addr.clone(), None),
        };
        let src = format!("//{src_host}/{share}");
        let st = u2.st.borrow();
        if let Some(l) = st.fstab.line_for_mp(&mpath) {
            if Some(l) != line && at_boot {
                return err.set_text(&format!("fstab already mounts something on {} (line {})", sys::short(&mpath), l + 1));
            }
        }
        let mounted_here = st.mrows.iter().any(|r| r.mp == mpath && r.mounted);
        if !at_boot && mounted_here {
            return err.set_text("something is already mounted there");
        }
        let me = st.acc.user(&st.me).cloned();
        let (uid, gid) = me.map(|x| (x.uid, x.gid)).unwrap_or((nix::unistd::getuid().as_raw(), nix::unistd::getgid().as_raw()));
        let saved = sys::home().join(".config/qshare/credentials").join(format!("{}-{}", sys::safe(&src_host.to_lowercase()), sys::safe(&usr)));
        let mut private = vec![];
        let creds: Option<String> = if pass.is_empty() && old_creds.is_some() && line.is_some() {
            old_creds.clone()
        } else if usr.is_empty() {
            None
        } else if !pass.is_empty() {
            private.push((saved.clone(), client::creds_text(&usr, &pass, &d)));
            Some(saved.display().to_string())
        } else if saved.exists() {
            Some(saved.display().to_string())
        } else {
            return err.set_text("type the password (it's saved for you only)");
        };
        let managed = ["guest", "credentials", "username", "user", "password", "pass", "uid", "gid", "vers", "ro", "rw", "nofail", "_netdev", "x-systemd.automount", "domain"];
        let mut opts = vec![match &creds {
            Some(c) => format!("credentials={c}"),
            None => "guest".into(),
        }];
        opts.push(format!("uid={uid}"));
        opts.push(format!("gid={gid}"));
        if !v.is_empty() {
            opts.push(format!("vers={v}"));
        }
        if ro.is_active() {
            opts.push("ro".into());
        }
        if let Some(e) = &entry {
            opts.extend(e.opts.iter().filter(|o| !managed.contains(&o.split('=').next().unwrap_or(""))).cloned());
        }
        let mut pre = vec![];
        if !Path::new(&mpath).exists() {
            let mine = Path::new(&mpath).ancestors().skip(1).find(|p| p.exists()).is_some_and(|p| sys::writable(&p.join("x")));
            pre.push(Op::Mkdir { path: mpath.clone(), root: !mine });
        }
        let live = st.live_fstab;
        let new_fstab = st.fstab.clone();
        drop(st);
        let mut q = vec![];
        if !private.is_empty() {
            q.push(format!("The password is saved in {} (mode 600).", sys::short(&saved.display().to_string())));
        }
        w2.close();
        if !at_boot {
            let mut ops = pre;
            ops.push(Op::Mount { src: src.clone(), mp: mpath.clone(), opts });
            let plan = Plan::new(format!("Mount {src}"), ops);
            q.insert(0, format!("Mount {src} on {}?", sys::short(&mpath)));
            let u3 = u2.clone();
            let p3 = plan.clone();
            return confirm(&u2, "Mount", &q, Some(&plan), "Mount", move || exec(&u3, p3.clone(), private.clone(), None, Then::Fstab));
        }
        opts.extend(sys::sv(&["nofail", "_netdev", "x-systemd.automount"]));
        let l = fstab::build(&src, &mpath, &opts);
        let mut new = new_fstab;
        match line {
            Some(i) => new.set_line(i, l.clone()),
            None => {
                new.add(format!("# qshare: {src}"));
                new.add(l);
            }
        }
        let restart = if live { vec![format!("{}.automount", sys::unit_escape(&mpath))] } else { vec![] };
        let umount = (live && mounted_here).then(|| mpath.clone());
        q.insert(0, format!("{} {src} on {} at boot?", if line.is_some() { "Update" } else { "Mount" }, sys::short(&mpath)));
        save_fstab(&u2, new, &format!("{src} at boot"), q, pre, umount, restart, vec![], private, None);
    });
    w.present();
}
