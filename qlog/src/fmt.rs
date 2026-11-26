use jiff::{tz::TimeZone, Timestamp};

/// "Nov 14 22:13:20" in the given zone.
pub fn clock(us: u64, tz: &TimeZone) -> String {
    Timestamp::from_microsecond(i64::try_from(us).unwrap_or(i64::MAX))
        .map(|t| t.to_zoned_datetime(tz.clone()).strftime("%b %d %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// "Nov 14 22:13" in the given zone.
pub fn short(us: u64, tz: &TimeZone) -> String {
    Timestamp::from_microsecond(i64::try_from(us).unwrap_or(i64::MAX))
        .map(|t| t.to_zoned_datetime(tz.clone()).strftime("%b %d %H:%M").to_string())
        .unwrap_or_default()
}

pub fn bytes(b: u64) -> String {
    const U: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b}B")
    } else if v < 10.0 {
        format!("{v:.1}{}", U[i])
    } else {
        format!("{v:.0}{}", U[i])
    }
}

/// Compact duration: "45s", "3min 2s", "2h 5min", "4d 3h".
pub fn dur(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}min")
    } else if m > 0 {
        format!("{m}min {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn now_us() -> u64 {
    u64::try_from(Timestamp::now().as_microsecond()).unwrap_or(0)
}

/// Terminal clipboard (OSC 52) needs base64.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18u32, 12, 6, 0].iter().enumerate() {
            if i <= c.len() {
                out.push(char::from(T[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(512), "512B");
        assert_eq!(bytes(1536), "1.5K");
        assert_eq!(dur(3 * 3600 + 120), "3h 2min");
        assert_eq!(clock(1_700_000_000_000_000, &TimeZone::UTC), "Nov 14 22:13:20");
        assert_eq!(base64(b"hi"), "aGk=");
        assert_eq!(base64(b"hello"), "aGVsbG8=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64(b""), "");
    }
}
