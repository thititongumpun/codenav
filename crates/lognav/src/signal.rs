use crate::model::{lookup_dot_path, Level, Signal};
use crate::timestamp::{clock_end, leading_ts, ts_at, TS_FIELD_CANDIDATES};
use regex::Regex;
use serde_json::{Map, Value};
use std::ops::Range;
use std::sync::OnceLock;

struct SignalRegexes {
    benign_zero_err: Regex,
    exc_name: Regex,
    fatal_kw: Regex,
    error_kw: Regex,
    fail_kw: Regex,
    norm_uuid: Regex,
    norm_hex: Regex,
    ipv6_cand: Regex,
    norm_ip: Regex,
    norm_ts: Regex,
    norm_dur: Regex,
    norm_num: Regex,
    norm_any_num: Regex,
    norm_ws: Regex,
    norm_digit_groups: Regex,
    norm_id: Regex,
    norm_long_token: Regex,
    access: Regex,
    trailing_attrs: Regex,
    attr: Regex,
    rails_done: Regex,
    error_counter: Regex,
}

fn regexes() -> &'static SignalRegexes {
    static RE: OnceLock<SignalRegexes> = OnceLock::new();
    RE.get_or_init(|| SignalRegexes {
        // Words that look like a failure but say there was none: `0 errors`, `# fail 0`,
        // `CRITICAL: 0`, `Failed requests: 0`, `failed=false`, `fail-fast`, `status = 'FAILED'`
        benign_zero_err: Regex::new(
            r"(?ix)
            \b0\s+(?:[a-z]+(?:s|\(s\))\s+)?(?:errors?|fails?|failed|failures?|exceptions?|critical|fatal)\b
            |\b(?:errors?|err|fails?|failed|failures?|critical|fatal|error_count|err_count)
              (?:\s+[a-z]+s)?\s*(?:[:=]\s*|\s)0\b
            |\b(?:errors?|err|failed|failures?)=(?:false|none|null|nil|no)\b
            |\bno\s+errors?\b|\bwithout\s+errors?\b
            |\bfail-[a-z]|\bon-failure\b|\bcontinue-on-error\b
            |(?:=|\bIN\s*\(|,)\s*'(?:fail|failed|failure|error)'",
        )
        .unwrap(),
        exc_name: Regex::new(
            r"\b(?:[A-Za-z_][A-Za-z0-9_]*\.)*([A-Z][A-Za-z0-9_]*(?:Exception|Error|Fault|Panic))\b|\b(?:java\.lang\.|Uncaught )(Exception|Error)\b",
        )
        .unwrap(),
        fatal_kw: Regex::new(
            r"\b(?:FATAL|CRITICAL|PANIC|OOMKilled|SIGSEGV|SIGKILL)\b|Segmentation fault|panicked at|^fatal error: |\(core dumped\)|^terminate called after|\bOut of memory: Kill|\boom-kill\b|PHP Fatal error:",
        )
        .unwrap(),
        error_kw: Regex::new(
            r"(?:^\s*(?:\[?ERROR\]?|\bERROR\s*[-:\]])|\bERROR\b|Traceback \(most recent call last\):|Assertion failed|\bI/O error\b|\bERR_PNPM_)",
        )
        .unwrap(),
        fail_kw: Regex::new(r"(?i)\b(?:FAIL|FAILED|FAILURE)\b").unwrap(),
        norm_uuid: Regex::new(
            r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        )
        .unwrap(),
        norm_hex: Regex::new(r"\b0x[0-9a-fA-F]+\b|\b[0-9a-fA-F]{12,}\b").unwrap(),
        ipv6_cand: Regex::new(r"[0-9a-fA-F:]{3,39}").unwrap(),
        norm_ip: Regex::new(r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b").unwrap(),
        norm_ts: Regex::new(r"\b(?:\d{4}[-/]\d{2}[-/]\d{2}[T ]|\d{2}/[A-Z][a-z]{2}/\d{4}:)\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z| ?[+-]\d{2}:?\d{2})?\b").unwrap(),
        norm_dur: Regex::new(r"\b(?:\d+(?:\.\d+)?(?:ms|us|µs|ns|s|m|h))+\b").unwrap(),
        norm_num: Regex::new(r"\b\d{2,}\b").unwrap(),
        norm_any_num: Regex::new(r"\b\d+\b").unwrap(),
        norm_ws: Regex::new(r"\s+").unwrap(),
        // `123_456`: one id, not two numbers
        norm_digit_groups: Regex::new(r"\b\d+(?:_\d+)+\b").unwrap(),
        // `order_12345`; short suffixes such as `x86_64` or `worker_1` stay
        norm_id: Regex::new(r"_\d{4,}(?:_\d+)*\b").unwrap(),
        norm_long_token: Regex::new(r"\b[A-Za-z0-9]{8,}\b").unwrap(),
        // `"GET /x HTTP/1.1" 500`, `GET /x 500`, `GET https://x "HTTP/1.1 500`
        access: Regex::new(
            r#"\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+"?([^\s"]+)"?(\s+HTTP/[\d.]+")?\s+("HTTP/[\d.]+\s+)?(\d{3})\b"#,
        )
        .unwrap(),
        trailing_attrs: Regex::new(
            r#"(?:\s+[A-Za-z_][\w.\-]*=(?:"(?:[^"\\]|\\.)*"|[^\s"]+))+\s*$"#,
        )
        .unwrap(),
        rails_done: Regex::new(r"\bCompleted (\d{3}) [A-Z][a-z]").unwrap(),
        // A closed list of names: `max_5xx=50` is a limit, and `x=DOWN` is also a pressed key
        error_counter: Regex::new(
            r#"(?:^|[\s,;|(])((?:http_?|hrsp_|status_?)?5xx=)[1-9]\d*(?:[\s,;|)]|$)|(\bstate: "error", count: )[1-9]"#,
        )
        .unwrap(),
        attr: Regex::new(r#"([A-Za-z_][\w.\-]*)=("(?:[^"\\]|\\.)*"|[^\s"]+)"#).unwrap(),
    })
}

const LEVEL_KEYS: &[&str] = &[
    "level",
    "lvl",
    "severity",
    "log_level",
    "logLevel",
    "levelname",
    "log.level",
    "@l",
    "Level",
    "LogLevel",
    // OpenTelemetry
    "SeverityText",
    "severityText",
    "severity_text",
];
const ERR_KEYS: &[&str] = &[
    "err",
    "error",
    "exception",
    "exc",
    "fault",
    "failure",
    "error_msg",
    "errorMessage",
    "err_msg",
    "stack",
    "stacktrace",
    "traceback",
];
const STATUS_KEYS: &[&str] = &[
    "status",
    "statusCode",
    "status_code",
    "http_status",
    "res.statusCode",
    "response.status",
    "response.statusCode",
    "httpRequest.status",
    "http.status_code",
    "http.response.status_code",
    "elb_status_code",
    "target_status_code",
];
/// Attributes whose value says what went wrong, so it stays in the signature.
const TELLING_ATTRS: &[&str] = &[
    "err",
    "error",
    "exception",
    "cause",
    "reason",
    "code",
    "status",
    "kind",
    "type",
    "state",
];
const MSG_KEYS: &[&str] = &[
    "msg",
    "message",
    "text",
    "reason",
    "why",
    "detail",
    "details",
    "summary",
    "MESSAGE",
    "@m",
    "@mt",
    "Message",
    "MessageTemplate",
    "RenderedMessage",
    "short_message",
    "log",
    "desc",
    // OpenTelemetry, Google Cloud, Azure, Rust tracing
    "Body",
    "body",
    "textPayload",
    "jsonPayload.message",
    "properties.message",
    "fields.message",
];

/// Names that `detect_json_level` looks up next to `LEVEL_KEYS`.
const OTHER_LEVEL_KEYS: &[&str] = &[
    "short_message",
    "PRIORITY",
    "s",
    "SeverityNumber",
    "severityNumber",
    "at",
    "status",
];
const OUTCOME_KEYS: &[&str] = &["ok", "success", "succeeded", "failed"];

const HAS_LEVEL: u8 = 1;
const HAS_ERR: u8 = 2;
const HAS_STATUS: u8 = 4;
const HAS_MSG: u8 = 8;
const HAS_OUTCOME: u8 = 16;

/// Which groups of the names above an object may have, from one pass over its keys: a record has
/// few of them, and each lookup of a missing one costs time. A group it reports can be missing,
/// a group it does not report is not there.
fn groups_of(obj: &Map<String, Value>) -> u8 {
    static GROUPS: OnceLock<[u8; 1024]> = OnceLock::new();
    let slot = |key: &str| {
        let b = key.as_bytes();
        let at = |i: usize| b.get(i).map_or(0, |c| usize::from(*c));
        (at(0) * 7 + at(b.len() / 2) * 37 + at(b.len().wrapping_sub(1)) * 101 + b.len() * 211)
            % 1024
    };
    let groups = GROUPS.get_or_init(|| {
        let mut groups = [0; 1024];
        for (keys, group) in [
            (LEVEL_KEYS, HAS_LEVEL),
            (OTHER_LEVEL_KEYS, HAS_LEVEL),
            (ERR_KEYS, HAS_ERR),
            (STATUS_KEYS, HAS_STATUS),
            (MSG_KEYS, HAS_MSG),
            (OUTCOME_KEYS, HAS_OUTCOME),
        ] {
            for key in keys {
                groups[slot(key)] |= group;
                // `lookup_dot_path` also reads `{"log": {"level": …}}`
                groups[slot(key.split('.').next().unwrap_or(key))] |= group;
            }
        }
        groups
    });
    obj.keys().fold(0, |found, key| found | groups[slot(key)])
}

/// Level written in a JSON value: a name, or a pino/bunyan number.
pub fn level_of_value(v: &Value) -> Option<Level> {
    if let Some(s) = v.as_str() {
        return Level::parse_str(s);
    }
    match v.as_i64()? {
        10 => Some(Level::Trace),
        20 => Some(Level::Debug),
        30 => Some(Level::Info),
        40 => Some(Level::Warn),
        50 => Some(Level::Error),
        60 => Some(Level::Fatal),
        _ => None,
    }
}

/// Extract severity level from a JSON object (before any pruning).
pub fn detect_json_level(val: &Value) -> Level {
    let Some(obj) = val.as_object() else {
        return Level::Unknown;
    };
    let int = |k: &str| {
        let v = obj.get(k)?;
        v.as_i64().or_else(|| v.as_str()?.parse().ok())
    };
    // GELF and journald use syslog numbers
    if obj.contains_key("short_message") || obj.contains_key("PRIORITY") {
        if let Some(l) = int("PRIORITY")
            .or_else(|| int("level"))
            .and_then(Level::from_syslog)
        {
            return l;
        }
    }
    if let Some(l) = LEVEL_KEYS
        .iter()
        .find_map(|k| lookup_dot_path(val, k).and_then(level_of_value))
    {
        return l;
    }
    // MongoDB `"s":"E"`; Heroku router `at=error`
    let mongo = obj
        .get("s")
        .filter(|_| obj.contains_key("c") && obj.contains_key("t"));
    let otel = || match int("SeverityNumber").or_else(|| int("severityNumber"))? {
        1..=4 => Some(Level::Trace),
        5..=8 => Some(Level::Debug),
        9..=12 => Some(Level::Info),
        13..=16 => Some(Level::Warn),
        17..=20 => Some(Level::Error),
        21..=24 => Some(Level::Fatal),
        _ => None,
    };
    // Datadog writes the level to `status`
    let word = |k: &str| Level::from_word(obj.get(k)?.as_str()?);
    mongo
        .and_then(level_of_value)
        .or_else(otel)
        .or_else(|| word("at"))
        .or_else(|| word("status"))
        .unwrap_or(Level::Unknown)
}

fn http_status(val: &Value) -> Option<i64> {
    STATUS_KEYS.iter().find_map(|k| {
        let v = lookup_dot_path(val, k)?;
        let code = v.as_i64().or_else(|| v.as_str()?.parse().ok())?;
        (100..=599).contains(&code).then_some(code)
    })
}

/// Signal-Before-Prune: inspect the FULL JSON value before any de-bloating/pruning.
/// Returns `(inferred_level, optional_signal, is_http_4xx)`.
pub fn detect_json_signal(val: &Value) -> (Level, Option<Signal>, bool) {
    let mut level = Level::Unknown;
    let Some(obj) = val.as_object() else {
        if let Some(s) = val.as_str() {
            let (l, sig) = detect_text_signal(s, level);
            return (l, sig, false);
        }
        return (level, None, false);
    };

    let groups = groups_of(obj);
    let has = |group: u8| groups & group != 0;
    if has(HAS_LEVEL) {
        level = detect_json_level(val);
    }

    // 1. Explicit ok==false / success==false / failed==true
    let bool_fail = has(HAS_OUTCOME)
        && OUTCOME_KEYS
            .iter()
            .any(|k| obj.get(*k).and_then(Value::as_bool) == Some(*k == "failed"));

    // 2. Explicit non-null/non-empty err/error/exception fields (NEVER match null, "", false, 0, [], {})
    let mut err_field_val: Option<(String, String)> = None;
    for &k in ERR_KEYS.iter().filter(|_| has(HAS_ERR)) {
        if let Some(v) = obj.get(k) {
            if let Some(desc) = error_field(k, v) {
                err_field_val = Some((k.to_string(), desc));
                break;
            }
        }
    }
    // Also check one level deep inside nested objects for explicit error fields
    if err_field_val.is_none() {
        for (parent_k, parent_v) in obj {
            if let Some(child_obj) = parent_v.as_object() {
                if groups_of(child_obj) & HAS_ERR == 0 {
                    continue;
                }
                for &k in ERR_KEYS {
                    if let Some(v) = child_obj.get(k) {
                        if let Some(desc) = error_field(k, v) {
                            err_field_val = Some((format!("{parent_k}.{k}"), desc));
                            break;
                        }
                    }
                }
                if err_field_val.is_some() {
                    break;
                }
            }
        }
    }

    // 3. HTTP status codes
    let status = has(HAS_STATUS).then(|| http_status(val)).flatten();
    let http_5xx = status.filter(|c| *c >= 500);
    let is_4xx = status.is_some_and(|c| (400..=499).contains(&c));

    let failed = err_field_val.is_some() || http_5xx.is_some() || bool_fail || is_4xx;
    if !failed && level != Level::Unknown && level < Level::Warn {
        return (level, None, false);
    }
    let ctx_prefix = build_json_context_prefix(obj);

    // Prioritize strongest structured signal
    if let Some((ek, ev)) = err_field_val {
        // A logger that wrote WARN or INFO next to an error field meant it
        let sig_lvl = match level {
            Level::Unknown => Level::Error,
            l if l >= Level::Error => l,
            Level::Warn => Level::Warn,
            _ if bool_fail || http_5xx.is_some() => Level::Error,
            _ => Level::Warn,
        };
        let norm = normalize_signature(&ev);
        let msg = first_msg_str(val).map(|m| normalize_signature(&m));
        let head = match msg {
            Some(m) if !m.is_empty() && m != norm => truncate_clean(&m, 90),
            _ => String::new(),
        };
        let base = [ctx_prefix.as_str(), head.as_str()]
            .iter()
            .filter(|p| !p.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let sig = format!("{base} {ek}={norm}").trim_start().to_string();
        let sample = truncate_clean(&format!("{ek}={ev}"), 140);
        return (
            sig_lvl,
            Some(Signal {
                level: sig_lvl,
                kind: "err",
                signature: truncate_clean(&sig, 160),
                sample,
                group: (!head.is_empty()).then(|| format!("{} {base}", sig_lvl.as_name())),
            }),
            is_4xx,
        );
    }

    if let Some(code) = http_5xx {
        let sig_lvl = if level >= Level::Error {
            level
        } else {
            Level::Error
        };
        let msg_hint = first_msg_str(val).unwrap_or_default();
        let sig = if ctx_prefix.is_empty() {
            if msg_hint.is_empty() {
                format!("HTTP {code}")
            } else {
                format!("HTTP {code}: {}", normalize_signature(&msg_hint))
            }
        } else {
            format!("{ctx_prefix} HTTP {code}")
        };
        return (
            sig_lvl,
            Some(Signal {
                level: sig_lvl,
                kind: "http_5xx",
                signature: sig,
                sample: format!("status={code} {msg_hint}").trim().to_string(),
                group: None,
            }),
            is_4xx,
        );
    }

    if bool_fail {
        let sig_lvl = if level >= Level::Error {
            level
        } else {
            Level::Error
        };
        let msg_hint = first_msg_str(val).unwrap_or_default();
        let sig = if !msg_hint.is_empty() {
            let norm = normalize_signature(&msg_hint);
            if ctx_prefix.is_empty() {
                format!("ok=false {norm}")
            } else {
                format!("{ctx_prefix} ok=false {norm}")
            }
        } else if !ctx_prefix.is_empty() {
            format!("{ctx_prefix} ok=false")
        } else {
            "ok=false".to_string()
        };
        return (
            sig_lvl,
            Some(Signal {
                level: sig_lvl,
                kind: "ok=false",
                signature: sig,
                sample: truncate_clean(&format!("ok=false {msg_hint}"), 140),
                group: None,
            }),
            is_4xx,
        );
    }

    // 4. Structured level ERROR / FATAL
    if level >= Level::Error {
        let msg_hint = first_msg_str(val).unwrap_or_default();
        let sig = if !msg_hint.is_empty() {
            let norm = normalize_signature(&msg_hint);
            if ctx_prefix.is_empty() {
                format!("{}: {norm}", level.as_name())
            } else {
                format!("{ctx_prefix} {}: {norm}", level.as_name())
            }
        } else if !ctx_prefix.is_empty() {
            format!("{ctx_prefix} {}", level.as_name())
        } else {
            level.as_name().to_string()
        };
        return (
            level,
            Some(Signal {
                level,
                kind: "level",
                signature: sig,
                sample: truncate_clean(&msg_hint, 140),
                group: None,
            }),
            is_4xx,
        );
    }

    // 5. No level field: the message may be a complete log line of its own (`INFO …`, nested
    // JSON), as in Docker's `log` or CloudWatch's `message`
    if level == Level::Unknown && has(HAS_MSG) {
        for &k in MSG_KEYS {
            let Some(s) = lookup_dot_path(val, k).and_then(Value::as_str) else {
                continue;
            };
            let (l, sig, _) = analyze_text(s, Level::Unknown);
            if let Some(mut sig) = sig {
                if !ctx_prefix.is_empty() {
                    sig.signature = format!("{ctx_prefix} {}", sig.signature);
                    sig.group = sig.group.map(|g| format!("{ctx_prefix} {g}"));
                }
                return (l, Some(sig), is_4xx);
            }
            if l != Level::Unknown {
                level = l;
                break;
            }
        }
    }

    // 6. Track 4xx as Warn if no higher signal was found
    if is_4xx {
        if level == Level::Unknown {
            level = Level::Warn;
        }
        return (
            level,
            Some(Signal {
                level: Level::Warn,
                kind: "http_4xx",
                signature: if ctx_prefix.is_empty() {
                    "HTTP 4xx".to_string()
                } else {
                    format!("{ctx_prefix} HTTP 4xx")
                },
                sample: "HTTP 4xx".to_string(),
                group: None,
            }),
            true,
        );
    }

    // 7. Structured WARN level
    if level == Level::Warn {
        let msg_hint = first_msg_str(val).unwrap_or_default();
        let norm = normalize_signature(&msg_hint);
        let sig = if ctx_prefix.is_empty() {
            format!("WARN: {norm}")
        } else if norm.is_empty() {
            format!("{ctx_prefix} WARN")
        } else {
            format!("{ctx_prefix} WARN: {norm}")
        };
        return (
            level,
            Some(Signal {
                level: Level::Warn,
                kind: "warn",
                signature: sig,
                sample: truncate_clean(&msg_hint, 140),
                group: None,
            }),
            false,
        );
    }

    (level, None, false)
}

/// Level, signal and embedded fields of a plaintext record.
pub fn analyze_text(text: &str, known_level: Level) -> (Level, Option<Signal>, Option<Value>) {
    let first = first_line(text);
    let (attrs, whole) = match embedded_fields(first) {
        Some((v, whole)) => (Some(v), whole),
        None => (None, false),
    };
    if let (Some(v), true) = (&attrs, whole) {
        let (level, mut signal, _) = detect_json_signal(v);
        if let (Some(sig), (Some(svc), _)) = (signal.as_mut(), extract_service_prefix(first)) {
            sig.signature = format!("{svc} {}", sig.signature);
            sig.group = sig.group.take().map(|g| format!("{svc} {g}"));
        }
        return (level, signal, attrs);
    }
    let (level, signal) = detect_text_signal(text, known_level);
    (level, signal, attrs)
}

/// Fields written inside a text line, and whether they are the whole record (a JSON object
/// behind a transport prefix, or logfmt) rather than extras after a message.
fn embedded_fields(line: &str) -> Option<(Value, bool)> {
    if line.contains('{') {
        let body = strip_transport(line);
        if body.starts_with('{') {
            if let Ok(v @ Value::Object(_)) = serde_json::from_str(body) {
                return Some((v, true));
            }
        }
    }
    if line.contains('=') {
        let map = logfmt_fields(line);
        let has = |keys: &[&str]| keys.iter().any(|k| map.contains_key(*k));
        let level = has(LEVEL_KEYS);
        let whole = map
            .get("at")
            .and_then(Value::as_str)
            .is_some_and(|v| Level::from_word(v).is_some())
            || (has(&["msg", "message"]) && (level || has(ERR_KEYS) || has(TS_FIELD_CANDIDATES)))
            || (map.len() >= 4 && level);
        // `ERROR player died level=3 hp=0`: the logger's own level is in front
        let whole = whole && detect_text_level(line) == Level::Unknown;
        if whole || map.len() >= 2 {
            return Some((Value::Object(map), whole));
        }
    }
    // `message {"id":1}`
    let start = line.find(" {\"")? + 1;
    let mut values = serde_json::Deserializer::from_str(&line[start..]).into_iter::<Value>();
    match values.next() {
        Some(Ok(v @ Value::Object(_))) => Some((v, false)),
        _ => None,
    }
}

/// Drop what log shippers put before the application's own line: `svc |`, timestamps,
/// `stdout F`, `[pod/name]`.
fn strip_transport(line: &str) -> &str {
    let (_, mut rest) = extract_service_prefix(line);
    for _ in 0..4 {
        rest = rest.trim_start();
        if let Some(end) = ts_at(rest).map(|(end, _)| end).or_else(|| clock_end(rest)) {
            rest = &rest[end..];
        } else if let Some(after) = ["stdout F ", "stderr F ", "stdout P ", "stderr P "]
            .iter()
            .find_map(|p| rest.strip_prefix(p))
        {
            rest = after;
        } else if let Some(pos) = rest.strip_prefix('[').and_then(|r| r.find("] {")) {
            rest = &rest[pos + 2..];
        } else {
            break;
        }
    }
    rest.trim()
}

/// The next match of the `attr` regex at or after `at`, in a single ASCII line: the ranges of its
/// key and value.
fn next_attr(line: &str, mut at: usize) -> Option<(Range<usize>, Range<usize>)> {
    let b = line.as_bytes();
    loop {
        let eq = at + memchr::memchr(b'=', &b[at..])?;
        let in_key = |c: &&u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-');
        let mut key = eq - b[at..eq].iter().rev().take_while(in_key).count();
        key += b[key..eq]
            .iter()
            .take_while(|c| !c.is_ascii_alphabetic() && **c != b'_')
            .count();
        at = eq + 1;
        // Before the value: reading it again for each `=` of `=====` takes quadratic time
        if key == eq {
            continue;
        }
        let end = if b.get(at) == Some(&b'"') {
            let mut end = at + 1;
            loop {
                match b.get(end) {
                    None => break at,
                    Some(b'"') => break end + 1,
                    Some(b'\\') => end += 2,
                    Some(_) => end += 1,
                }
            }
        } else {
            let in_value = |c: &&u8| !matches!(c, b'\t'..=b'\r' | b' ' | b'"');
            at + b[at..].iter().take_while(in_value).count()
        };
        if at < end {
            return Some((key..eq, at..end));
        }
    }
}

/// `key=value key="quoted value"` pairs; words that are not pairs are skipped.
fn logfmt_fields(line: &str) -> Map<String, Value> {
    let mut map = Map::new();
    let mut insert = |key: &str, raw: &str| {
        let value = if let Some(q) = raw.strip_prefix('"') {
            // Go's %q is close enough to a JSON string; fall back to the text between the quotes
            serde_json::from_str(raw)
                .unwrap_or_else(|_| Value::String(q.trim_end_matches('"').to_string()))
        } else {
            match raw {
                "null" | "nil" | "<nil>" => Value::Null,
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => match raw.parse::<i64>() {
                    Ok(n) if n.to_string() == raw => Value::from(n),
                    _ => Value::String(raw.to_string()),
                },
            }
        };
        map.entry(key.to_string()).or_insert(value);
    };
    if line.is_ascii() {
        let mut at = 0;
        while let Some((key, value)) = next_attr(line, at) {
            at = value.end;
            insert(&line[key], &line[value]);
        }
    } else {
        for c in regexes().attr.captures_iter(line) {
            insert(&c[1], &c[2]);
        }
    }
    map
}

/// `(method, path, status, is_access_log_line)` of an HTTP request logged as text.
pub fn http_access(line: &str) -> Option<(&str, &str, i64, bool)> {
    static METHOD: OnceLock<Regex> = OnceLock::new();
    let method =
        METHOD.get_or_init(|| Regex::new("GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS").unwrap());
    if !method.is_match(line) {
        return None;
    }
    let c = regexes().access.captures(line)?;
    let code: i64 = c[5].parse().ok()?;
    let path = c.get(2)?.as_str();
    (100..=599).contains(&code).then_some((
        c.get(1)?.as_str(),
        path.split('?').next().unwrap_or(path),
        code,
        c.get(3).is_some() || c.get(4).is_some(),
    ))
}

/// Detect level and signal from a plaintext or logcat record.
pub fn detect_text_signal(text: &str, known_level: Level) -> (Level, Option<Signal>) {
    let first = first_line(text);
    let level = if known_level == Level::Unknown {
        detect_text_level(text)
    } else {
        known_level
    };
    let signal = |level: Level, kind: &'static str, signature: String| {
        let sig = Signal {
            level,
            kind,
            signature,
            sample: truncate_clean(first, 140),
            group: None,
        };
        (level, Some(sig))
    };

    if let Some((method, path, code, access_log)) = http_access(first) {
        let svc = extract_service_prefix(first).0;
        let svc = svc.map(|s| format!("{s} ")).unwrap_or_default();
        if code >= 500 && level < Level::Error {
            let sig = normalize_tokens(&format!("{svc}HTTP {code} {method} {path}"), 140).replacen(
                "HTTP <n>",
                &format!("HTTP {code}"),
                1,
            );
            return signal(Level::Error, "http_5xx", sig);
        }
        if code >= 400 && level < Level::Warn {
            return signal(Level::Warn, "http_4xx", format!("{svc}HTTP {code}"));
        }
        if access_log && level < Level::Warn {
            return (level, None);
        }
    }
    let rails = first
        .contains("Completed ")
        .then(|| regexes().rails_done.captures(first));
    if let Some(c) = rails.flatten() {
        if c[1].starts_with('5') && level < Level::Error {
            let rest = &first[c.get(0).map_or(0, |m| m.start())..];
            let sig = format!("HTTP {}: {}", &c[1], normalize_tokens(rest, 120));
            return signal(Level::Error, "http_5xx", sig);
        }
    }
    if is_test_progress(strip_leading_ts(first)) {
        return (level, None);
    }

    // A level the application wrote wins over failure words in the message. Only an attached
    // stack trace can raise it.
    let multi_line = text.trim_end().contains('\n');
    let has_stack = level < Level::Warn && multi_line;
    if level == Level::Unknown || level >= Level::Error || has_stack {
        if let Some((found, kind, sig)) = match_failure_in_text(text) {
            // `ERROR charge failed` + traceback: keep the message next to the exception
            let sig = if level >= Level::Error
                && multi_line
                && !is_dotnet_header(first)
                && match_failure_in_text(first).is_none_or(|(_, k, _)| k != kind)
            {
                truncate_clean(&format!("{}: {sig}", normalize_signature(first)), 200)
            } else {
                sig
            };
            return signal(found.max(level), kind, sig);
        }
    }
    if level >= Level::Warn {
        let head = if is_dotnet_header(first) {
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            first.to_string()
        };
        let kind = if level == Level::Warn {
            "warn"
        } else {
            "level"
        };
        let sig = format!("{}: {}", level.as_name(), normalize_signature(&head));
        return signal(level, kind, sig);
    }
    if level == Level::Unknown && (first.contains("5xx=") || first.contains("\"error\", count: ")) {
        if let Some(c) = regexes().error_counter.captures(first) {
            let name = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
            return signal(Level::Warn, "counter", format!("{name}<n>"));
        }
    }
    (level, None)
}

/// `=== RUN TestError`, `ok 1 - throws TypeError`, `test_error PASSED`: a test name or a commit
/// subject is not a failure.
fn is_test_progress(line: &str) -> bool {
    [
        "=== RUN",
        "=== PAUSE",
        "=== CONT",
        "--- PASS",
        "--- SKIP",
        "PASS ",
        "ok  \t",
        "✓ ",
        "✔ ",
        "HEAD is now at ",
    ]
    .iter()
    .any(|p| line.starts_with(p))
        || line.ends_with(" PASSED")
        || line.contains(" PASSED ")
        || line
            .strip_prefix("ok ")
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// `fail: Shop.PayController[0]`: the message is on the next, indented line.
pub fn is_dotnet_header(line: &str) -> bool {
    ["trce: ", "dbug: ", "info: ", "warn: ", "fail: ", "crit: "]
        .iter()
        .any(|p| line.starts_with(p))
        && line.trim_end().ends_with(']')
}

/// Frames that tools draw around an error (`│ Error: …`, ` ⨯ Error: …`).
fn strip_decoration(line: &str) -> &str {
    line.trim_start_matches([
        ' ', '│', '╷', '╵', '┃', '⨯', '✖', '✗', '✘', '×', '❌', '●', '▲',
    ])
}

/// Level written in the header of a text line, before the message starts.
///
/// Walks over header tokens (times, PIDs, `[thread]`, `logger.name`). A few plain words are
/// skipped too (host, container or job name), but after one only an uppercase level name counts.
pub fn detect_text_level(line: &str) -> Level {
    let (_, line) = extract_service_prefix(first_line(line));
    let mut rest = strip_decoration(line);
    let mut fallback = Level::Unknown;
    // syslog `<PRI>`, optionally followed by the RFC 5424 version
    if let Some((pri, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
        if let Some(l) = pri
            .parse::<i64>()
            .ok()
            .and_then(|p| Level::from_syslog(p & 7))
        {
            fallback = l;
            rest = after.strip_prefix("1 ").unwrap_or(after);
        }
    }
    if rest.starts_with("ERR_PNPM_") {
        return Level::Error;
    }
    let mut after_ts = false;
    let mut skipped = 0;
    let mut prev = "";
    for n in 0..14 {
        rest = rest.trim_start_matches([' ', '\t', '|', '#', ']', ',']);
        let inner = rest.strip_prefix('[').unwrap_or(rest);
        if let Some((end, _)) = ts_at(inner) {
            // klog: `E1229 17:00:00.123456`
            let b = inner.as_bytes();
            if b[1].is_ascii_digit() && !b[0].is_ascii_digit() {
                return Level::parse_str(&inner[..1]).unwrap_or(fallback);
            }
            let syslog = b[0].is_ascii_alphabetic();
            rest = &inner[end..];
            if syslog && !rest.starts_with(']') {
                // `Dec 29 17:00:00 myhost app[1]:`: the host may be any word
                if let Some((host, after)) = rest.trim_start().split_once(' ') {
                    if level_token(host, false).is_none() && !host.ends_with(':') {
                        rest = after;
                    }
                }
            }
            (after_ts, skipped, prev) = (true, 0, "");
            continue;
        }
        if let Some(end) = clock_end(inner) {
            rest = &inner[end..];
            after_ts = true;
            continue;
        }
        let end = if rest.starts_with('[') {
            rest.find(']').filter(|p| *p <= 80).map(|p| p + 1)
        } else {
            None
        };
        let end = end.unwrap_or_else(|| rest.find([' ', '\t', '|', ',']).unwrap_or(rest.len()));
        let (tok, tail) = rest.split_at(end);
        // Keys of a JSON body are not header words: `10:01:02 {"ok": true, "err": null}`
        if tok.is_empty() || tok == "{" || tok.starts_with("{\"") {
            break;
        }
        let next = tail.trim_start();
        // `# ERROR: 0`, `(HIGH: 0, CRITICAL: 0)` are counts
        let after_number = next.trim_start_matches(|c: char| c.is_ascii_digit());
        let counts = tok.ends_with(':')
            && after_number.len() < next.len()
            && (after_number.trim().is_empty() || after_number.starts_with([')', ',']));
        if !counts {
            // What makes a lowercase or capitalised word a level and not part of a sentence
            let column = after_ts && (tail.starts_with('\t') || tail.starts_with("  "));
            let located = prev.bytes().any(|b| b.is_ascii_digit())
                && (prev.ends_with(':')
                    || prev
                        .split_once(':')
                        .is_some_and(|(l, c)| is_number(l) && is_number(c)));
            let first_word =
                n == 0 && next.starts_with(|c: char| c.is_ascii_uppercase() || c == '"');
            let marked =
                column || located || prev == "npm" || prev == "-" || (first_word && tok == "error");
            let level = if skipped == 0 {
                level_token(tok, marked)
            } else {
                strict_level(tok)
            };
            if let Some(l) = level
                .or_else(|| (skipped == 0).then(|| letter_level(n, tok, next, prev, after_ts))?)
            {
                return l;
            }
        }
        let header_like = tok.starts_with(['[', '<'])
            || tok.bytes().any(|b| b.is_ascii_digit())
            || tok.contains(['-', '_', '.', '/', '@', '$', ':'])
            || matches!(tok, "npm" | "stdout" | "stderr" | "F" | "P")
            // `ts - logger - LEVEL - msg`, `logger | LEVEL`, `ts,LEVEL,logger`
            || (prev == "-" && next.starts_with("- "))
            || tail.starts_with(',')
            || next.starts_with('|');
        if !header_like {
            skipped += 1;
            // `job name<TAB>step name<TAB>2026-…Z ##[error]…`
            if skipped > 3 {
                match leading_ts(line).filter(|(start, ..)| *start > line.len() - rest.len()) {
                    Some((start, ..)) => rest = &line[start..],
                    None => break,
                }
                continue;
            }
        }
        prev = tok;
        rest = tail;
    }
    fallback
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Full level names in capitals, for places where a sentence may already have started.
fn strict_level(tok: &str) -> Option<Level> {
    let word = tok.trim_matches(|c: char| "[](){}<>:-*".contains(c));
    matches!(
        word,
        "FATAL" | "CRITICAL" | "SEVERE" | "ERROR" | "WARN" | "WARNING" | "INFO" | "DEBUG" | "TRACE"
    )
    .then(|| Level::from_word(word))?
}

/// Levels written as one letter.
fn letter_level(n: usize, tok: &str, next: &str, prev: &str, after_ts: bool) -> Option<Level> {
    let letter = tok.get(..1)?;
    let level = Level::parse_str(letter).filter(|_| letter != "A" && letter != "a")?;
    let upper = letter.as_bytes()[0].is_ascii_uppercase();
    let found = match &tok[1..] {
        // Android and MongoDB: `… 1234 1235 E Tag:`, `<ts> I NETWORK`
        "" => after_ts && prev.bytes().all(|b| b.is_ascii_digit()),
        // apt `E: Unable to locate`, kotlinc `e: file:///…`
        ":" => {
            n == 0
                && matches!(letter, "E" | "W" | "e" | "w")
                && (upper || next.starts_with("file:"))
        }
        // logcat `E/Tag( 123): …`, `E/Tag: …`
        t if t.starts_with('/') && t.len() > 1 => {
            upper
                && (n == 0 || after_ts)
                && (next.starts_with(['(', ':']) || t.contains('(') || t.ends_with(':'))
        }
        _ => false,
    };
    found.then_some(level)
}

/// Read one header token as a level: `ERROR`, `[error]`, `<Error>:`, `[core:error]`,
/// `production.ERROR:`, `ERRO[0002]`, `INFO/MainProcess]`, `WARNING:logger:message`, `error:`.
/// Lowercase needs something to mark it as a level.
fn level_token(tok: &str, marked: bool) -> Option<Level> {
    // PostgreSQL: the statement it logs is not an event
    if matches!(
        tok,
        "LOG:" | "STATEMENT:" | "DETAIL:" | "HINT:" | "CONTEXT:"
    ) {
        return Some(Level::Info);
    }
    let bracketed = tok.starts_with(['[', '<']);
    let core = tok.trim_matches(|c: char| "[](){}<>|,;\"*-!:".contains(c));
    let end = core.find([':', '[', '/', ',']).unwrap_or(core.len());
    let word = &core[..end];
    if let Some(level) = Level::from_word(word) {
        // `fail:` is .NET's error; `Alert` or `notice` alone are just words
        let delimited =
            core[end..].starts_with([':', '[']) || tok.trim_end_matches(')').ends_with(':');
        if marked || bracketed || delimited || word.bytes().all(|b| b.is_ascii_uppercase()) {
            return Some(level);
        }
    }
    let last = if bracketed {
        core.rsplit_once(':')?.1
    } else if tok.ends_with(':') {
        core.rsplit_once('.')?.1
    } else {
        return None;
    };
    Level::from_word(last).filter(|_| bracketed || last.bytes().all(|b| b.is_ascii_uppercase()))
}

/// Extract optional Docker Compose / k8s leading `service | <rest>` tag.
/// Rejects Markdown table rows (starting or ending with `|`).
pub fn extract_service_prefix(line: &str) -> (Option<&str>, &str) {
    let trimmed = line.trim_start();
    if trimmed.starts_with('|') || trimmed.trim_end().ends_with('|') {
        return (None, trimmed);
    }
    let search_len = trimmed.len().min(48);
    let mut bound = search_len;
    while bound > 0 && !trimmed.is_char_boundary(bound) {
        bound -= 1;
    }
    if let Some(pipe_pos) = trimmed[..bound].find('|') {
        let lhs = trimmed[..pipe_pos].trim_end();
        let rhs = trimmed[pipe_pos + 1..].trim_start();
        if !lhs.is_empty()
            && lhs.len() <= 40
            && !rhs.is_empty()
            && lhs.as_bytes()[0].is_ascii_alphanumeric()
            && lhs
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return (Some(lhs), rhs);
        }
    }
    (None, trimmed)
}

fn strip_leading_ts(s: &str) -> &str {
    let trimmed = strip_decoration(s);
    let (start, end) = match leading_ts(trimmed) {
        // Not the value of `time="…"`
        Some((start, end, _)) if !trimmed[..start].ends_with(['=', '"']) => (start, end),
        _ => {
            let start = usize::from(trimmed.starts_with('['));
            match clock_end(&trimmed[start..]) {
                Some(len) => (start, start + len),
                None => return trimmed,
            }
        }
    };
    let rest = &trimmed[end..];
    // `[ts]`, but also `[ts: INFO/MainProcess]` and `[ts #123]`
    let close = if trimmed[..start].ends_with('[') {
        rest.find(']').filter(|p| *p <= 48)
    } else {
        None
    };
    rest[close.map_or(0, |p| p + 1)..].trim_start_matches([' ', '\t', ',', '|'])
}

/// Strip leading `<ts> LEVEL [pid ---] [thread] logger - ` boilerplate from plaintext log lines
/// while keeping the core error/exception class and message intact.
pub fn strip_log_boilerplate(s: &str) -> &str {
    let mut cur = strip_decoration(s);
    if let Some((pri, after)) = cur.strip_prefix('<').and_then(|r| r.split_once('>')) {
        if !pri.is_empty() && pri.bytes().all(|b| b.is_ascii_digit()) {
            cur = after.strip_prefix("1 ").unwrap_or(after);
        }
    }
    let mut after_ts = strip_leading_ts(cur);
    for p in ["stdout F ", "stderr F ", "stdout P ", "stderr P "] {
        after_ts = after_ts.strip_prefix(p).unwrap_or(after_ts);
    }
    after_ts = strip_leading_ts(after_ts.trim_start_matches("##"));
    let stripped_ts = after_ts.len() < cur.len();
    cur = after_ts.trim_start();

    // Strip optional severity token (`ERROR`, `[ERROR]`, `WARN`, `INFO`, `DEBUG`, `TRACE`, etc.)
    // without stripping `FATAL` from `FATAL EXCEPTION: ...`
    let mut stripped_level = false;
    {
        let (bracketed, inner) = if let Some(rest) = cur.strip_prefix('[') {
            (true, rest)
        } else {
            (false, cur)
        };
        let tok_len = inner
            .bytes()
            .take_while(|b| b.is_ascii_alphabetic())
            .count();
        let tok = &inner[..tok_len];
        let level = Level::from_word(tok);
        let is_lvl = match tok {
            "PANIC" | "FAIL" => false,
            _ if tok.bytes().all(|b| b.is_ascii_uppercase()) => level.is_some(),
            _ => {
                let marked = bracketed || inner[tok_len..].starts_with([':', '\t']);
                marked && level.is_some_and(|l| l <= Level::Error)
            }
        };
        if is_lvl {
            let after = &inner[tok_len..];
            let next_rest = if bracketed {
                after.strip_prefix(']')
            } else if after.is_empty()
                || after.starts_with(' ')
                || after.starts_with('\t')
                || after.starts_with(':')
                || after.starts_with('-')
                || after.starts_with('|')
                || after.starts_with(',')
            {
                Some(after)
            } else {
                None
            };
            if let Some(rest) = next_rest {
                let candidate = rest.trim_start_matches([' ', '\t', '|', ',']);
                let keep_fatal_exc = tok == "FATAL"
                    && candidate
                        .get(..9)
                        .is_some_and(|p| p.eq_ignore_ascii_case("EXCEPTION"));
                if !candidate.is_empty() && !keep_fatal_exc {
                    // Don't strip bare `FATAL: ...` inside a message if we didn't have a timestamp
                    let is_fatal_colon = tok == "FATAL" && rest.starts_with(':') && !stripped_ts;
                    if !is_fatal_colon {
                        cur = candidate;
                        stripped_level = true;
                    }
                }
            }
        }
    }

    // Strip optional Spring Boot `<pid> --- `
    {
        let digits = cur.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 {
            let after_digits = cur[digits..].trim_start();
            if let Some(after_dashes) = after_digits.strip_prefix("---") {
                if after_dashes.starts_with(' ') || after_dashes.starts_with('\t') {
                    let cand = after_dashes.trim_start();
                    if !cand.is_empty() {
                        cur = cand;
                    }
                }
            }
        }
    }

    // Strip up to 2 leading bracketed metadata tokens like `[http-nio-8080-exec-1]`
    for _ in 0..2 {
        if let Some(rest) = cur.strip_prefix('[') {
            if let Some(close) = rest.find(']') {
                if close > 0 && close <= 64 {
                    let after = rest[close + 1..].trim_start();
                    if !after.is_empty() {
                        cur = after;
                        continue;
                    }
                }
            }
        }
        break;
    }

    // Strip bare leading `- ` or `: ` left after timestamp/level stripping
    if stripped_ts || stripped_level {
        // `- logger - LEVEL - message`, `| LEVEL | module - message`
        for sep in [" - ", " | "] {
            let head_end = cur.char_indices().nth(80).map_or(cur.len(), |(i, _)| i);
            let lead = cur.trim_start_matches(['-', '|', ' ']);
            let offset = cur.len() - lead.len();
            let mut pos = offset;
            for part in cur[offset..head_end].split(sep).take(3) {
                let end = pos + part.len();
                if Level::from_word(part.trim()).is_some() && cur[end..].starts_with(sep) {
                    cur = cur[end + sep.len()..].trim_start();
                    break;
                }
                pos = end + sep.len();
            }
        }
        if let Some(rest) = cur.strip_prefix("- ").or_else(|| cur.strip_prefix(": ")) {
            let cand = rest.trim_start();
            if !cand.is_empty() {
                cur = cand;
            }
        }
    }

    // Strip Java/Spring/Python logger name followed by ` - ` or `<spaces>: `
    // NEVER strip an Exception/Error/Fault/Panic/FATAL token!
    let look_len = cur.len().min(96);
    let mut bound = look_len;
    while bound > 0 && !cur.is_char_boundary(bound) {
        bound -= 1;
    }
    let head = &cur[..bound];
    if let Some(dash_pos) = head.find(" - ") {
        let logger = head[..dash_pos].trim();
        let after = cur[dash_pos + 3..].trim_start();
        if is_logger_token(logger) && !after.is_empty() {
            cur = after;
        }
    } else if let Some(colon_pos) = head.find(" : ") {
        let logger = head[..colon_pos].trim();
        let after = cur[colon_pos + 3..].trim_start();
        if is_logger_token(logger) && !after.is_empty() {
            cur = after;
        }
    } else if let Some(pos) = find_padded_spring_colon(head) {
        let logger = head[..pos].trim();
        let after = cur[pos + 1..].trim_start();
        if is_logger_token(logger) && !after.is_empty() {
            cur = after;
        }
    }

    cur
}

fn find_padded_spring_colon(s: &str) -> Option<usize> {
    // Matches Spring Boot padded logger column like `o.a.c.c.C.[.[.[/].[dispatcherServlet]    : msg`
    let bytes = s.as_bytes();
    (2..bytes.len()).find(|&i| {
        bytes[i] == b':' && bytes[i - 1] == b' ' && i + 1 < bytes.len() && bytes[i + 1] == b' '
    })
}

fn is_logger_token(tok: &str) -> bool {
    if tok.len() < 2 || tok.len() > 80 {
        return false;
    }
    if tok.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if tok.contains("Exception")
        || tok.contains("Error")
        || tok.contains("Fault")
        || tok.contains("Panic")
        || tok.contains("FATAL")
        || tok.contains("panicked")
    {
        return false;
    }
    tok.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'.' | b'_' | b'$' | b'-' | b'/' | b'[' | b']' | b':')
    })
}

fn match_failure_in_text(text: &str) -> Option<(Level, &'static str, String)> {
    // One word of every pattern below. No word has a space: taking out `0 errors` leaves one, so
    // that could complete a phrase that is not in `text`.
    static WORDS: OnceLock<Regex> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        Regex::new(
            r"FATAL|CRITICAL|PANIC|OOMKilled|SIGSEGV|SIGKILL|Segmentation|panicked|fatal|dumped\)|terminate|memory:|oom-kill|Fatal|Exception|Error|Fault|Panic|ERROR|Traceback|Assertion|I/O|ERR_PNPM_|(?i:fail)",
        )
        .unwrap()
    });
    if !words.is_match(text) {
        return None;
    }
    let re = regexes();
    let first = first_line(text);
    let (first_svc, _) = extract_service_prefix(first);

    // Exclude benign zero-error summaries like "0 errors", "errors: 0", "err=0", "fail=0"
    let cleaned = if re.benign_zero_err.is_match(text) {
        re.benign_zero_err.replace_all(text, " ").into_owned()
    } else {
        String::new()
    };
    let haystack = if cleaned.is_empty() {
        text
    } else {
        cleaned.as_str()
    };

    // 1. Fatal / panic / OOM
    if re.fatal_kw.is_match(haystack) {
        let focus = find_best_signal_line(haystack, &re.fatal_kw).unwrap_or(first);
        let exc_anchor = re
            .exc_name
            .captures(focus)
            .and_then(|c| c.get(0))
            .map(|m| m.as_str());
        return Some((
            Level::Fatal,
            "panic",
            normalize_signal_focus(focus, first_svc, exc_anchor),
        ));
    }

    // 2. Named Exception / Error class (e.g. SocketTimeoutException, ValueError, OutOfMemoryError)
    for caps in re.exc_name.captures_iter(haystack) {
        let Some(name) = caps.get(1).or(caps.get(2)) else {
            continue;
        };
        let exc = name.as_str();
        // `GET /ErrorBoundaryError.js` names a file, not a failure
        let in_path = haystack[..name.start()].ends_with('/')
            && haystack[name.end()..].starts_with(['.', '/', '?', ' ']);
        if in_path || is_benign_exception_word(exc) {
            continue;
        }
        let focus = find_line_containing(haystack, exc).unwrap_or(first);
        let norm = normalize_signal_focus(focus, first_svc, caps.get(0).map(|m| m.as_str()));
        let sig = if norm.contains(exc) {
            norm
        } else {
            format!("{exc}: {norm}")
        };
        return Some((Level::Error, "exc", sig));
    }

    // 3. Explicit ERROR / Traceback / Assertion failed
    if re.error_kw.is_match(haystack) {
        let focus = find_best_signal_line(haystack, &re.error_kw).unwrap_or(first);
        return Some((
            Level::Error,
            "error",
            normalize_signal_focus(focus, first_svc, None),
        ));
    }

    // 4. Explicit FAIL / FAILED / FAILURE
    if re.fail_kw.is_match(haystack) {
        let focus = find_best_signal_line(haystack, &re.fail_kw).unwrap_or(first);
        return Some((
            Level::Error,
            "fail",
            normalize_signal_focus(focus, first_svc, None),
        ));
    }

    None
}

