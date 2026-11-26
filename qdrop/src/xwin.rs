// Low-level X11 pieces on x11rb (pure Rust, no Xlib): atoms, window creation, pushing a cairo
// image to a window, Shape cut-outs, monitors, keyboard mapping.

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_WM_STATE_STICKY,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_ACTIVE_WINDOW,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_DESKTOP,
        _MOTIF_WM_HINTS,
        UTF8_STRING,
        STRING,
        TEXT,
        CLIPBOARD,
        TARGETS,
        INCR,
        QDROP_SEL,
        QDROP_DND,
        XdndAware,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndSelection,
        XdndActionCopy,
        XdndTypeList,
        URI_LIST: b"text/uri-list",
        GNOME_FILES: b"x-special/gnome-copied-files",
        IMAGE_PNG: b"image/png",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
    }
}

pub struct X {
    pub conn: RustConnection,
    pub screen: usize,
    pub root: Window,
    pub atoms: Atoms,
    pub visual: Visualid,
    pub depth: u8,
    pub colormap: Colormap,
    pub argb: bool,
    pub have_shape: bool,
    pub max_req: usize,
    pub min_keycode: u8,
    pub keysyms_per: u8,
    pub keysyms: Vec<u32>,
}

impl X {
    pub fn connect() -> Res<X> {
        let (conn, screen) = RustConnection::connect(None)?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let s = &conn.setup().roots[screen];
        let root = s.root;
        let mut visual = s.root_visual;
        let mut depth = s.root_depth;
        let mut colormap = s.default_colormap;
        let cm_name = format!("_NET_WM_CM_S{screen}");
        let cm = conn.intern_atom(false, cm_name.as_bytes())?.reply()?.atom;
        let compositor = conn.get_selection_owner(cm)?.reply()?.owner != x11rb::NONE;
        let mut argb = false;
        if compositor {
            'outer: for d in &s.allowed_depths {
                if d.depth != 32 {
                    continue;
                }
                for v in &d.visuals {
                    if v.class == VisualClass::TRUE_COLOR {
                        visual = v.visual_id;
                        depth = 32;
                        argb = true;
                        break 'outer;
                    }
                }
            }
            if argb {
                colormap = conn.generate_id()?;
                conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
            }
        }
        let have_shape = conn.extension_information(shape::X11_EXTENSION_NAME)?.is_some();
        let max_req = conn.maximum_request_bytes();
        let min_keycode = conn.setup().min_keycode;
        let max_keycode = conn.setup().max_keycode;
        let km = conn.get_keyboard_mapping(min_keycode, max_keycode - min_keycode + 1)?.reply()?;
        Ok(X {
            conn,
            screen,
            root,
            atoms,
            visual,
            depth,
            colormap,
            argb,
            have_shape,
            max_req,
            min_keycode,
            keysyms_per: km.keysyms_per_keycode,
            keysyms: km.keysyms,
        })
    }

    pub fn refresh_keymap(&mut self) -> Res<()> {
        let min = self.conn.setup().min_keycode;
        let max = self.conn.setup().max_keycode;
        let km = self.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        self.keysyms_per = km.keysyms_per_keycode;
        self.keysyms = km.keysyms;
        Ok(())
    }

    /// Keysym for a keycode: column 0 (unshifted) or 1 (shifted).
    pub fn keysym(&self, code: u8, col: usize) -> u32 {
        let per = self.keysyms_per as usize;
        if code < self.min_keycode || per == 0 {
            return 0;
        }
        let i = (code - self.min_keycode) as usize * per;
        let k = |c: usize| if c < per { self.keysyms.get(i + c).copied().unwrap_or(0) } else { 0 };
        let v = k(col);
        if v == 0 && col == 1 {
            // no shifted keysym: letters shift to upper case, others stay
            let b = k(0);
            if (0x61..=0x7a).contains(&b) {
                return b - 0x20;
            }
            return b;
        }
        v
    }

    pub fn create_window(&self, w: u16, h: u16, bg: u32, override_redirect: bool, events: EventMask) -> Res<Window> {
        let win = self.conn.generate_id()?;
        let aux = CreateWindowAux::new()
            .background_pixel(if self.argb { 0 } else { bg })
            .border_pixel(0)
            .colormap(self.colormap)
            .override_redirect(if override_redirect { 1 } else { 0 })
            .save_under(if override_redirect { 1 } else { 0 })
            .event_mask(events);
        self.conn.create_window(self.depth, win, self.root, 0, 0, w.max(1), h.max(1), 0, WindowClass::INPUT_OUTPUT, self.visual, &aux)?;
        Ok(win)
    }

    pub fn set_background(&self, win: Window, bg: u32) -> Res<()> {
        self.conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().background_pixel(if self.argb { 0 } else { bg }))?;
        Ok(())
    }

    /// Copy a cairo ARGB32 image (premultiplied, the same layout X uses for depth 32/24 ZPixmap
    /// on little-endian servers) into the window, in strips that fit the request size limit.
    pub fn put_image(&self, win: Window, gc: Gcontext, data: &[u8], w: u16, h: u16, stride: usize) -> Res<()> {
        if w == 0 || h == 0 {
            return Ok(());
        }
        let rows_per = ((self.max_req.saturating_sub(64)) / stride.max(1)).max(1);
        let mut y = 0usize;
        while y < h as usize {
            let n = rows_per.min(h as usize - y);
            let chunk = &data[y * stride..(y + n) * stride];
            self.conn.put_image(ImageFormat::Z_PIXMAP, win, gc, w, n as u16, 0, y as i16, 0, self.depth, chunk)?;
            y += n;
        }
        Ok(())
    }

    /// Upload the part (x, y, w, h) of a 32-bit image whose rows are `stride` bytes apart.
    pub fn put_image_part(&self, win: Window, gc: Gcontext, data: &[u8], stride: usize, (x, y, w, h): (usize, usize, usize, usize)) -> Res<()> {
        if w == 0 || h == 0 {
            return Ok(());
        }
        let row = w * 4;
        let rows_per = (self.max_req.saturating_sub(64) / row).max(1).min(h);
        let mut buf = Vec::with_capacity(rows_per * row);
        let mut done = 0usize;
        while done < h {
            let n = rows_per.min(h - done);
            buf.clear();
            for r in y + done..y + done + n {
                let s = r * stride + x * 4;
                buf.extend_from_slice(data.get(s..s + row).ok_or("put_image_part: out of bounds")?);
            }
            self.conn.put_image(ImageFormat::Z_PIXMAP, win, gc, w as u16, n as u16, x as i16, (y + done) as i16, 0, self.depth, &buf)?;
            done += n;
        }
        Ok(())
    }

    /// Set the window's shape from a coverage mask (one byte per pixel, nonzero = inside).
    /// kind: bounding (no compositor) or input (compositor: drawing is already transparent).
    pub fn shape_from_mask(&self, win: Window, mask: &[u8], w: usize, h: usize, stride: usize, full: bool) -> Res<()> {
        if !self.have_shape {
            return Ok(());
        }
        let kind = if self.argb { shape::SK::INPUT } else { shape::SK::BOUNDING };
        if full {
            self.conn.shape_mask(shape::SO::SET, kind, win, 0, 0, x11rb::NONE)?;
            return Ok(());
        }
        let mut rects = Vec::new();
        for y in 0..h {
            let row = &mask[y * stride..y * stride + w];
            let mut x = 0;
            while x < w {
                if row[x] == 0 {
                    x += 1;
                    continue;
                }
                let s = x;
                while x < w && row[x] != 0 {
                    x += 1;
                }
                rects.push(Rectangle { x: s as i16, y: y as i16, width: (x - s) as u16, height: 1 });
            }
        }
        // merge identical runs on consecutive rows into taller rectangles
        rects.sort_by_key(|r| (r.x, r.width, r.y));
        let mut merged: Vec<Rectangle> = Vec::with_capacity(rects.len());
        for r in rects {
            if let Some(m) = merged.last_mut() {
                if m.x == r.x && m.width == r.width && m.y + m.height as i16 == r.y {
                    m.height += 1;
                    continue;
                }
            }
            merged.push(r);
        }
        self.conn.shape_rectangles(shape::SO::SET, kind, ClipOrdering::UNSORTED, win, 0, 0, &merged)?;
        Ok(())
    }

    pub fn set_title_and_class(&self, win: Window, title: &str, instance: &str, class: &str) -> Res<()> {
        let a = &self.atoms;
        self.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes())?;
        self.conn.change_property8(PropMode::REPLACE, win, a._NET_WM_NAME, a.UTF8_STRING, title.as_bytes())?;
        let mut wc = Vec::new();
        wc.extend_from_slice(instance.as_bytes());
        wc.push(0);
        wc.extend_from_slice(class.as_bytes());
        wc.push(0);
        self.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, &wc)?;
        Ok(())
    }

    pub fn set_size_hints(&self, win: Window, x: i32, y: i32, w: i32, h: i32) -> Res<()> {
        let hints = x11rb::properties::WmSizeHints {
            position: Some((x11rb::properties::WmSizeHintsSpecification::UserSpecified, x, y)),
            min_size: Some((w, h)),
            max_size: Some((w, h)),
            ..Default::default()
        };
        hints.set_normal_hints(&self.conn, win)?;
        Ok(())
    }

    /// Monitor rectangle under the pointer (falls back to the primary, then the whole screen).
    pub fn monitor_under_pointer(&self) -> (i32, i32, i32, i32) {
        let s = &self.conn.setup().roots[self.screen];
        let mut r = (0, 0, s.width_in_pixels as i32, s.height_in_pixels as i32);
        let (px, py) = match self.conn.query_pointer(self.root).ok().and_then(|c| c.reply().ok()) {
            Some(p) => (p.root_x as i32, p.root_y as i32),
            None => (r.2 / 2, r.3 / 2),
        };
        if let Some(m) = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok()) {
            let mut pick = None;
            for mon in &m.monitors {
                let (x, y, w, h) = (mon.x as i32, mon.y as i32, mon.width as i32, mon.height as i32);
                if px >= x && px < x + w && py >= y && py < y + h {
                    pick = Some((x, y, w, h));
                }
                if pick.is_none() && mon.primary {
                    pick = Some((x, y, w, h));
                }
            }
            if let Some(p) = pick.or(m.monitors.first().map(|mon| (mon.x as i32, mon.y as i32, mon.width as i32, mon.height as i32))) {
                r = p;
            }
        }
        r
    }

    pub fn send_client_message(&self, dest: Window, win: Window, ty: Atom, data: [u32; 5], mask: EventMask) -> Res<()> {
        let ev = ClientMessageEvent::new(32, win, ty, data);
        self.conn.send_event(false, dest, mask, ev)?;
        Ok(())
    }
}

