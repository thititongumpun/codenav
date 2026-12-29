use serde_json::Value;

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
];

/// Extract timestamp from a JSON object, returning `(epoch_ms, has_year, field_name)`.
pub fn extract_json_timestamp(val: &Value) -> Option<(i64, bool, String)> {
    let obj = val.as_object()?;
    for &key in TS_FIELD_CANDIDATES {
        if let Some(v) = obj.get(key) {
            if let Some((ms, has_year)) = parse_json_ts_value(v) {
                return Some((ms, has_year, key.to_string()));
            }
        }
    }
    None
}

pub fn parse_json_ts_value(v: &Value) -> Option<(i64, bool)> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                normalize_epoch_int(i).map(|ms| (ms, true))
            } else if let Some(u) = n.as_u64() {
                if u <= i64::MAX as u64 {
                    normalize_epoch_int(u as i64).map(|ms| (ms, true))
                } else {
                    None
                }
            } else if let Some(f) = n.as_f64() {
                normalize_epoch_float(f).map(|ms| (ms, true))
            } else {
                None
            }
        }
        Value::String(s) => parse_timestamp_str(s),
        _ => None,
    }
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

/// Parse an ISO-8601 string, epoch string, or logcat `MM-DD HH:MM:SS.mmm` timestamp.
/// Returns `(ms, has_year)`.
pub fn parse_timestamp_str(s: &str) -> Option<(i64, bool)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Pure numeric epoch string
    if s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(v) = s.parse::<i64>() {
            return normalize_epoch_int(v).map(|ms| (ms, true));
        }
    }
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        if let Ok(f) = s.parse::<f64>() {
            return normalize_epoch_float(f).map(|ms| (ms, true));
        }
    }

    // ISO-8601: YYYY-MM-DD[T ]HH:MM:SS[.fff][Z|+HH:MM|-HH:MM]
    if let Some(ms) = parse_iso8601(s) {
        return Some((ms, true));
    }

    // Logcat: MM-DD HH:MM:SS.mmm
    if let Some(ms) = parse_logcat_ts(s) {
        return Some((ms, false));
    }

    None
}

/// Extract a timestamp from the start (or near the start, first 96 chars) of a plaintext line.
pub fn extract_text_timestamp(line: &str) -> Option<(i64, bool)> {
    let trimmed = line.trim_start();
    // Skip optional leading '['
    let candidate = trimmed.strip_prefix('[').unwrap_or(trimmed);
    if candidate.len() >= 19 {
        let bytes = candidate.as_bytes();
        // YYYY-MM-DD[T ]HH:MM:SS...
        if is_iso8601_start(bytes, 0) {
            let end = iso8601_token_end(candidate, 0);
            if let Some(ms) = parse_iso8601(&candidate[..end]) {
                return Some((ms, true));
            }
        }
    }
    if candidate.len() >= 18 {
        let bytes = candidate.as_bytes();
        // MM-DD HH:MM:SS.mmm
        if bytes[2] == b'-'
            && bytes[5] == b' '
            && bytes[8] == b':'
            && bytes[11] == b':'
            && candidate.is_char_boundary(18)
        {
            if let Some(ms) = parse_logcat_ts(&candidate[..18]) {
                return Some((ms, false));
            }
        }
    }

    // Scan first 96 chars for embedded ISO-8601 timestamp (e.g. Docker Compose `api-1 | 2026-...`,
    // Kubernetes `[pod] 2026-...`, Java/Spring logs).
    let scan_end = line
        .char_indices()
        .nth(96)
        .map(|(idx, _)| idx)
        .unwrap_or(line.len());
    let bytes = line.as_bytes();
    if bytes.len() >= 19 {
        let max_start = scan_end.min(bytes.len() - 19);
        for i in 0..=max_start {
            if !line.is_char_boundary(i) {
                continue;
            }
            if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
                continue;
            }
            if is_iso8601_start(bytes, i) {
                let end = iso8601_token_end(line, i);
                if let Some(ms) = parse_iso8601(&line[i..end]) {
                    return Some((ms, true));
                }
            }
        }
    }

    // Also check logcat timestamp after a `service | ` prefix within first 64 chars
    let mut pipe_limit = scan_end.min(64);
    while pipe_limit > 0 && !line.is_char_boundary(pipe_limit) {
        pipe_limit -= 1;
    }
    if let Some(pipe_pos) = line[..pipe_limit].find('|') {
        let after = line[pipe_pos + 1..].trim_start();
        if after.len() >= 18 {
            let ab = after.as_bytes();
            if ab[2] == b'-'
                && ab[5] == b' '
                && ab[8] == b':'
                && ab[11] == b':'
                && after.is_char_boundary(18)
            {
                if let Some(ms) = parse_logcat_ts(&after[..18]) {
                    return Some((ms, false));
                }
            }
        }
    }

    None
}