fn normalize_signal_focus(
    focus: &str,
    fallback_svc: Option<&str>,
    exc_anchor: Option<&str>,
) -> String {
    let (svc, rest) = extract_service_prefix(focus);
    let svc = svc.or(fallback_svc);
    let mut core = strip_log_boilerplate(rest);
    // If verbose prefix before the exception class would push the exception past 140 chars,
    // jump directly to the exception class name so it's NEVER cut off!
    if let Some(exc) = exc_anchor {
        if core.len() > 120 {
            if let Some(pos) = core.find(exc) {
                if pos > 24 {
                    core = &core[pos..];
                }
            }
        }
    }
    let combined = match svc {
        Some(tag) if !core.is_empty() => format!("{tag} {core}"),
        Some(tag) => tag.to_string(),
        None => core.to_string(),
    };
    normalize_tokens(&mask_trailing_attrs(&combined), 140)
}

fn is_benign_exception_word(w: &str) -> bool {
    matches!(w, "NoError" | "ZeroError" | "NonError")
}

fn find_best_signal_line<'a>(text: &'a str, re: &Regex) -> Option<&'a str> {
    for line in text.lines() {
        let t = line.trim();
        if !t.is_empty() && re.is_match(t) {
            return Some(t);
        }
    }
    None
}

fn find_line_containing<'a>(text: &'a str, needle: &str) -> Option<&'a str> {
    // Prefer the last matching line for Python tracebacks (the actual `ValueError: ...` line)
    let mut found = None;
    for line in text.lines() {
        let t = line.trim();
        if t.contains(needle) {
            found = Some(t);
            // For Java stacktraces, the first line has the primary exception
            if !text.contains("Traceback (most recent call last):") {
                return found;
            }
        }
    }
    found
}

