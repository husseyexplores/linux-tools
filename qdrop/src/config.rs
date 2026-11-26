// Config file (~/.config/qdrop/config) and the Omarchy theme colors. Same format as qnote/qcalc:
// `key = value` lines, `#` comments, unknown keys ignored.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Config {
    // Look
    pub font: String,
    pub width: f64,   // px at 96 dpi
    pub qr_size: f64, // px at 96 dpi
    pub max_rows: usize,
    // Layout (px at 96 dpi)
    pub radius: f64,
    pub window_radius: f64,
    pub window_padding: f64,
    pub row_gap: f64,
    pub box_padding_x: f64,
    pub box_padding_y: f64,
    pub border_width: f64,
    pub window_border: f64,
    // Behavior
    pub pinned: bool,
    pub close_button: bool,
    pub pin_button: bool,
    pub context_menu: bool,
    pub omarchy_theme: bool,
    pub notify: bool,
    pub copy_received_text: bool,
    // Network
    pub port: u16, // 0 = any free port
    pub interface: String,
    pub idle_timeout: u64, // seconds without a transfer before qdrop hides (0 = never)
    pub close_after_transfer: bool,
    pub qr_uppercase: bool,
    pub save_dir: PathBuf,
    pub max_upload: u64, // bytes per file
    pub max_text: usize, // bytes of text (paste, phone text)
    pub keys: Vec<(String, String)>,
    // Colors
    pub bg: u32,
    pub field: u32,
    pub border: u32,
    /// window border while qdrop has keyboard focus
    pub border_focused: u32,
    pub fg: u32,
    pub dim: u32,
    pub accent: u32,
    pub sel: u32,
    pub error: u32,
    pub warn: u32,
    pub ok: u32,
}

pub fn home() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => PathBuf::from("/tmp"),
    }
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

pub fn config_path() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("qdrop/config")
}

/// Private folder for clipboard images that are shared ($XDG_RUNTIME_DIR is a per-user tmpfs).
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(v) if Path::new(&v).is_absolute() => PathBuf::from(v).join("qdrop"),
        _ => xdg("XDG_CACHE_HOME", ".cache").join("qdrop"),
    }
}

pub fn default_save_dir() -> PathBuf {
    home().join("Downloads/qdrop")
}

impl Default for Config {
    fn default() -> Self {
        Config {
            font: "Sans 10".into(),
            width: 380.0,
            qr_size: 240.0,
            max_rows: 6,
            radius: 0.0,
            window_radius: 0.0,
            window_padding: 6.0,
            row_gap: 6.0,
            box_padding_x: 12.0,
            box_padding_y: 9.0,
            border_width: 1.0,
            window_border: 1.0,
            pinned: true,
            close_button: true,
            pin_button: true,
            context_menu: true,
            omarchy_theme: false,
            notify: true,
            copy_received_text: true,
            port: 28317,
            interface: String::new(),
            idle_timeout: 300,
            close_after_transfer: false,
            qr_uppercase: true,
            save_dir: default_save_dir(),
            max_upload: 8 << 30,
            max_text: 1 << 20,
            keys: Vec::new(),
            bg: 0x1b1d23,
            field: 0x262931,
            border: 0x3a3f4b,
            border_focused: 0x4a5872,
            fg: 0xe8e8ea,
            dim: 0x8b919c,
            accent: 0x4e5c72,
            sel: 0x2f4f7f,
            error: 0xe0707a,
            warn: 0xe5c07b,
            ok: 0x8fbf7f,
        }
    }
}

pub fn read_limited(path: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut s = String::new();
    f.take(limit).read_to_string(&mut s).ok()?;
    Some(s)
}

fn parse_bool(v: &str) -> bool {
    matches!(v, "true" | "1" | "yes" | "on")
}

