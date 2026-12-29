use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy)]
pub struct RedactConfig {
    pub redact_secrets: bool,
    pub redact_pii: bool,
}

impl RedactConfig {
    pub fn from_flags(no_redact: bool, redact_pii: bool) -> Self {
        Self {
            redact_secrets: !no_redact,
            redact_pii,
        }
    }

    pub fn enabled(self) -> bool {
        self.redact_secrets || self.redact_pii
    }
}

struct SecretRegexes {
    bearer: Regex,
    basic: Regex,
    aws_key: Regex,
    gh_token: Regex,
    sk_token: Regex,
    pem_key: Regex,
    kv_secret: Regex,
}

struct PiiRegexes {
    email: Regex,
    mac: Regex,
    ipv4: Regex,
    gps: Regex,
}

fn secret_regexes() -> &'static SecretRegexes {
    static RE: OnceLock<SecretRegexes> = OnceLock::new();
    RE.get_or_init(|| SecretRegexes {
        bearer: Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._\-+/=]{8,}").unwrap(),
        basic: Regex::new(r"(?i)\bBasic\s+[A-Za-z0-9+/=]{8,}").unwrap(),
        aws_key: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
        gh_token: Regex::new(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b").unwrap(),
        sk_token: Regex::new(r"\bsk[-_][A-Za-z0-9_\-]{16,}\b").unwrap(),
        pem_key: Regex::new(
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .unwrap(),
        kv_secret: Regex::new(
            r"(?i)\b(password|passwd|secret|token|api_key|apikey|access_key|private_key|authorization)\s*([=:])\s*([^\s,;&\x22\x27}]+)",
        )
        .unwrap(),
    })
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

pub fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("token")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("authorization")
        || lower.contains("private_key")
        || lower.contains("privatekey")
        || lower.contains("access_key")
        || lower == "cookie"
        || lower == "set-cookie"
}

pub fn is_pii_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "lat" | "lon" | "lng" | "latitude" | "longitude" | "gps" | "email" | "ip" | "mac"
    )
}

pub fn redact_str(input: &str, cfg: RedactConfig) -> String {
    if !cfg.enabled() {
        return input.to_string();
    }
    let mut s = input.to_string();
    if cfg.redact_secrets {
        let re = secret_regexes();
        // Fast-path check to avoid regex work on ordinary strings
        let maybe_secret = s.contains("Bearer")
            || s.contains("bearer")
            || s.contains("Basic")
            || s.contains("AKIA")
            || s.contains("ghp_")
            || s.contains("gho_")
            || s.contains("ghu_")
            || s.contains("ghs_")
            || s.contains("ghr_")
            || s.contains("sk_")
            || s.contains("sk-")
            || s.contains("PRIVATE KEY")
            || s.contains('=')
            || s.contains(':');
        if maybe_secret {
            if s.contains("PRIVATE KEY") {
                s = re.pem_key.replace_all(&s, "<redacted>").into_owned();
            }
            if s.contains("Bearer") || s.contains("bearer") || s.contains("BEARER") {
                s = re.bearer.replace_all(&s, "Bearer <redacted>").into_owned();
            }
            if s.contains("Basic") || s.contains("basic") || s.contains("BASIC") {
                s = re.basic.replace_all(&s, "Basic <redacted>").into_owned();
            }
            if s.contains("AKIA") {
                s = re.aws_key.replace_all(&s, "<redacted>").into_owned();
            }
            if s.contains("gh") {
                s = re.gh_token.replace_all(&s, "<redacted>").into_owned();
            }
            if s.contains("sk_") || s.contains("sk-") {
                s = re.sk_token.replace_all(&s, "<redacted>").into_owned();
            }
            if s.contains('=') || s.contains(':') {
                s = re
                    .kv_secret
                    .replace_all(&s, |caps: &regex::Captures| {
                        let val = &caps[3];
                        if val == "<redacted>" {
                            caps[0].to_string()
                        } else {
                            format!("{}{}<redacted>", &caps[1], &caps[2])
                        }
                    })
                    .into_owned();
            }
        }
    }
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

pub fn redact_json_value(val: &mut Value, cfg: RedactConfig) {
    if !cfg.enabled() {
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if cfg.redact_secrets && is_secret_key(k) {
                    if !v.is_null() {
                        *v = Value::String("<redacted>".to_string());
                    }
                    continue;
                }
                if cfg.redact_pii && is_pii_key(k) {
                    if !v.is_null() {
                        let lower = k.to_ascii_lowercase();
                        let tag = if matches!(
                            lower.as_str(),
                            "lat" | "lon" | "lng" | "latitude" | "longitude" | "gps"
                        ) {
                            "<gps>"
                        } else if lower == "email" {
                            "<email>"
                        } else if lower == "mac" {
                            "<mac>"
                        } else {
                            "<ip>"
                        };
                        *v = Value::String(tag.to_string());
                    }
                    continue;
                }
                redact_json_value(v, cfg);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_json_value(item, cfg);
            }
        }
        Value::String(s) => {
            let red = redact_str(s, cfg);
            if red != *s {
                *s = red;
            }
        }
        _ => {}
    }
}