/// `stack: "prod-eu"` names a deployment; only a real trace counts as an error.
fn error_field(key: &str, v: &Value) -> Option<String> {
    if let ("stack" | "stacktrace" | "traceback", Some(s)) = (key, v.as_str()) {
        let trace = s.contains('\n') || s.contains("Error") || s.contains("Exception");
        return trace.then(|| non_empty_error_value(v))?;
    }
    non_empty_error_value(v)
}

/// Returns `Some(description)` ONLY if the value represents a genuine non-empty error.
/// Explicitly rejects `null`, `""`, `false`, `0`, `"0"`, `"null"`, `"none"`, `"ok"`, `[]`, `{}`.
pub fn non_empty_error_value(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(false) => None,
        Value::Bool(true) => Some("true".to_string()),
        Value::Number(n) => {
            if n.as_i64() == Some(0) || n.as_u64() == Some(0) || n.as_f64() == Some(0.0) {
                None
            } else {
                Some(n.to_string())
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty()
                || t.eq_ignore_ascii_case("null")
                || t.eq_ignore_ascii_case("none")
                || t.eq_ignore_ascii_case("nil")
                || t.eq_ignore_ascii_case("ok")
                || t.eq_ignore_ascii_case("false")
                || t == "0"
            {
                None
            } else {
                Some(first_line(t).to_string())
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                None
            } else {
                Some(truncate_clean(&v.to_string(), 100))
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                None
            } else if let Some(msg) = map
                .get("message")
                .or_else(|| map.get("msg"))
                .or_else(|| map.get("type"))
                .and_then(Value::as_str)
            {
                if !msg.trim().is_empty() {
                    Some(first_line(msg).to_string())
                } else {
                    Some(truncate_clean(&v.to_string(), 100))
                }
            } else {
                Some(truncate_clean(&v.to_string(), 100))
            }
        }
    }
}

