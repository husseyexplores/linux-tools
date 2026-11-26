// Small helpers: random tokens, filename sanitizing, escaping, sizes, MIME types.

use std::time::Instant;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let mut filled = 0;
    while filled < N {
        match rustix::rand::getrandom(&mut b[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(n) => filled += n,
            Err(rustix::io::Errno::INTR) => {}
            // No usable randomness means no safe token. Never fall back to something guessable.
            Err(e) => panic!("getrandom failed: {e}"),
        }
    }
    b
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// 128 random bits as 26 base32 characters (A-Z, 2-7). Upper case, so a URL holding it fits the
/// QR code "alphanumeric" mode, which makes the code smaller and quicker to scan.
pub fn new_token() -> String {
    let b = random_bytes::<16>();
    let mut out = String::with_capacity(26);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for &x in &b {
        acc = (acc << 8) | x as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Compare a request's token with ours in constant time (for the given length), ignoring ASCII
/// case: phone QR scanners may lower-case the URL.
pub fn token_eq(given: &str, ours: &str) -> bool {
    let (a, b) = (given.as_bytes(), ours.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i].to_ascii_uppercase() ^ b[i];
    }
    diff == 0
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

fn is_bad_char(c: char) -> bool {
    let u = c as u32;
    u < 0x20
        || (0x7f..=0x9f).contains(&u)
        || c == '/'
        || c == '\\'
        // bidi controls (they can make "evil.exe.jpg" look like "evil.gpj.exe"), zero-width, BOM
        || (0x200b..=0x200f).contains(&u)
        || (0x202a..=0x202e).contains(&u)
        || (0x2066..=0x2069).contains(&u)
        || u == 0xfeff
}

/// Cut `s` to at most `max` bytes on a char boundary.
pub fn cut_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub const MAX_NAME_BYTES: usize = 200;

/// Turn a filename that came from the network into one safe to create in the save folder:
/// only the last path component is kept, control/bidi characters and path separators go,
/// leading dots go (no hidden files, no "." or ".."), the name is at most 200 bytes with the
/// extension kept. Never empty.
pub fn sanitize_filename(raw: &str) -> String {
    // last component under both separators
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = base.chars().filter(|&c| !is_bad_char(c)).collect();
    let t = s.trim_matches(|c: char| c.is_whitespace()).trim_start_matches('.').trim_end_matches(['.', ' ']);
    s = t.to_string();
    if s.is_empty() {
        return "upload".into();
    }
    if s.len() > MAX_NAME_BYTES {
        match s.rfind('.') {
            Some(dot) if dot > 0 && s.len() - dot <= 16 => {
                let ext = s[dot..].to_string();
                let stem = cut_utf8(&s[..dot], MAX_NAME_BYTES - ext.len()).to_string();
                s = stem + &ext;
            }
            _ => s = cut_utf8(&s, MAX_NAME_BYTES).to_string(),
        }
    }
    s
}

/// "photo.jpg" -> "photo (2).jpg"
pub fn numbered_name(name: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    let stem = cut_utf8(stem, MAX_NAME_BYTES.saturating_sub(ext.len() + 8));
    format!("{stem} ({n}){ext}")
}

pub fn html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

/// Percent-encode everything except unreserved characters (RFC 3986).
pub fn pct_encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Decode %XX escapes (and '+' as space when `plus`). Invalid escapes are kept as is; the result
/// is lossy UTF-8.
pub fn pct_decode(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hexv = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hexv(b[i + 1]), hexv(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(if plus && b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Content-Disposition with an ASCII fallback and the exact UTF-8 name (RFC 6266 / 5987).
pub fn content_disposition(kind: &str, name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' })
        .collect();
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}", pct_encode(name))
}

pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.0} {}", U[i])
    }
}

/// MIME type from the extension. Types a browser would run or render as a page (HTML, SVG, XML,
/// JS) are served as plain bytes.
pub fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "epub" => "application/epub+zip",
        "txt" | "log" | "md" | "csv" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "vcf" => "text/vcard",
        "ics" => "text/calendar",
        _ => "application/octet-stream",
    }
}

/// Images the phone page may show inline as a preview (never SVG: it can hold script).
pub fn previewable(name: &str) -> bool {
    matches!(mime_for(name), "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/avif" | "image/bmp")
}

/// Monotonic milliseconds since the first call.
pub fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("QDROP_DEBUG").is_some_and(|v| !v.is_empty() && v != "0"))
}

#[macro_export]
macro_rules! dbg_log {
    ($($t:tt)*) => {
        if $crate::util::debug() { eprintln!("qdropd: {}", format!($($t)*)); }
    };
}

/// Run a program without waiting for it and without leaving a zombie (a thread reaps it).
pub fn spawn_detached(prog: &str, args: &[&str]) {
    use std::process::{Command, Stdio};
    let child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut c) = child {
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_shape() {
        let t = new_token();
        assert_eq!(t.len(), 26);
        assert!(t.bytes().all(|b| B32.contains(&b)));
        assert_ne!(t, new_token());
        assert!(token_eq(&t.to_ascii_lowercase(), &t));
        assert!(!token_eq(&t[..25], &t));
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(sanitize_filename(".."), "upload");
        assert_eq!(sanitize_filename("."), "upload");
        assert_eq!(sanitize_filename(""), "upload");
        assert_eq!(sanitize_filename("/"), "upload");
        assert_eq!(sanitize_filename(".bashrc"), "bashrc");
        assert_eq!(sanitize_filename("a\0b\nc\r.txt"), "abc.txt");
        assert_eq!(sanitize_filename("evil\u{202e}gpj.exe"), "evilgpj.exe");
        assert_eq!(sanitize_filename("  photo.jpg  "), "photo.jpg");
        assert_eq!(sanitize_filename("name. . ."), "name");
        assert_eq!(sanitize_filename("IMG_1234.HEIC"), "IMG_1234.HEIC");
        assert_eq!(sanitize_filename("Ünïcødé 写真.png"), "Ünïcødé 写真.png");
        let long = "é".repeat(300) + ".jpeg";
        let s = sanitize_filename(&long);
        assert!(s.len() <= MAX_NAME_BYTES && s.ends_with(".jpeg"));
        let long2 = "x".repeat(500);
        assert_eq!(sanitize_filename(&long2).len(), MAX_NAME_BYTES);
    }

    #[test]
    fn numbering() {
        assert_eq!(numbered_name("a.jpg", 2), "a (2).jpg");
        assert_eq!(numbered_name("noext", 3), "noext (3)");
    }

    #[test]
    fn percent() {
        assert_eq!(pct_decode("a%20b%2Fc", false), "a b/c");
        assert_eq!(pct_decode("a+b", true), "a b");
        assert_eq!(pct_decode("bad%zz%4", false), "bad%zz%4");
        assert_eq!(pct_decode("%E5%86%99", false), "写");
        assert_eq!(pct_encode("a b/é"), "a%20b%2F%C3%A9");
    }

    #[test]
    fn disposition() {
        assert_eq!(
            content_disposition("attachment", "a\"b é.txt"),
            "attachment; filename=\"a_b _.txt\"; filename*=UTF-8''a%22b%20%C3%A9.txt"
        );
    }

    #[test]
    fn mime() {
        assert_eq!(mime_for("x.HTML"), "application/octet-stream");
        assert_eq!(mime_for("x.svg"), "application/octet-stream");
        assert!(!previewable("x.svg"));
        assert!(previewable("x.JPG"));
    }
}
