use crate::model::{Level, Signal};
use regex::Regex;
use serde_json::Value;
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
}

fn regexes() -> &'static SignalRegexes {
    static RE: OnceLock<SignalRegexes> = OnceLock::new();
    RE.get_or_init(|| SignalRegexes {
        benign_zero_err: Regex::new(
            r"(?i)(?:\b0\s+(?:errors?|fails?|failed|failures?|exceptions?)\b|\b(?:errors?|err|fails?|failed|failures?|error_count|err_count)\s*[:=]\s*0\b|\bno\s+errors?\b|\bwithout\s+errors?\b)",
        )
        .unwrap(),
        exc_name: Regex::new(
            r"\b(?:[A-Za-z_][A-Za-z0-9_]*\.)*([A-Z][A-Za-z0-9_]*(?:Exception|Error|Fault|Panic))\b",
        )
        .unwrap(),
        fatal_kw: Regex::new(
            r"\b(?:FATAL|CRITICAL|PANIC|OOMKilled|SIGSEGV|SIGKILL)\b|Segmentation fault|panicked at",
        )
        .unwrap(),
        error_kw: Regex::new(
            r"(?:^\s*(?:\[?ERROR\]?|\bERROR\s*[-:\]])|\bERROR\b|Traceback \(most recent call last\):|Assertion failed)",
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
        norm_ts: Regex::new(r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b").unwrap(),
        norm_dur: Regex::new(r"\b\d+(?:\.\d+)?(?:ms|us|ns|s)\b").unwrap(),
        norm_num: Regex::new(r"\b\d{2,}\b").unwrap(),
        norm_any_num: Regex::new(r"\b\d+\b").unwrap(),
        norm_ws: Regex::new(r"\s+").unwrap(),
    })
}

const LEVEL_KEYS: &[&str] = &["level", "lvl", "severity", "log_level", "logLevel"];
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
const STATUS_KEYS: &[&str] = &["status", "statusCode", "status_code", "http_status"];
const MSG_KEYS: &[&str] = &[
    "msg", "message", "text", "reason", "why", "detail", "details", "summary",
];

/// Extract severity level from a JSON object (before any pruning).
pub fn detect_json_level(val: &Value) -> Level {
    let Some(obj) = val.as_object() else {
        return Level::Unknown;
    };
    for &k in LEVEL_KEYS {
        if let Some(v) = obj.get(k) {
            if let Some(s) = v.as_str() {
                if let Some(lvl) = Level::parse_str(s) {
                    return lvl;
                }
            }
        }
    }
    Level::Unknown
}

/// Signal-Before-Prune: inspect the FULL JSON value before any de-bloating/pruning.
/// Returns `(inferred_level, optional_signal, is_http_4xx)`.
pub fn detect_json_signal(val: &Value) -> (Level, Option<Signal>, bool) {
    let mut level = detect_json_level(val);
    let Some(obj) = val.as_object() else {
        if let Some(s) = val.as_str() {
            let (l, sig) = detect_text_signal(s, level);
            return (l, sig, false);
        }
        return (level, None, false);
    };

    let ctx_prefix = build_json_context_prefix(obj);

    // 1. Explicit ok==false / success==false / failed==true
    let mut bool_fail = false;
    for k in ["ok", "success", "succeeded"] {
        if obj.get(k).and_then(Value::as_bool) == Some(false) {
            bool_fail = true;
            break;
        }
    }
    if obj.get("failed").and_then(Value::as_bool) == Some(true) {
        bool_fail = true;
    }

    // 2. Explicit non-null/non-empty err/error/exception fields (NEVER match null, "", false, 0, [], {})
    let mut err_field_val: Option<(String, String)> = None;
    for &k in ERR_KEYS {
        if let Some(v) = obj.get(k) {
            if let Some(desc) = non_empty_error_value(v) {
                err_field_val = Some((k.to_string(), desc));
                break;
            }
        }
    }
    // Also check one level deep inside nested objects for explicit error fields
    if err_field_val.is_none() {
        for (parent_k, parent_v) in obj {
            if let Some(child_obj) = parent_v.as_object() {
                for &k in ERR_KEYS {
                    if let Some(v) = child_obj.get(k) {
                        if let Some(desc) = non_empty_error_value(v) {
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
    let mut http_5xx: Option<i64> = None;
    let mut is_4xx = false;
    for &k in STATUS_KEYS {
        if let Some(code) = obj.get(k).and_then(Value::as_i64) {
            if (500..=599).contains(&code) {
                http_5xx = Some(code);
                break;
            } else if (400..=499).contains(&code) {
                is_4xx = true;
            }
        }
    }

    // Prioritize strongest structured signal
    if let Some((ek, ev)) = err_field_val {
        let sig_lvl = if level >= Level::Error {
            level
        } else {
            Level::Error
        };
        let norm = normalize_signature(&ev);
        let sig = if ctx_prefix.is_empty() {
            format!("{ek}={norm}")
        } else {
            format!("{ctx_prefix} {ek}={norm}")
        };
        let sample = truncate_clean(&format!("{ek}={ev}"), 140);
        return (
            sig_lvl,
            Some(Signal {
                level: sig_lvl,
                kind: "err",
                signature: sig,
                sample,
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
        let msg_hint = first_msg_str(obj).unwrap_or_default();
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
        let msg_hint = first_msg_str(obj).unwrap_or_default();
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
            }),
            is_4xx,
        );
    }

    // 4. Structured level ERROR / FATAL
    if level >= Level::Error {
        let msg_hint = first_msg_str(obj).unwrap_or_default();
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
            }),
            is_4xx,
        );
    }

    // 5. Inspect message fields for embedded exceptions/failures (even when level is missing or INFO)
    for &k in MSG_KEYS {
        if let Some(s) = obj.get(k).and_then(Value::as_str) {
            if let Some((sig_lvl, kind, raw_sig)) = match_failure_in_text(s, level) {
                let final_lvl = if sig_lvl > level { sig_lvl } else { level };
                let sig = if ctx_prefix.is_empty() {
                    raw_sig
                } else {
                    format!("{ctx_prefix} {raw_sig}")
                };
                return (
                    final_lvl,
                    Some(Signal {
                        level: sig_lvl,
                        kind,
                        signature: sig,
                        sample: truncate_clean(s, 140),
                    }),
                    is_4xx,
                );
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
            }),
            true,
        );
    }

    // 7. Structured WARN level
    if level == Level::Warn {
        let msg_hint = first_msg_str(obj).unwrap_or_default();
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
            }),
            false,
        );
    }

    (level, None, false)
}

