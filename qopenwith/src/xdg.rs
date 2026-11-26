//! Everything the XDG specs say decides "what opens what": desktop entries from every
//! applications directory, the mimeapps.list files in precedence order, and the resolution
//! of a type's default app. All parsed in-process, so the picture is ready in milliseconds.

use crate::mime::Mime;
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|s| !s.is_empty())
}

pub struct Env {
    pub home: PathBuf,
    pub config_home: PathBuf,
    pub config_dirs: Vec<PathBuf>,
    pub data_home: PathBuf,
    pub data_dirs: Vec<PathBuf>,
    pub state_home: PathBuf,
    /// XDG_CURRENT_DESKTOP as set ("XFCE", "Hyprland", "ubuntu:GNOME").
    pub desktop: String,
    /// Its parts, lowercased: the prefixes of `<desktop>-mimeapps.list`.
    pub desktops: Vec<String>,
    pub locale: Vec<String>,
    pub path: Vec<PathBuf>,
}

impl Env {
    pub fn from_env() -> Env {
        let home = PathBuf::from(var("HOME").unwrap_or_else(|| "/".into()));
        // Per the base directory spec, relative paths in these variables are ignored.
        let one = |k: &str, d: &str| var(k).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(d));
        let list = |k: &str, d: &str| {
            let mut v: Vec<PathBuf> = vec![];
            for p in var(k).unwrap_or_else(|| d.into()).split(':').map(PathBuf::from) {
                if p.is_absolute() && !v.contains(&p) {
                    v.push(p);
                }
            }
            v
        };
        let desktop = var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        Env {
            config_home: one("XDG_CONFIG_HOME", ".config"),
            config_dirs: list("XDG_CONFIG_DIRS", "/etc/xdg"),
            data_home: one("XDG_DATA_HOME", ".local/share"),
            data_dirs: list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
            state_home: one("XDG_STATE_HOME", ".local/state"),
            desktops: desktop.split(':').filter(|s| !s.is_empty()).map(|s| s.to_lowercase()).collect(),
            desktop,
            locale: locale_keys(),
            path: std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect(),
            home,
        }
    }

    pub fn is(&self, d: &str) -> bool {
        self.desktops.iter().any(|x| x == d)
    }

    /// `~/…` for paths under home.
    pub fn short(&self, p: &Path) -> String {
        match p.strip_prefix(&self.home) {
            Ok(r) if self.home != Path::new("/") => format!("~/{}", r.display()),
            _ => p.display().to_string(),
        }
    }

    /// The one file qopenwith writes defaults to.
    pub fn target(&self) -> PathBuf {
        self.config_home.join("mimeapps.list")
    }
}

/// Locale suffixes for `Name[xx]`, most specific first (Desktop Entry spec).
fn locale_keys() -> Vec<String> {
    let l = var("LC_ALL").or_else(|| var("LC_MESSAGES")).or_else(|| var("LANG")).unwrap_or_default();
    if l.is_empty() || l == "C" || l == "POSIX" || l.starts_with("C.") {
        return vec![];
    }
    let (l, md) = match l.split_once('@') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (l, None),
    };
    let l = l.split('.').next().unwrap_or("").to_string();
    let (lang, country) = match l.split_once('_') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (l, None),
    };
    let mut v = vec![];
    if let (Some(c), Some(m)) = (&country, &md) {
        v.push(format!("{lang}_{c}@{m}"));
    }
    if let Some(c) = &country {
        v.push(format!("{lang}_{c}"));
    }
    if let Some(m) = &md {
        v.push(format!("{lang}@{m}"));
    }
    v.push(lang);
    v
}

// ---------------------------------------------------------------- desktop entries

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DirKind {
    User,
    System,
    Flatpak,
    FlatpakUser,
    Snap,
}

impl DirKind {
    pub fn tag(self) -> &'static str {
        match self {
            DirKind::User => "local",
            DirKind::System => "",
            DirKind::Flatpak => "flatpak",
            DirKind::FlatpakUser => "flatpak",
            DirKind::Snap => "snap",
        }
    }
}

pub struct DirFile {
    pub id: String,
    /// MimeType= exactly as written (what update-desktop-database puts in the cache).
    pub mime: Vec<String>,
    /// Types in any *MimeType= key (X-XFCE-MimeType…): xdg-mime's last resort greps for them.
    loose: Vec<String>,
    pref: i64,
}

pub struct AppDir {
    pub path: PathBuf,
    pub kind: DirKind,
    /// False for Flatpak/Snap dirs that exist but are missing from XDG_DATA_DIRS.
    pub in_env: bool,
    pub files: Vec<DirFile>,
    /// mimeinfo.cache, keys as written.
    pub cache: Option<HashMap<String, Vec<String>>>,
    /// mimeinfo.cache as GLib reads it: keys unaliased, apps in file order. GLib takes a
    /// dir's associations only from here, never from MimeType= directly.
    pub assoc: HashMap<String, Vec<String>>,
}

pub struct App {
    pub id: String,
    pub path: PathBuf,
    pub dir: usize,
    pub name: String,
    pub exec: String,
    pub program: String,
    /// MimeType=, canonicalized.
    pub mime: Vec<String>,
    pub is_app: bool,
    pub hidden: bool,
    pub no_display: bool,
    pub try_exec_ok: bool,
    pub exec_ok: bool,
}

