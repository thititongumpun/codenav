use serde_json::Value;
use std::cmp::Ordering;

pub const TS_FIELD_CANDIDATES: &[&str] = &[
    "time",
    "ts",
    "timestamp",
    "@timestamp",
    "datetime",
    "date",
    "t",
    "logged_at",
    "created_at",
    "asctime",
    "@t",
    "Timestamp",
    "eventTime",
    "__REALTIME_TIMESTAMP",
];

/// What a parsed timestamp actually says. Two kinds are never subtracted from each other:
/// `17:00` without an offset may or may not be the same instant as `10:00Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TsKind {
    /// Epoch, `Z` or an explicit offset: a real instant.
    Zoned,
    /// Full date without an offset: wall-clock time as written.
    Naive,
    /// Logcat, syslog, klog: stored in reference year 2000.
    NoYear,
}

/// `(epoch_ms, kind)`; for `Naive`/`NoYear` the ms is the wall clock read as if it were UTC.
pub type Ts = (i64, TsKind);

/// Extract timestamp from a JSON object, returning `(ts, field_name)`.
pub fn extract_json_timestamp(val: &Value) -> Option<(Ts, String)> {
    let obj = val.as_object()?;
    TS_FIELD_CANDIDATES.iter().find_map(|&key| {
        let ts = parse_json_ts_value(obj.get(key)?)?;
        Some((ts, key.to_string()))
    })
}

pub fn parse_json_ts_value(v: &Value) -> Option<Ts> {
    let ms = match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => normalize_epoch_int(i),
            None => normalize_epoch_float(n.as_f64()?),
        },
        Value::String(s) => return parse_timestamp_str(s),
        // MongoDB extended JSON: {"t": {"$date": "2026-..."}}
        Value::Object(m) => return parse_json_ts_value(m.get("$date")?),
        _ => None,
    };
    ms.map(|ms| (ms, TsKind::Zoned))
}

/// Normalize an epoch integer (s / ms / us / ns) into milliseconds.
pub fn normalize_epoch_int(v: i64) -> Option<i64> {
    if v <= 0 {
        return None;
    }
    // Nanoseconds: ~1e18 (2001..2286)
    if v >= 100_000_000_000_000_000 {
        Some(v / 1_000_000)
    // Microseconds: ~1e15
    } else if v >= 100_000_000_000_000 {
        Some(v / 1_000)
    // Milliseconds: ~1e12 (1973..5138)
    } else if v >= 100_000_000_000 {
        Some(v)
    // Seconds: ~1e9 (1973..5138)
    } else if v >= 100_000_000 {
        Some(v * 1_000)
    } else {
        None
    }
}

pub fn normalize_epoch_float(f: f64) -> Option<i64> {
    if !f.is_finite() || f <= 0.0 {
        return None;
    }
    if f >= 1e17 {
        Some((f / 1e6) as i64)
    } else if f >= 1e14 {
        Some((f / 1e3) as i64)
    } else if f >= 1e11 {
        Some(f as i64)
    } else if f >= 1e8 {
        Some((f * 1000.0) as i64)
    } else {
        None
    }
}

/// Parse an epoch string or any timestamp `ts_at` knows at the start of `s`.
pub fn parse_timestamp_str(s: &str) -> Option<Ts> {
    let s = s.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let ms = match s.parse::<i64>() {
            Ok(v) => normalize_epoch_int(v),
            Err(_) => normalize_epoch_float(s.parse().ok()?),
        };
        return ms.map(|ms| (ms, TsKind::Zoned));
    }
    ts_at(s).map(|(_, ts)| ts)
}

/// Like `parse_timestamp_str`, but the whole string must be the timestamp.
pub fn parse_exact_timestamp(s: &str) -> Option<Ts> {
    let s = s.trim();
    match ts_at(s) {
        Some((end, ts)) => (end == s.len()).then_some(ts),
        None => parse_timestamp_str(s),
    }
}