pub fn parse_color(v: &str) -> Option<u32> {
    let s = v.strip_prefix('#').unwrap_or(v);
    if s.len() != 6 {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// Blend two colors: t = 0 gives a, t = 1 gives b.
pub fn mix(a: u32, b: u32, t: f64) -> u32 {
    let mut out = 0;
    for sh in [0, 8, 16] {
        let ca = ((a >> sh) & 0xff) as f64;
        let cb = ((b >> sh) & 0xff) as f64;
        out |= ((ca + (cb - ca) * t + 0.5) as u32) << sh;
    }
    out
}

/// "~/x" -> $HOME/x. Anything that isn't absolute afterwards is rejected.
pub fn expand_path(v: &str) -> Option<PathBuf> {
    let p = if v == "~" {
        home()
    } else if let Some(rest) = v.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(v)
    };
    if p.is_absolute() {
        Some(p)
    } else {
        None
    }
}

/// Folder that holds the current Omarchy theme.
pub fn omarchy_current_dir() -> PathBuf {
    let state = xdg("XDG_STATE_HOME", ".local/state").join("omarchy/current");
    let old = home().join(".config/omarchy/current"); // older Omarchy
    if !state.exists() && old.exists() {
        return old;
    }
    state
}

fn apply_omarchy_theme(c: &mut Config) {
    let Some(text) = read_limited(&omarchy_current_dir().join("theme/colors.toml"), 1 << 20) else { return };
    let mut t = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let mut v = v.trim();
        if v.len() >= 2 && (v.starts_with('"') || v.starts_with('\'')) && v.ends_with(&v[..1]) {
            v = &v[1..v.len() - 1];
        }
        if let Some(col) = parse_color(v) {
            t.insert(k.trim().to_string(), col);
        }
    }
    let (Some(&bg), Some(&fg)) = (t.get("background"), t.get("foreground")) else { return };
    let get = |k: &str, f: u32| t.get(k).copied().unwrap_or(f);
    c.bg = bg;
    c.fg = fg;
    c.field = get("lighter_background", mix(bg, fg, 0.06));
    c.border = get("muted", mix(bg, fg, 0.25));
    c.dim = mix(fg, bg, 0.4);
    c.accent = get("accent", get("blue", c.accent));
    c.sel = get("selection", mix(bg, c.accent, 0.3));
    c.border_focused = c.accent;
    c.error = get("red", c.error);
    c.warn = get("yellow", c.warn);
    c.ok = get("green", c.ok);
}

pub fn load() -> Config {
    let mut c = Config::default();
    if let Some(text) = read_limited(&config_path(), 1 << 20) {
        parse_into(&mut c, &text);
    }
    if c.omarchy_theme {
        apply_omarchy_theme(&mut c);
    }
    c
}

/// A value with its trailing comment removed: "# " at the start, or whitespace before '#'
/// (so colors like #aabbcc stay intact).
fn strip_value(v: &str) -> &str {
    let v = v.trim();
    if v == "#" || v.starts_with("# ") {
        return "";
    }
    let b = v.as_bytes();
    for i in 1..b.len() {
        if b[i] == b'#' && (b[i - 1] == b' ' || b[i - 1] == b'\t') {
            return v[..i].trim();
        }
    }
    v
}