impl App {
    /// Usable as a handler. GLib and xdg-utils both skip Hidden entries, a failed
    /// TryExec, and an Exec program that isn't there.
    pub fn installed(&self) -> bool {
        self.is_app && !self.hidden && self.try_exec_ok && self.exec_ok
    }
    /// Meant to be installed, but its program is gone: skipped like an uninstalled app.
    pub fn broken(&self) -> bool {
        self.is_app && !self.hidden && self.try_exec_ok && !self.exec_ok
    }
}

/// [Desktop Entry] keys only; values with the spec's string escapes undone.
fn parse_entry(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let mut inside = false;
    for l in text.lines() {
        let l = l.trim_start();
        if l.starts_with('[') {
            if inside {
                break;
            }
            inside = l.trim_end() == "[Desktop Entry]";
            continue;
        }
        if !inside || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            m.entry(k.trim().to_string()).or_insert_with(|| unescape(v.trim()));
        }
    }
    m
}

fn unescape(v: &str) -> String {
    if !v.contains('\\') {
        return v.to_string();
    }
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn list_val(v: &str) -> Vec<String> {
    v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// The program an Exec= line runs: its first word, past `env VAR=…`.
pub fn exec_program(exec: &str) -> String {
    let mut toks = vec![];
    let mut cur = String::new();
    let (mut inq, mut quoted) = (false, false);
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        if inq {
            match c {
                '"' => inq = false,
                '\\' => cur.extend(it.next()),
                _ => cur.push(c),
            }
        } else {
            match c {
                '"' => {
                    inq = true;
                    quoted = true;
                }
                ' ' | '\t' => {
                    if quoted || !cur.is_empty() {
                        toks.push(std::mem::take(&mut cur));
                        quoted = false;
                    }
                }
                _ => cur.push(c),
            }
        }
        if toks.len() > 8 {
            break;
        }
    }
    if quoted || !cur.is_empty() {
        toks.push(cur);
    }
    let mut it = toks.into_iter().peekable();
    if it.peek().is_some_and(|t| t == "env" || t.ends_with("/env")) {
        it.next();
        while it.peek().is_some_and(|t| t.contains('=') || t.starts_with('-')) {
            it.next();
        }
    }
    it.next().unwrap_or_default()
}

fn is_exec(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

struct Which<'a> {
    path: &'a [PathBuf],
    cache: HashMap<String, bool>,
}

impl Which<'_> {
    fn ok(&mut self, prog: &str) -> bool {
        if prog.is_empty() {
            return false;
        }
        if let Some(&b) = self.cache.get(prog) {
            return b;
        }
        let b = if prog.contains('/') { is_exec(Path::new(prog)) } else { self.path.iter().any(|d| is_exec(&d.join(prog))) };
        self.cache.insert(prog.to_string(), b);
        b
    }
}

fn scan(root: &Path, prefix: &str, depth: u8, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(root) else { return };
    let mut ents: Vec<_> = rd.flatten().collect();
    ents.sort_by_key(|e| e.file_name());
    for e in ents {
        let name = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        if name.ends_with(".desktop") {
            if p.is_file() {
                out.push((format!("{prefix}{name}"), p));
            }
        } else if depth < 3 && !name.starts_with('.') && p.is_dir() {
            scan(&p, &format!("{prefix}{name}-"), depth + 1, out);
        }
    }
}

/// mimeinfo.cache as written, plus GLib's view of it (keys unaliased, in file order).
fn read_cache(p: &Path, mime: &Mime) -> (Option<HashMap<String, Vec<String>>>, HashMap<String, Vec<String>>) {
    let Ok(s) = fs::read_to_string(p) else { return (None, HashMap::new()) };
    let mut raw = HashMap::new();
    let mut assoc: HashMap<String, Vec<String>> = HashMap::new();
    let mut inside = false;
    for l in s.lines() {
        if l.starts_with('[') {
            inside = l.trim() == "[MIME Cache]";
        } else if inside {
            if let Some((k, v)) = l.split_once('=') {
                let apps = list_val(v);
                let e = assoc.entry(mime.canon(k.trim())).or_default();
                for a in &apps {
                    if !e.contains(a) {
                        e.push(a.clone());
                    }
                }
                raw.entry(k.trim().to_string()).or_insert(apps);
            }
        }
    }
    (Some(raw), assoc)
}

// ---------------------------------------------------------------- mimeapps.list

