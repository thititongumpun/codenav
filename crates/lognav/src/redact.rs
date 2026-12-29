use crate::model::{Level, Record, RecordBody};
use crate::signal::{analyze_text, detect_json_signal, detect_text_signal};
pub use ::redact::is_secret_key;
use ::redact::{
    describes, is_card_field, is_header, is_name_field, is_value_field, learn, style_of, Known,
    Style, MASK,
};
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::io::IsTerminal;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy)]
pub struct RedactConfig {
    pub redact_secrets: bool,
    pub redact_pii: bool,
}

impl RedactConfig {
    /// What these tools print normally goes to an AI agent, so only a person at a terminal can
    /// switch the masking off.
    pub fn from_flags(no_redact: bool, redact_pii: bool) -> Result<Self, (i32, String)> {
        if no_redact && !std::io::stdout().is_terminal() {
            return Err((
                2,
                "--no-redact works only when a person runs lognav in a terminal, not through a pipe or an agent".to_string(),
            ));
        }
        Ok(Self {
            redact_secrets: !no_redact,
            redact_pii,
        })
    }

    pub fn enabled(self) -> bool {
        self.redact_secrets || self.redact_pii
    }
}

struct PiiRegexes {
    email: Regex,
    mac: Regex,
    ipv4: Regex,
    gps: Regex,
}

fn pii_regexes() -> &'static PiiRegexes {
    static RE: OnceLock<PiiRegexes> = OnceLock::new();
    RE.get_or_init(|| PiiRegexes {
        email: Regex::new(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b").unwrap(),
        mac: Regex::new(r"\b(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}\b").unwrap(),
        ipv4: Regex::new(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b")
            .unwrap(),
        gps: Regex::new(r"-?\d{1,2}\.\d{4,},\s*-?\d{1,3}\.\d{4,}").unwrap(),
    })
}

pub fn is_pii_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "lat" | "lon" | "lng" | "latitude" | "longitude" | "gps" | "email" | "ip" | "mac"
    )
}

pub fn redact_str(input: &str, cfg: RedactConfig) -> String {
    redact_text(input, Style::Log, cfg)
}

fn redact_text(input: &str, style: Style, cfg: RedactConfig) -> String {
    let mut s = if cfg.redact_secrets {
        ::redact::text(input, style).into_owned()
    } else {
        input.to_string()
    };
    if cfg.redact_pii {
        let re = pii_regexes();
        if s.contains('@') {
            s = re.email.replace_all(&s, "<email>").into_owned();
        }
        if s.contains(':') || s.contains('-') {
            s = re.mac.replace_all(&s, "<mac>").into_owned();
        }
        if s.contains(',') && s.contains('.') {
            s = re.gps.replace_all(&s, "<gps>").into_owned();
        }
        if s.contains('.') {
            s = re.ipv4.replace_all(&s, "<ip>").into_owned();
        }
    }
    s
}