fn parse_size(v: &str) -> Option<u64> {
    let v = v.trim();
    let (num, mul) = match v.as_bytes().last()? {
        b'K' | b'k' => (&v[..v.len() - 1], 1u64 << 10),
        b'M' | b'm' => (&v[..v.len() - 1], 1 << 20),
        b'G' | b'g' => (&v[..v.len() - 1], 1 << 30),
        b'T' | b't' => (&v[..v.len() - 1], 1 << 40),
        _ => (v, 1),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(mul)
}

pub fn parse_into(c: &mut Config, text: &str) {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        let mut v = strip_value(v);
        if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
            v = &v[1..v.len() - 1];
        }
        if v.is_empty() && !k.starts_with("key_") {
            continue;
        }
        let num = |out: &mut f64, lo: f64, hi: f64| {
            if let Ok(d) = v.parse::<f64>() {
                if d.is_finite() {
                    *out = d.clamp(lo, hi);
                }
            }
        };
        let col = |out: &mut u32| {
            if let Some(x) = parse_color(v) {
                *out = x;
            }
        };
        match k {
            _ if k.starts_with("key_") => c.keys.push((k[4..].to_string(), v.to_string())),
            "font" => c.font = v.to_string(),
            "width" => num(&mut c.width, 280.0, 2000.0),
            "qr_size" => num(&mut c.qr_size, 120.0, 1200.0),
            "max_rows" => {
                if let Ok(n) = v.parse::<usize>() {
                    c.max_rows = n.clamp(1, 50)
                }
            }
            "radius" => num(&mut c.radius, 0.0, 200.0),
            "window_radius" => num(&mut c.window_radius, 0.0, 200.0),
            "window_padding" => num(&mut c.window_padding, 0.0, 200.0),
            "row_gap" => num(&mut c.row_gap, 0.0, 200.0),
            "box_padding_x" => num(&mut c.box_padding_x, 0.0, 200.0),
            "box_padding_y" => num(&mut c.box_padding_y, 0.0, 200.0),
            "border_width" => num(&mut c.border_width, 0.0, 20.0),
            "window_border" => num(&mut c.window_border, 0.0, 20.0),
            "pinned" => c.pinned = parse_bool(v),
            "close_button" => c.close_button = parse_bool(v),
            "pin_button" => c.pin_button = parse_bool(v),
            "context_menu" => c.context_menu = parse_bool(v),
            "omarchy_theme" => c.omarchy_theme = parse_bool(v),
            "notify" => c.notify = parse_bool(v),
            "copy_received_text" => c.copy_received_text = parse_bool(v),
            "port" => {
                if let Ok(p) = v.parse::<u16>() {
                    c.port = p
                }
            }
            "interface" => c.interface = if v == "auto" { String::new() } else { v.to_string() },
            "idle_timeout" => {
                if let Ok(s) = v.parse::<u64>() {
                    c.idle_timeout = s.min(7 * 24 * 3600)
                }
            }
            "close_after_transfer" => c.close_after_transfer = parse_bool(v),
            "qr_uppercase" => c.qr_uppercase = parse_bool(v),
            "save_dir" => {
                if let Some(p) = expand_path(v) {
                    c.save_dir = p
                }
            }
            "max_upload" => {
                if let Some(n) = parse_size(v) {
                    c.max_upload = n.max(1)
                }
            }
            "max_text" => {
                if let Some(n) = parse_size(v) {
                    c.max_text = n.clamp(1024, 16 << 20) as usize
                }
            }
            "color_bg" => col(&mut c.bg),
            "color_field" => col(&mut c.field),
            "color_border" => col(&mut c.border),
            "color_border_focused" => col(&mut c.border_focused),
            "color_text" => col(&mut c.fg),
            "color_muted" => col(&mut c.dim),
            "color_accent" => col(&mut c.accent),
            "color_selection" => col(&mut c.sel),
            "color_error" => col(&mut c.error),
            "color_warning" => col(&mut c.warn),
            "color_ok" => col(&mut c.ok),
            _ => {}
        }
    }
}

/// Show a path with $HOME as "~".
pub fn tilde(p: &Path) -> String {
    let h = home();
    match p.strip_prefix(&h) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// Write `save_dir = ...` into the config file: replace an existing (uncommented) line, or append
/// one. Atomic (temp file + rename). If the config is a symlink (stow), the file it points to is
/// rewritten, so the link stays.
pub fn store_save_dir(dir: &Path) -> std::io::Result<()> {
    let path = config_path();
    let target = std::fs::canonicalize(&path).unwrap_or(path.clone());
    let old = read_limited(&target, 1 << 20).unwrap_or_default();
    let shown = tilde(dir);
    if shown.contains('\n') || shown.contains('#') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "path can't hold # or a newline"));
    }
    let line = format!("save_dir = {shown}");
    let mut out = String::with_capacity(old.len() + line.len() + 2);
    let mut done = false;
    for l in old.lines() {
        let t = l.trim_start();
        if !done && t.starts_with("save_dir") && t[8..].trim_start().starts_with('=') {
            out.push_str(&line);
            done = true;
        } else {
            out.push_str(l);
        }
        out.push('\n');
    }
    if !done {
        out.push_str(&line);
        out.push('\n');
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("qdrop-tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_values_and_comments() {
        let mut c = Config::default();
        parse_into(
            &mut c,
            "port = 0\ncolor_bg = #102030  # bg\nmax_upload = 2G\nsave_dir = /srv/in\nidle_timeout = 60 # x\n",
        );
        assert_eq!(c.port, 0);
        assert_eq!(c.bg, 0x102030);
        assert_eq!(c.max_upload, 2 << 30);
        assert_eq!(c.save_dir, PathBuf::from("/srv/in"));
        assert_eq!(c.idle_timeout, 60);
    }

    #[test]
    fn shipped_config_matches_defaults() {
        let mut c = Config::default();
        parse_into(&mut c, include_str!("../config"));
        let d = Config::default();
        assert_eq!(format!("{c:?}"), format!("{d:?}"));
    }

    #[test]
    fn relative_save_dir_is_ignored() {
        let mut c = Config::default();
        parse_into(&mut c, "save_dir = relative/x\n");
        assert_eq!(c.save_dir, default_save_dir());
    }
}