pub const DEFAULT: usize = 0;
pub const ADDED: usize = 1;
pub const REMOVED: usize = 2;
pub const SECTIONS: [&str; 3] = ["Default Applications", "Added Associations", "Removed Associations"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListKind {
    /// In XDG_CONFIG_HOME: yours.
    User,
    /// In XDG_CONFIG_DIRS (/etc/xdg): set by the distro or an admin.
    System,
    /// In XDG_DATA_HOME/applications: yours, but a deprecated location.
    UserData,
    /// In XDG_DATA_DIRS/applications: shipped by the distro (Omarchy, Ubuntu, Fedora…).
    SystemData,
}

pub struct Entry {
    pub key: String,
    pub apps: Vec<String>,
    pub line: usize,
}

pub struct ListFile {
    pub path: PathBuf,
    pub kind: ListKind,
    /// The desktop of a `<desktop>-mimeapps.list`.
    pub desktop: Option<String>,
    /// Per section, keyed by canonical type. Duplicate keys: the last wins, as in GLib.
    pub sec: [HashMap<String, Entry>; 3],
    /// For xdg-mime's view: the first line of each key in [Default Applications], as written.
    pub first_default: HashMap<String, Vec<String>>,
    /// (section, key, line numbers) for keys written more than once.
    pub dups: Vec<(usize, String, Vec<usize>)>,
}

fn parse_list(path: PathBuf, kind: ListKind, desktop: Option<String>, text: &str, mime: &Mime) -> ListFile {
    let mut f = ListFile { path, kind, desktop, sec: Default::default(), first_default: HashMap::new(), dups: vec![] };
    let mut cur: Option<usize> = None;
    let mut lines_of: HashMap<(usize, String), Vec<usize>> = HashMap::new();
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            cur = SECTIONS.iter().position(|s| t == format!("[{s}]"));
            continue;
        }
        let (Some(s), Some((k, v))) = (cur, t.split_once('=')) else { continue };
        let k = k.trim();
        let apps = list_val(v);
        if s == DEFAULT && l.starts_with(&format!("{k}=")) {
            f.first_default.entry(k.to_string()).or_insert_with(|| apps.clone());
        }
        let c = mime.canon(k);
        lines_of.entry((s, c.clone())).or_default().push(i + 1);
        f.sec[s].insert(c, Entry { key: k.to_string(), apps, line: i + 1 });
    }
    let mut d: Vec<_> = lines_of.into_iter().filter(|(_, v)| v.len() > 1).map(|((s, k), v)| (s, k, v)).collect();
    d.sort();
    f.dups = d;
    f
}

// ---------------------------------------------------------------- categories

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Hash)]
pub enum Cat {
    Documents,
    Images,
    Video,
    Audio,
    Archives,
    Web,
    Text,
    Folders,
    Other,
}

pub const CATS: [Cat; 9] = [Cat::Documents, Cat::Images, Cat::Video, Cat::Audio, Cat::Archives, Cat::Web, Cat::Text, Cat::Folders, Cat::Other];

impl Cat {
    pub fn name(self) -> &'static str {
        match self {
            Cat::Documents => "documents",
            Cat::Images => "images",
            Cat::Video => "video",
            Cat::Audio => "audio",
            Cat::Archives => "archives",
            Cat::Web => "web",
            Cat::Text => "text",
            Cat::Folders => "folders",
            Cat::Other => "other",
        }
    }
    pub fn parse(s: &str) -> Option<Cat> {
        let s = s.to_lowercase();
        CATS.into_iter().find(|c| c.name().starts_with(&s) || (s == "urls" && *c == Cat::Web) || (s == "code" && *c == Cat::Text))
    }
}

const ARCHIVES: &[&str] = &[
    "zip", "x-zip", "x-zip-compressed", "x-tar", "x-gtar", "gzip", "x-gzip", "x-bzip", "x-bzip2", "x-bzip3", "x-xz", "x-lzma",
    "x-lz4", "x-lzip", "x-lzop", "zstd", "x-zstd", "x-7z-compressed", "x-rar", "vnd.rar", "x-rar-compressed", "x-cpio",
    "x-ar", "x-archive", "x-arj", "x-lha", "x-lzh-compressed", "x-compress", "x-cd-image", "x-iso9660-image", "vnd.efi.iso",
    "x-deb", "vnd.debian.binary-package", "x-rpm", "x-source-rpm", "x-xar", "x-cab", "vnd.ms-cab-compressed", "x-ace",
    "x-alz", "x-stuffit", "x-zoo", "x-lrzip", "x-apple-diskimage", "x-java-archive", "java-archive", "x-squashfs-image",
    "x-arc", "x-tzo", "x-lhz", "x-rzip", "x-par2", "x-chrome-extension", "x-xpinstall", "x-msi", "x-ms-wim",
];

const DOC_PREFIXES: &[&str] = &[
    "vnd.oasis.opendocument.", "vnd.openxmlformats-officedocument.", "vnd.ms-word", "vnd.ms-excel", "vnd.ms-powerpoint",
    "vnd.sun.xml.", "vnd.stardivision.", "vnd.comicbook", "x-cb", "vnd.lotus-", "vnd.apple.", "x-iwork-", "vnd.amazon.",
    "x-fictionbook", "vnd.wordperfect", "x-abiword", "x-kword", "x-kspread", "x-kpresenter", "x-gnumeric",
];

const DOCS: &[&str] = &[
    "pdf", "x-pdf", "postscript", "x-dvi", "epub+zip", "x-mobipocket-ebook", "msword", "rtf", "vnd.visio", "vnd.ms-publisher",
    "vnd.ms-xpsdocument", "oxps", "x-mswrite", "x-xpsdocument", "x-ms-reader", "x-zip-compressed-fb2", "x-mspublisher",
    "vnd.ms-works", "x-mswrite", "x-starcalc", "x-starwriter", "x-gzpostscript", "x-bzpdf", "x-gzpdf", "x-xzpdf", "x-ext-cbz",
];