/// Detect level and signal from a plaintext or logcat record.
pub fn detect_text_signal(text: &str, known_level: Level) -> (Level, Option<Signal>) {
    let mut level = known_level;
    if level == Level::Unknown {
        level = detect_text_level(text);
    }

    // Check explicit failure keywords/exceptions first (even if level is INFO or Unknown)
    if let Some((sig_lvl, kind, sig)) = match_failure_in_text(text, level) {
        let final_lvl = if sig_lvl > level { sig_lvl } else { level };
        return (
            final_lvl,
            Some(Signal {
                level: sig_lvl,
                kind,
                signature: sig,
                sample: truncate_clean(first_line(text), 140),
            }),
        );
    }

    if level >= Level::Error {
        let first = first_line(text);
        let sig = format!("{}: {}", level.as_name(), normalize_signature(first));
        return (
            level,
            Some(Signal {
                level,
                kind: "level",
                signature: sig,
                sample: truncate_clean(first, 140),
            }),
        );
    }

    if level == Level::Warn {
        let first = first_line(text);
        let sig = format!("WARN: {}", normalize_signature(first));
        return (
            level,
            Some(Signal {
                level: Level::Warn,
                kind: "warn",
                signature: sig,
                sample: truncate_clean(first, 140),
            }),
        );
    }

    (level, None)
}

