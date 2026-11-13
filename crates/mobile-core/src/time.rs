//! `Date.parse` / `toISOString` for the timestamps the SDKs exchange.
//!
//! Only the ECMAScript date-time string format is understood (`2026-11-12T10:00:00.000Z`, with the
//! optional parts the standard allows). Two inputs differ from a JS engine on purpose:
//!   * a date-time without `Z` or an offset is local time in JS; the core has no time zone and
//!     treats it as unparsable (callers then fall back to "now", like for any bad timestamp);
//!   * engine-specific legacy formats (`Nov 12 2026`) are unparsable.
//!
//! No SDK or native collector emits either form.
#![forbid(unsafe_code)]

const MS_PER_DAY: i64 = 86_400_000;
/// ECMAScript time value range.
const MAX_TIME: i64 = 8_640_000_000_000_000;

/// Days from 1970-01-01 to the given proleptic Gregorian date (month 1..=12).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

struct Cursor<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn digits(&mut self, n: usize) -> Option<i64> {
        let part = self.b.get(self.pos..self.pos + n)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.pos += n;
        Some(part.iter().fold(0i64, |acc, d| acc * 10 + i64::from(d - b'0')))
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.b.get(self.pos) == Some(&c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn done(&self) -> bool {
        self.pos == self.b.len()
    }
}

/// JS `Date.parse(s)` in ms since the epoch; `None` where JS answers `NaN` (and for the two
/// documented differences above).
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let mut c = Cursor { b: s.as_bytes(), pos: 0 };
    let year = if c.eat(b'+') {
        c.digits(6)?
    } else if c.eat(b'-') {
        let y = c.digits(6)?;
        if y == 0 {
            return None; // "-000000" is not a valid year
        }
        -y
    } else {
        c.digits(4)?
    };
    let (mut month, mut day) = (1, 1);
    if c.eat(b'-') {
        month = c.digits(2)?;
        if c.eat(b'-') {
            day = c.digits(2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut ms_of_day = 0i64;
    let mut offset_min = 0i64;
    if c.eat(b'T') {
        let hour = c.digits(2)?;
        if !c.eat(b':') {
            return None;
        }
        let minute = c.digits(2)?;
        let mut second = 0;
        let mut milli = 0;
        if c.eat(b':') {
            second = c.digits(2)?;
            if c.eat(b'.') {
                // Engines accept any number of fraction digits and keep milliseconds.
                let start = c.pos;
                while c.b.get(c.pos).is_some_and(u8::is_ascii_digit) {
                    c.pos += 1;
                }
                let frac = &c.b[start..c.pos];
                if frac.is_empty() {
                    return None;
                }
                for i in 0..3 {
                    milli = milli * 10 + frac.get(i).map_or(0, |d| i64::from(d - b'0'));
                }
            }
        }
        if hour > 24 || minute > 59 || second > 59 || (hour == 24 && (minute, second, milli) != (0, 0, 0)) {
            return None;
        }
        ms_of_day = ((hour * 60 + minute) * 60 + second) * 1000 + milli;
        if c.eat(b'Z') {
        } else if c.eat(b'+') || c.eat(b'-') {
            let sign = if c.b[c.pos - 1] == b'-' { -1 } else { 1 };
            let oh = c.digits(2)?;
            if !c.eat(b':') {
                return None;
            }
            let om = c.digits(2)?;
            if oh > 23 || om > 59 {
                return None;
            }
            offset_min = sign * (oh * 60 + om);
        } else {
            return None; // local time: no time zone here
        }
    }
    if !c.done() {
        return None;
    }
    let t = days_from_civil(year, month, day) * MS_PER_DAY + ms_of_day - offset_min * 60_000;
    (-MAX_TIME..=MAX_TIME).contains(&t).then_some(t)
}

/// JS `new Date(ms).toISOString()`; `None` outside the time value range (JS throws there).
pub fn iso_from_ms(ms: i64) -> Option<String> {
    if !(-MAX_TIME..=MAX_TIME).contains(&ms) {
        return None;
    }
    let days = ms.div_euclid(MS_PER_DAY);
    let rem = ms.rem_euclid(MS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let (h, m, s, milli) = (rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000);
    let y = if (0..=9999).contains(&year) { format!("{year:04}") } else { format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs()) };
    Some(format!("{y}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{milli:03}Z"))
}

/// `parseRetryAfter` of sdk-core `transport.ts`: delta-seconds or an HTTP date (IMF-fixdate, the
/// only form RFC 9110 lets a server generate) → ms to wait.
pub fn parse_retry_after_ms(value: &str, now_ms: i64) -> Option<f64> {
    let v = value.trim_matches(crate::text::is_js_whitespace);
    if v.is_empty() {
        return None;
    }
    let numeric = {
        let (int, frac) = v.split_once('.').map_or((v, None), |(a, b)| (a, Some(b)));
        !int.is_empty() && int.bytes().all(|b| b.is_ascii_digit()) && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
    };
    if numeric {
        let secs: f64 = v.parse().ok()?;
        // Math.round: halves round up.
        return Some((secs * 1000.0 + 0.5).floor().max(0.0));
    }
    let t = parse_http_date_ms(v)?;
    Some(((t - now_ms) as f64).max(0.0))
}

/// `Sun, 06 Nov 1994 08:49:37 GMT`.
fn parse_http_date_ms(v: &str) -> Option<i64> {
    let b = v.as_bytes();
    if b.len() != 29 || &b[3..5] != b", " || b[7] != b' ' || b[11] != b' ' || b[16] != b' ' || b[19] != b':' || b[22] != b':' || &b[25..] != b" GMT" {
        return None;
    }
    if !["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].contains(&&v[..3]) {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { if b[r.clone()].iter().all(u8::is_ascii_digit) { v[r].parse().ok() } else { None } };
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| *m == &v[8..11])? as i64 + 1;
    let (day, year, h, m, s) = (num(5..7)?, num(12..16)?, num(17..19)?, num(20..22)?, num(23..25)?);
    if !(1..=31).contains(&day) || h > 23 || m > 59 || s > 59 {
        return None;
    }
    Some(days_from_civil(year, month, day) * MS_PER_DAY + ((h * 60 + m) * 60 + s) * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_ecmascript_format() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso_ms("2026-11-12T10:00:00.000Z"), Some(1_794_477_600_000));
        assert_eq!(parse_iso_ms("2026-11-12T10:00:00Z"), Some(1_794_477_600_000));
        assert_eq!(parse_iso_ms("2026-11-12T13:00:00.000+03:00"), Some(1_794_477_600_000));
        assert_eq!(parse_iso_ms("2026-11-12T10:00Z"), Some(1_794_477_600_000));
        assert_eq!(parse_iso_ms("2026-11-12T10:00:00.1239Z"), Some(1_794_477_600_123));
        assert_eq!(parse_iso_ms("2026-11-12"), Some(1_794_441_600_000));
        assert_eq!(parse_iso_ms("2026"), Some(1_767_225_600_000));
        assert_eq!(parse_iso_ms("1969-12-31T23:59:59.999Z"), Some(-1));
        assert_eq!(parse_iso_ms("+010000-01-01T00:00:00.000Z"), Some(253_402_300_800_000));
        for bad in [
            "",
            "now",
            "2026-11-12T10:00:00",
            "2026-13-01",
            "2026-11-12T25:00:00Z",
            "2026-11-12 10:00:00Z",
            "Nov 12 2026",
            "2026-11-12T10:00:00.Z",
            "2026-11-12T10:00:00.000Zx",
            "12345",
        ] {
            assert_eq!(parse_iso_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn formats_like_to_iso_string() {
        assert_eq!(iso_from_ms(0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(1_794_477_600_123).unwrap(), "2026-11-12T10:00:00.123Z");
        assert_eq!(iso_from_ms(-1).unwrap(), "1969-12-31T23:59:59.999Z");
        assert_eq!(iso_from_ms(253_402_300_800_000).unwrap(), "+010000-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(-62_198_755_200_000).unwrap(), "-000001-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(MAX_TIME + 1), None);
        for ms in [0i64, 951_782_400_000, 1_709_164_800_000, 4_102_444_799_999, -86_400_001] {
            assert_eq!(parse_iso_ms(&iso_from_ms(ms).unwrap()), Some(ms));
        }
    }

    #[test]
    fn retry_after() {
        assert_eq!(parse_retry_after_ms("120", 0), Some(120_000.0));
        assert_eq!(parse_retry_after_ms(" 1.5 ", 0), Some(1500.0));
        assert_eq!(parse_retry_after_ms("0", 0), Some(0.0));
        assert_eq!(parse_retry_after_ms("Thu, 12 Nov 2026 10:00:30 GMT", 1_794_477_600_000), Some(30_000.0));
        assert_eq!(parse_retry_after_ms("Thu, 12 Nov 2026 09:00:00 GMT", 1_794_477_600_000), Some(0.0));
        for bad in ["", "soon", "-5", "1.", "12 Nov 2026"] {
            assert_eq!(parse_retry_after_ms(bad, 0), None, "{bad}");
        }
    }
}
