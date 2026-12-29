use regex::Regex;
use serde_json::{Map, Value};

pub const FAT_FIELD_THRESHOLD: usize = 160;
pub const MAX_TEXT_LINE_DEBLOAT: usize = 400;
pub const MATCH_EXCERPT_THRESHOLD_CHARS: usize = 300;
pub const MATCH_EXCERPT_RADIUS_CHARS: usize = 120;

const READABLE_KEYS: &[&str] = &[
    "msg",
    "message",
    "err",
    "error",
    "exception",
    "reason",
    "detail",
    "MESSAGE",
    "@m",
    "Body",
    "textPayload",
];

/// Compute fat fields (`name`, `serialized_bytes`) for top-level JSON object fields > 160B.
/// Called BEFORE any pruning/de-bloating.
pub fn measure_fat_fields(val: &Value) -> Vec<(String, usize)> {
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let mut fat = Vec::new();
    for (k, v) in obj {
        let sz = estimate_value_bytes(v);
        if sz > FAT_FIELD_THRESHOLD {
            fat.push((k.clone(), sz));
        }
    }
    fat
}

pub fn estimate_value_bytes(v: &Value) -> usize {
    match v {
        Value::Null => 4,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.len(),
        Value::Array(arr) => {
            let mut sum = 2;
            for item in arr {
                sum += estimate_value_bytes(item) + 1;
            }
            sum
        }
        Value::Object(map) => {
            let mut sum = 2;
            for (k, val) in map {
                sum += k.len() + 4 + estimate_value_bytes(val);
            }
            sum
        }
    }
}

/// Smart De-bloat for JSON values (default ON, disabled with `--full`):
/// - Recursively omit `null` keys from objects
/// - Shrink any field value > 160 bytes into `"<field NNNNB>"`
/// - When `match_re` matches inside an oversized string field, emit a compact match-centered
///   excerpt instead of hiding the match behind `"<field NNNNB>"`.
pub fn debloat_json(val: &Value) -> Value {
    debloat_json_with_match(val, None)
}

pub fn debloat_json_with_match(val: &Value, match_re: Option<&Regex>) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                let sz = estimate_value_bytes(v);
                if sz > FAT_FIELD_THRESHOLD {
                    if let (Value::String(s), Some(re)) = (v, match_re) {
                        if let Some(excerpt) = excerpt_around_match_force(s, re, 72) {
                            out.insert(k.clone(), Value::String(excerpt));
                            continue;
                        }
                    }
                    // The message is what the reader came for: show its start
                    let shown = match v {
                        Value::String(s) if READABLE_KEYS.contains(&k.as_str()) => {
                            let s = s.trim();
                            let end = s.char_indices().nth(FAT_FIELD_THRESHOLD);
                            match end {
                                Some((end, _)) => format!("{}... <{k} {sz}B>", &s[..end]),
                                None => s.to_string(),
                            }
                        }
                        _ => format!("<{k} {sz}B>"),
                    };
                    out.insert(k.clone(), Value::String(shown));
                } else {
                    out.insert(k.clone(), debloat_json_with_match(v, match_re));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|item| debloat_json_with_match(item, match_re))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Project only the specified fields from a JSON object (supporting dot-paths).
pub fn project_json_fields(val: &Value, fields: &[String]) -> Value {
    let mut out = Map::new();
    for f in fields {
        if let Some(v) = crate::model::lookup_dot_path(val, f) {
            out.insert(f.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Smart De-bloat for long plaintext lines (unless `--full`).
pub fn debloat_text(s: &str) -> String {
    if s.len() <= MAX_TEXT_LINE_DEBLOAT {
        return s.to_string();
    }
    let keep = MAX_TEXT_LINE_DEBLOAT.saturating_sub(24);
    let mut end = keep.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let rem = s.len() - end;
    format!("{} ... <+{rem}B>", &s[..end])
}

/// Extract a UTF-8-safe match-centered window (`+/- radius_chars` around first match)
/// for long plaintext / Markdown lines (`> 300 chars`) instead of truncating from byte 0.
pub fn excerpt_around_match(s: &str, re: &Regex, radius_chars: usize) -> Option<String> {
    if s.chars().count() <= MATCH_EXCERPT_THRESHOLD_CHARS
        && s.len() <= MATCH_EXCERPT_THRESHOLD_CHARS
    {
        return None;
    }
    excerpt_around_match_force(s, re, radius_chars)
}

/// Same as `excerpt_around_match`, without the 300-char minimum length gate
/// (used for oversized JSON string fields > 160 B that match a query regex).
pub fn excerpt_around_match_force(s: &str, re: &Regex, radius_chars: usize) -> Option<String> {
    let m = re.find(s)?;
    let match_start = m.start();
    // Cap huge regex match spans (e.g. `.*foo`) so the excerpt remains compact
    let match_end = {
        let matched = &s[m.start()..m.end()];
        if matched.chars().count() > 240 {
            matched
                .char_indices()
                .nth(240)
                .map(|(off, _)| m.start() + off)
                .unwrap_or(m.end())
        } else {
            m.end()
        }
    };

    let win_start = if radius_chars == 0 {
        match_start
    } else {
        s[..match_start]
            .char_indices()
            .rev()
            .nth(radius_chars - 1)
            .map(|(idx, _)| idx)
            .unwrap_or(0)
    };
    let win_end = if radius_chars == 0 {
        match_end
    } else {
        s[match_end..]
            .char_indices()
            .nth(radius_chars)
            .map(|(off, _)| match_end + off)
            .unwrap_or(s.len())
    };

    let prefix = if win_start > 0 { "..." } else { "" };
    let suffix = if win_end < s.len() { "..." } else { "" };
    Some(format!(
        "{prefix}{}{suffix} <total {}B>",
        &s[win_start..win_end],
        s.len()
    ))
}