fn build_json_context_prefix(obj: &serde_json::Map<String, Value>) -> String {
    let mut parts = Vec::new();
    for k in ["event", "what", "service", "component", "tag", "module"] {
        if let Some(s) = obj.get(k).and_then(Value::as_str) {
            if !s.is_empty() && s.len() <= 32 {
                parts.push(s.to_string());
                if parts.len() == 2 {
                    break;
                }
            }
        }
    }
    parts.join("/")
}

pub fn first_msg_str(val: &Value) -> Option<String> {
    for &k in MSG_KEYS {
        if let Some(s) = lookup_dot_path(val, k).and_then(Value::as_str) {
            let t = first_line(s).trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    // structlog puts the message in `event`; short ones are already the context prefix
    val.get("event")
        .and_then(Value::as_str)
        .filter(|s| s.len() > 32)
        .map(|s| first_line(s).to_string())
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s).trim()
}

/// Normalize dynamic IDs/numbers/timestamps/IPs/durations/hex so equivalent errors cluster cleanly.
pub fn normalize_signature(raw: &str) -> String {
    let line = first_line(raw);
    let (svc, rest) = extract_service_prefix(line);
    let core = mask_trailing_attrs(strip_log_boilerplate(rest));
    let combined = match svc {
        Some(tag) if !core.is_empty() => format!("{tag} {core}"),
        Some(tag) => tag.to_string(),
        None => core.to_string(),
    };
    normalize_tokens(&combined, 140)
}

/// `connect failed host=a port=1 err=refused` -> `connect failed host=<v> port=<v> err=refused`:
/// attributes vary per record, the message does not.
fn mask_trailing_attrs(s: &str) -> std::borrow::Cow<'_, str> {
    let re = regexes();
    let Some(m) = re.trailing_attrs.find(s).filter(|m| m.start() > 0) else {
        return s.into();
    };
    let masked = re.attr.replace_all(m.as_str(), |c: &regex::Captures| {
        if TELLING_ATTRS.contains(&&c[1]) {
            c[0].to_string()
        } else {
            format!("{}=<v>", &c[1])
        }
    });
    format!("{}{masked}", &s[..m.start()]).into()
}