fn digits(b: &[u8], i: usize, n: usize) -> Option<i64> {
    let s = b.get(i..i + n)?;
    s.iter().try_fold(0i64, |acc, c| {
        c.is_ascii_digit().then(|| acc * 10 + (c - b'0') as i64)
    })
}

fn month_at(b: &[u8], i: usize) -> Option<i64> {
    const MONTHS: [&[u8; 3]; 12] = [
        b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov",
        b"Dec",
    ];
    let m = b.get(i..i + 3)?;
    MONTHS.iter().position(|k| *k == m).map(|p| p as i64 + 1)
}

/// `HH:MM:SS[.fraction]` at byte `i`: `(end, ms_of_day)`.
fn clock_at(b: &[u8], i: usize) -> Option<(usize, i64)> {
    let (h, m, s) = (digits(b, i, 2)?, digits(b, i + 3, 2)?, digits(b, i + 6, 2)?);
    if b[i + 2] != b':' || b[i + 5] != b':' || h > 23 || m > 59 || s > 60 {
        return None;
    }
    let mut end = i + 8;
    let mut ms = 0;
    if matches!(b.get(end), Some(b'.' | b',')) && b.get(end + 1).is_some_and(u8::is_ascii_digit) {
        end += 1;
        let mut scale = 100;
        while let Some(d) = b.get(end).filter(|d| d.is_ascii_digit()) {
            ms += (d - b'0') as i64 * scale;
            scale /= 10;
            end += 1;
        }
    }
    Some((end, ((h * 60 + m) * 60 + s) * 1_000 + ms))
}

/// Bare `HH:MM:SS[.fraction]` at the start of `s`; returns its end.
pub fn clock_end(s: &str) -> Option<usize> {
    let (end, _) = clock_at(s.as_bytes(), 0)?;
    let next = s.as_bytes().get(end);
    next.map_or(true, |c| {
        c.is_ascii_whitespace() || matches!(c, b']' | b'|')
    })
    .then_some(end)
}

/// `Z`, `UTC`, `GMT`, `+07:00`, `+0700` or `+07`, optionally after one space: `(end, offset_ms)`.
fn zone_at(b: &[u8], i: usize) -> Option<(usize, i64)> {
    let j = if b.get(i) == Some(&b' ') { i + 1 } else { i };
    let (end, offset_min) = match b.get(j)? {
        b'Z' | b'z' => (j + 1, 0),
        b'U' | b'G' if matches!(b.get(j..j + 3), Some(b"UTC" | b"GMT")) => (j + 3, 0),
        sign @ (b'+' | b'-') => {
            let h = digits(b, j + 1, 2)?;
            let (m, end) = if b.get(j + 3) == Some(&b':') {
                (digits(b, j + 4, 2)?, j + 6)
            } else if let Some(m) = digits(b, j + 3, 2) {
                (m, j + 5)
            } else {
                (0, j + 3)
            };
            if h > 14 || m > 59 {
                return None;
            }
            (end, (h * 60 + m) * if *sign == b'+' { 1 } else { -1 })
        }
        _ => return None,
    };
    (!b.get(end).is_some_and(u8::is_ascii_alphanumeric)).then_some((end, offset_min * 60_000))
}

fn date_ms(y: i64, m: i64, d: i64, ms_of_day: i64) -> Option<i64> {
    ((1..=12).contains(&m) && (1..=31).contains(&d))
        .then(|| days_from_civil(y, m as u32, d as u32) * 86_400_000 + ms_of_day)
}