/// Font DPI and antialiasing from the Xft resources (same as qnote).
pub fn read_xresources(x: &X, fo: &mut cairo::FontOptions) -> f64 {
    let mut dpi = 96.0;
    let Ok(db) = x11rb::resource_manager::new_from_default(&x.conn) else { return dpi };
    if let Some(d) = db.get_string("Xft.dpi", "Xft.Dpi").and_then(|s| s.trim().parse::<f64>().ok()) {
        if d > 30.0 && d < 1000.0 {
            dpi = d;
        }
    }
    if let Some(a) = db.get_string("Xft.antialias", "Xft.Antialias") {
        fo.set_antialias(if a.trim() == "0" || a.trim() == "false" { cairo::Antialias::None } else { cairo::Antialias::Gray });
    }
    if let Some(s) = db.get_string("Xft.rgba", "Xft.Rgba") {
        let o = match s.trim() {
            "rgb" => Some(cairo::SubpixelOrder::Rgb),
            "bgr" => Some(cairo::SubpixelOrder::Bgr),
            "vrgb" => Some(cairo::SubpixelOrder::Vrgb),
            "vbgr" => Some(cairo::SubpixelOrder::Vbgr),
            _ => None,
        };
        if let Some(o) = o {
            fo.set_antialias(cairo::Antialias::Subpixel);
            fo.set_subpixel_order(o);
        }
    }
    if let Some(s) = db.get_string("Xft.hintstyle", "Xft.Hintstyle") {
        fo.set_hint_style(match s.trim() {
            "hintnone" => cairo::HintStyle::None,
            "hintslight" => cairo::HintStyle::Slight,
            "hintmedium" => cairo::HintStyle::Medium,
            "hintfull" => cairo::HintStyle::Full,
            _ => cairo::HintStyle::Default,
        });
    }
    dpi
}