fn normalize_tokens(input: &str, max_bytes: usize) -> String {
    let re = regexes();
    // Only the start is kept anyway; a dumped payload can be megabytes long
    let input = &input[..floor_boundary(input, 2048)];
    let s = re.norm_ts.replace_all(input, "<ts>");
    let s = re.norm_uuid.replace_all(&s, "<uuid>");
    let s = re.norm_ip.replace_all(&s, "<ip>");
    let s = mask_ipv6(&s, &re.ipv6_cand);
    let s = re.norm_dur.replace_all(&s, "<dur>");
    let s = re.norm_digit_groups.replace_all(&s, "<n>");
    let s = re.norm_id.replace_all(&s, "_<n>");
    let s = mask_numbers_preserving_locs(&s, &re.norm_num);
    let s = re.norm_hex.replace_all(&s, "<hex>");
    let s = re.norm_long_token.replace_all(&s, |c: &regex::Captures| {
        let tok = &c[0];
        let digits = tok.bytes().filter(u8::is_ascii_digit).count();
        let hex = tok.bytes().all(|b| b.is_ascii_hexdigit());
        if (tok.len() >= 16 && digits >= 3) || (hex && digits >= 2) {
            "<id>".to_string()
        } else {
            tok.to_string()
        }
    });
    let s = re.norm_ws.replace_all(&s, " ");
    truncate_clean(s.trim(), max_bytes)
}