/// Parse a timestamp at the very start of `s`, returning `(end_byte, ts)`.
///
/// ISO-8601, `2026/12/29 17:00:56` (Go, nginx), `29/Dec/2026:17:00:00 +0700` (access logs),
/// `29 Dec 2026 …` (Redis), `29-Dec-2026 …` (PHP), `Dec 29 17:00:00` (syslog),
/// `Tue Dec 29 17:00:00 2026` (ctime, Apache), `12-29 17:00:00` (logcat), `E1229 17:00:00` (klog).
pub fn ts_at(s: &str) -> Option<(usize, Ts)> {
    let b = s.as_bytes();
    let dated = |y: i64, m: i64, d: i64, clock_start: usize| {
        let (end, tod) = clock_at(b, clock_start)?;
        let ms = date_ms(y, m, d, tod)?;
        Some(match zone_at(b, end) {
            Some((end, offset)) => (end, (ms - offset, TsKind::Zoned)),
            None => (end, (ms, TsKind::Naive)),
        })
    };
    let yearless = |m: i64, d: i64, clock_start: usize| {
        let (end, tod) = clock_at(b, clock_start)?;
        Some((end, (date_ms(2000, m, d, tod)?, TsKind::NoYear)))
    };

    let first = *b.first()?;
    if first.is_ascii_digit() {
        if let (Some(y), Some(m), Some(d)) = (digits(b, 0, 4), digits(b, 5, 2), digits(b, 8, 2)) {
            let sep_ok = matches!(b[4], b'-' | b'/') && b[7] == b[4];
            return (sep_ok && matches!(b.get(10), Some(b'T' | b't' | b' ')))
                .then(|| dated(y, m, d, 11))?;
        }
        if let (Some(d), Some(m), Some(y)) = (digits(b, 0, 2), month_at(b, 3), digits(b, 7, 4)) {
            let sep_ok = matches!(b[2], b'/' | b'-' | b' ') && b[6] == b[2];
            return (sep_ok && matches!(b.get(11), Some(b':' | b' ')))
                .then(|| dated(y, m, d, 12))?;
        }
        let (m, d) = (digits(b, 0, 2)?, digits(b, 3, 2)?);
        return (b[2] == b'-' && b.get(5) == Some(&b' ')).then(|| yearless(m, d, 6))?;
    }

    if matches!(first, b'I' | b'W' | b'E' | b'F') {
        if let (Some(m), Some(d), Some(b' ')) = (digits(b, 1, 2), digits(b, 3, 2), b.get(5)) {
            return yearless(m, d, 6);
        }
    }

    let i = if b.get(3) == Some(&b' ') && month_at(b, 4).is_some() {
        4
    } else {
        0
    };
    let m = month_at(b, i)?;
    if b.get(i + 3) != Some(&b' ') || b.get(i + 6) != Some(&b' ') {
        return None;
    }
    let d = digits(b, i + 4, 2).or_else(|| (b[i + 4] == b' ').then(|| digits(b, i + 5, 1))?)?;
    let (end, tod) = clock_at(b, i + 7)?;
    if let (Some(b' '), Some(y)) = (b.get(end), digits(b, end + 1, 4)) {
        if (1970..2200).contains(&y) && !b.get(end + 5).is_some_and(u8::is_ascii_alphanumeric) {
            return Some((end + 5, (date_ms(y, m, d, tod)?, TsKind::Naive)));
        }
    }
    yearless(m, d, i + 7)
}