/// X keysym -> char, for typing into the folder field (Latin-1 and Unicode keysyms).
pub fn keysym_char(ks: u32) -> Option<char> {
    match ks {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(ks),
        0x0100_0100..=0x0110_ffff => char::from_u32(ks - 0x0100_0000),
        _ => None,
    }
}

pub fn keysym_from_name(name: &str) -> Option<u32> {
    let n = name.trim();
    if n.chars().count() == 1 {
        let c = n.chars().next()?.to_ascii_lowercase();
        if c.is_ascii_graphic() {
            return Some(c as u32);
        }
    }
    let l = n.to_ascii_lowercase();
    if let Some(f) = l.strip_prefix('f') {
        if let Ok(k) = f.parse::<u32>() {
            if (1..=24).contains(&k) {
                return Some(0xffbe + k - 1);
            }
        }
    }
    Some(match l.as_str() {
        "escape" | "esc" => 0xff1b,
        "tab" => 0xff09,
        "return" | "enter" => 0xff0d,
        "kp_enter" => 0xff8d,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" | "ins" => 0xff63,
        "home" => 0xff50,
        "end" => 0xff57,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "page_up" | "prior" => 0xff55,
        "page_down" | "next" => 0xff56,
        "space" => 0x20,
        "plus" => 0x2b,
        "minus" => 0x2d,
        "comma" => 0x2c,
        "period" => 0x2e,
        "slash" => 0x2f,
        _ => return None,
    })
}