pub fn detect_text_level(line: &str) -> Level {
    let first = first_line(line).trim_start();
    // Strip optional Docker Compose / k8s `service | ` prefix
    let (_, without_svc) = extract_service_prefix(first);
    let prefix: String = without_svc.chars().take(80).collect();
    // Strip leading timestamp if present
    let after_ts = strip_leading_ts(&prefix);
    let trimmed = after_ts.trim_start_matches(['[', '(', ' ', '\t', '|', '-']);
    let tok_len = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    let tok = &trimmed[..tok_len];
    let after_tok = trimmed.as_bytes().get(tok_len).copied();
    match tok {
        "FATAL" | "CRITICAL" | "CRIT" | "PANIC" | "EMERG" => Level::Fatal,
        "ERROR" | "ERR" | "SEVERE" => Level::Error,
        "WARN" | "WARNING" => Level::Warn,
        "INFO" | "NOTICE" => Level::Info,
        "DEBUG" => Level::Debug,
        "TRACE" | "VERBOSE" => Level::Trace,
        _ => {
            // Recognize compiler/tool lowercase prefixes like `warning: deprecated`, `error[E0308]: ...`
            if matches!(after_tok, Some(b':' | b'[' | b']' | b'(')) {
                match tok.to_ascii_uppercase().as_str() {
                    "FATAL" | "CRITICAL" | "PANIC" => Level::Fatal,
                    "ERROR" | "ERR" => Level::Error,
                    "WARN" | "WARNING" => Level::Warn,
                    "INFO" => Level::Info,
                    "DEBUG" => Level::Debug,
                    "TRACE" => Level::Trace,
                    _ => Level::Unknown,
                }
            } else {
                Level::Unknown
            }
        }
    }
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
    let trimmed = s.trim_start();
    let (had_bracket, cand) = match trimmed.strip_prefix('[') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    let b = cand.as_bytes();
    if b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && matches!(b[10], b'T' | b't' | b' ')
        && b[13] == b':'
        && b[16] == b':'
    {
        let mut pos = 19;
        if pos < b.len() && (b[pos] == b'.' || b[pos] == b',') {
            pos += 1;
            while pos < b.len() && b[pos].is_ascii_digit() {
                pos += 1;
            }
        }
        if pos < b.len() && matches!(b[pos], b'Z' | b'z') {
            pos += 1;
        } else if pos < b.len() && matches!(b[pos], b'+' | b'-') {
            pos += 1;
            while pos < b.len() && (b[pos].is_ascii_digit() || b[pos] == b':') {
                pos += 1;
            }
        }
        if had_bracket && pos < b.len() && b[pos] == b']' {
            pos += 1;
        }
        return cand[pos..].trim_start();
    }
    if b.len() >= 18 && b[2] == b'-' && b[5] == b' ' && b[8] == b':' && b[11] == b':' {
        let mut pos = 18;
        if had_bracket && pos < b.len() && b[pos] == b']' {
            pos += 1;
        }
        return cand.get(pos..).unwrap_or("").trim_start();
    }
    // Bare HH:MM:SS[.fff]
    if b.len() >= 8
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b':'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5] == b':'
        && b[6].is_ascii_digit()
        && b[7].is_ascii_digit()
    {
        let mut pos = 8;
        if pos < b.len() && (b[pos] == b'.' || b[pos] == b',') {
            pos += 1;
            while pos < b.len() && b[pos].is_ascii_digit() {
                pos += 1;
            }
        }
        if had_bracket && pos < b.len() && b[pos] == b']' {
            pos += 1;
        }
        if pos == b.len() || b[pos].is_ascii_whitespace() {
            return cand[pos..].trim_start();
        }
    }
    s
}

