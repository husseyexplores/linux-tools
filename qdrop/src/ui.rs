// The qdrop window: two QR codes (to phone / from phone), the shared and received lists,
// transfers, the notch with × and the pin, the right-click menu, drag and drop (XDND), the
// clipboard, and the folder field.

use crate::config::{self, Config};
use crate::net::{self, Iface, Wifi};
use crate::server::{Event, Notify, Opts, PState, Progress, Server};
use crate::share::{self, Kind, Shares, ZipState};
use crate::util::{human_size, now_ms, spawn_detached};
use crate::xwin::{self, keysym_char, keysym_from_name, Res, X};
use pango::prelude::*;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event as XEvent;
use x11rb::wrapper::ConnectionExt as _;

const OB_D: f64 = 14.0; // notch button size, px at 96 dpi
const MAX_IMAGE: usize = 64 << 20;
const MAX_URI_LIST: usize = 1 << 20;
const MOD_SHIFT: u16 = 1;
const MOD_LOCK: u16 = 2;
const MOD_CTRL: u16 = 4;
const MOD_ALT: u16 = 8;
const MOD_SUPER: u16 = 64;
const MOD_MASK: u16 = MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Send,
    Receive,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Close,
    Pin,
    TabSend,
    TabRecv,
    Qr,
    Url,
    Remove(u32),
    Received(usize),
    Clear,
    Folder,
    ChangeDir,
    Field,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Hide,
    Switch,
    Paste,
    CopyLink,
    RemoveLast,
    Clear,
    OpenFolder,
    ChangeFolder,
    NextNetwork,
    Reload,
    Center,
    Pin,
    Quit,
}

const ACTIONS: &[(&str, Action, &str)] = &[
    ("hide", Action::Hide, "Escape"),
    ("switch", Action::Switch, "Tab, shift+Tab"),
    ("paste", Action::Paste, "ctrl+v, shift+Insert"),
    ("copy_link", Action::CopyLink, "ctrl+c"),
    ("remove_last", Action::RemoveLast, "Delete, BackSpace"),
    ("clear", Action::Clear, "ctrl+Delete"),
    ("open_folder", Action::OpenFolder, "ctrl+o"),
    ("change_folder", Action::ChangeFolder, "ctrl+shift+o"),
    ("next_network", Action::NextNetwork, "ctrl+n"),
    ("reload", Action::Reload, "ctrl+shift+r"),
    ("center", Action::Center, "ctrl+shift+0"),
    ("pin", Action::Pin, "ctrl+p"),
    ("quit", Action::Quit, ""),
];

struct Binding {
    mods: u16,
    sym: u32,
    action: Action,
}

fn parse_combo(s: &str) -> Option<(u16, u32)> {
    let mut mods = 0;
    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    // "ctrl++" style isn't supported; "plus" names the key
    let (key, ms) = parts.split_last()?;
    for m in ms {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CTRL,
            "shift" => MOD_SHIFT,
            "alt" | "mod1" => MOD_ALT,
            "super" | "mod4" | "win" => MOD_SUPER,
            _ => return None,
        };
    }
    // ctrl+shift+0 is typed as ctrl+")" on most layouts; we match unshifted keysyms anyway
    Some((mods, keysym_from_name(key)?))
}

fn build_bindings(cfg: &Config) -> Vec<Binding> {
    let mut out = Vec::new();
    for (name, act, def) in ACTIONS {
        let spec = cfg.keys.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or(def);
        if spec.trim() == "none" {
            continue;
        }
        for combo in spec.split(',') {
            if combo.trim().is_empty() {
                continue;
            }
            match parse_combo(combo) {
                Some((mods, sym)) => out.push(Binding { mods, sym, action: *act }),
                None => crate::dbg_log!("config: can't parse shortcut {combo:?} for key_{name}"),
            }
        }
    }
    out
}

fn hint_for(binds: &[Binding], a: Action) -> String {
    let Some(b) = binds.iter().find(|b| b.action == a) else { return String::new() };
    let mut s = String::new();
    for (m, n) in [(MOD_CTRL, "Ctrl+"), (MOD_SHIFT, "Shift+"), (MOD_ALT, "Alt+"), (MOD_SUPER, "Super+")] {
        if b.mods & m != 0 {
            s.push_str(n);
        }
    }
    let k = match b.sym {
        0xff1b => "Esc".into(),
        0xff09 => "Tab".into(),
        0xffff => "Del".into(),
        0xff08 => "Backspace".into(),
        0xff63 => "Ins".into(),
        0xff0d => "Enter".into(),
        k if (0xffbe..0xffbe + 24).contains(&k) => format!("F{}", k - 0xffbe + 1),
        k => char::from_u32(k).map(|c| c.to_ascii_uppercase().to_string()).unwrap_or_default(),
    };
    s + &k
}

#[derive(Clone, Copy, Default)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    fn near(&self, px: f64, py: f64, d: f64) -> bool {
        px >= self.x - d && py >= self.y - d && px < self.x + self.w + d && py < self.y + self.h + d
    }
}

struct TransferView {
    p: Progress,
    start: u64,
    /// bytes already there when this run started (a resumed upload), for the speed readout
    base: u64,
    gone_at: u64, // 0 = running
}

struct Received {
    name: String,
    path: Option<PathBuf>,
    size: u64,
    text: Option<String>,
}

#[derive(PartialEq)]
enum Purpose {
    Paste,
    PasteField,
    Drop,
}

/// An in-flight clipboard/drag-and-drop read.
struct Fetch {
    purpose: Purpose,
    sel: Atom,
    target: Atom, // 0 = asking for TARGETS
    incr: Option<Vec<u8>>,
    limit: usize,
    deadline: u64,
}

#[derive(Default)]
struct Dnd {
    source: Window,
    target: Atom,
    hover: bool,
}

struct Field {
    text: String,
    cur: usize,
}

const MENU: &[(&str, MenuAct, bool)] = &[
    ("Close", MenuAct::A(Action::Hide), false),
    ("Pinned", MenuAct::A(Action::Pin), false),
    ("Center", MenuAct::A(Action::Center), true),
    ("Paste", MenuAct::A(Action::Paste), false),
    ("Copy link", MenuAct::A(Action::CopyLink), false),
    ("Clear shared items", MenuAct::A(Action::Clear), true),
    ("Open save folder", MenuAct::A(Action::OpenFolder), false),
    ("Change save folder…", MenuAct::A(Action::ChangeFolder), false),
    ("Switch network", MenuAct::A(Action::NextNetwork), true),
    ("Reload config", MenuAct::A(Action::Reload), true),
    ("Quit qdrop", MenuAct::A(Action::Quit), false),
];

#[derive(Clone, Copy, PartialEq)]
enum MenuAct {
    A(Action),
}

struct Menu {
    win: Window,
    gc: Gcontext,
    open: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hover: i32,
    press: i32,
    moved: bool,
    ox: i32,
    oy: i32,
    item_h: f64,
    sep_h: f64,
    padx: f64,
    pady: f64,
}

pub struct Ui {
    pub x: X,
    win: Window,
    gc: Gcontext,
    cfg: Config,
    binds: Vec<Binding>,
    scale: f64,
    pctx: pango::Context,
    font: pango::FontDescription,
    small: pango::FontDescription,
    line_h: f64,
    small_h: f64,
    pad: f64,
    gap: f64,
    hpad: f64,
    vpad: f64,
    notch_h: f64,
    notch_w: f64,
    tab_h: f64,
    row_h: f64,
    w: i32,
    h: i32,
    win_x: i32,
    win_y: i32,
    user_pos: bool,
    back: Option<cairo::ImageSurface>,
    pub visible: bool,
    mapped: bool,
    has_focus: bool,
    pub need_redraw: bool,
    /// only the window border changed (focus): see redraw_border()
    pub need_border: bool,
    show_time: u64,
    pinned: bool,
    mode: Mode,
    pub shares: Shares,
    save_dir: Arc<RwLock<PathBuf>>,
    server: Option<Server>,
    server_err: Option<String>,
    tripped: bool,
    ifaces: Vec<Iface>,
    iface: Option<Iface>,
    wifi: Option<Wifi>,
    ufw: bool,
    seen_request: bool,
    transfers: BTreeMap<u64, TransferView>,
    received: Vec<Received>,
    downloaded: std::collections::HashSet<u32>,
    pending_notify: Vec<(String, u64)>,
    notify_at: u64,
    msg: Option<(String, u32, u64)>,
    hover: Hit,
    press: Hit,
    drag: Option<(i32, i32, i32, i32, bool)>,
    dnd: Dnd,
    fetch: Option<Fetch>,
    clip_text: String,
    field: Option<Field>,
    menu: Option<Menu>,
    hits: Vec<(Rect, Hit)>,
    pub notify: Notify,
    pub quit: bool,
    qr_cache: Option<(String, qrcode::QrCode)>,
    close_at: u64,
    last_time: u32,
    clip_count: u32,
    pub theme: Option<crate::theme::Watch>,
}

fn set_color(cr: &cairo::Context, c: u32, a: f64) {
    cr.set_source_rgba(((c >> 16) & 255) as f64 / 255.0, ((c >> 8) & 255) as f64 / 255.0, (c & 255) as f64 / 255.0, a);
}

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w.min(h) / 2.0);
    if r <= 0.5 {
        cr.rectangle(x, y, w, h);
        return;
    }
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