const CODE: &[&str] = &[
    "json", "javascript", "x-javascript", "ecmascript", "xml", "x-yaml", "yaml", "toml", "x-toml", "sql", "x-sql",
    "x-shellscript", "x-sh", "x-csh", "x-perl", "x-ruby", "x-php", "x-desktop", "x-subrip", "x-awk", "x-m4", "x-troff",
    "x-troff-man", "x-wine-extension-ini", "x-gettext-translation", "x-ipynb+json", "x-lua", "x-tcl", "x-zerosize",
    "x-trash", "typescript", "x-typescript", "x-python", "x-python3", "x-gdscript", "geo+json", "ld+json", "schema+json",
];

pub fn cat_of(t: &str) -> Cat {
    let (top, sub) = t.split_once('/').unwrap_or((t, ""));
    match top {
        "x-scheme-handler" => return Cat::Web,
        "inode" => return if sub == "directory" || sub == "mount-point" { Cat::Folders } else { Cat::Other },
        "image" if sub == "vnd.djvu" || sub == "x-djvu" || sub == "vnd.djvu+multipage" => return Cat::Documents,
        "image" => return Cat::Images,
        "video" => return Cat::Video,
        "audio" => return Cat::Audio,
        _ => {}
    }
    if t == "text/html" || t == "application/xhtml+xml" || sub.starts_with("x-extension-htm") || sub.starts_with("x-extension-xht")
        || sub == "x-extension-shtml" || t == "application/x-mswinurl" || t == "text/x-uri"
    {
        return Cat::Web;
    }
    if t == "text/rtf" {
        return Cat::Documents;
    }
    if top == "application" {
        if DOCS.contains(&sub) || DOC_PREFIXES.iter().any(|p| sub.starts_with(p)) {
            return Cat::Documents;
        }
        if ARCHIVES.contains(&sub) || sub.ends_with("-compressed-tar") || sub.ends_with("-tar") || sub.contains("tar+") {
            return Cat::Archives;
        }
        if matches!(sub, "ogg" | "x-ogg" | "x-cue" | "x-flac") {
            return Cat::Audio;
        }
        if matches!(sub, "vnd.rn-realmedia" | "x-matroska" | "x-flash-video" | "mxf" | "vnd.apple.mpegurl" | "x-mpegurl" | "x-quicktime-media-link" | "x-shockwave-flash" | "sdp") {
            return Cat::Video;
        }
        if CODE.contains(&sub) || sub.ends_with("+json") || sub.ends_with("script") || (sub.ends_with("+xml") && sub != "xhtml+xml") || sub.starts_with("x-python") {
            return Cat::Text;
        }
    }
    if top == "text" {
        return Cat::Text;
    }
    Cat::Other
}

/// Types always listed, even with no app for them, so a gap is visible ("nothing opens .rar").
const COMMON: &[&str] = &[
    "application/pdf", "application/epub+zip", "application/vnd.oasis.opendocument.text",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "image/png", "image/jpeg", "image/gif",
    "image/webp", "image/svg+xml", "video/mp4", "video/x-matroska", "video/webm", "audio/mpeg", "audio/flac", "audio/ogg",
    "application/zip", "application/x-tar", "application/x-7z-compressed", "application/vnd.rar", "x-scheme-handler/http",
    "x-scheme-handler/https", "x-scheme-handler/mailto", "text/html", "text/plain", "text/markdown", "application/json",
    "inode/directory",
];

// ---------------------------------------------------------------- resolution

#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// [Default Applications] in lists[file] at line.
    Default { file: usize, line: usize },
    /// No default anywhere: the first association, from [Added Associations].
    Added { file: usize, line: usize },
    /// No default anywhere: the first app for it in dirs[dir]/mimeinfo.cache.
    Declared { dir: usize },
    Nothing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrKind {
    /// This entry decides.
    Win,
    /// The entry names an app that isn't installed: skipped.
    Missing,
    /// A lower-precedence file says otherwise: ignored.
    Lower,
}