/// Redact the value of one field, by its name and by its content.
pub fn redact_field(field: &str, value: &str, cfg: RedactConfig) -> String {
    let mut val = Value::String(value.to_string());
    redact_named(field, &mut val, cfg, &mut Vec::new());
    match val {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

/// Redact every field of a record. Returns whether anything changed.
pub fn redact_json_value(val: &mut Value, cfg: RedactConfig) -> bool {
    let mut learned = Vec::new();
    let changed = walk(val, cfg, &mut learned);
    if !learned.is_empty() {
        forget(val, &Known::new(&learned));
    }
    changed
}

/// Mask everything in a record before any of it is shortened, normalized or grouped. A value that
/// one field names as a secret is masked in the other fields too.
pub fn mask_record(mut rec: Record, cfg: RedactConfig) -> Record {
    if !cfg.enabled() {
        return rec;
    }
    let style = match style_of(&rec.stream) {
        Style::Config => Style::Config,
        _ => Style::Log,
    };
    let changed = match &mut rec.body {
        RecordBody::Json { value, .. } => redact_json_value(value, cfg),
        RecordBody::Logcat { msg, raw, .. } => {
            let clean = redact_str(raw, cfg);
            let changed = clean != *raw;
            if changed {
                *msg = message_of(raw, &clean, msg, Style::Log, cfg);
                *raw = clean;
            }
            changed
        }
        RecordBody::Text { msg, raw, attrs } => {
            let clean = redact_text(raw, style, cfg);
            let changed = clean != *raw;
            if changed {
                *msg = message_of(raw, &clean, msg, style, cfg);
                *raw = clean;
                if let Some(a) = attrs {
                    redact_json_value(a, cfg);
                }
            }
            changed
        }
    };
    if changed && rec.signal.is_some() {
        let again = match &rec.body {
            RecordBody::Json { value, .. } => detect_json_signal(value).1,
            RecordBody::Logcat { msg, .. } => detect_text_signal(msg, rec.level).1,
            RecordBody::Text { raw, .. } => analyze_text(raw, Level::Unknown).1,
        };
        if let Some(old) = rec.signal.as_mut() {
            match again {
                Some(new) => {
                    old.signature = new.signature;
                    old.sample = new.sample;
                    old.group = new.group;
                }
                None => {
                    old.signature = redact_str(&old.signature, cfg);
                    old.sample = redact_str(&old.sample, cfg);
                    old.group = old.group.as_ref().map(|g| redact_str(g, cfg));
                }
            }
        }
    }
    rec
}

/// The masked message of a record. In `AuthToken: x` the prefix that the message lost names the
/// secret, so take the message out of the masked line.
fn message_of(raw: &str, clean: &str, msg: &str, style: Style, cfg: RedactConfig) -> String {
    let prefix = raw.strip_suffix(msg);
    match prefix.and_then(|p| clean.strip_prefix(p)) {
        Some(rest) => rest.to_string(),
        None => {
            let mut learned = Vec::new();
            ::redact::text_learning(raw, style, &mut learned);
            let msg = redact_text(msg, style, cfg);
            Known::new(&learned).mask(&msg).into_owned()
        }
    }
}

fn walk(val: &mut Value, cfg: RedactConfig, learned: &mut Vec<String>) -> bool {
    let mut changed = false;
    match val {
        Value::Object(map) => {
            // {"name": "DB_PASSWORD", "value": "…"}, {"loc": ["body", "password"], "input": "…"}
            let named = map
                .iter()
                .filter(|(k, _)| is_name_field(k))
                .filter_map(|(_, v)| v.as_str().or_else(|| v.as_array()?.last()?.as_str()))
                .find(|n| is_secret_key(n))
                .map(str::to_string);
            if cfg.redact_secrets {
                mask_bound(map, learned);
                changed |= mask_keys(map, learned);
            }
            // {"kind": "Secret", "data": {"any name": "…"}}
            let kind = map.get("kind").and_then(Value::as_str);
            let store = kind == Some("Secret");
            let stores = kind == Some("SecretList");
            if let Some(Value::Array(items)) = map.get_mut("items").filter(|_| stores) {
                for item in items.iter_mut().filter_map(Value::as_object_mut) {
                    item.insert("kind".into(), "Secret".into());
                }
            }
            let jwk = map.contains_key("kty");
            for (k, v) in map.iter_mut() {
                let lower = k.to_ascii_lowercase();
                let name = match &named {
                    _ if jwk
                        && matches!(k.as_str(), "d" | "p" | "q" | "dp" | "dq" | "qi" | "k") =>
                    {
                        "secret"
                    }
                    Some(n) if is_value_field(k) => n,
                    _ if store && matches!(lower.as_str(), "data" | "stringdata") => "secret",
                    _ => k,
                };
                changed |= redact_named(name, v, cfg, learned);
            }
        }
        Value::Array(arr) => {
            if cfg.redact_secrets {
                changed |= mask_command(arr, learned);
            }
            // [["token", "…"], …]
            let pair = |v: &Value| {
                v.as_array()
                    .is_some_and(|p| p.len() == 2 && p[0].is_string())
            };
            if arr.iter().all(pair) {
                for item in arr.iter_mut().filter_map(Value::as_array_mut) {
                    let name = item[0].as_str().unwrap_or_default().to_string();
                    changed |= redact_named(&name, &mut item[1], cfg, learned);
                    changed |= walk(&mut item[0], cfg, learned);
                }
                return changed;
            }
            // ["--password", "…"], ["Cookie", "…"]
            let mut flag: Option<String> = None;
            // Node's rawHeaders: ["host", "x", "apikey", "…"]
            let host = |v: &Value| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("host"));
            let headers = arr.len() % 2 == 0 && arr.iter().step_by(2).any(host);
            for (i, item) in arr.iter_mut().enumerate() {
                let named = headers && i % 2 == 0;
                let next = item
                    .as_str()
                    .filter(|s| ((named || s.starts_with('-')) && is_secret_key(s)) || is_header(s))
                    .map(str::to_string);
                changed |= match flag.take() {
                    Some(name) if next.is_none() => redact_named(&name, item, cfg, learned),
                    _ => walk(item, cfg, learned),
                };
                flag = next;
            }
        }
        Value::String(s) => {
            if cfg.redact_secrets {
                if let Cow::Owned(clean) = ::redact::text_learning(s, Style::Log, learned) {
                    *s = clean;
                    changed = true;
                }
            }
            if cfg.redact_pii {
                let pii_only = RedactConfig {
                    redact_secrets: false,
                    ..cfg
                };
                *s = redact_str(s, pii_only);
                changed = true;
            }
        }
        _ => {}
    }
    changed
}

/// {"sql": "INSERT … (name, password) VALUES (?, ?)", "bindings": ["bob", "…"]}: learn the values
/// that a statement puts into secret columns. {"columns": ["password"], "values": ["…"]} too.
fn mask_bound(map: &serde_json::Map<String, Value>, learned: &mut Vec<String>) {
    let lists = || map.values().filter_map(Value::as_array);
    for sql in map.values().filter_map(Value::as_str) {
        let lower = sql.to_ascii_lowercase();
        if sql.contains(['?', '$', '@']) && (lower.contains("insert") || lower.contains("update")) {
            for list in lists() {
                let bound = format!("{sql} {}", Value::Array(list.clone()));
                ::redact::text_learning(&bound, Style::Log, learned);
            }
        }
    }
    let list = |k: &str| map.get(k).and_then(Value::as_array);
    if let (Some(names), Some(values)) = (list("columns"), list("values")) {
        for (name, value) in names.iter().zip(values) {
            if name.as_str().is_some_and(is_secret_key) {
                learn(&compact(value), learned);
            }
        }
    }
}

/// {"https://x/?token=…": "down"}: a key can hold a secret too.
fn mask_keys(map: &mut serde_json::Map<String, Value>, learned: &mut Vec<String>) -> bool {
    let telling = |k: &String| k.len() >= 16 && k.contains([':', '=', '{', '.', '-', '_']);
    let clean: Vec<(String, String)> = map
        .keys()
        .filter(|k| telling(k))
        .filter_map(|k| match ::redact::text_learning(k, Style::Log, learned) {
            Cow::Owned(clean) => Some((k.clone(), clean)),
            Cow::Borrowed(_) => None,
        })
        .collect();
    rename(map, &clean);
    !clean.is_empty()
}

fn rename(map: &mut serde_json::Map<String, Value>, names: &[(String, String)]) {
    if names.is_empty() {
        return;
    }
    let renamed = std::mem::take(map).into_iter().map(|(k, v)| {
        let new = names.iter().find(|(old, _)| *old == k);
        (new.map_or(k, |(_, new)| new.clone()), v)
    });
    *map = renamed.collect();
}

/// The value of a field: masked whole if the name says that it is a secret.
pub fn redact_named(
    name: &str,
    val: &mut Value,
    cfg: RedactConfig,
    learned: &mut Vec<String>,
) -> bool {
    if cfg.redact_secrets && is_secret_key(name) {
        mask_all(name, val, learned);
        return true;
    }
    if cfg.redact_secrets {
        match val {
            Value::String(_) | Value::Number(_) if is_card_field(name, &compact(val)) => {
                learn(&compact(val), learned);
                *val = Value::String(MASK.to_string());
                return true;
            }
            // {"card": {"number": "…"}}
            Value::Object(map) => {
                for field in ["number", "no", "pan"] {
                    if let Some(v) = map.get_mut(field) {
                        if is_card_field(name, &compact(v)) {
                            *v = Value::String(MASK.to_string());
                        }
                    }
                }
            }
            // {"auth": ["user", "…"]}, but not a list of scopes
            Value::Array(items) if name == "auth" && items.len() == 2 => {
                let word = |s: &str| s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
                if items[1].as_str().is_some_and(|s| !word(s)) {
                    mask_all("password", &mut items[1], learned);
                    return true;
                }
            }
            _ => {}
        }
    }
    if cfg.redact_pii && is_pii_key(name) && !val.is_null() {
        let tag = match name.to_ascii_lowercase().as_str() {
            "email" => "<email>",
            "mac" => "<mac>",
            "ip" => "<ip>",
            _ => "<gps>",
        };
        *val = Value::String(tag.to_string());
        return true;
    }
    walk(val, cfg, learned)
}

fn compact(val: &Value) -> String {
    val.as_str().map_or_else(|| val.to_string(), str::to_string)
}

/// `["mysql", "-pSECRET"]`, `["curl", "-u", "user:SECRET"]`: read the list as one command line.
fn mask_command(items: &mut [Value], learned: &mut Vec<String>) -> bool {
    let words: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
    let Some(words) =
        words.filter(|w| w.first() == Some(&"AUTH") || w.iter().any(|s| s.starts_with('-')))
    else {
        return false;
    };
    let mut secrets = Vec::new();
    ::redact::text_learning(&words.join(" "), Style::Log, &mut secrets);
    let mut changed = false;
    for item in items.iter_mut() {
        let Value::String(s) = item else { continue };
        if let Some(lead) = secrets.iter().find_map(|v| s.strip_suffix(v.as_str())) {
            *s = format!("{lead}{}", MASK);
            changed = true;
        }
    }
    learned.append(&mut secrets);
    changed
}

fn mask_all(name: &str, val: &mut Value, learned: &mut Vec<String>) {
    let text = match val {
        Value::Null | Value::Bool(_) => return,
        Value::Array(items) => {
            return items.iter_mut().for_each(|v| mask_all(name, v, learned));
        }
        Value::Object(map) => {
            // {"tokens": {"x1y2z3…": "bob"}}
            let random = |k: &&String| {
                let digits = k.bytes().filter(u8::is_ascii_digit).count();
                k.len() >= 16 && digits >= 2 && !k.contains(['_', '-', '.', ' '])
            };
            let names: Vec<_> = map.keys().filter(random).cloned().collect();
            let names: Vec<_> = names.into_iter().map(|k| (k, MASK.to_string())).collect();
            rename(map, &names);
            for (k, v) in map.iter_mut() {
                // {"credentials": {"type": "basic", "user": "app", "value": "…"}}
                if is_secret_key(k) {
                    mask_all(k, v, learned);
                } else if v.is_object() || v.is_array() || !describes(k) {
                    // `auth` alone says too little: {"auth": {"key": "…"}}
                    let exact = name.eq_ignore_ascii_case("auth")
                        && matches!(k.as_str(), "key" | "value" | "parameter" | "bearer");
                    mask_all(if exact { "password" } else { name }, v, learned);
                }
            }
            return;
        }
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
    };
    if ::redact::value(name, &text, Style::Log) != text.as_str() {
        learn(&text, learned);
        *val = Value::String(MASK.to_string());
    }
}

fn forget(val: &mut Value, known: &Known) {
    match val {
        Value::Object(map) => {
            let names = map.keys().filter_map(|k| match known.mask(k) {
                Cow::Owned(clean) if clean != *k => Some((k.clone(), clean)),
                _ => None,
            });
            let names: Vec<_> = names.collect();
            rename(map, &names);
            map.values_mut().for_each(|v| forget(v, known));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| forget(v, known)),
        Value::String(s) => {
            if let Cow::Owned(clean) = known.mask(s) {
                *s = clean;
            }
        }
        _ => {}
    }
}
