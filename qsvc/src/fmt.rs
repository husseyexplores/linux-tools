use jiff::{tz::TimeZone, Timestamp};

/// "Nov 14 22:13:20" in the given zone.
pub fn clock(us: i64, tz: &TimeZone) -> String {
    Timestamp::from_microsecond(us)
        .map(|t| t.to_zoned_datetime(tz.clone()).strftime("%b %d %H:%M:%S").to_string())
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

pub fn cpu(ns: u64) -> String {
    let ms = ns / 1_000_000;
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        dur(ms / 1000)
    }
}

pub fn now_us() -> u64 {
    Timestamp::now().as_microsecond().max(0) as u64
}

/// "Nov 14 22:13:20 (3h 2min ago)" or "... (in 5min)" for future times.
pub fn when(us: u64, tz: &TimeZone) -> String {
    if us == 0 {
        return "-".into();
    }
    let now = now_us();
    let rel = if us <= now { format!("{} ago", dur((now - us) / 1_000_000)) } else { format!("in {}", dur((us - now) / 1_000_000)) };
    format!("{} ({rel})", clock(i64::try_from(us).unwrap_or(i64::MAX), tz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(512), "512B");
        assert_eq!(bytes(1536), "1.5K");
        assert_eq!(bytes(300 << 20), "300M");
        assert_eq!(dur(59), "59s");
        assert_eq!(dur(3 * 3600 + 120), "3h 2min");
        assert_eq!(dur(90000), "1d 1h");
        assert_eq!(cpu(1_500_000_000), "1.5s");
        assert_eq!(clock(1_700_000_000_000_000, &TimeZone::UTC), "Nov 14 22:13:20");
    }
}