#[derive(Clone, Debug)]
pub struct Tr {
    pub file: usize,
    pub line: usize,
    pub ty: String,
    pub app: String,
    pub kind: TrKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Src {
    Default,
    Added,
    /// From a dir's mimeinfo.cache (built from the apps' MimeType=).
    Declared,
    /// Lists the type in MimeType=, but its dir's mimeinfo.cache doesn't have it yet, so
    /// GLib programs don't offer it. Never picked as the default.
    Uncached,
}

#[derive(Clone, Debug)]
pub struct Cand {
    pub id: String,
    /// The parent type it handles, if it doesn't handle this type itself.
    pub via: Option<String>,
    pub src: Src,
}

#[derive(Clone, Debug)]
pub struct Res {
    pub default: Option<String>,
    /// The parent type the default came from (text/plain for text/x-python, say).
    pub via: Option<String>,
    pub why: Why,
    pub trace: Vec<Tr>,
    pub cands: Vec<Cand>,
    /// Removed in [Removed Associations]: (file, app).
    pub removed: Vec<(usize, String)>,
    /// What `xdg-mime query default` (and so xdg-open without a desktop) answers.
    pub xdg_mime: Option<String>,
}

pub struct TypeRow {
    pub name: String,
    pub cat: Cat,
    pub exts: String,
    pub res: Res,
}

pub struct XfceHelper {
    pub key: &'static str,
    pub value: String,
    pub name: String,
}

/// One step of GLib's lookup: the mimeapps.list files and the applications dir of one base dir.
struct Layer {
    lists: Vec<usize>,
    dir: Option<usize>,
}

pub struct Db {
    pub env: Env,
    pub mime: Mime,
    pub dirs: Vec<AppDir>,
    pub apps: Vec<App>,
    pub by_id: HashMap<String, usize>,
    /// Desktop files hidden by one with the same ID in a higher-precedence dir.
    pub shadowed: Vec<(String, PathBuf)>,
    pub lists: Vec<ListFile>,
    layers: Vec<Layer>,
    /// Dirs searched by xdg-mime (env only), as indices into dirs.
    env_dirs: Vec<usize>,
    pub types: Vec<TypeRow>,
    pub type_idx: HashMap<String, usize>,
    pub xfce: Vec<XfceHelper>,
    pub omarchy: bool,
}

impl Db {
    pub fn load(env: Env) -> Db {
        let mut mime_dirs = vec![env.data_home.join("mime")];
        mime_dirs.extend(env.data_dirs.iter().map(|d| d.join("mime")));
        let mime = Mime::load(mime_dirs, &env.locale);

        // Applications dirs, in precedence order, plus Flatpak and Snap exports even
        // when the session forgot to put them in XDG_DATA_DIRS.
        let mut bases: Vec<(PathBuf, bool)> = vec![(env.data_home.clone(), true)];
        bases.extend(env.data_dirs.iter().map(|d| (d.clone(), true)));
        for extra in [env.data_home.join("flatpak/exports/share"), PathBuf::from("/var/lib/flatpak/exports/share"), PathBuf::from("/var/lib/snapd/desktop")] {
            if !bases.iter().any(|(b, _)| *b == extra) && extra.join("applications").is_dir() {
                bases.push((extra, false));
            }
        }
        let flat_user = env.data_home.join("flatpak");
        let mut which = Which { path: &env.path, cache: HashMap::new() };
        let mut dirs = vec![];
        let mut apps: Vec<App> = vec![];
        let mut by_id = HashMap::new();
        let mut shadowed = vec![];
        for (i, (b, in_env)) in bases.iter().enumerate() {
            let path = b.join("applications");
            let kind = if i == 0 {
                DirKind::User
            } else if b.starts_with(&flat_user) {
                DirKind::FlatpakUser
            } else if b.to_string_lossy().contains("/flatpak/") {
                DirKind::Flatpak
            } else if b.starts_with("/var/lib/snapd") {
                DirKind::Snap
            } else {
                DirKind::System
            };
            let mut found = vec![];
            scan(&path, "", 0, &mut found);
            let mut files = vec![];
            for (id, p) in found {
                let Ok(text) = fs::read_to_string(&p) else { continue };
                let e = parse_entry(&text);
                let raw_mime = e.get("MimeType").map(|v| list_val(v)).unwrap_or_default();
                let loose = e.iter().filter(|(k, _)| k.ends_with("MimeType")).flat_map(|(_, v)| list_val(v)).collect();
                let pref = e.get("InitialPreference").and_then(|v| v.parse().ok()).unwrap_or(0);
                files.push(DirFile { id: id.clone(), mime: raw_mime.clone(), loose, pref });
                if by_id.contains_key(&id) {
                    shadowed.push((id, p));
                    continue;
                }
                let get = |k: &str| -> Option<&String> {
                    env.locale.iter().find_map(|l| e.get(&format!("{k}[{l}]"))).or_else(|| e.get(k))
                };
                let yes = |k: &str| e.get(k).is_some_and(|v| v == "true");
                let exec = e.get("Exec").cloned().unwrap_or_default();
                let program = exec_program(&exec);
                let try_exec_ok = e.get("TryExec").is_none_or(|t| which.ok(t));
                let mut m: Vec<String> = vec![];
                for t in raw_mime {
                    let c = mime.canon(&t);
                    if !m.contains(&c) {
                        m.push(c);
                    }
                }
                let is_app = e.get("Type").is_some_and(|t| t == "Application");
                // DBusActivatable apps start over D-Bus; Exec is only a fallback.
                let exec_ok = which.ok(&program) || (program.is_empty() && yes("DBusActivatable"));
                by_id.insert(id.clone(), apps.len());
                apps.push(App {
                    id: id.clone(),
                    path: p,
                    dir: i,
                    name: get("Name").cloned().unwrap_or_else(|| id.trim_end_matches(".desktop").to_string()),
                    exec,
                    program,
                    mime: m,
                    is_app,
                    hidden: yes("Hidden"),
                    no_display: yes("NoDisplay"),
                    try_exec_ok,
                    exec_ok,
                });
            }
            let (cache, assoc) = read_cache(&path.join("mimeinfo.cache"), &mime);
            dirs.push(AppDir {
                cache,
                assoc,
                path,
                kind,
                in_env: *in_env,
                files,
            });
        }

        // mimeapps.list files in the spec's precedence order, grouped into GLib's layers.
        let mut lists = vec![];
        let mut layers = vec![];
        let add_lists = |dir: &Path, kind: ListKind, lists: &mut Vec<ListFile>| -> Vec<usize> {
            let mut ix = vec![];
            let names = env.desktops.iter().map(|d| (Some(d.clone()), format!("{d}-mimeapps.list"))).chain([(None, "mimeapps.list".to_string())]);
            for (desk, n) in names {
                let p = dir.join(n);
                if let Ok(text) = fs::read_to_string(&p) {
                    ix.push(lists.len());
                    lists.push(parse_list(p, kind, desk, &text, &mime));
                }
            }
            ix
        };
        let l = add_lists(&env.config_home, ListKind::User, &mut lists);
        layers.push(Layer { lists: l, dir: None });
        for d in &env.config_dirs {
            let l = add_lists(d, ListKind::System, &mut lists);
            layers.push(Layer { lists: l, dir: None });
        }
        for (i, d) in dirs.iter().enumerate() {
            let kind = if i == 0 { ListKind::UserData } else { ListKind::SystemData };
            let l = if d.in_env { add_lists(&d.path, kind, &mut lists) } else { vec![] };
            layers.push(Layer { lists: l, dir: Some(i) });
        }
        let env_dirs = (0..dirs.len()).filter(|&i| dirs[i].in_env).collect();

        let xfce = if env.is("xfce") { xfce_helpers(&env) } else { vec![] };
        let omarchy = env.data_home.join("omarchy").is_dir() || env.config_home.join("omarchy").is_dir();
        let mut db = Db { env, mime, dirs, apps, by_id, shadowed, lists, layers, env_dirs, types: vec![], type_idx: HashMap::new(), xfce, omarchy };

        let mut names: HashSet<String> = COMMON.iter().map(|s| s.to_string()).collect();
        for a in &db.apps {
            if a.installed() {
                names.extend(a.mime.iter().cloned());
            }
        }
        for f in &db.lists {
            for s in &f.sec {
                names.extend(s.keys().cloned());
            }
        }
        let mut names: Vec<String> = names.into_iter().filter(|n| n.contains('/') && !n.contains('*')).collect();
        names.sort_by(|a, b| cat_of(a).cmp(&cat_of(b)).then(a.cmp(b)));
        for n in names {
            db.ensure_type(&n);
        }
        db
    }