/// Replace long numbers with `<n>`, while preserving source code locations like `file.rs:142:9`
/// or `OrderService.java:142` so crash signatures keep actionable line numbers.
fn mask_numbers_preserving_locs(s: &str, num_re: &Regex) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    for m in num_re.find_iter(s) {
        let start = m.start();
        if start > 0 && bytes[start - 1] == b':' && is_preceded_by_source_loc(s, start - 1) {
            continue;
        }
        out.push_str(&s[last..start]);
        out.push_str("<n>");
        last = m.end();
    }
    if last == 0 {
        return s.to_string();
    }
    out.push_str(&s[last..]);
    out
}

fn is_preceded_by_source_loc(s: &str, colon_idx: usize) -> bool {
    let prefix = &s[..colon_idx];
    // Handle `file.ext:line:col` by stripping a trailing `:digits`
    let before = if let Some(prev_colon) = prefix.rfind(':') {
        let tail = &prefix[prev_colon + 1..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            &prefix[..prev_colon]
        } else {
            prefix
        }
    } else {
        prefix
    };
    let lower = before.as_bytes()[before.len().saturating_sub(6)..].to_ascii_lowercase();
    [
        ".rs", ".py", ".java", ".kt", ".kts", ".ts", ".tsx", ".js", ".jsx", ".go", ".c", ".cc",
        ".cpp", ".h", ".rb", ".php", ".cs", ".swift",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext.as_bytes()))
}