fn pct_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hv = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hv(b[i + 1]), hv(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Local file paths from a text/uri-list or x-special/gnome-copied-files payload.
pub fn parse_uri_list(data: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(data);
    let host = net::hostname();
    let mut out = Vec::new();
    for line in text.split(['\n', '\r']) {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l == "copy" || l == "cut" {
            continue;
        }
        let Some(rest) = l.strip_prefix("file://") else { continue };
        let (h, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => continue,
        };
        if !(h.is_empty() || h == "localhost" || h == host) {
            continue; // a file on another machine
        }
        let raw = pct_decode_bytes(path);
        if raw.contains(&0) {
            continue;
        }
        out.push(PathBuf::from(OsString::from_vec(raw)));
        if out.len() >= share::MAX_ITEMS {
            break;
        }
    }
    out
}

impl Ui {
    pub fn new(cfg: Config, notify: Notify, shares: Shares) -> Res<Ui> {
        let x = X::connect()?;
        let mut fo = cairo::FontOptions::new()?;
        let dpi = xwin::read_xresources(&x, &mut fo);
        let fm = pangocairo::FontMap::default();
        let pctx = fm.create_context();
        pangocairo::functions::context_set_resolution(&pctx, dpi);
        pangocairo::functions::context_set_font_options(&pctx, Some(&fo));
        let events = EventMask::KEY_PRESS
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::EXPOSURE
            | EventMask::PROPERTY_CHANGE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::FOCUS_CHANGE
            | EventMask::LEAVE_WINDOW;
        let win = x.create_window(400, 400, cfg.bg, false, events)?;
        let gc = x.conn.generate_id()?;
        x.conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0))?;
        let a = &x.atoms;
        x.set_title_and_class(win, "qdrop", "qdrop", "QDrop")?;
        x.conn.change_property32(PropMode::REPLACE, win, a.WM_PROTOCOLS, AtomEnum::ATOM, &[a.WM_DELETE_WINDOW])?;
        x.conn.change_property32(PropMode::REPLACE, win, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[a._NET_WM_WINDOW_TYPE_DIALOG])?;
        x.conn.change_property32(PropMode::REPLACE, win, a._MOTIF_WM_HINTS, a._MOTIF_WM_HINTS, &[2, 0, 0, 0, 0])?;
        x.conn.change_property32(PropMode::REPLACE, win, a._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()])?;
        x.conn.change_property32(PropMode::REPLACE, win, a.XdndAware, AtomEnum::ATOM, &[5])?;
        let hints = x11rb::properties::WmHints { input: Some(true), initial_state: Some(x11rb::properties::WmHintsState::Normal), ..Default::default() };
        hints.set(&x.conn, win)?;
        let save_dir = Arc::new(RwLock::new(cfg.save_dir.clone()));
        let binds = build_bindings(&cfg);
        let pinned = cfg.pinned;
        let mut ui = Ui {
            x,
            win,
            gc,
            binds,
            scale: dpi / 96.0,
            pctx,
            font: pango::FontDescription::new(),
            small: pango::FontDescription::new(),
            line_h: 16.0,
            small_h: 14.0,
            pad: 6.0,
            gap: 6.0,
            hpad: 12.0,
            vpad: 9.0,
            notch_h: 0.0,
            notch_w: 0.0,
            tab_h: 24.0,
            row_h: 24.0,
            w: 380,
            h: 400,
            win_x: 0,
            win_y: 0,
            user_pos: false,
            back: None,
            visible: false,
            mapped: false,
            has_focus: false,
            need_redraw: true,
            need_border: false,
            show_time: 0,
            pinned,
            mode: Mode::Receive,
            shares,
            save_dir,
            server: None,
            server_err: None,
            tripped: false,
            ifaces: Vec::new(),
            iface: None,
            wifi: None,
            ufw: false,
            seen_request: false,
            transfers: BTreeMap::new(),
            received: Vec::new(),
            downloaded: Default::default(),
            pending_notify: Vec::new(),
            notify_at: 0,
            msg: None,
            hover: Hit::None,
            press: Hit::None,
            drag: None,
            dnd: Dnd::default(),
            fetch: None,
            clip_text: String::new(),
            field: None,
            menu: None,
            hits: Vec::new(),
            notify,
            quit: false,
            qr_cache: None,
            close_at: 0,
            last_time: 0,
            clip_count: 0,
            theme: None,
            cfg,
        };
        ui.setup_fonts();
        ui.theme = crate::theme::Watch::new(ui.cfg.omarchy_theme);
        Ok(ui)
    }

    fn setup_fonts(&mut self) {
        let mut f = pango::FontDescription::from_string(&self.cfg.font);
        if f.size() <= 0 {
            f.set_size(10 * pango::SCALE);
        }
        let mut s = f.clone();
        s.set_size((f.size() as f64 * 0.92) as i32);
        self.font = f;
        self.small = s;
        let l = pango::Layout::new(&self.pctx);
        l.set_font_description(Some(&self.font));
        l.set_text("Ag8()");
        self.line_h = l.pixel_size().1.max(1) as f64;
        l.set_font_description(Some(&self.small));
        self.small_h = l.pixel_size().1.max(1) as f64;
        let sc = self.scale;
        self.pad = (self.cfg.window_padding * sc).round();
        self.gap = (self.cfg.row_gap * sc).round();
        self.hpad = (self.cfg.box_padding_x * sc).round();
        self.vpad = (self.cfg.box_padding_y * sc).round();
        self.tab_h = (self.small_h + 10.0 * sc).round();
        self.row_h = (self.small_h + 12.0 * sc).round();
        let nb = self.cfg.close_button as i32 + self.cfg.pin_button as i32;
        let d = (OB_D * sc).round();
        self.notch_h = if nb > 0 { d } else { 0.0 };
        self.notch_w = nb as f64 * d;
        self.w = (self.cfg.width * sc).round() as i32;
    }

    fn layout(&self, font: &pango::FontDescription, text: &str) -> pango::Layout {
        let l = pango::Layout::new(&self.pctx);
        l.set_font_description(Some(font));
        l.set_text(text);
        l
    }

    fn ellipsized(&self, font: &pango::FontDescription, text: &str, w: f64, mode: pango::EllipsizeMode) -> pango::Layout {
        let l = self.layout(font, text);
        l.set_width((w.max(1.0) * pango::SCALE as f64) as i32);
        l.set_ellipsize(mode);
        l.set_single_paragraph_mode(true);
        l
    }

    // ------------------------------------------------------------ server lifecycle

    fn start_server(&mut self) {
        self.server = None;
        self.server_err = None;
        self.tripped = false;
        self.seen_request = false;
        self.qr_cache = None;
        if self.ifaces.is_empty() || self.iface.is_none() {
            self.ifaces = net::interfaces();
            self.iface = net::pick(&self.ifaces, &self.cfg.interface);
        }
        let Some(ifc) = self.iface.clone() else {
            self.server_err = Some("No network connection.".into());
            return;
        };
        let opts = Opts {
            ip: ifc.ip,
            prefix: ifc.prefix,
            port: self.cfg.port,
            shares: self.shares.clone(),
            save_dir: self.save_dir.clone(),
            max_upload: self.cfg.max_upload,
            max_text: self.cfg.max_text,
            notify: self.notify.clone(),
            host_label: net::hostname(),
        };
        match Server::start(opts) {
            Ok(s) => self.server = Some(s),
            Err(e) => {
                self.server_err = Some(if self.cfg.port != 0 {
                    format!("Can't listen on {}:{}–{}: {e}", ifc.ip, self.cfg.port, self.cfg.port.saturating_add(9))
                } else {
                    format!("Can't start the server: {e}")
                })
            }
        }
        // Wi-Fi name/encryption: a subprocess, so off the UI thread
        let n = self.notify.clone();
        let name = ifc.name.clone();
        self.wifi = None;
        std::thread::spawn(move || {
            let w = net::wifi_info(&name);
            n.send(Event::Wifi(name, w));
        });
        self.ufw = net::ufw_enabled();
    }

    fn stop_server(&mut self) {
        self.server = None; // Drop stops it and cuts connections
        self.transfers.clear();
    }

    fn current_url(&self) -> Option<String> {
        let s = self.server.as_ref()?;
        Some(match self.mode {
            Mode::Send => s.send_url(self.cfg.qr_uppercase),
            Mode::Receive => s.recv_url(self.cfg.qr_uppercase),
        })
    }

    fn display_url(&self) -> Option<String> {
        let s = self.server.as_ref()?;
        Some(match self.mode {
            Mode::Send => s.send_url(false),
            Mode::Receive => s.recv_url(false),
        })
    }

    // ------------------------------------------------------------ show / hide

    pub fn show(&mut self) -> Res<()> {
        if self.visible {
            self.activate()?;
            return Ok(());
        }
        self.mode = if self.shares.read().unwrap().items.is_empty() { Mode::Receive } else { Mode::Send };
        self.ifaces.clear();
        self.start_server();
        self.h = self.compute_height();
        if !self.user_pos {
            self.center_pos();
        }
        self.x.set_size_hints(self.win, self.win_x, self.win_y, self.w, self.h)?;
        let a = &self.x.atoms;
        self.x.conn.change_property32(
            PropMode::REPLACE,
            self.win,
            a._NET_WM_STATE,
            AtomEnum::ATOM,
            &[a._NET_WM_STATE_ABOVE, a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER, a._NET_WM_STATE_STICKY],
        )?;
        self.x.conn.change_property32(PropMode::REPLACE, self.win, a._NET_WM_DESKTOP, AtomEnum::CARDINAL, &[0xFFFF_FFFF])?;
        self.x.conn.configure_window(
            self.win,
            &ConfigureWindowAux::new().x(self.win_x).y(self.win_y).width(self.w as u32).height(self.h as u32),
        )?;
        self.apply_shape()?;
        self.x.conn.map_window(self.win)?;
        self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
        self.visible = true;
        self.show_time = now_ms();
        self.need_redraw = true;
        Ok(())
    }

    pub fn hide(&mut self) -> Res<()> {
        self.menu_close()?;
        if !self.visible {
            return Ok(());
        }
        self.field = None;
        self.stop_server();
        self.x.conn.unmap_window(self.win)?;
        // ICCCM withdraw: tell the WM with a synthetic UnmapNotify
        let ev = UnmapNotifyEvent { response_type: UNMAP_NOTIFY_EVENT, sequence: 0, event: self.x.root, window: self.win, from_configure: false };
        self.x.conn.send_event(false, self.x.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev)?;
        self.visible = false;
        self.mapped = false;
        self.has_focus = false;
        self.drag = None;
        self.press = Hit::None;
        self.hover = Hit::None;
        self.dnd = Dnd::default();
        self.close_at = 0;
        Ok(())
    }

    pub fn toggle(&mut self) -> Res<()> {
        if self.visible && self.has_focus {
            self.hide()
        } else {
            self.show()
        }
    }

    fn activate(&self) -> Res<()> {
        let a = &self.x.atoms;
        self.x.send_client_message(
            self.x.root,
            self.win,
            a._NET_ACTIVE_WINDOW,
            [2, 0, 0, 0, 0],
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        )?;
        self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
        self.x.conn.set_input_focus(InputFocus::PARENT, self.win, x11rb::CURRENT_TIME)?;
        Ok(())
    }

    fn center_pos(&mut self) {
        let (mx, my, mw, mh) = self.x.monitor_under_pointer();
        self.win_x = mx + (mw - self.w) / 2;
        self.win_y = my + ((mh - self.h) / 2).max(0);
    }

    fn center_window(&mut self) -> Res<()> {
        self.user_pos = false;
        if !self.visible {
            return Ok(());
        }
        self.center_pos();
        self.x.set_size_hints(self.win, self.win_x, self.win_y, self.w, self.h)?;
        self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().x(self.win_x).y(self.win_y))?;
        Ok(())
    }

    // ------------------------------------------------------------ geometry

    fn window_outline(&self, cr: &cairo::Context, inset: f64) {
        use std::f64::consts::PI;
        let (w, h) = (self.w as f64, self.h as f64);
        let r = ((self.cfg.window_radius * self.scale).min(w.min(h - self.notch_h) / 2.0) - inset).max(0.0);
        let (x0, x1, y0, yb) = (inset, w - inset, self.notch_h + inset, h - inset);
        if self.notch_h <= 0.0 {
            rounded(cr, x0, y0, x1 - x0, yb - y0, r);
            return;
        }
        let nr = ((self.cfg.window_radius * self.scale * 0.75).min(self.notch_h / 2.0) - inset).max(0.0);
        let (nx, ny) = (w - self.notch_w + inset, inset);
        cr.new_sub_path();
        cr.arc(x0 + r, y0 + r, r, PI, 1.5 * PI);
        cr.line_to(nx, y0);
        cr.arc(nx + nr, ny + nr, nr, PI, 1.5 * PI);
        cr.arc(x1 - nr, ny + nr, nr, 1.5 * PI, 2.0 * PI);
        cr.arc(x1 - r, yb - r, r, 0.0, 0.5 * PI);
        cr.arc(x0 + r, yb - r, r, 0.5 * PI, PI);
        cr.close_path();
    }

    fn apply_shape(&self) -> Res<()> {
        if !self.x.have_shape {
            return Ok(());
        }
        if self.notch_h <= 0.0 && self.cfg.window_radius <= 0.0 {
            return self.x.shape_from_mask(self.win, &[], 0, 0, 0, true);
        }
        let (w, h) = (self.w, self.h);
        let mut s = cairo::ImageSurface::create(cairo::Format::A8, w, h)?;
        {
            let cr = cairo::Context::new(&s)?;
            cr.set_antialias(cairo::Antialias::None);
            cr.set_source_rgba(0.0, 0.0, 0.0, 1.0);
            self.window_outline(&cr, 0.0);
            cr.fill()?;
        }
        s.flush();
        let stride = s.stride() as usize;
        let data = s.data()?;
        self.x.shape_from_mask(self.win, &data, w as usize, h as usize, stride, false)
    }

    fn qr_px(&self) -> f64 {
        (self.cfg.qr_size * self.scale).round()
    }

    fn info_lines(&self) -> Vec<(String, u32)> {
        let c = &self.cfg;
        let mut v = Vec::new();
        if let Some((m, col, _)) = &self.msg {
            v.push((m.clone(), *col));
        }
        if self.tripped {
            v.push(("Stopped after too many wrong links. Close and reopen qdrop.".into(), c.error));
        } else if let Some(e) = &self.server_err {
            v.push((e.clone(), c.error));
        } else if let (Some(s), Some(i)) = (&self.server, &self.iface) {
            let net = match &self.wifi {
                Some(w) if !w.ssid.is_empty() => format!("Wi-Fi “{}”", w.ssid),
                _ => i.name.clone(),
            };
            v.push((format!("{net} · {}:{}", s.ip(), s.port()), c.dim));
            if self.wifi.as_ref().and_then(|w| w.open) == Some(true) {
                v.push(("Open Wi-Fi: anyone nearby can see what is sent.".into(), c.error));
            }
            if self.ufw && !self.seen_request {
                v.push((format!("ufw is on: allow port {} if the phone can't connect.", s.port()), c.warn));
            }
        }
        v
    }

    fn list_rows(&self) -> usize {
        let max = self.cfg.max_rows;
        let n = match self.mode {
            Mode::Send => {
                let l = self.shares.read().unwrap();
                l.items.len() + matches!(l.zip, ZipState::Preparing { .. } | ZipState::Failed(_)) as usize
            }
            Mode::Receive => self.received.len(),
        };
        if n > max {
            max + 1
        } else {
            n
        }
    }

    fn compute_height(&self) -> i32 {
        let mut y = self.notch_h + self.pad + self.tab_h + self.gap + self.qr_px() + self.gap;
        y += self.small_h; // URL
        let info = self.info_lines().len() as f64;
        y += self.gap * 0.5 + info * (self.small_h + 2.0 * self.scale);
        let tr = self.transfers.len().min(4) as f64;
        let rows = self.list_rows() as f64 + tr + 1.0; // + footer
        y += self.gap + rows * self.row_h + 2.0 * self.scale;
        if self.field.is_some() {
            y += self.row_h * 0.0;
        }
        y += self.pad;
        y.ceil() as i32
    }

    fn apply_size(&mut self) -> Res<()> {
        let nh = self.compute_height();
        if nh == self.h {
            return Ok(());
        }
        self.h = nh;
        if self.visible {
            self.x.set_size_hints(self.win, self.win_x, self.win_y, self.w, self.h)?;
            self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().width(self.w as u32).height(self.h as u32))?;
            self.apply_shape()?;
        }
        self.need_redraw = true;
        Ok(())
    }

    // ------------------------------------------------------------ drawing

    pub fn redraw(&mut self) -> Res<()> {
        self.apply_size()?;
        self.need_redraw = false;
        self.need_border = false;
        let (w, h) = (self.w, self.h);
        if self.back.as_ref().map(|b| (b.width(), b.height())) != Some((w, h)) {
            self.back = Some(cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?);
        }
        let mut back = self.back.take().unwrap();
        let hits = {
            let cr = cairo::Context::new(&back)?;
            let r = self.draw(&cr);
            drop(cr);
            r?
        };
        self.hits = hits;
        back.flush();
        let stride = back.stride() as usize;
        {
            let data = back.data()?;
            self.x.put_image(self.win, self.gc, &data, w as u16, h as u16, stride)?;
        }
        self.back = Some(back);
        Ok(())
    }

    fn window_border_px(&self) -> f64 {
        if self.cfg.window_border > 0.0 { (self.cfg.window_border * self.scale).round().max(1.0) } else { 0.0 }
    }

    /// Accent while something is dragged over the window; otherwise it shows keyboard focus.
    fn window_border_color(&self) -> u32 {
        let c = &self.cfg;
        if self.dnd.hover { c.accent } else if self.has_focus { c.border_focused } else { c.border }
    }

    /// Focus changes repaint only a ring along the window edge: from the window rectangle in to one
    /// pixel past the border (the window padding keeps content off it), then upload the edge strips
    /// holding it. The clip is not antialiased, so each pixel in it is redrawn whole and matches what
    /// a full redraw draws there; the rest of the back buffer is still the last full frame.
    pub fn redraw_border(&mut self) -> Res<()> {
        self.need_border = false;
        if !self.mapped {
            return Ok(());
        }
        let (w, h) = (self.w, self.h);
        let wb = self.window_border_px();
        if wb <= 0.0 {
            return Ok(());
        }
        if self.pad < wb + 1.0 || self.back.as_ref().map(|b| (b.width(), b.height())) != Some((w, h)) {
            self.prepare_frame();
            return self.redraw();
        }
        let mut back = self.back.take().unwrap();
        let r = (|| -> Res<()> {
            let cr = cairo::Context::new(&back)?;
            cr.set_antialias(cairo::Antialias::None);
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
            cr.rectangle(0.0, 0.0, w as f64, h as f64);
            self.window_outline(&cr, wb + 1.0);
            cr.clip();
            cr.set_antialias(cairo::Antialias::Default);
            cr.set_fill_rule(cairo::FillRule::Winding);
            cr.set_operator(cairo::Operator::Clear);
            cr.paint()?;
            cr.set_operator(cairo::Operator::Over);
            set_color(&cr, self.cfg.bg, 1.0);
            if self.x.argb {
                self.window_outline(&cr, 0.0);
                cr.fill()?;
            } else {
                cr.paint()?;
            }
            self.window_outline(&cr, wb / 2.0);
            set_color(&cr, self.window_border_color(), 1.0);
            cr.set_line_width(wb);
            cr.stroke()?;
            Ok(())
        })();
        if r.is_err() {
            self.back = Some(back);
            return r;
        }
        back.flush();
        let stride = back.stride() as usize;
        let up = {
            let data = back.data()?;
            // Strips wide enough for the rounded corners, where the ring reaches in by the radius.
            let (wu, hu) = (w as usize, h as usize);
            let rad = (self.cfg.window_radius * self.scale).max(0.0);
            let t = (rad.max(wb + 1.0).ceil() as usize + 1).min(wu / 2).min(hu / 2);
            let top = (self.notch_h.max(0.0).ceil() as usize + t).min(hu);
            let bottom = hu.saturating_sub(t).max(top);
            (|| -> Res<()> {
                self.x.put_image_part(self.win, self.gc, &data, stride, (0, 0, wu, top))?;
                self.x.put_image_part(self.win, self.gc, &data, stride, (0, bottom, wu, hu - bottom))?;
                self.x.put_image_part(self.win, self.gc, &data, stride, (0, top, t, bottom - top))?;
                self.x.put_image_part(self.win, self.gc, &data, stride, (wu - t, top, t, bottom - top))?;
                Ok(())
            })()
        };
        self.back = Some(back);
        up
    }

    fn text(&self, cr: &cairo::Context, l: &pango::Layout, x: f64, y: f64, col: u32) {
        set_color(cr, col, 1.0);
        cr.move_to(x, y);
        pangocairo::functions::show_layout(cr, l);
    }

    fn draw(&self, cr: &cairo::Context) -> Res<Vec<(Rect, Hit)>> {
        let c = &self.cfg;
        let sc = self.scale;
        let (w, h) = (self.w as f64, self.h as f64);
        let mut hits: Vec<(Rect, Hit)> = Vec::new();
        cr.set_operator(cairo::Operator::Clear);
        cr.paint()?;
        cr.set_operator(cairo::Operator::Over);
        set_color(cr, c.bg, 1.0);
        if self.x.argb {
            self.window_outline(cr, 0.0);
            cr.fill()?;
        } else {
            cr.paint()?;
        }
        let wb = if c.window_border > 0.0 { (c.window_border * sc).round().max(1.0) } else { 0.0 };
        let bw = if c.border_width > 0.0 { (c.border_width * sc).round().max(1.0) } else { 0.0 };
        let br = c.radius * sc;
        let pad = self.pad;
        let inner_w = w - 2.0 * pad;

        // tabs
        let ty = self.notch_h + pad;
        let mut tx = pad;
        for (label, hit, mode) in [("To phone", Hit::TabSend, Mode::Send), ("From phone", Hit::TabRecv, Mode::Receive)] {
            let count = match mode {
                Mode::Send => self.shares.read().unwrap().items.len(),
                Mode::Receive => self.received.len(),
            };
            let label = if count > 0 { format!("{label} · {count}") } else { label.to_string() };
            let l = self.layout(&self.small, &label);
            let lw = l.pixel_size().0 as f64;
            let tw = (lw + 2.0 * 10.0 * sc).round();
            let r = Rect { x: tx, y: ty, w: tw, h: self.tab_h };
            let cur = self.mode == mode;
            if cur || self.hover == hit {
                rounded(cr, r.x, r.y, r.w, r.h, br);
                set_color(cr, if cur { c.field } else { c.border }, if cur { 1.0 } else { 0.5 });
                cr.fill()?;
                if cur && bw > 0.0 {
                    rounded(cr, r.x + bw / 2.0, r.y + bw / 2.0, r.w - bw, r.h - bw, br);
                    set_color(cr, c.border, 1.0);
                    cr.set_line_width(bw);
                    cr.stroke()?;
                }
            }
            self.text(cr, &l, tx + 10.0 * sc, ty + ((self.tab_h - self.small_h) / 2.0).round(), if cur { c.fg } else { c.dim });
            hits.push((r, hit));
            tx += tw + 4.0 * sc;
        }

        // QR code or drop zone
        let q = self.qr_px();
        let qx = ((w - q) / 2.0).round();
        let qy = (ty + self.tab_h + self.gap).round();
        let qrect = Rect { x: qx, y: qy, w: q, h: q };
        let empty_send = self.mode == Mode::Send && self.shares.read().unwrap().items.is_empty();
        if self.dnd.hover || empty_send {
            rounded(cr, qx + 0.5, qy + 0.5, q - 1.0, q - 1.0, (br.max(6.0 * sc)).min(q / 4.0));
            set_color(cr, if self.dnd.hover { c.sel } else { c.field }, 1.0);
            cr.fill_preserve()?;
            set_color(cr, if self.dnd.hover { c.accent } else { c.border }, 1.0);
            cr.set_line_width((1.5 * sc).max(1.0));
            cr.set_dash(&[6.0 * sc, 4.0 * sc], 0.0);
            cr.stroke()?;
            cr.set_dash(&[], 0.0);
            let msg = if self.dnd.hover { "Drop to share" } else { "Drop files here\nor paste with Ctrl+V" };
            let l = self.layout(&self.font, msg);
            l.set_alignment(pango::Alignment::Center);
            l.set_width((q * pango::SCALE as f64) as i32);
            let lh = l.pixel_size().1 as f64;
            self.text(cr, &l, qx, (qy + (q - lh) / 2.0).round(), if self.dnd.hover { c.fg } else { c.dim });
        } else if let Some(url) = self.current_url() {
            self.draw_qr(cr, &url, qx, qy, q)?;
            hits.push((qrect, Hit::Qr));
        } else {
            rounded(cr, qx, qy, q, q, br);
            set_color(cr, c.field, 1.0);
            cr.fill()?;
            let l = self.layout(&self.font, "Not available");
            l.set_alignment(pango::Alignment::Center);
            l.set_width((q * pango::SCALE as f64) as i32);
            self.text(cr, &l, qx, qy + q / 2.0 - self.line_h / 2.0, c.dim);
        }

        // URL
        let mut y = qy + q + self.gap;
        if let Some(u) = self.display_url() {
            // shown without "http://" so it fits; Copy link (or a click here) copies all of it
            let u = u.strip_prefix("http://").unwrap_or(&u).to_string();
            let l = self.ellipsized(&self.small, &u, inner_w, pango::EllipsizeMode::Middle);
            l.set_alignment(pango::Alignment::Center);
            let lw = l.pixel_size().0 as f64;
            let ux = ((w - lw) / 2.0).round();
            self.text(cr, &l, pad, y, if self.hover == Hit::Url { c.fg } else { c.dim });
            hits.push((Rect { x: ux, y, w: lw, h: self.small_h }, Hit::Url));
        }
        y += self.small_h + self.gap * 0.5;
        for (line, col) in self.info_lines() {
            let l = self.ellipsized(&self.small, &line, inner_w, pango::EllipsizeMode::End);
            l.set_alignment(pango::Alignment::Center);
            self.text(cr, &l, pad, y, col);
            y += self.small_h + 2.0 * sc;
        }

        // list box: transfers, items, footer
        y += self.gap;
        let tr: Vec<&TransferView> = self.transfers.values().rev().take(4).collect();
        let rows = self.list_rows() + tr.len() + 1;
        let box_h = rows as f64 * self.row_h + 2.0 * sc;
        let lb = Rect { x: pad, y, w: inner_w, h: box_h };
        rounded(cr, lb.x, lb.y, lb.w, lb.h, br);
        set_color(cr, c.field, 1.0);
        cr.fill()?;
        if bw > 0.0 {
            rounded(cr, lb.x + bw / 2.0, lb.y + bw / 2.0, lb.w - bw, lb.h - bw, br);
            set_color(cr, if self.field.is_some() { c.accent } else { c.border }, 1.0);
            cr.set_line_width(bw);
            cr.stroke()?;
        }
        let rx = lb.x + self.hpad * 0.75;
        let rw = lb.w - 1.5 * self.hpad;
        let mut ry = lb.y + sc;
        let row_text_y = |ry: f64| (ry + (self.row_h - self.small_h) / 2.0).round();
        let now = now_ms();

        for t in &tr {
            let p = &t.p;
            let arrow = if p.up { "↓" } else { "↑" };
            let state = match p.state {
                PState::Done => "done ✓".to_string(),
                PState::Failed => "failed".to_string(),
                PState::Paused => {
                    let pct = if p.total > 0 { p.done * 100 / p.total } else { 0 };
                    format!("paused · {pct}%")
                }
                PState::Running => {
                    let el = (now.saturating_sub(t.start)).max(1) as f64 / 1000.0;
                    let pct = if p.total > 0 { p.done * 100 / p.total } else { 0 };
                    format!("{pct}% · {}/s", human_size((p.done.saturating_sub(t.base) as f64 / el) as u64))
                }
            };
            let sl = self.layout(&self.small, &state);
            let sw = sl.pixel_size().0 as f64;
            let nl = self.ellipsized(&self.small, &format!("{arrow} {}", p.name), rw - sw - 10.0 * sc, pango::EllipsizeMode::Middle);
            self.text(cr, &nl, rx, row_text_y(ry), c.fg);
            let col = match p.state {
                PState::Done => c.ok,
                PState::Failed => c.error,
                PState::Paused => c.warn,
                PState::Running => c.dim,
            };
            self.text(cr, &sl, rx + rw - sw, row_text_y(ry), col);
            // progress bar along the bottom of the row
            let bh = (2.0 * sc).max(2.0);
            let frac = if p.total > 0 { (p.done as f64 / p.total as f64).clamp(0.0, 1.0) } else { 0.0 };
            set_color(cr, c.border, 1.0);
            cr.rectangle(rx, ry + self.row_h - bh - 1.0, rw, bh);
            cr.fill()?;
            set_color(cr, if p.state == PState::Failed { c.error } else { c.accent }, 1.0);
            cr.rectangle(rx, ry + self.row_h - bh - 1.0, rw * if p.state == PState::Done { 1.0 } else { frac }, bh);
            cr.fill()?;
            ry += self.row_h;
        }

        let max = self.cfg.max_rows;
        let xsz = (self.small_h * 0.75).round();
        match self.mode {
            Mode::Send => {
                let l = self.shares.read().unwrap();
                let n = l.items.len();
                let show = if n > max { max } else { n };
                // newest first
                for it in l.items.iter().rev().take(show) {
                    let r = Rect { x: lb.x, y: ry, w: lb.w, h: self.row_h };
                    let hit = Hit::Remove(it.id);
                    let size = match &it.kind {
                        Kind::Text { text } => format!("text · {}", human_size(text.len() as u64)),
                        Kind::Folder { files, total, .. } => format!("{} files · {}", files.len(), human_size(*total)),
                        Kind::File { size, .. } => human_size(*size),
                    };
                    let done = self.downloaded.contains(&it.id);
                    let size = if done { format!("✓ {size}") } else { size };
                    let sl = self.layout(&self.small, &size);
                    let sw = sl.pixel_size().0 as f64;
                    let name = match &it.kind {
                        Kind::Text { text } => format!("“{}”", text.lines().next().unwrap_or("").trim()),
                        Kind::Folder { .. } => format!("{}/", it.name),
                        _ => it.name.clone(),
                    };
                    let avail = rw - sw - xsz - 18.0 * sc;
                    let nl = self.ellipsized(&self.small, &name, avail, pango::EllipsizeMode::Middle);
                    self.text(cr, &nl, rx, row_text_y(ry), c.fg);
                    self.text(cr, &sl, rx + rw - xsz - 8.0 * sc - sw, row_text_y(ry), if done { c.ok } else { c.dim });
                    // remove ×
                    let xr = Rect { x: rx + rw - xsz, y: ry + (self.row_h - xsz) / 2.0, w: xsz, h: xsz };
                    let hov = self.hover == hit;
                    let k = xsz * 0.3;
                    let (cx, cy) = (xr.x + xsz / 2.0, xr.y + xsz / 2.0);
                    set_color(cr, if hov { c.error } else { c.dim }, 1.0);
                    cr.set_line_width((1.2 * sc).max(1.0));
                    cr.set_line_cap(cairo::LineCap::Round);
                    cr.move_to(cx - k, cy - k);
                    cr.line_to(cx + k, cy + k);
                    cr.move_to(cx + k, cy - k);
                    cr.line_to(cx - k, cy + k);
                    cr.stroke()?;
                    hits.push((Rect { x: xr.x - 6.0 * sc, y: r.y, w: xsz + 12.0 * sc, h: r.h }, hit));
                    ry += self.row_h;
                }
                if n > max {
                    let ml = self.layout(&self.small, &format!("+ {} more", n - max));
                    self.text(cr, &ml, rx, row_text_y(ry), c.dim);
                    ry += self.row_h;
                }
                match &l.zip {
                    ZipState::Preparing { done, total } => {
                        let pct = if *total > 0 { done.load(Ordering::Relaxed) * 100 / total } else { 0 };
                        let zl = self.layout(&self.small, &format!("Preparing “download all” zip… {pct}%"));
                        self.text(cr, &zl, rx, row_text_y(ry), c.dim);
                        ry += self.row_h;
                    }
                    ZipState::Failed(e) => {
                        let zl = self.ellipsized(&self.small, &format!("No zip: {e}"), rw, pango::EllipsizeMode::End);
                        self.text(cr, &zl, rx, row_text_y(ry), c.error);
                        ry += self.row_h;
                    }
                    _ => {}
                }
                // footer
                let total: u64 = l.items.iter().map(|i| i.size()).sum();
                let foot = if n == 0 {
                    "Nothing shared yet".to_string()
                } else {
                    format!("{n} item{} · {} · drop or paste to add", if n == 1 { "" } else { "s" }, human_size(total))
                };
                drop(l);
                let cl = self.layout(&self.small, "Clear");
                let cw = cl.pixel_size().0 as f64;
                let fl = self.ellipsized(&self.small, &foot, rw - cw - 12.0 * sc, pango::EllipsizeMode::End);
                self.text(cr, &fl, rx, row_text_y(ry), c.dim);
                if n > 0 {
                    self.text(cr, &cl, rx + rw - cw, row_text_y(ry), if self.hover == Hit::Clear { c.error } else { c.dim });
                    hits.push((Rect { x: rx + rw - cw - 4.0, y: ry, w: cw + 8.0, h: self.row_h }, Hit::Clear));
                }
            }
            Mode::Receive => {
                let n = self.received.len();
                let show = n.min(max);
                for (i, r) in self.received.iter().enumerate().take(show) {
                    let hit = Hit::Received(i);
                    let hov = self.hover == hit;
                    if hov {
                        rounded(cr, lb.x + 2.0 * sc, ry, lb.w - 4.0 * sc, self.row_h, br.min(self.row_h / 2.0) * 0.7);
                        set_color(cr, c.sel, 1.0);
                        cr.fill()?;
                    }
                    let right = if r.text.is_some() { "copy".to_string() } else { human_size(r.size) };
                    let sl = self.layout(&self.small, &right);
                    let sw = sl.pixel_size().0 as f64;
                    let name = match &r.text {
                        Some(t) => format!("“{}”", t.lines().next().unwrap_or("").trim()),
                        None => r.name.clone(),
                    };
                    let nl = self.ellipsized(&self.small, &name, rw - sw - 12.0 * sc, pango::EllipsizeMode::Middle);
                    self.text(cr, &nl, rx, row_text_y(ry), c.fg);
                    self.text(cr, &sl, rx + rw - sw, row_text_y(ry), c.dim);
                    hits.push((Rect { x: lb.x, y: ry, w: lb.w, h: self.row_h }, hit));
                    ry += self.row_h;
                }
                if n > max {
                    let ml = self.layout(&self.small, &format!("+ {} more in the folder", n - max));
                    self.text(cr, &ml, rx, row_text_y(ry), c.dim);
                    ry += self.row_h;
                }
                // footer: save folder, or the folder field
                if let Some(f) = &self.field {
                    let l = self.ellipsized(&self.small, &f.text, rw, pango::EllipsizeMode::Start);
                    let ty = row_text_y(ry);
                    self.text(cr, &l, rx, ty, c.fg);
                    // cursor (the field scrolls to show the end, so measure from the right when cut)
                    let full = self.layout(&self.small, &f.text);
                    let fw = full.pixel_size().0 as f64;
                    let pre = self.layout(&self.small, &f.text[..f.cur]);
                    let pw = pre.pixel_size().0 as f64;
                    let cx = if fw > rw { rx + rw - (fw - pw) } else { rx + pw };
                    if cx >= rx {
                        set_color(cr, c.accent, 1.0);
                        cr.rectangle(cx.round(), ty, (1.5 * sc).max(1.0), self.small_h);
                        cr.fill()?;
                    }
                    hits.push((Rect { x: lb.x, y: ry, w: lb.w, h: self.row_h }, Hit::Field));
                } else {
                    let dir = config::tilde(&self.save_dir.read().unwrap());
                    let cl = self.layout(&self.small, "Change");
                    let cw = cl.pixel_size().0 as f64;
                    let fl = self.ellipsized(&self.small, &format!("Saving to {dir}"), rw - cw - 12.0 * sc, pango::EllipsizeMode::Middle);
                    let fw = fl.pixel_size().0 as f64;
                    self.text(cr, &fl, rx, row_text_y(ry), if self.hover == Hit::Folder { c.fg } else { c.dim });
                    hits.push((Rect { x: rx, y: ry, w: fw, h: self.row_h }, Hit::Folder));
                    if self.uploading() {
                        // frozen until the upload is done
                        self.text(cr, &cl, rx + rw - cw, row_text_y(ry), c.border);
                    } else {
                        self.text(cr, &cl, rx + rw - cw, row_text_y(ry), if self.hover == Hit::ChangeDir { c.fg } else { c.dim });
                        hits.push((Rect { x: rx + rw - cw - 4.0, y: ry, w: cw + 8.0, h: self.row_h }, Hit::ChangeDir));
                    }
                }
            }
        }

        // window border
        if wb > 0.0 {
            self.window_outline(cr, wb / 2.0);
            set_color(cr, self.window_border_color(), 1.0);
            cr.set_line_width(wb);
            cr.stroke()?;
        }

        // notch buttons
        let d = (OB_D * sc).round();
        if c.close_button {
            let r = Rect { x: w - d, y: 0.0, w: d, h: d };
            let hov = self.hover == Hit::Close || self.press == Hit::Close;
            let (cx, cy, k) = (r.x + d / 2.0, d / 2.0, d * 0.17);
            set_color(cr, if hov { c.error } else { c.dim }, if self.press == Hit::Close { 0.7 } else { 1.0 });
            cr.set_line_width((1.2 * sc).max(1.0));
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(cx - k, cy - k);
            cr.line_to(cx + k, cy + k);
            cr.move_to(cx + k, cy - k);
            cr.line_to(cx - k, cy + k);
            cr.stroke()?;
            hits.push((r, Hit::Close));
        }
        if c.pin_button {
            let slot = if c.close_button { 1.0 } else { 0.0 };
            let r = Rect { x: w - d - slot * d, y: 0.0, w: d, h: d };
            let hov = self.hover == Hit::Pin || self.press == Hit::Pin;
            let (cx, cy, u) = (r.x + d / 2.0, d / 2.0, d * 0.085);
            if self.pinned {
                let s = (d * 0.72).round();
                rounded(cr, (cx - s / 2.0).round(), (cy - s / 2.0).round(), s, s, (3.0 * sc).round());
                set_color(cr, c.field, 1.0);
                cr.fill()?;
            }
            cr.save()?;
            cr.translate(cx, cy + 0.1 * u);
            if !self.pinned {
                cr.rotate(std::f64::consts::PI / 4.0);
            }
            const P: [(f64, f64); 10] = [
                (-1.2, -2.6),
                (1.2, -2.6),
                (1.2, -2.0),
                (0.75, -2.0),
                (0.75, -0.7),
                (1.7, 0.3),
                (-1.7, 0.3),
                (-0.75, -0.7),
                (-0.75, -2.0),
                (-1.2, -2.0),
            ];
            for (px, py) in P {
                cr.line_to(px * u, py * u);
            }
            cr.close_path();
            cr.move_to(0.0, 0.3 * u);
            cr.line_to(0.0, 2.7 * u);
            cr.restore()?;
            let col = if self.pinned { c.accent } else if hov { c.fg } else { c.dim };
            set_color(cr, col, if self.press == Hit::Pin { 0.7 } else { 1.0 });
            cr.set_line_width((1.1 * sc).max(1.0));
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_cap(cairo::LineCap::Round);
            if self.pinned {
                cr.fill_preserve()?;
            }
            cr.stroke()?;
            hits.push((r, Hit::Pin));
        }
        let _ = h;
        Ok(hits)
    }

    fn draw_qr(&self, cr: &cairo::Context, url: &str, x: f64, y: f64, size: f64) -> Res<()> {
        let code = match &self.qr_cache {
            Some((u, c)) if u == url => c.clone(),
            _ => qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M)?,
        };
        let n = code.width();
        let m = n + 8; // 4 modules of quiet zone on each side
        let px = (size / m as f64).floor().max(1.0);
        let full = px * m as f64;
        let ox = (x + (size - full) / 2.0).round();
        let oy = (y + (size - full) / 2.0).round();
        // a QR code needs dark modules on a light background, whatever the theme
        rounded(cr, ox, oy, full, full, (px * 2.0).min(8.0 * self.scale));
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill()?;
        cr.set_source_rgb(0.0, 0.0, 0.0);
        let colors = code.to_colors();
        for yy in 0..n {
            for xx in 0..n {
                if colors[yy * n + xx] == qrcode::Color::Dark {
                    cr.rectangle(ox + (xx + 4) as f64 * px, oy + (yy + 4) as f64 * px, px, px);
                }
            }
        }
        cr.fill()?;
        Ok(())
    }

    /// Keep the QR matrix between frames (progress redraws happen often).
    fn update_qr_cache(&mut self) {
        let Some(url) = self.current_url() else { return };
        if self.qr_cache.as_ref().is_some_and(|(u, _)| *u == url) {
            return;
        }
        if let Ok(c) = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M) {
            self.qr_cache = Some((url, c));
        }
    }

    pub fn prepare_frame(&mut self) {
        self.update_qr_cache();
    }

    // ------------------------------------------------------------ messages

    fn say(&mut self, m: impl Into<String>, error: bool) {
        let col = if error { self.cfg.error } else { self.cfg.ok };
        self.msg = Some((m.into(), col, now_ms() + if error { 5000 } else { 2500 }));
        self.need_redraw = true;
    }

    // ------------------------------------------------------------ actions

    pub fn run_action(&mut self, a: Action) -> Res<()> {
        match a {
            Action::Hide => self.hide()?,
            Action::Switch => {
                self.mode = if self.mode == Mode::Send { Mode::Receive } else { Mode::Send };
                self.field = None;
            }
            Action::Paste => self.request_paste(Purpose::Paste)?,
            Action::CopyLink => self.copy_link()?,
            Action::RemoveLast => {
                let last = self.shares.read().unwrap().items.last().map(|i| i.id);
                if let Some(id) = last {
                    self.remove_item(id);
                }
            }
            Action::Clear => {
                share::clear(&self.shares);
                self.after_share_change();
                self.downloaded.clear();
            }
            Action::OpenFolder => {
                let d = self.save_dir.read().unwrap().clone();
                let _ = std::fs::create_dir_all(&d);
                spawn_detached("xdg-open", &[&d.to_string_lossy()]);
            }
            Action::ChangeFolder => {
                self.mode = Mode::Receive;
                if self.uploading() {
                    self.say("Wait for the upload to finish", true);
                    return Ok(());
                }
                let t = config::tilde(&self.save_dir.read().unwrap());
                let t = if t.ends_with('/') { t } else { t + "/" };
                self.field = Some(Field { cur: t.len(), text: t });
            }
            Action::NextNetwork => {
                self.ifaces = net::interfaces();
                if self.ifaces.len() > 1 {
                    let cur = self.iface.as_ref().and_then(|c| self.ifaces.iter().position(|i| i == c));
                    let next = cur.map(|i| (i + 1) % self.ifaces.len()).unwrap_or(0);
                    self.iface = Some(self.ifaces[next].clone());
                    if self.visible {
                        let keep = std::mem::take(&mut self.ifaces);
                        let ifc = self.iface.clone();
                        self.stop_server();
                        self.ifaces = keep;
                        self.iface = ifc;
                        self.start_server();
                    }
                    let n = self.iface.as_ref().map(|i| format!("{} ({})", i.name, i.ip)).unwrap_or_default();
                    self.say(format!("Now on {n}"), false);
                } else {
                    self.say("No other network to switch to", false);
                }
            }
            Action::Reload => self.reload_config()?,
            Action::Center => self.center_window()?,
            Action::Pin => self.pinned = !self.pinned,
            Action::Quit => self.quit = true,
        }
        self.need_redraw = true;
        Ok(())
    }

    fn remove_item(&mut self, id: u32) {
        share::remove(&self.shares, id);
        self.downloaded.remove(&id);
        self.after_share_change();
    }

    fn after_share_change(&mut self) {
        let n = self.notify.clone();
        share::refresh_zip(&self.shares, move || n.send(Event::Wake));
        self.need_redraw = true;
    }

    pub fn reload_config(&mut self) -> Res<()> {
        self.menu_close()?;
        let cx = self.win_x + self.w / 2;
        let old_dir = self.cfg.save_dir.clone();
        let old_net = (self.cfg.port, self.cfg.interface.clone());
        self.cfg = config::load();
        self.binds = build_bindings(&self.cfg);
        if self.cfg.save_dir != old_dir {
            *self.save_dir.write().unwrap() = self.cfg.save_dir.clone();
        }
        self.setup_fonts();
        self.x.set_background(self.win, self.cfg.bg)?;
        self.theme = crate::theme::Watch::new(self.cfg.omarchy_theme);
        if self.visible {
            if (self.cfg.port, self.cfg.interface.clone()) != old_net {
                self.ifaces.clear();
                self.iface = None;
                self.start_server();
            }
            self.h = self.compute_height();
            self.win_x = cx - self.w / 2;
            self.x.set_size_hints(self.win, self.win_x, self.win_y, self.w, self.h)?;
            self.x.conn.configure_window(
                self.win,
                &ConfigureWindowAux::new().x(self.win_x).y(self.win_y).width(self.w as u32).height(self.h as u32),
            )?;
            self.apply_shape()?;
        }
        self.need_redraw = true;
        Ok(())
    }

    pub fn reload_theme(&mut self) -> Res<()> {
        let c = config::load();
        let d = &mut self.cfg;
        (d.bg, d.field, d.border, d.fg, d.dim, d.accent, d.sel, d.error, d.warn, d.ok) =
            (c.bg, c.field, c.border, c.fg, c.dim, c.accent, c.sel, c.error, c.warn, c.ok);
        d.border_focused = c.border_focused;
        self.x.set_background(self.win, self.cfg.bg)?;
        self.need_redraw = true;
        if self.menu.as_ref().is_some_and(|m| m.open) {
            self.menu_redraw()?;
        }
        Ok(())
    }

    /// Paths from the CLI, a drop or a paste. Opening a big folder takes a moment, so it runs
    /// on a thread and reports back.
    pub fn add_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let shares = self.shares.clone();
        let n = self.notify.clone();
        std::thread::spawn(move || {
            let mut new = Vec::new();
            let mut err = None;
            for p in paths {
                match share::open_path(&p) {
                    Ok((name, kind)) => new.push((name, kind, None)),
                    Err(e) => {
                        if err.is_none() {
                            err = Some(e)
                        }
                    }
                }
            }
            let added = share::add(&shares, new);
            n.send(Event::SharesAdded { added, error: err });
        });
    }

    pub fn add_text(&mut self, text: String) {
        let text: String = text.chars().filter(|&c| c != '\0').collect();
        if text.trim().is_empty() {
            return;
        }
        let max = self.cfg.max_text;
        let text = crate::util::cut_utf8(&text, max).to_string();
        let added = share::add(&self.shares, vec![("Text".into(), Kind::Text { text }, None)]);
        self.on_added(added, None);
    }

    fn add_image(&mut self, png: Vec<u8>) {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let dir = config::runtime_dir();
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
        self.clip_count += 1;
        let name = format!("clipboard-{}.png", self.clip_count);
        let path = dir.join(format!("{}-{name}", crate::util::hex(&crate::util::random_bytes::<4>())));
        let res = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &png));
        if let Err(e) = res {
            self.say(format!("Can't save the image: {e}"), true);
            return;
        }
        match share::open_path(&path) {
            Ok((_, kind)) => {
                let added = share::add(&self.shares, vec![(name, kind, Some(path))]);
                self.on_added(added, None);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                self.say(e, true);
            }
        }
    }

    pub fn on_added(&mut self, added: usize, error: Option<String>) {
        if added > 0 {
            self.mode = Mode::Send;
            self.field = None;
            self.after_share_change();
        }
        if let Some(e) = error {
            self.say(e, true);
        } else if added == 0 && self.shares.read().unwrap().items.len() >= share::MAX_ITEMS {
            self.say(format!("Up to {} items can be shared", share::MAX_ITEMS), true);
        }
        self.need_redraw = true;
    }

    // ------------------------------------------------------------ server events

    pub fn on_event(&mut self, ev: Event) -> Res<()> {
        match ev {
            Event::Wake => {}
            Event::Activity => {
                if !self.seen_request {
                    self.seen_request = true;
                    self.need_redraw = true;
                }
            }
            Event::Progress(p) => {
                let now = now_ms();
                let fin = p.state != PState::Running;
                let e = self.transfers.entry(p.id).or_insert(TransferView { p: p.clone(), start: now, base: p.done, gone_at: 0 });
                if p.state == PState::Running && e.p.state != PState::Running {
                    // a paused upload continues: time its speed from here
                    e.start = now;
                    e.base = p.done;
                }
                e.p = p;
                e.gone_at = if !fin {
                    0
                } else {
                    now + match e.p.state {
                        PState::Failed => 5000,
                        PState::Paused => 10 * 60 * 1000, // until the phone continues it
                        _ => 2500,
                    }
                };
                self.need_redraw = true;
            }
            Event::Received { name, path, size } => {
                self.received.insert(0, Received { name: name.clone(), path: Some(path), size, text: None });
                self.received.truncate(500);
                self.pending_notify.push((name, size));
                self.notify_at = now_ms() + 1200;
                if self.mode == Mode::Send && self.shares.read().unwrap().items.is_empty() {
                    self.mode = Mode::Receive;
                }
                self.transfer_finished();
                self.need_redraw = true;
            }
            Event::Text(t) => {
                if self.cfg.copy_received_text {
                    self.own_clipboard(t.clone())?;
                }
                let first: String = t.lines().next().unwrap_or("").chars().take(80).collect();
                self.received.insert(0, Received { name: String::new(), path: None, size: t.len() as u64, text: Some(t) });
                self.mode = Mode::Receive;
                if self.cfg.notify {
                    notify_send(
                        if self.cfg.copy_received_text { "Text received · copied" } else { "Text received" },
                        &first,
                        None,
                    );
                }
                self.say(if self.cfg.copy_received_text { "Text received and copied" } else { "Text received" }, false);
                self.transfer_finished();
            }
            Event::Downloaded { id } => {
                self.downloaded.insert(id);
                if let Some(it) = self.shares.read().unwrap().find(id) {
                    it.downloads.fetch_add(1, Ordering::Relaxed);
                }
                self.transfer_finished();
                self.need_redraw = true;
            }
            Event::Tripwire => {
                self.stop_server();
                self.tripped = true;
                self.need_redraw = true;
            }
            Event::Wifi(name, w) => {
                if self.iface.as_ref().is_some_and(|i| i.name == name) {
                    self.wifi = w;
                    self.need_redraw = true;
                }
            }
            Event::SharesAdded { added, error } => self.on_added(added, error),
        }
        Ok(())
    }

    fn transfer_finished(&mut self) {
        if self.cfg.close_after_transfer {
            self.close_at = now_ms() + 1500;
        }
    }

    /// Timers: messages, finished transfers, batched notifications, idle stop. Returns the
    /// next deadline (ms) or 0.
    pub fn tick(&mut self) -> Res<u64> {
        let now = now_ms();
        let mut next = 0u64;
        let mut want = |t: u64| {
            if t > 0 && (next == 0 || t < next) {
                next = t
            }
        };
        if let Some((_, _, until)) = &self.msg {
            if now >= *until {
                self.msg = None;
                self.need_redraw = true;
            } else {
                want(*until);
            }
        }
        let before = self.transfers.len();
        self.transfers.retain(|_, t| t.gone_at == 0 || t.gone_at > now);
        if self.transfers.len() != before {
            self.need_redraw = true;
        }
        for t in self.transfers.values() {
            if t.gone_at > 0 {
                want(t.gone_at);
            }
        }
        let busy = self.server.as_ref().is_some_and(|s| s.busy());
        if !self.pending_notify.is_empty() {
            if now >= self.notify_at && !self.transfers.values().any(|t| t.p.up && t.p.state == PState::Running) {
                let items = std::mem::take(&mut self.pending_notify);
                if self.cfg.notify {
                    let dir = self.save_dir.read().unwrap().clone();
                    let (sum, body) = if items.len() == 1 {
                        ("File received".to_string(), format!("{} ({})", items[0].0, human_size(items[0].1)))
                    } else {
                        let total: u64 = items.iter().map(|i| i.1).sum();
                        (format!("{} files received", items.len()), format!("{} in {}", human_size(total), config::tilde(&dir)))
                    };
                    notify_send(&sum, &body, Some(dir));
                }
            } else {
                want(self.notify_at.max(now + 300));
            }
        }
        if self.close_at > 0 {
            if busy {
                self.close_at = now + 1500;
            }
            if now >= self.close_at {
                self.close_at = 0;
                if self.visible {
                    self.hide()?;
                }
            } else {
                want(self.close_at);
            }
        }
        // stop after a while without transfers
        if self.visible && self.cfg.idle_timeout > 0 {
            if let Some(s) = &self.server {
                if busy {
                    s.touch();
                }
                let limit = self.cfg.idle_timeout * 1000;
                let idle = s.idle_ms().min(now.saturating_sub(self.show_time));
                if !busy && idle >= limit && self.field.is_none() {
                    crate::dbg_log!("idle for {}s: hiding", self.cfg.idle_timeout);
                    self.hide()?;
                } else {
                    want(now + (limit.saturating_sub(idle)).max(1000));
                }
            }
        }
        if self.fetch.as_ref().is_some_and(|f| now >= f.deadline) {
            self.fetch_failed()?;
        }
        if let Some(f) = &self.fetch {
            want(f.deadline);
        }
        if self.transfers.values().any(|t| t.p.state == PState::Running) {
            want(now + 250); // speed readout
            self.need_redraw = true;
        }
        if matches!(self.shares.read().unwrap().zip, ZipState::Preparing { .. }) {
            want(now + 200);
            self.need_redraw = true;
        }
        Ok(next)
    }

    // ------------------------------------------------------------ clipboard

    fn own_clipboard(&mut self, text: String) -> Res<()> {
        self.clip_text = text;
        let a = &self.x.atoms;
        self.x.conn.set_selection_owner(self.win, a.CLIPBOARD, self.last_time)?;
        Ok(())
    }

    fn copy_link(&mut self) -> Res<()> {
        if let Some(u) = self.display_url() {
            self.own_clipboard(u)?;
            self.say("Link copied", false);
        }
        Ok(())
    }

    fn request_paste(&mut self, purpose: Purpose) -> Res<()> {
        let a = &self.x.atoms;
        self.x.conn.convert_selection(self.win, a.CLIPBOARD, a.TARGETS, a.QDROP_SEL, self.last_time)?;
        self.fetch = Some(Fetch { purpose, sel: a.CLIPBOARD, target: 0, incr: None, limit: 64 << 10, deadline: now_ms() + 3000 });
        Ok(())
    }

    fn fetch_failed(&mut self) -> Res<()> {
        if let Some(f) = self.fetch.take() {
            if f.purpose == Purpose::Drop {
                self.dnd_finish(false)?;
            } else if f.target != 0 {
                self.say("Nothing to paste", true);
            }
        }
        Ok(())
    }

    fn handle_selection_request(&mut self, e: &SelectionRequestEvent) -> Res<()> {
        let a = &self.x.atoms;
        let prop = if e.property == x11rb::NONE { e.target } else { e.property };
        let mut ok = false;
        if e.selection == a.CLIPBOARD && e.owner == self.win && !self.clip_text.is_empty() {
            if e.target == a.TARGETS {
                self.x.conn.change_property32(
                    PropMode::REPLACE,
                    e.requestor,
                    prop,
                    AtomEnum::ATOM,
                    &[a.TARGETS, a.UTF8_STRING, a.STRING, a.TEXT, a.TEXT_PLAIN_UTF8],
                )?;
                ok = true;
            } else if [a.UTF8_STRING, a.STRING, a.TEXT, a.TEXT_PLAIN_UTF8].contains(&e.target)
                && self.clip_text.len() < self.x.max_req.saturating_sub(256)
            {
                let ty = if e.target == a.TEXT { a.UTF8_STRING } else { e.target };
                self.x.conn.change_property8(PropMode::REPLACE, e.requestor, prop, ty, self.clip_text.as_bytes())?;
                ok = true;
            }
        }
        let ev = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if ok { prop } else { x11rb::NONE },
        };
        self.x.conn.send_event(false, e.requestor, EventMask::NO_EVENT, ev)?;
        Ok(())
    }

    fn prop_for(&self, f: &Fetch) -> Atom {
        if f.purpose == Purpose::Drop {
            self.x.atoms.QDROP_DND
        } else {
            self.x.atoms.QDROP_SEL
        }
    }

    fn on_selection_notify(&mut self, e: &SelectionNotifyEvent) -> Res<()> {
        let Some(f) = self.fetch.as_ref() else { return Ok(()) };
        if e.requestor != self.win || e.selection != f.sel {
            return Ok(());
        }
        if e.property == x11rb::NONE {
            return self.fetch_failed();
        }
        let prop = self.prop_for(f);
        let limit = f.limit;
        let r = self.x.conn.get_property(true, self.win, prop, AtomEnum::ANY, 0, (limit / 4 + 1) as u32)?.reply()?;
        let a = self.x.atoms;
        if r.type_ == a.INCR {
            if let Some(f) = self.fetch.as_mut() {
                f.incr = Some(Vec::new());
                f.deadline = now_ms() + 3000;
            }
            return Ok(());
        }
        if r.bytes_after > 0 {
            self.fetch = None;
            self.say("Too big to paste", true);
            if f_is_drop(&self.fetch) {
                self.dnd_finish(false)?;
            }
            return Ok(());
        }
        if self.fetch.as_ref().is_some_and(|f| f.target == 0) {
            // TARGETS reply: pick the best type
            let targets: Vec<Atom> = r.value32().map(|v| v.collect()).unwrap_or_default();
            let pick = [a.URI_LIST, a.GNOME_FILES, a.IMAGE_PNG, a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.STRING]
                .into_iter()
                .find(|t| targets.contains(t));
            let purpose_field = self.fetch.as_ref().is_some_and(|f| f.purpose == Purpose::PasteField);
            let pick = if purpose_field {
                [a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.STRING].into_iter().find(|t| targets.contains(t))
            } else {
                pick
            };
            let Some(t) = pick else {
                self.fetch = None;
                self.say("Nothing to paste", true);
                return Ok(());
            };
            let limit = if t == a.IMAGE_PNG {
                MAX_IMAGE
            } else if t == a.URI_LIST || t == a.GNOME_FILES {
                MAX_URI_LIST
            } else {
                self.cfg.max_text
            };
            self.x.conn.convert_selection(self.win, a.CLIPBOARD, t, a.QDROP_SEL, self.last_time)?;
            if let Some(f) = self.fetch.as_mut() {
                f.target = t;
                f.limit = limit;
                f.deadline = now_ms() + 3000;
            }
            return Ok(());
        }
        let data = r.value;
        self.got_data(data)
    }

    fn on_property_notify(&mut self, e: &PropertyNotifyEvent) -> Res<()> {
        let Some(f) = self.fetch.as_ref() else { return Ok(()) };
        if f.incr.is_none() || e.window != self.win || e.atom != self.prop_for(f) || e.state != Property::NEW_VALUE {
            return Ok(());
        }
        let prop = self.prop_for(f);
        let r = self.x.conn.get_property(true, self.win, prop, AtomEnum::ANY, 0, (f.limit / 4 + 1) as u32)?.reply()?;
        let f = self.fetch.as_mut().unwrap();
        if r.value.is_empty() {
            let data = f.incr.take().unwrap_or_default();
            return self.got_data(data);
        }
        let buf = f.incr.as_mut().unwrap();
        if buf.len() + r.value.len() > f.limit {
            let drop = f.purpose == Purpose::Drop;
            self.fetch = None;
            self.say("Too big to paste", true);
            if drop {
                self.dnd_finish(false)?;
            }
            return Ok(());
        }
        buf.extend_from_slice(&r.value);
        f.deadline = now_ms() + 3000;
        Ok(())
    }

    fn got_data(&mut self, data: Vec<u8>) -> Res<()> {
        let Some(f) = self.fetch.take() else { return Ok(()) };
        let a = self.x.atoms;
        let t = f.target;
        if f.purpose == Purpose::PasteField {
            if let Some(fl) = self.field.as_mut() {
                let s: String = String::from_utf8_lossy(&data).chars().filter(|c| !c.is_control()).collect();
                fl.text.insert_str(fl.cur, &s);
                fl.cur += s.len();
            }
            self.need_redraw = true;
            return Ok(());
        }
        let mut accepted = true;
        if t == a.URI_LIST || t == a.GNOME_FILES {
            let paths = parse_uri_list(&data);
            if paths.is_empty() {
                accepted = false;
                self.say("No local files in what was dropped", true);
            } else {
                self.add_paths(paths);
            }
        } else if t == a.IMAGE_PNG {
            if data.starts_with(b"\x89PNG\r\n\x1a\n") {
                self.add_image(data);
            } else {
                accepted = false;
            }
        } else {
            let s = String::from_utf8_lossy(&data).into_owned();
            // a dropped/pasted "file:///..." text is a file too
            let paths = if s.trim_start().starts_with("file://") { parse_uri_list(s.as_bytes()) } else { Vec::new() };
            if !paths.is_empty() {
                self.add_paths(paths);
            } else if s.trim().is_empty() {
                accepted = false;
            } else {
                self.add_text(s);
            }
        }
        if f.purpose == Purpose::Drop {
            self.dnd_finish(accepted)?;
        }
        self.need_redraw = true;
        Ok(())
    }

    // ------------------------------------------------------------ drag and drop (XDND v5)

    fn dnd_finish(&mut self, accepted: bool) -> Res<()> {
        let a = self.x.atoms;
        if self.dnd.source != 0 {
            self.x.send_client_message(
                self.dnd.source,
                self.dnd.source,
                a.XdndFinished,
                [self.win, accepted as u32, if accepted { a.XdndActionCopy } else { 0 }, 0, 0],
                EventMask::NO_EVENT,
            )?;
        }
        self.dnd = Dnd::default();
        self.need_redraw = true;
        Ok(())
    }

    fn on_client_message(&mut self, e: &ClientMessageEvent) -> Res<()> {
        let a = self.x.atoms;
        let d = e.data.as_data32();
        if e.type_ == a.WM_PROTOCOLS && d[0] == a.WM_DELETE_WINDOW {
            return self.hide();
        }
        if e.type_ == a.XdndEnter {
            let source = d[0];
            let mut types: Vec<Atom> = d[2..5].iter().copied().filter(|&t| t != 0).collect();
            if d[1] & 1 != 0 {
                if let Ok(r) = self.x.conn.get_property(false, source, a.XdndTypeList, AtomEnum::ATOM, 0, 256)?.reply() {
                    types = r.value32().map(|v| v.collect()).unwrap_or_default();
                }
            }
            let target = [a.URI_LIST, a.GNOME_FILES, a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.TEXT_PLAIN, a.STRING]
                .into_iter()
                .find(|t| types.contains(t))
                .unwrap_or(0);
            self.dnd = Dnd { source, target, hover: false };
        } else if e.type_ == a.XdndPosition {
            let source = d[0];
            if self.dnd.source != source {
                self.dnd = Dnd { source, target: 0, hover: false };
            }
            let accept = self.dnd.target != 0 && self.fetch.is_none();
            if self.dnd.hover != accept {
                self.dnd.hover = accept;
                self.need_redraw = true;
            }
            self.x.send_client_message(
                source,
                source,
                a.XdndStatus,
                [self.win, if accept { 1 | 2 } else { 2 }, 0, 0, if accept { a.XdndActionCopy } else { 0 }],
                EventMask::NO_EVENT,
            )?;
        } else if e.type_ == a.XdndLeave {
            self.dnd = Dnd::default();
            self.need_redraw = true;
        } else if e.type_ == a.XdndDrop {
            let source = d[0];
            let time = d[2];
            if self.dnd.source != source || self.dnd.target == 0 || self.fetch.is_some() {
                self.dnd.source = source;
                return self.dnd_finish(false);
            }
            self.dnd.hover = false;
            let t = self.dnd.target;
            let limit = if t == a.URI_LIST || t == a.GNOME_FILES { MAX_URI_LIST } else { self.cfg.max_text };
            self.x.conn.convert_selection(self.win, a.XdndSelection, t, a.QDROP_DND, time)?;
            self.fetch = Some(Fetch { purpose: Purpose::Drop, sel: a.XdndSelection, target: t, incr: None, limit, deadline: now_ms() + 5000 });
            self.need_redraw = true;
        }
        Ok(())
    }

    // ------------------------------------------------------------ input

    fn hit_at(&self, x: f64, y: f64) -> Hit {
        let d = 3.0;
        for (r, h) in self.hits.iter().rev() {
            let near = matches!(h, Hit::Close | Hit::Pin);
            if if near { r.near(x, y, d) } else { r.contains(x, y) } {
                return *h;
            }
        }
        Hit::None
    }

    fn on_key(&mut self, e: &KeyPressEvent) -> Res<()> {
        self.last_time = e.time;
        let state = u16::from(e.state);
        let sym0 = self.x.keysym(e.detail, 0);
        if self.menu.as_ref().is_some_and(|m| m.open) {
            return self.menu_key(sym0);
        }
        let shift = state & MOD_SHIFT != 0;
        let mods = state & MOD_MASK;
        if self.field.is_some() {
            return self.field_key(sym0, e.detail, state, shift);
        }
        // shortcuts match the unshifted keysym (so ctrl+shift+0 works whatever Shift+0 types)
        let norm = |k: u32| if (0x41..=0x5a).contains(&k) { k + 0x20 } else { k };
        let k = norm(sym0);
        let act = self.binds.iter().find(|b| b.mods == mods && b.sym == k).map(|b| b.action);
        if let Some(a) = act {
            self.run_action(a)?;
        }
        Ok(())
    }

    fn field_key(&mut self, sym0: u32, code: u8, state: u16, shift: bool) -> Res<()> {
        let ctrl = state & MOD_CTRL != 0;
        let caps = state & MOD_LOCK != 0;
        let Some(f) = self.field.as_mut() else { return Ok(()) };
        let prev = |s: &str, i: usize| s[..i].chars().next_back().map(|c| i - c.len_utf8()).unwrap_or(0);
        let next = |s: &str, i: usize| s[i..].chars().next().map(|c| i + c.len_utf8()).unwrap_or(i);
        match sym0 {
            0xff1b => self.field = None, // Escape
            0xff0d | 0xff8d => return self.commit_field(),
            0xff08 => {
                if f.cur > 0 {
                    let p = if ctrl {
                        f.text[..f.cur].trim_end_matches('/').rfind('/').map(|i| i + 1).unwrap_or(0)
                    } else {
                        prev(&f.text, f.cur)
                    };
                    f.text.replace_range(p..f.cur, "");
                    f.cur = p;
                }
            }
            0xffff => {
                if f.cur < f.text.len() {
                    let n = next(&f.text, f.cur);
                    f.text.replace_range(f.cur..n, "");
                }
            }
            0xff51 => f.cur = prev(&f.text, f.cur),
            0xff53 => f.cur = next(&f.text, f.cur),
            0xff50 => f.cur = 0,
            0xff57 => f.cur = f.text.len(),
            0xff09 => {
                // Tab: complete a folder name
                if let Some((t, c)) = complete_dir(&f.text[..f.cur]) {
                    let rest = f.text[f.cur..].to_string();
                    f.text = t + &rest;
                    f.cur = c;
                }
            }
            _ if ctrl && sym0 == 'u' as u32 => {
                f.text.replace_range(..f.cur, "");
                f.cur = 0;
            }
            _ if ctrl && sym0 == 'v' as u32 => return self.request_paste(Purpose::PasteField),
            _ if ctrl => {}
            _ => {
                let mut k = self.x.keysym(code, if shift { 1 } else { 0 });
                if caps && (0x61..=0x7a).contains(&k) {
                    k -= 0x20;
                }
                if let Some(ch) = keysym_char(k) {
                    let f = self.field.as_mut().unwrap();
                    f.text.insert(f.cur, ch);
                    f.cur += ch.len_utf8();
                }
            }
        }
        self.need_redraw = true;
        Ok(())
    }

    fn commit_field(&mut self) -> Res<()> {
        let Some(f) = self.field.as_ref() else { return Ok(()) };
        if self.uploading() {
            // the field was opened before the upload started: keep it, say why it can't be saved yet
            self.say("Wait for the upload to finish", true);
            return Ok(());
        }
        let raw = f.text.trim().to_string();
        let Some(p) = config::expand_path(&raw) else {
            self.say("Use a full path, like ~/Downloads/qdrop", true);
            return Ok(());
        };
        if raw.contains('#') || raw.contains('\n') {
            self.say("The path can't contain #", true);
            return Ok(());
        }
        use std::os::unix::fs::DirBuilderExt;
        if let Err(e) = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&p) {
            self.say(format!("Can't create {}: {e}", config::tilde(&p)), true);
            return Ok(());
        }
        if !p.is_dir() || rustix::fs::access(&p, rustix::fs::Access::WRITE_OK).is_err() {
            self.say(format!("Can't write to {}", config::tilde(&p)), true);
            return Ok(());
        }
        *self.save_dir.write().unwrap() = p.clone();
        self.cfg.save_dir = p.clone();
        self.field = None;
        match config::store_save_dir(&p) {
            Ok(()) => self.say(format!("Saving to {}", config::tilde(&p)), false),
            Err(e) => self.say(format!("Saving to {} (not written to the config: {e})", config::tilde(&p)), true),
        }
        Ok(())
    }

    fn on_button_press(&mut self, e: &ButtonPressEvent) -> Res<()> {
        self.last_time = e.time;
        if self.menu.as_ref().is_some_and(|m| m.open) {
            return self.menu_pointer_press(e.root_x as i32, e.root_y as i32);
        }
        let (x, y) = (e.event_x as f64, e.event_y as f64);
        let h = self.hit_at(x, y);
        match e.detail {
            1 => {
                self.press = h;
                if h == Hit::None {
                    let g = self.x.conn.get_geometry(self.win)?.reply()?;
                    let t = self.x.conn.translate_coordinates(self.win, self.x.root, 0, 0)?.reply()?;
                    let _ = g;
                    self.drag = Some((e.root_x as i32, e.root_y as i32, t.dst_x as i32, t.dst_y as i32, false));
                }
                if self.field.is_some() && h != Hit::Field {
                    self.field = None;
                }
                self.need_redraw = true;
            }
            3 => {
                if self.cfg.context_menu {
                    self.menu_open_at(e.root_x as i32, e.root_y as i32)?;
                }
            }
            2 => {
                // middle click pastes the primary selection, as text or files
                let a = self.x.atoms;
                self.x.conn.convert_selection(self.win, AtomEnum::PRIMARY.into(), a.TARGETS, a.QDROP_SEL, e.time)?;
                self.fetch = Some(Fetch { purpose: Purpose::Paste, sel: AtomEnum::PRIMARY.into(), target: 0, incr: None, limit: 64 << 10, deadline: now_ms() + 3000 });
            }
            _ => {}
        }
        Ok(())
    }

    fn on_button_release(&mut self, e: &ButtonReleaseEvent) -> Res<()> {
        self.last_time = e.time;
        if self.menu.as_ref().is_some_and(|m| m.open) {
            return self.menu_pointer_release(e.root_x as i32, e.root_y as i32);
        }
        if e.detail != 1 {
            return Ok(());
        }
        let was_drag = self.drag.take().is_some_and(|d| d.4);
        if was_drag {
            return Ok(());
        }
        let h = self.hit_at(e.event_x as f64, e.event_y as f64);
        let p = std::mem::replace(&mut self.press, Hit::None);
        self.need_redraw = true;
        if h != p {
            return Ok(());
        }
        match h {
            Hit::Close => self.hide()?,
            Hit::Pin => self.run_action(Action::Pin)?,
            Hit::TabSend => {
                self.mode = Mode::Send;
                self.field = None;
            }
            Hit::TabRecv => self.mode = Mode::Receive,
            Hit::Qr | Hit::Url => self.copy_link()?,
            Hit::Remove(id) => self.remove_item(id),
            Hit::Clear => self.run_action(Action::Clear)?,
            Hit::Folder => self.run_action(Action::OpenFolder)?,
            Hit::ChangeDir => self.run_action(Action::ChangeFolder)?,
            Hit::Received(i) => {
                if let Some(r) = self.received.get(i) {
                    if let Some(t) = r.text.clone() {
                        self.own_clipboard(t)?;
                        self.say("Copied", false);
                    } else if let Some(p) = &r.path {
                        if p.exists() {
                            spawn_detached("xdg-open", &[&p.to_string_lossy()]);
                        } else {
                            self.say("That file is gone", true);
                        }
                    }
                }
            }
            Hit::Field | Hit::None => {}
        }
        Ok(())
    }

    fn on_motion(&mut self, e: &MotionNotifyEvent) -> Res<()> {
        if self.menu.as_ref().is_some_and(|m| m.open) {
            return self.menu_motion(e.root_x as i32, e.root_y as i32);
        }
        if let Some(d) = self.drag.as_mut() {
            let (dx, dy) = (e.root_x as i32 - d.0, e.root_y as i32 - d.1);
            if d.4 || dx.abs() > 3 || dy.abs() > 3 {
                d.4 = true;
                self.win_x = d.2 + dx;
                self.win_y = d.3 + dy;
                self.user_pos = true;
                self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().x(self.win_x).y(self.win_y))?;
                return Ok(());
            }
        }
        let h = self.hit_at(e.event_x as f64, e.event_y as f64);
        if h != self.hover {
            self.hover = h;
            self.need_redraw = true;
        }
        Ok(())
    }

    pub fn handle_x_event(&mut self, ev: XEvent) -> Res<()> {
        match ev {
            XEvent::Expose(e) => {
                if e.count == 0 {
                    if self.menu.as_ref().is_some_and(|m| m.win == e.window) {
                        self.menu_redraw()?;
                    } else {
                        self.need_redraw = true;
                    }
                }
            }
            XEvent::MapNotify(e) if e.window == self.win => {
                self.mapped = true;
                self.need_redraw = true;
                if self.visible {
                    self.activate()?;
                }
            }
            XEvent::UnmapNotify(e) if e.window == self.win => self.mapped = false,
            XEvent::ConfigureNotify(e) if e.window == self.win => {
                if e.width as i32 != self.w || e.height as i32 != self.h {
                    self.need_redraw = true;
                }
            }
            XEvent::FocusIn(e) => {
                if e.mode != NotifyMode::GRAB && e.mode != NotifyMode::UNGRAB {
                    if !self.has_focus {
                        self.need_border = true;
                    }
                    self.has_focus = true;
                }
            }
            XEvent::FocusOut(e) => {
                if e.mode == NotifyMode::GRAB || e.detail == NotifyDetail::INFERIOR || e.detail == NotifyDetail::POINTER {
                    return Ok(());
                }
                if self.has_focus {
                    self.need_border = true;
                }
                self.has_focus = false;
                self.menu_close()?;
                // unpinned hides when focus leaves, but never in the middle of a transfer
                let busy = self.server.as_ref().is_some_and(|s| s.busy());
                if !self.pinned && self.visible && now_ms() - self.show_time > 250 && !busy && self.dnd.source == 0 {
                    self.hide()?;
                }
            }
            XEvent::KeyPress(e) => self.on_key(&e)?,
            XEvent::ButtonPress(e) => self.on_button_press(&e)?,
            XEvent::ButtonRelease(e) => self.on_button_release(&e)?,
            XEvent::MotionNotify(e) => self.on_motion(&e)?,
            XEvent::LeaveNotify(e) if e.event == self.win => {
                if self.hover != Hit::None {
                    self.hover = Hit::None;
                    self.need_redraw = true;
                }
            }
            XEvent::ClientMessage(e) => self.on_client_message(&e)?,
            XEvent::SelectionRequest(e) => self.handle_selection_request(&e)?,
            XEvent::SelectionNotify(e) => self.on_selection_notify(&e)?,
            XEvent::PropertyNotify(e) => self.on_property_notify(&e)?,
            XEvent::MappingNotify(_) => self.x.refresh_keymap()?,
            XEvent::Error(e) => crate::dbg_log!("X error {:?}", e),
            _ => {}
        }
        Ok(())
    }

    // ------------------------------------------------------------ context menu

    /// An upload from the phone is running or paused (and could still resume): the save folder
    /// stays put until it's done, so one batch never ends up split over two folders.
    fn uploading(&self) -> bool {
        self.transfers.values().any(|t| t.p.up && matches!(t.p.state, PState::Running | PState::Paused))
    }

    fn menu_disabled(&self, i: usize) -> bool {
        match MENU[i].1 {
            MenuAct::A(Action::ChangeFolder) => self.uploading(),
            MenuAct::A(Action::Clear) => self.shares.read().unwrap().items.is_empty(),
            MenuAct::A(Action::CopyLink) => self.server.is_none(),
            MenuAct::A(Action::NextNetwork) => self.ifaces.len() < 2,
            _ => false,
        }
    }

    fn menu_item_y(&self, m: &Menu, i: usize) -> f64 {
        let mut y = m.pady;
        for k in 0..i {
            y += m.item_h;
            if MENU[k].2 {
                y += m.sep_h;
            }
        }
        y
    }

    fn menu_item_at(&self, m: &Menu, x: i32, y: i32) -> i32 {
        if x < 0 || x >= m.w {
            return -1;
        }
        for i in 0..MENU.len() {
            let iy = self.menu_item_y(m, i);
            if (y as f64) >= iy && (y as f64) < iy + m.item_h {
                return i as i32;
            }
        }
        -1
    }

    fn menu_label(&self, i: usize) -> String {
        match MENU[i].1 {
            MenuAct::A(Action::NextNetwork) => match &self.iface {
                Some(c) if self.ifaces.len() > 1 => {
                    let pos = self.ifaces.iter().position(|i| i == c).unwrap_or(0);
                    let n = &self.ifaces[(pos + 1) % self.ifaces.len()];
                    format!("Switch to {} ({})", n.name, n.ip)
                }
                _ => "Switch network".into(),
            },
            _ => MENU[i].0.to_string(),
        }
    }

    fn menu_open_at(&mut self, rx: i32, ry: i32) -> Res<()> {
        self.ifaces = if self.ifaces.is_empty() { net::interfaces() } else { std::mem::take(&mut self.ifaces) };
        if self.menu.is_none() {
            let win = self.x.create_window(
                10,
                10,
                self.cfg.field,
                true,
                EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            )?;
            let a = &self.x.atoms;
            self.x.conn.change_property32(PropMode::REPLACE, win, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[a._NET_WM_WINDOW_TYPE_POPUP_MENU])?;
            let gc = self.x.conn.generate_id()?;
            self.x.conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0))?;
            self.menu = Some(Menu {
                win,
                gc,
                open: false,
                x: 0,
                y: 0,
                w: 10,
                h: 10,
                hover: -1,
                press: -1,
                moved: false,
                ox: 0,
                oy: 0,
                item_h: 0.0,
                sep_h: 0.0,
                padx: 0.0,
                pady: 0.0,
            });
        }
        let sc = self.scale;
        let item_h = (self.small_h + 10.0 * sc).round();
        let mut maxw: f64 = 0.0;
        for i in 0..MENU.len() {
            let l = self.layout(&self.small, &self.menu_label(i));
            let hint = match MENU[i].1 {
                MenuAct::A(a) => hint_for(&self.binds, a),
            };
            let hl = self.layout(&self.small, &hint);
            let cb = if MENU[i].1 == MenuAct::A(Action::Pin) { (self.small_h * 0.8).round() + (8.0 * sc).round() } else { 0.0 };
            let hw = hl.pixel_size().0 as f64;
            maxw = maxw.max(l.pixel_size().0 as f64 + if hw > 0.0 { (28.0 * sc).round() + hw } else { 0.0 } + cb);
        }
        let (padx, pady, sep_h) = ((12.0 * sc).round(), (4.0 * sc).round(), (7.0 * sc).round());
        let mw = ((150.0 * sc).round()).max(maxw + 2.0 * padx) as i32;
        let mut mh = pady;
        for (_, _, sep) in MENU {
            mh += item_h + if *sep { sep_h } else { 0.0 };
        }
        let mh = (mh + pady).round() as i32;
        // Keep the menu inside the window when it fits: focus-follows-mouse compositors (Hyprland)
        // skip popup menus, so a menu sticking out would let the window behind take focus.
        let t = self.x.conn.translate_coordinates(self.win, self.x.root, 0, 0)?.reply()?;
        let (bx, by) = (t.dst_x as i32, t.dst_y as i32 + self.notch_h as i32);
        let (bw, bh) = (self.w, self.h - self.notch_h as i32);
        let mut mx = rx + 1;
        let mut my = ry + 1;
        if mw <= bw && mh <= bh {
            if mx + mw > bx + bw {
                mx = (rx - mw).max(bx);
            }
            if my + mh > by + bh {
                my = (ry - mh).max(by);
            }
            mx = mx.clamp(bx, bx + bw - mw);
            my = my.clamp(by, by + bh - mh);
        } else {
            let (sx, sy, sw, sh) = self.x.monitor_under_pointer();
            if mx + mw > sx + sw {
                mx = rx - mw;
            }
            if my + mh > sy + sh {
                my = ry - mh;
            }
        }
        {
            let m = self.menu.as_mut().unwrap();
            (m.x, m.y, m.w, m.h, m.item_h, m.sep_h, m.padx, m.pady) = (mx, my, mw, mh, item_h, sep_h, padx, pady);
            (m.hover, m.press, m.moved, m.ox, m.oy, m.open) = (-1, -1, false, rx, ry, true);
        }
        let (win, bg) = (self.menu.as_ref().unwrap().win, self.cfg.field);
        self.x.set_background(win, bg)?;
        self.x.conn.configure_window(
            win,
            &ConfigureWindowAux::new().x(mx).y(my).width(mw as u32).height(mh as u32).stack_mode(StackMode::ABOVE),
        )?;
        // rounded corners
        let r = (self.cfg.radius * sc).min(8.0 * sc);
        if self.x.have_shape && r > 0.5 {
            let mut s = cairo::ImageSurface::create(cairo::Format::A8, mw, mh)?;
            {
                let cr = cairo::Context::new(&s)?;
                cr.set_antialias(cairo::Antialias::None);
                rounded(&cr, 0.0, 0.0, mw as f64, mh as f64, r);
                cr.fill()?;
            }
            s.flush();
            let stride = s.stride() as usize;
            let data = s.data()?;
            self.x.shape_from_mask(win, &data, mw as usize, mh as usize, stride, false)?;
        }
        self.x.conn.map_window(win)?;
        self.x.conn.grab_pointer(
            false,
            win,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            self.last_time,
        )?;
        self.menu_redraw()
    }

    fn menu_close(&mut self) -> Res<()> {
        let Some(m) = self.menu.as_mut() else { return Ok(()) };
        if !m.open {
            return Ok(());
        }
        m.open = false;
        let win = m.win;
        self.x.conn.ungrab_pointer(x11rb::CURRENT_TIME)?;
        self.x.conn.unmap_window(win)?;
        self.need_redraw = true;
        Ok(())
    }

    fn menu_redraw(&mut self) -> Res<()> {
        let Some(m) = self.menu.as_ref() else { return Ok(()) };
        if !m.open {
            return Ok(());
        }
        let c = &self.cfg;
        let sc = self.scale;
        let (mw, mh) = (m.w, m.h);
        let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, mw, mh)?;
        {
            let cr = cairo::Context::new(&s)?;
            let r = (c.radius * sc).min(8.0 * sc);
            if !self.x.argb {
                set_color(&cr, c.bg, 1.0);
                cr.paint()?;
            }
            rounded(&cr, 0.5, 0.5, mw as f64 - 1.0, mh as f64 - 1.0, (r - 0.5).max(0.0));
            set_color(&cr, c.field, 1.0);
            cr.fill_preserve()?;
            set_color(&cr, c.border, 1.0);
            cr.set_line_width(1.0);
            cr.stroke()?;
            let inset = (4.0 * sc).round();
            for i in 0..MENU.len() {
                let y = self.menu_item_y(m, i);
                let dis = self.menu_disabled(i);
                let hov = i as i32 == m.hover && !dis;
                let danger = MENU[i].1 == MenuAct::A(Action::Quit);
                if hov {
                    rounded(&cr, inset, y, mw as f64 - 2.0 * inset, m.item_h, r.min(m.item_h / 2.0) * 0.7);
                    if danger {
                        set_color(&cr, c.error, 0.22);
                    } else {
                        set_color(&cr, c.sel, 1.0);
                    }
                    cr.fill()?;
                }
                let ty = y + ((m.item_h - self.small_h) / 2.0).round();
                let l = self.layout(&self.small, &self.menu_label(i));
                let col = if dis { c.dim } else if danger && hov { c.error } else { c.fg };
                set_color(&cr, col, if dis { 0.7 } else { 1.0 });
                cr.move_to(m.padx, ty);
                pangocairo::functions::show_layout(&cr, &l);
                if MENU[i].1 == MenuAct::A(Action::Pin) {
                    let lw = l.pixel_size().0 as f64;
                    let sz = (self.small_h * 0.8).round();
                    let (bx, by) = (m.padx + lw + (8.0 * sc).round(), (y + (m.item_h - sz) / 2.0).round());
                    rounded(&cr, bx + 0.5, by + 0.5, sz - 1.0, sz - 1.0, (2.0 * sc).round());
                    if self.pinned {
                        set_color(&cr, c.accent, 1.0);
                        cr.fill()?;
                        set_color(&cr, c.field, 1.0);
                        cr.set_line_width((1.6 * sc).max(1.2));
                        cr.set_line_cap(cairo::LineCap::Round);
                        cr.set_line_join(cairo::LineJoin::Round);
                        cr.move_to(bx + sz * 0.25, by + sz * 0.52);
                        cr.line_to(bx + sz * 0.43, by + sz * 0.70);
                        cr.line_to(bx + sz * 0.76, by + sz * 0.32);
                        cr.stroke()?;
                        cr.set_line_width(1.0);
                    } else {
                        set_color(&cr, c.dim, 1.0);
                        cr.set_line_width(1.0);
                        cr.stroke()?;
                    }
                }
                let hint = match MENU[i].1 {
                    MenuAct::A(a) => hint_for(&self.binds, a),
                };
                if !hint.is_empty() {
                    let hl = self.layout(&self.small, &hint);
                    let hw = hl.pixel_size().0 as f64;
                    set_color(&cr, c.dim, if dis { 0.7 } else { 1.0 });
                    cr.move_to(mw as f64 - m.padx - hw, ty);
                    pangocairo::functions::show_layout(&cr, &hl);
                }
                if MENU[i].2 && i < MENU.len() - 1 {
                    let sy = (y + m.item_h + m.sep_h / 2.0).round() + 0.5;
                    set_color(&cr, c.border, 1.0);
                    cr.move_to(inset * 2.0, sy);
                    cr.line_to(mw as f64 - inset * 2.0, sy);
                    cr.stroke()?;
                }
            }
        }
        s.flush();
        let stride = s.stride() as usize;
        let data = s.data()?;
        self.x.put_image(m.win, m.gc, &data, mw as u16, mh as u16, stride)?;
        Ok(())
    }

    fn menu_motion(&mut self, rx: i32, ry: i32) -> Res<()> {
        let m = self.menu.as_ref().unwrap();
        let idx = self.menu_item_at(m, rx - m.x, ry - m.y);
        let m = self.menu.as_mut().unwrap();
        if (rx - m.ox).abs() > 3 || (ry - m.oy).abs() > 3 {
            m.moved = true;
        }
        if idx != m.hover {
            m.hover = idx;
            return self.menu_redraw();
        }
        Ok(())
    }

    fn menu_pointer_press(&mut self, rx: i32, ry: i32) -> Res<()> {
        let m = self.menu.as_ref().unwrap();
        let inside = rx >= m.x && rx < m.x + m.w && ry >= m.y && ry < m.y + m.h;
        let idx = self.menu_item_at(m, rx - m.x, ry - m.y);
        if !inside {
            return self.menu_close();
        }
        self.menu.as_mut().unwrap().press = idx;
        Ok(())
    }

    fn menu_pointer_release(&mut self, rx: i32, ry: i32) -> Res<()> {
        let m = self.menu.as_ref().unwrap();
        let idx = self.menu_item_at(m, rx - m.x, ry - m.y);
        let go = idx >= 0 && (idx == m.press || (m.press == -1 && m.moved));
        self.menu.as_mut().unwrap().press = -1;
        if go {
            self.menu_activate(idx as usize)?;
        }
        Ok(())
    }

    fn menu_activate(&mut self, i: usize) -> Res<()> {
        let ok = i < MENU.len() && !self.menu_disabled(i);
        self.menu_close()?;
        if ok {
            let MenuAct::A(a) = MENU[i].1;
            self.run_action(a)?;
        }
        Ok(())
    }

    fn menu_key(&mut self, sym: u32) -> Res<()> {
        let n = MENU.len() as i32;
        let step = |ui: &mut Ui, d: i32| -> Res<()> {
            for _ in 0..n {
                let m = ui.menu.as_mut().unwrap();
                m.hover = if m.hover < 0 { if d > 0 { 0 } else { n - 1 } } else { (m.hover + d + n) % n };
                let h = m.hover as usize;
                if !ui.menu_disabled(h) {
                    break;
                }
            }
            ui.menu_redraw()
        };
        match sym {
            0xff1b => self.menu_close()?,
            0xff52 => step(self, -1)?,
            0xff54 => step(self, 1)?,
            0xff0d | 0xff8d | 0x20 => {
                let h = self.menu.as_ref().unwrap().hover;
                if h >= 0 {
                    self.menu_activate(h as usize)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

}

fn f_is_drop(f: &Option<Fetch>) -> bool {
    f.as_ref().is_some_and(|f| f.purpose == Purpose::Drop)
}

/// Complete the last component of a folder path typed into the field.
fn complete_dir(typed: &str) -> Option<(String, usize)> {
    let exp = config::expand_path(typed)?;
    let s = typed.to_string();
    let (dir_typed, prefix) = match s.rfind('/') {
        Some(i) => (s[..=i].to_string(), s[i + 1..].to_string()),
        None => return None,
    };
    let dir = if typed.ends_with('/') { exp.clone() } else { exp.parent()?.to_path_buf() };
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) || e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(&prefix) && (!n.starts_with('.') || prefix.starts_with('.')))
        .collect();
    names.sort();
    let first = names.first()?.clone();
    let common = names.iter().fold(first.clone(), |acc, n| {
        let mut k = 0;
        for (a, b) in acc.chars().zip(n.chars()) {
            if a != b {
                break;
            }
            k += a.len_utf8();
        }
        acc[..k].to_string()
    });
    let mut out = dir_typed + &common;
    if names.len() == 1 {
        out.push('/');
    }
    let c = out.len();
    Some((out, c))
}

/// A desktop notification. With a folder it gets an "Open folder" button (libnotify 0.7.9+);
/// notify-send then waits for the click, so it runs on its own thread.
pub fn notify_send(summary: &str, body: &str, open_dir: Option<PathBuf>) {
    let (summary, body) = (summary.to_string(), body.to_string());
    std::thread::spawn(move || {
        use std::process::{Command, Stdio};
        let base = |c: &mut Command| {
            c.args(["-a", "qdrop", "-i", "folder-download", "--", &summary, &body])
                .stdin(Stdio::null())
                .stderr(Stdio::null());
        };
        if let Some(dir) = &open_dir {
            let mut c = Command::new("notify-send");
            c.args(["-A", "open=Open folder"]);
            base(&mut c);
            if let Ok(out) = c.stdout(Stdio::piped()).output() {
                if out.status.success() {
                    if String::from_utf8_lossy(&out.stdout).trim() == "open" {
                        spawn_detached("xdg-open", &[&dir.to_string_lossy()]);
                    }
                    return;
                }
            }
        }
        let mut c = Command::new("notify-send");
        base(&mut c);
        let _ = c.stdout(Stdio::null()).status();
    });
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uri_lists() {
        let p = parse_uri_list(b"# c\r\nfile:///home/a/x%20y.txt\r\nfile://localhost/tmp/z\r\nfile://otherhost/etc/passwd\r\nhttp://x/y\r\n");
        assert_eq!(p, vec![PathBuf::from("/home/a/x y.txt"), PathBuf::from("/tmp/z")]);
        let g = parse_uri_list(b"copy\nfile:///a/b");
        assert_eq!(g, vec![PathBuf::from("/a/b")]);
        assert!(parse_uri_list(b"file:///a%00b").is_empty());
    }
    #[test]
    fn combos() {
        assert_eq!(parse_combo("ctrl+shift+r"), Some((MOD_CTRL | MOD_SHIFT, 'r' as u32)));
        assert_eq!(parse_combo("Escape"), Some((0, 0xff1b)));
        assert_eq!(parse_combo("hyper+x"), None);
    }
}