/// Find the record's own timestamp in the line header, returning `(start, end, ts)`.
///
/// Only header-looking tokens may come before it (`api-1 |`, `[main]`, `INFO`, an IP, `time=`),
/// so a time mentioned inside the message is never taken for the time of the record.
pub fn leading_ts(line: &str) -> Option<(usize, usize, Ts)> {
    let b = line.as_bytes();
    let mut i = 0;
    let mut prev = "";
    // `api-7d9f api 2026-…Z msg`, `https 2026-…Z app/lb/…`: one container or protocol name
    let mut plain_words = 0;
    for n in 0..10 {
        while b
            .get(i)
            .is_some_and(|c| matches!(c, b' ' | b'\t' | b'|' | b'('))
        {
            i += 1;
        }
        let bracketed = b.get(i) == Some(&b'[');
        let at = i + usize::from(bracketed);
        if at >= b.len() || at > 120 {
            return None;
        }
        if let Some((len, ts)) = ts_at(&line[at..]) {
            // `Expires 2027-01-01T00:00:00Z` is a statement about that date
            let message = line[at + len..].trim_matches([' ', ']', ')', '.']);
            return (plain_words == 0 || !message.is_empty()).then_some((at, at + len, ts));
        }
        let tail = &line[at..];
        let mut end = i + line[i..].find([' ', '\t']).unwrap_or(line.len() - i);
        let tok = &line[i..end];
        if n == 0 {
            let num = tail.split([' ', '\t', ']']).next().unwrap_or("");
            let epoch = num.len() == 13 || (num.len() > 11 && num.as_bytes()[10] == b'.');
            if epoch && num.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
                return Some((at, at + num.len(), parse_timestamp_str(num)?));
            }
        }
        if bracketed {
            end = at + tail.find(']').filter(|p| *p <= 80)? + 1;
        } else if let Some((key, val)) = tok.split_once('=') {
            let quoted = val.starts_with('"');
            let start = i + key.len() + 1 + usize::from(quoted);
            let len = if quoted {
                line[start..].find('"')?
            } else {
                val.len()
            };
            if TS_FIELD_CANDIDATES.contains(&key) {
                let ts = parse_timestamp_str(&line[start..start + len])?;
                return Some((start, start + len, ts));
            }
            end = start + len + usize::from(quoted);
        } else {
            let next = line[end..].trim_start().as_bytes().first();
            let bare = tok.trim_end_matches([':', ',']);
            let header_like = tok == "-"
                || next == Some(&b'|')
                || tok.bytes().any(|c| c.is_ascii_digit())
                || (tok.is_ascii() && tok.contains(['-', '_', '.', '/', '@']))
                || crate::model::Level::from_word(bare).is_some()
                || (bare.len() == 1 && tok.ends_with(','))
                // access logs: `203.0.113.9 - alice [29/Dec/2026:…]`
                || (prev == "-" && next == Some(&b'['));
            if !header_like {
                // `job name<TAB>step name<TAB>2026-…Z msg` (gh run view --log)
                if n == 0 && line[end..].contains('\t') {
                    if let Some(found) = ts_in_third_column(line) {
                        return Some(found);
                    }
                }
                plain_words += 1;
                let name = tok
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
                if plain_words > 1 || n > 1 || !name {
                    return None;
                }
            }
        }
        prev = tok;
        i = end;
    }
    None
}

fn ts_in_third_column(line: &str) -> Option<(usize, usize, Ts)> {
    let (second_tab, _) = line.match_indices('\t').nth(1)?;
    let at = second_tab + 1;
    let (len, ts) = ts_at(line.get(at..)?.trim_start_matches('\u{feff}'))?;
    let at = at
        + if line[at..].starts_with('\u{feff}') {
            3
        } else {
            0
        };
    Some((at, at + len, ts))
}

pub fn extract_text_timestamp(line: &str) -> Option<Ts> {
    leading_ts(line).map(|(_, _, ts)| ts)
}

fn in_ref_year(ms: i64) -> i64 {
    let days = ms.div_euclid(86_400_000);
    let (_, m, d) = civil_from_days(days);
    days_from_civil(2000, m, d) * 86_400_000 + ms.rem_euclid(86_400_000)
}

/// Compare a record time with a time the user typed. A missing year on either side drops the
/// year from both; a missing offset compares the clocks as written.
pub fn cmp_typed(rec: Ts, typed: Ts) -> Ordering {
    let (a, b) = align_typed(rec, typed);
    a.cmp(&b)
}

/// Bring a record time and a typed time onto the same scale (see `cmp_typed`).
pub fn align_typed(rec: Ts, typed: Ts) -> (i64, i64) {
    if rec.1 == TsKind::NoYear || typed.1 == TsKind::NoYear {
        let (a, b) = (in_ref_year(rec.0), in_ref_year(typed.0));
        (a + new_year_shift(a, b), b)
    } else {
        (rec.0, typed.0)
    }
}

const REF_YEAR_MS: i64 = 366 * 86_400_000;