    pub fn app(&self, id: &str) -> Option<&App> {
        self.by_id.get(id).map(|&i| &self.apps[i])
    }

    /// Installed where other programs can find it: Flatpak/Snap dirs missing from
    /// XDG_DATA_DIRS are listed, but GLib and xdg-utils can't see them.
    pub fn installed(&self, id: &str) -> bool {
        self.app(id).is_some_and(|a| a.installed() && self.dirs[a.dir].in_env)
    }

    pub fn visible(&self, a: &App) -> bool {
        self.dirs[a.dir].in_env
    }

    pub fn app_name(&self, id: &str) -> String {
        self.app(id).map(|a| a.name.clone()).unwrap_or_else(|| id.trim_end_matches(".desktop").to_string())
    }

    /// Row index of a type, adding the row (and resolving it) if it isn't listed yet.
    pub fn ensure_type(&mut self, t: &str) -> usize {
        let t = self.mime.canon(t);
        if let Some(&i) = self.type_idx.get(&t) {
            return i;
        }
        let res = self.resolve(&t);
        let exts = self.mime.exts(&t).iter().take(3).cloned().collect::<Vec<_>>().join(" ");
        self.type_idx.insert(t.clone(), self.types.len());
        self.types.push(TypeRow { cat: cat_of(&t), name: t, exts, res });
        self.types.len() - 1
    }

    pub fn row(&self, t: &str) -> Option<&TypeRow> {
        self.type_idx.get(&self.mime.canon(t)).map(|&i| &self.types[i])
    }