fn is_iso8601_start(b: &[u8], i: usize) -> bool {
    i + 19 <= b.len()
        && b[i].is_ascii_digit()
        && b[i + 1].is_ascii_digit()
        && b[i + 2].is_ascii_digit()
        && b[i + 3].is_ascii_digit()
        && b[i + 4] == b'-'
        && b[i + 5].is_ascii_digit()
        && b[i + 6].is_ascii_digit()
        && b[i + 7] == b'-'
        && b[i + 8].is_ascii_digit()
        && b[i + 9].is_ascii_digit()
        && matches!(b[i + 10], b'T' | b't' | b' ')
        && b[i + 11].is_ascii_digit()
        && b[i + 12].is_ascii_digit()
        && b[i + 13] == b':'
        && b[i + 14].is_ascii_digit()
        && b[i + 15].is_ascii_digit()
        && b[i + 16] == b':'
        && b[i + 17].is_ascii_digit()
        && b[i + 18].is_ascii_digit()
}

fn iso8601_token_end(s: &str, start: usize) -> usize {
    let b = s.as_bytes();
    let mut pos = start + 19;
    if pos < b.len() && (b[pos] == b'.' || b[pos] == b',') {
        let frac_start = pos + 1;
        if frac_start < b.len() && b[frac_start].is_ascii_digit() {
            pos = frac_start;
            while pos < b.len() && b[pos].is_ascii_digit() {
                pos += 1;
            }
        }
    }
    if pos < b.len() {
        match b[pos] {
            b'Z' | b'z' => {
                pos += 1;
            }
            b'+' | b'-' => {
                let tz = &b[pos + 1..];
                if tz.len() >= 5
                    && tz[0].is_ascii_digit()
                    && tz[1].is_ascii_digit()
                    && tz[2] == b':'
                    && tz[3].is_ascii_digit()
                    && tz[4].is_ascii_digit()
                {
                    pos += 6;
                } else if tz.len() >= 4
                    && tz[0].is_ascii_digit()
                    && tz[1].is_ascii_digit()
                    && tz[2].is_ascii_digit()
                    && tz[3].is_ascii_digit()
                {
                    pos += 5;
                } else if tz.len() >= 2 && tz[0].is_ascii_digit() && tz[1].is_ascii_digit() {
                    pos += 3;
                }
            }
            _ => {}
        }
    }
    pos
}

pub fn parse_iso8601(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let min: u32 = s.get(14..16)?.parse().ok()?;
    let sec: u32 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
        || sec > 60
    {
        return None;
    }

    let mut pos = 19;
    let mut millis: i64 = 0;
    if pos < b.len() && (b[pos] == b'.' || b[pos] == b',') {
        pos += 1;
        let start = pos;
        while pos < b.len() && b[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &s[start..pos];
        if !frac.is_empty() {
            let mut val: i64 = 0;
            let mut digits = 0;
            for ch in frac.bytes().take(3) {
                val = val * 10 + (ch - b'0') as i64;
                digits += 1;
            }
            while digits < 3 {
                val *= 10;
                digits += 1;
            }
            millis = val;
        }
    }

    let mut tz_offset_sec: i64 = 0;
    if pos < b.len() {
        match b[pos] {
            b'Z' | b'z' => {}
            b'+' | b'-' => {
                let sign: i64 = if b[pos] == b'+' { 1 } else { -1 };
                pos += 1;
                let rest = &s[pos..];
                let (tz_h, tz_m) = if rest.len() >= 5 && rest.as_bytes()[2] == b':' {
                    (
                        rest[0..2].parse::<i64>().ok()?,
                        rest[3..5].parse::<i64>().ok()?,
                    )
                } else if rest.len() >= 4 {
                    (
                        rest[0..2].parse::<i64>().ok()?,
                        rest[2..4].parse::<i64>().ok()?,
                    )
                } else if rest.len() >= 2 {
                    (rest[0..2].parse::<i64>().ok()?, 0)
                } else {
                    return None;
                };
                tz_offset_sec = sign * (tz_h * 3600 + tz_m * 60);
            }
            _ => {}
        }
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64 - tz_offset_sec;
    Some(secs * 1_000 + millis)
}

pub fn parse_logcat_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 14 {
        return None;
    }
    if b[2] != b'-' || b[5] != b' ' || b[8] != b':' || b[11] != b':' {
        return None;
    }
    let month: u32 = s.get(0..2)?.parse().ok()?;
    let day: u32 = s.get(3..5)?.parse().ok()?;
    let hour: u32 = s.get(6..8)?.parse().ok()?;
    let min: u32 = s.get(9..11)?.parse().ok()?;
    let sec: u32 = s.get(12..14)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
        || sec > 60
    {
        return None;
    }
    let mut millis: i64 = 0;
    if b.len() >= 18 && b[14] == b'.' {
        millis = s.get(15..18)?.parse().ok()?;
    }
    // Use leap-year reference 2000 so 02-29 is valid and deltas are exact within a year
    let days = days_from_civil(2000, month, day);
    let secs = days * 86_400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64;
    Some(secs * 1_000 + millis)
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

pub fn format_ts_ms(ms: i64, has_year: bool) -> String {
    let total_secs = ms.div_euclid(1_000);
    let rem_ms = ms.rem_euclid(1_000);
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    let (year, month, day) = civil_from_days(days);
    if has_year {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{rem_ms:03}Z")
    } else {
        format!("{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}.{rem_ms:03}")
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