/// Mask genuine IPv6 addresses while NEVER misclassifying code locations like `file.rs:142:9:`
/// or bare `HH:MM:SS` times or Rust paths (`std::foo`, `dead::beef`) as `<ipv6>`.
fn mask_ipv6(s: &str, cand_re: &Regex) -> String {
    if !s.contains(':') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    for m in cand_re.find_iter(s) {
        let start = m.start();
        let end = m.end();
        let tok = m.as_str();
        if is_real_ipv6(bytes, start, end, tok) {
            out.push_str(&s[last..start]);
            out.push_str("<ipv6>");
            last = end;
        }
    }
    if last == 0 {
        return s.to_string();
    }
    out.push_str(&s[last..]);
    out
}

fn is_real_ipv6(bytes: &[u8], start: usize, end: usize, tok: &str) -> bool {
    // Boundary checks: never preceded by word char, '.', ':', or '/' (blocks `.rs:142:9:`, etc.)
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b':' | b'/') {
            return false;
        }
    }
    if end < bytes.len() {
        let next = bytes[end];
        if next.is_ascii_alphanumeric() || matches!(next, b'_' | b'.' | b'/') {
            return false;
        }
    }

    let colons = tok.bytes().filter(|&b| b == b':').count();
    if !(2..=7).contains(&colons) {
        return false;
    }
    if tok.contains(":::") {
        return false;
    }

    if tok.contains("::") {
        // Must have at most one `::`
        if tok.matches("::").count() > 1 {
            return false;
        }
        // Every non-empty group must be 1..=4 hex chars
        if !tok
            .split(':')
            .all(|g| g.is_empty() || (g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit())))
        {
            return false;
        }
        // Require starts/ends with `::`, or >= 3 colons, or at least one digit (avoids `dead::beef`)
        tok.starts_with("::")
            || tok.ends_with("::")
            || colons >= 3
            || tok.bytes().any(|b| b.is_ascii_digit())
    } else {
        // Without `::`: cannot start or end with `:`, must have >= 3 colons (4+ hex groups),
        // and each group must be 1..=4 hex digits.
        if tok.starts_with(':') || tok.ends_with(':') || colons < 3 {
            return false;
        }
        tok.split(':')
            .all(|g| !g.is_empty() && g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}

/// Aggressive template normalization (also collapses single digits) for `--no-noise` clustering.
pub fn normalize_template(raw: &str) -> String {
    let re = regexes();
    let line = first_line(raw);
    let (svc, rest) = extract_service_prefix(line);
    let core = strip_log_boilerplate(rest);
    // Attribute values stay: `via=backup` among 300 `via=primary` is not noise
    let sig = normalize_tokens(&format!("{} {core}", svc.unwrap_or("")), 140);
    re.norm_any_num.replace_all(&sig, "<n>").into_owned()
}

/// Largest char boundary that is not after `max`.
pub fn floor_boundary(s: &str, max: usize) -> usize {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

pub fn truncate_clean(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_attr_finds_what_the_regex_finds() {
        const PIECES: &[&str] = &[
            "=",
            "\"",
            "\\",
            " ",
            "\t",
            "\x0b",
            "\x1f",
            "\r",
            ".",
            "-",
            "_",
            "a",
            "Z",
            "7",
            "k=v",
            "k=\"v w\"",
            "={",
            ",",
        ];
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        for _ in 0..50_000 {
            let line: String = (0..next(14)).map(|_| PIECES[next(PIECES.len())]).collect();
            let want: Vec<_> = regexes()
                .attr
                .captures_iter(&line)
                .map(|c| (c.get(1).unwrap().range(), c.get(2).unwrap().range()))
                .collect();
            let first = next_attr(&line, 0);
            let found = std::iter::successors(first, |(_, value)| next_attr(&line, value.end));
            assert_eq!(found.collect::<Vec<_>>(), want, "{line:?}");
        }
    }

    #[test]
    fn next_attr_is_linear_without_keys() {
        // Hours if each `=` reads to the end of the line
        for piece in ["=", "1=", "x!=", "a&=", "=\""] {
            assert_eq!(next_attr(&piece.repeat(2_000_000), 0), None, "{piece}");
        }
    }

    #[test]
    fn a_phrase_completed_by_removing_a_benign_word_is_still_a_failure() {
        for line in ["Segmentation,'error'fault", "x panicked,'error'at y"] {
            let (level, _) = detect_text_signal(line, Level::Unknown);
            assert_eq!(level, Level::Fatal, "{line}");
        }
    }
}