    /// Resolve the default app the way GLib does (Thunar, Nautilus, gio, exo-open, most
    /// GTK and Qt apps): defaults for the type and then its parents, across all
    /// mimeapps.list files in order; if none, the first association.
    pub fn resolve(&self, t: &str) -> Res {
        let lineage = self.mime.lineage(t);
        let mut res = Res { default: None, via: None, why: Why::Nothing, trace: vec![], cands: vec![], removed: vec![], xdg_mime: self.xdg_mime(t) };
        let mut seen = HashSet::new();
        // GLib's order, checked against gio: for the type, then each parent in turn, its
        // [Default Applications] across all files, then its associations, dir by dir:
        // [Added Associations], the dir's mimeinfo.cache, then [Removed Associations].
        for ty in &lineage {
            let via = (ty != t).then(|| ty.clone());
            for (fi, f) in self.lists.iter().enumerate() {
                let Some(e) = f.sec[DEFAULT].get(ty) else { continue };
                if res.default.is_some() {
                    if ty == t {
                        if let Some(a) = e.apps.first() {
                            res.trace.push(Tr { file: fi, line: e.line, ty: ty.clone(), app: a.clone(), kind: TrKind::Lower });
                        }
                    }
                    continue;
                }
                for a in &e.apps {
                    if self.installed(a) {
                        res.default = Some(a.clone());
                        res.via = via.clone();
                        res.why = Why::Default { file: fi, line: e.line };
                        res.trace.push(Tr { file: fi, line: e.line, ty: ty.clone(), app: a.clone(), kind: TrKind::Win });
                        break;
                    }
                    res.trace.push(Tr { file: fi, line: e.line, ty: ty.clone(), app: a.clone(), kind: TrKind::Missing });
                }
            }
            let mut blocked: HashSet<&str> = HashSet::new();
            for layer in &self.layers {
                for &fi in &layer.lists {
                    let f = &self.lists[fi];
                    if let Some(e) = f.sec[ADDED].get(ty) {
                        for a in &e.apps {
                            if !blocked.contains(a.as_str()) && self.installed(a) && seen.insert(a.clone()) {
                                if res.default.is_none() {
                                    res.default = Some(a.clone());
                                    res.via = via.clone();
                                    res.why = Why::Added { file: fi, line: e.line };
                                }
                                res.cands.push(Cand { id: a.clone(), via: via.clone(), src: Src::Added });
                            }
                        }
                    }
                }
                // Then this dir's mimeinfo.cache. An ID whose desktop file is in a higher
                // dir is masked: that dir's cache speaks for it.
                if let Some(di) = layer.dir.filter(|&d| self.dirs[d].in_env) {
                    for a in self.dirs[di].assoc.get(ty).into_iter().flatten() {
                        let masked = self.app(a).is_some_and(|x| x.dir < di);
                        if !masked && !blocked.contains(a.as_str()) && self.installed(a) && seen.insert(a.clone()) {
                            if res.default.is_none() {
                                res.default = Some(a.clone());
                                res.via = via.clone();
                                res.why = Why::Declared { dir: di };
                            }
                            res.cands.push(Cand { id: a.clone(), via: via.clone(), src: Src::Declared });
                        }
                    }
                }
                // Removals only reach lower dirs (gio: a dir's own [Removed Associations]
                // don't remove entries of its own cache).
                for &fi in &layer.lists {
                    if let Some(e) = self.lists[fi].sec[REMOVED].get(ty) {
                        for a in &e.apps {
                            blocked.insert(a);
                            if ty == t {
                                res.removed.push((fi, a.clone()));
                            }
                        }
                    }
                }
            }
        }
        // Apps that declare the type but are missing from a stale mimeinfo.cache.
        let mut late: Vec<&App> = self.apps.iter().filter(|a| a.installed() && a.mime.iter().any(|m| m == t) && !seen.contains(&a.id)).collect();
        late.sort_by(|a, b| a.id.cmp(&b.id));
        for a in late {
            res.cands.push(Cand { id: a.id.clone(), via: None, src: Src::Uncached });
        }
        if let Some(d) = &res.default {
            if let Some(i) = res.cands.iter().position(|c| c.id == *d) {
                let c = res.cands.remove(i);
                res.cands.insert(0, c);
            } else {
                res.cands.insert(0, Cand { id: d.clone(), via: res.via.clone(), src: Src::Default });
            }
        }
        res
    }

    /// What xdg-utils' generic `xdg-mime query default` prints: the first installed
    /// app of the first [Default Applications] line (first match, as written), else the
    /// first entry in mimeinfo.cache. It ignores parent types and [Added Associations].
    fn xdg_mime(&self, t: &str) -> Option<String> {
        let runs = |id: &str| self.app(id).is_some_and(|a| a.installed() && a.exec_ok);
        for f in &self.lists {
            if let Some(apps) = f.first_default.get(t) {
                if let Some(a) = apps.iter().find(|a| runs(a)) {
                    return Some(a.clone());
                }
            }
        }
        for &di in &self.env_dirs {
            if let Some(c) = &self.dirs[di].cache {
                if let Some(a) = c.get(t).and_then(|v| v.first()) {
                    return Some(a.clone());
                }
            }
        }
        // defapp_fallback: the first desktop file that mentions "type;" at all.
        let mut best: Option<(&DirFile, i64)> = None;
        for &di in &self.env_dirs {
            for f in self.dirs[di].files.iter().filter(|f| f.loose.iter().any(|m| m == t)) {
                if best.is_none_or(|(_, p)| f.pref > p) {
                    best = Some((f, f.pref));
                }
            }
        }
        best.map(|(f, _)| f.id.clone())
    }

    /// Recompute every row (after a change on disk).
    pub fn reloaded(&self) -> Db {
        let extra: Vec<String> = self.types.iter().map(|r| r.name.clone()).collect();
        let mut db = Db::load(Env::from_env());
        for t in extra {
            db.ensure_type(&t);
        }
        db
    }