/// Without a year, `Jan 1` right after `Dec 31` is the next year, not 365 days back. Returns what
/// to add to `ms` to bring it next to `other`.
pub fn new_year_shift(ms: i64, other: i64) -> i64 {
    const FAR: i64 = 300 * 86_400_000;
    match ms - other {
        d if d < -FAR => REF_YEAR_MS,
        d if d > FAR => -REF_YEAR_MS,
        _ => 0,
    }
}

/// Distance between two record times, or `None` when they are not on the same scale.
pub fn ts_distance(a: Ts, b: Ts) -> Option<u64> {
    (a.1 == b.1).then(|| a.0.abs_diff(b.0))
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Howard Hinnant's days-to-civil algorithm.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

pub fn format_ts((ms, kind): Ts) -> String {
    let days = ms.div_euclid(86_400_000);
    let tod = ms.rem_euclid(86_400_000);
    let (sod, rem_ms) = (tod / 1_000, tod % 1_000);
    let (hour, min, sec) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    let (year, month, day) = civil_from_days(days);
    let clock = format!("{hour:02}:{min:02}:{sec:02}.{rem_ms:03}");
    match kind {
        TsKind::Zoned => format!("{year:04}-{month:02}-{day:02}T{clock}Z"),
        TsKind::Naive => format!("{year:04}-{month:02}-{day:02}T{clock}"),
        TsKind::NoYear => format!("{month:02}-{day:02} {clock}"),
    }
}

pub fn format_duration_ms(ms: i64) -> String {
    let abs = ms.unsigned_abs();
    if abs < 1_000 {
        format!("{abs}ms")
    } else if abs < 60_000 {
        if abs % 1_000 == 0 {
            format!("{}s", abs / 1_000)
        } else {
            format!("{:.1}s", abs as f64 / 1_000.0)
        }
    } else if abs < 3_600_000 {
        let m = abs / 60_000;
        let s = (abs % 60_000) / 1_000;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m{s}s")
        }
    } else if abs < 86_400_000 {
        let h = abs / 3_600_000;
        let m = (abs % 3_600_000) / 60_000;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m}m")
        }
    } else {
        let d = abs / 86_400_000;
        let h = (abs % 86_400_000) / 3_600_000;
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d{h}h")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSpec {
    TimeMs(i64),
    Rows(u64),
}

pub fn parse_window(s: &str) -> Result<WindowSpec, String> {
    let s = s.trim();
    if let Some(num) = s.strip_suffix("ms") {
        let n: i64 = num
            .parse()
            .map_err(|_| format!("invalid window duration: {s}"))?;
        return Ok(WindowSpec::TimeMs(n.max(0)));
    }
    if let Some(num) = s.strip_suffix('r') {
        let n: u64 = num
            .parse()
            .map_err(|_| format!("invalid row window: {s}"))?;
        return Ok(WindowSpec::Rows(n));
    }
    if let Some(num) = s.strip_suffix('s') {
        let n: f64 = num
            .parse()
            .map_err(|_| format!("invalid window duration: {s}"))?;
        return Ok(WindowSpec::TimeMs((n * 1_000.0).max(0.0) as i64));
    }
    if let Some(num) = s.strip_suffix('m') {
        let n: f64 = num
            .parse()
            .map_err(|_| format!("invalid window duration: {s}"))?;
        return Ok(WindowSpec::TimeMs((n * 60_000.0).max(0.0) as i64));
    }
    if let Some(num) = s.strip_suffix('h') {
        let n: f64 = num
            .parse()
            .map_err(|_| format!("invalid window duration: {s}"))?;
        return Ok(WindowSpec::TimeMs((n * 3_600_000.0).max(0.0) as i64));
    }
    // Plain number -> seconds
    if let Ok(n) = s.parse::<i64>() {
        return Ok(WindowSpec::TimeMs(n.max(0) * 1_000));
    }
    Err(format!(
        "invalid --window '{s}' (expected e.g. 5s, 500ms, 2m, 10r)"
    ))
}
