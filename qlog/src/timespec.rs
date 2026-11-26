//! Time expressions for --since/--until and the `t` prompt:
//! "-1h", "30min ago", "now", "today", "yesterday", "10:30", "2026-11-25", "2026-11-25 14:00".

use jiff::{civil, tz::TimeZone, Timestamp, ZonedDateTime};

fn unit_secs(u: &str) -> Option<i64> {
    Some(match u {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86400,
        "w" | "week" | "weeks" => 7 * 86400,
        _ => return None,
    })
}

/// "-1h", "1h ago", "90 min ago", "-2d".
fn relative(s: &str) -> Option<i64> {
    let body = s.strip_prefix('-').or_else(|| s.strip_suffix("ago"))?.trim();
    let split = body.find(|c: char| !c.is_ascii_digit())?;
    let (n, u) = body.split_at(split);
    let n: i64 = n.parse().ok()?;
    n.checked_mul(unit_secs(u.trim())?)
}

fn at(dt: civil::DateTime, tz: &TimeZone) -> Option<u64> {
    let z = dt.to_zoned_datetime(tz.clone()).ok()?;
    u64::try_from(z.timestamp().as_microsecond()).ok()
}

/// One point in time, in microseconds since the epoch.
pub fn parse(s: &str, now: Timestamp, tz: &TimeZone) -> Option<u64> {
    let s = s.trim();
    let today = ZonedDateTime::new(now, tz.clone()).date();
    let us = |t: Timestamp| u64::try_from(t.as_microsecond()).ok();
    match s {
        "now" => return us(now),
        "today" => return at(today.to_datetime(civil::Time::midnight()), tz),
        "yesterday" => return at(today.yesterday().ok()?.to_datetime(civil::Time::midnight()), tz),
        "tomorrow" => return at(today.tomorrow().ok()?.to_datetime(civil::Time::midnight()), tz),
        _ => {}
    }
    if let Some(secs) = relative(s) {
        return us(now.checked_sub(jiff::SignedDuration::from_secs(secs)).ok()?);
    }
    if let Ok(dt) = s.parse::<civil::DateTime>() {
        return at(dt, tz);
    }
    if let Ok(d) = s.parse::<civil::Date>() {
        return at(d.to_datetime(civil::Time::midnight()), tz);
    }
    if let Ok(t) = s.parse::<civil::Time>() {
        return at(today.to_datetime(t), tz);
    }
    None
}

/// "A", "A..B", "A..", "..B". Empty means no limits.
pub fn range(s: &str, now: Timestamp, tz: &TimeZone) -> Result<(Option<u64>, Option<u64>), String> {
    let s = s.trim();
    let one = |p: &str| -> Result<Option<u64>, String> {
        let p = p.trim();
        if p.is_empty() {
            return Ok(None);
        }
        parse(p, now, tz).map(Some).ok_or_else(|| format!("can't read the time \"{p}\""))
    };
    let (a, b) = match s.split_once("..") {
        Some((a, b)) => (one(a)?, one(b)?),
        None => (one(s)?, None),
    };
    if let (Some(a), Some(b)) = (a, b) {
        if a > b {
            return Err("the start is after the end".into());
        }
    }
    Ok((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        // 2026-11-26 12:00:00 UTC
        "2026-11-26T12:00:00Z".parse().unwrap()
    }
    const H: u64 = 3_600_000_000;

    #[test]
    fn points() {
        let tz = TimeZone::UTC;
        let n = u64::try_from(now().as_microsecond()).unwrap();
        assert_eq!(parse("now", now(), &tz), Some(n));
        assert_eq!(parse("-1h", now(), &tz), Some(n - H));
        assert_eq!(parse("90 min ago", now(), &tz), Some(n - H * 3 / 2));
        assert_eq!(parse("-2d", now(), &tz), Some(n - 48 * H));
        assert_eq!(parse("today", now(), &tz), Some(n - 12 * H));
        assert_eq!(parse("yesterday", now(), &tz), Some(n - 36 * H));
        assert_eq!(parse("10:30", now(), &tz), Some(n - 3 * H / 2));
        assert_eq!(parse("2026-11-26", now(), &tz), Some(n - 12 * H));
        assert_eq!(parse("2026-11-26 14:00", now(), &tz), Some(n + 2 * H));
        assert_eq!(parse("2026-11-26T14:00:30", now(), &tz), Some(n + 2 * H + 30_000_000));
        assert_eq!(parse("soon", now(), &tz), None);
        assert_eq!(parse("-1x", now(), &tz), None);
    }

    #[test]
    fn ranges() {
        let tz = TimeZone::UTC;
        let n = u64::try_from(now().as_microsecond()).unwrap();
        assert_eq!(range("", now(), &tz), Ok((None, None)));
        assert_eq!(range("-1h", now(), &tz), Ok((Some(n - H), None)));
        assert_eq!(range("..-1h", now(), &tz), Ok((None, Some(n - H))));
        assert_eq!(range("-2h..-1h", now(), &tz), Ok((Some(n - 2 * H), Some(n - H))));
        assert!(range("-1h..-2h", now(), &tz).is_err());
        assert!(range("x..", now(), &tz).is_err());
    }
}