    /// The type for a command-line target: a file or folder, `.ext`, a MIME type, a URL or scheme.
    pub fn target_type(&self, s: &str) -> Option<String> {
        let p = Path::new(s);
        if s.starts_with("file://") {
            return self.target_type(&s[7..]);
        }
        if p.is_dir() {
            return Some("inode/directory".into());
        }
        if p.exists() {
            return Some(self.file_type(p));
        }
        let looks_type = s.split_once('/').is_some_and(|(a, b)| {
            !b.contains('/')
                && !b.is_empty()
                && matches!(a, "application" | "audio" | "image" | "video" | "text" | "inode" | "x-scheme-handler" | "font" | "model" | "message" | "multipart" | "x-content" | "chemical")
        });
        if looks_type {
            return Some(self.mime.canon(s));
        }
        if let Some((scheme, _)) = s.split_once(':') {
            if !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) && scheme.chars().next()?.is_ascii_alphabetic() {
                return Some(format!("x-scheme-handler/{}", scheme.to_lowercase()));
            }
        }
        let name = s.trim_start_matches('*');
        let name = if name.starts_with('.') { format!("x{name}") } else { name.to_string() };
        if let Some(t) = self.mime.for_name(&name) {
            return Some(t);
        }
        let scheme = format!("x-scheme-handler/{}", s.to_lowercase());
        self.type_idx.contains_key(&scheme).then_some(scheme)
    }

    /// An existing file's type: its name per shared-mime-info's globs, else sniffed by
    /// `xdg-mime query filetype` (or `file`), the way xdg-open does it.
    fn file_type(&self, p: &Path) -> String {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(t) = self.mime.for_name(&name) {
            return t;
        }
        let run = |cmd: &str, args: &[&std::ffi::OsStr]| {
            std::process::Command::new(cmd)
                .args(args)
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().split(';').next().unwrap_or("").to_string())
                .filter(|s| s.contains('/'))
        };
        let os = p.as_os_str();
        run("xdg-mime", &["query".as_ref(), "filetype".as_ref(), os])
            .or_else(|| run("file", &["--brief".as_ref(), "--mime-type".as_ref(), "--".as_ref(), os]))
            .map(|t| self.mime.canon(&t))
            .unwrap_or_else(|| "application/octet-stream".into())
    }

    pub fn list_label(&self, fi: usize) -> String {
        self.env.short(&self.lists[fi].path)
    }

    /// The user's own files that beat ~/.config/mimeapps.list: `~/.config/<desktop>-mimeapps.list`.
    pub fn user_overrides(&self, t: &str) -> Vec<(usize, &Entry)> {
        let target = self.env.target();
        self.lists
            .iter()
            .enumerate()
            .take_while(|(_, f)| f.path != target)
            .filter(|(_, f)| f.kind == ListKind::User)
            .filter_map(|(i, f)| f.sec[DEFAULT].get(t).map(|e| (i, e)))
            .collect()
    }
}

/// XFCE's Preferred Applications (~/.config/xfce4/helpers.rc): exo-open sends http(s)
/// links to WebBrowser and mailto: to MailReader, whatever mimeapps.list says.
fn xfce_helpers(env: &Env) -> Vec<XfceHelper> {
    let mut files = vec![env.config_home.join("xfce4/helpers.rc")];
    files.extend(env.config_dirs.iter().map(|d| d.join("xfce4/helpers.rc")));
    let texts: Vec<String> = files.iter().filter_map(|f| fs::read_to_string(f).ok()).collect();
    let mut out = vec![];
    for key in ["WebBrowser", "MailReader", "FileManager", "TerminalEmulator"] {
        let v = texts.iter().find_map(|t| {
            t.lines().find_map(|l| l.trim().strip_prefix(key).and_then(|r| r.trim_start().strip_prefix('=')).map(|v| v.trim().to_string()))
        });
        let Some(value) = v.filter(|v| !v.is_empty()) else { continue };
        let mut hdirs = vec![env.data_home.join("xfce4/helpers")];
        hdirs.extend(env.data_dirs.iter().map(|d| d.join("xfce4/helpers")));
        let name = hdirs
            .iter()
            .find_map(|d| fs::read_to_string(d.join(format!("{value}.desktop"))).ok())
            .and_then(|t| parse_entry(&t).get("Name").cloned())
            .unwrap_or_else(|| value.clone());
        out.push(XfceHelper { key, value, name });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exec() {
        assert_eq!(exec_program("firefox %u"), "firefox");
        assert_eq!(exec_program("env FOO=1 BAR=2 /opt/x/app --a %F"), "/opt/x/app");
        assert_eq!(exec_program("\"/opt/My App/run\" %f"), "/opt/My App/run");
        assert_eq!(exec_program("/usr/bin/flatpak run --branch=stable org.x.Y"), "/usr/bin/flatpak");
    }
    #[test]
    fn cats() {
        assert_eq!(cat_of("application/pdf"), Cat::Documents);
        assert_eq!(cat_of("x-scheme-handler/https"), Cat::Web);
        assert_eq!(cat_of("application/x-compressed-tar"), Cat::Archives);
        assert_eq!(cat_of("application/json"), Cat::Text);
        assert_eq!(cat_of("inode/directory"), Cat::Folders);
        assert_eq!(cat_of("video/mp4"), Cat::Video);
        assert_eq!(cat_of("application/vnd.openxmlformats-officedocument.wordprocessingml.document"), Cat::Documents);
    }
}