/// Strip leading `<ts> LEVEL [pid ---] [thread] logger - ` boilerplate from plaintext log lines
/// while keeping the core error/exception class and message intact.
fn strip_log_boilerplate(s: &str) -> &str {
    let mut cur = s.trim_start();
    let after_ts = strip_leading_ts(cur);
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
        let is_lvl = matches!(
            tok,
            "FATAL"
                | "CRITICAL"
                | "CRIT"
                | "ERROR"
                | "ERR"
                | "SEVERE"
                | "WARN"
                | "WARNING"
                | "INFO"
                | "NOTICE"
                | "DEBUG"
                | "TRACE"
                | "VERBOSE"
        );
        if is_lvl {
            let after = &inner[tok_len..];
            let next_rest = if bracketed {
                after.strip_prefix(']')
            } else if after.is_empty()
                || after.starts_with(' ')
                || after.starts_with('\t')
                || after.starts_with(':')
                || after.starts_with('-')
            {
                Some(after)
            } else {
                None
            };
            if let Some(rest) = next_rest {
                let candidate = rest.trim_start();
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
    (2..bytes.len())
        .find(|&i| bytes[i] == b':' && bytes[i - 1] == b' ' && i + 1 < bytes.len() && bytes[i + 1] == b' ')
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

fn match_failure_in_text(text: &str, known_level: Level) -> Option<(Level, &'static str, String)> {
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
    if let Some(caps) = re.exc_name.captures(haystack) {
        let exc = &caps[1];
        if !is_benign_exception_word(exc) {
            let focus = find_line_containing(haystack, exc).unwrap_or(first);
            let full_exc = caps.get(0).map(|m| m.as_str());
            let norm = normalize_signal_focus(focus, first_svc, full_exc);
            let sig = if norm.contains(exc) {
                norm
            } else {
                format!("{exc}: {norm}")
            };
            return Some((Level::Error, "exc", sig));
        }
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

    // 4. Explicit FAIL / FAILED / FAILURE (skip if line is DEBUG/TRACE or benign)
    if known_level != Level::Debug
        && known_level != Level::Trace
        && re.fail_kw.is_match(haystack)
    {
        let focus = find_best_signal_line(haystack, &re.fail_kw).unwrap_or(first);
        return Some((
            Level::Error,
            "fail",
            normalize_signal_focus(focus, first_svc, None),
        ));
    }

    None
}

fn normalize_signal_focus(focus: &str, fallback_svc: Option<&str>, exc_anchor: Option<&str>) -> String {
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
    normalize_tokens(&combined, 140)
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

/// Returns `Some(description)` ONLY if the value represents a genuine non-empty error.
/// Explicitly rejects `null`, `""`, `false`, `0`, `"0"`, `"null"`, `"none"`, `"ok"`, `[]`, `{}`.
fn non_empty_error_value(v: &Value) -> Option<String> {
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

fn first_msg_str(obj: &serde_json::Map<String, Value>) -> Option<String> {
    for &k in MSG_KEYS {
        if let Some(s) = obj.get(k).and_then(Value::as_str) {
            let t = first_line(s).trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s).trim()
}

/// Normalize dynamic IDs/numbers/timestamps/IPs/durations/hex so equivalent errors cluster cleanly.
pub fn normalize_signature(raw: &str) -> String {
    let line = first_line(raw);
    let (svc, rest) = extract_service_prefix(line);
    let core = strip_log_boilerplate(rest);
    let combined = match svc {
        Some(tag) if !core.is_empty() => format!("{tag} {core}"),
        Some(tag) => tag.to_string(),
        None => core.to_string(),
    };
    normalize_tokens(&combined, 140)
}

fn normalize_tokens(input: &str, max_bytes: usize) -> String {
    let re = regexes();
    let s = re.norm_ts.replace_all(input, "<ts>");
    let s = re.norm_uuid.replace_all(&s, "<uuid>");
    let s = re.norm_ip.replace_all(&s, "<ip>");
    let s = mask_ipv6(&s, &re.ipv6_cand);
    let s = re.norm_dur.replace_all(&s, "<dur>");
    let s = re.norm_hex.replace_all(&s, "<hex>");
    let s = mask_numbers_preserving_locs(&s, &re.norm_num);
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
    let lower = before.to_ascii_lowercase();
    [
        ".rs", ".py", ".java", ".kt", ".kts", ".ts", ".tsx", ".js", ".jsx", ".go", ".c", ".cc",
        ".cpp", ".h", ".rb", ".php", ".cs", ".swift",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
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
    let sig = normalize_signature(raw);
    re.norm_any_num.replace_all(&sig, "<n>").into_owned()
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
