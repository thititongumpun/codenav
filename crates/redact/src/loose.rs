//! Values that no `=` or `:` ties to their name: `token [x]`, `password is x`,
//! `getenv("TOKEN").orElse("x")`, and text in which quotes and signs are encoded.

use crate::keys::{counts, holds_many, looks_random, odd_word, value_is_harmless};
use crate::{found, head, is_secret_key, quoted_span, re, Name, Style};
use regex::Regex;
use std::borrow::Cow;
use std::sync::OnceLock;

type Ranges = Vec<(usize, usize)>;

/// `API key provided: x`, `password for bob: x`, `token is x`, `token (x)`, `invalid token "x"`
pub(crate) fn prose(input: &str, name: &Name) -> Ranges {
    static RE: OnceLock<Regex> = OnceLock::new();
    let link = RE.get_or_init(|| {
        re(concat!(
            r#"(?i)^["'`]?(?:\s+(?:provided|received|value|found|entered|used|code|header|generated))?(?:\s+\d{1,2}|\(\s*\d+\))?"#,
            r#"(?:\s+(?:for|of|at)(?:\s+(?:user|account))?\s+[^\s:=]+)?(?:\s*\((?:plain|raw)\))?"#,
            r#"(?:\s*(?:[:=：→]|=>|->)\s*|\s+(?:(?:(?:is|was)\s+)?generated for [^\s:]+|is|was|are|to|will be|has been (?:re)?set to|(?:re)?set to|changed(?: from)?|with)\b:?\s*|\s*[|]\s*|\s+[.\-]+\s+|[ \t]+|)(?:is\s+)?"#
        ))
    });
    let rest = &input[name.end..];
    let Some(m) = link.find(head(rest)) else {
        return Vec::new();
    };
    let from = name.end + m.end();
    let told = m.as_str().contains([':', '=', '|', '：', '→']) || m.as_str().trim().contains(' ');
    if let Some((a, b, next)) = quoted_span(input, from) {
        let v = &input[a..b];
        let word = |v: &str| v.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_');
        let key = input[next..].starts_with([':', '=']);
        let secret = !key && b < next && (told || v.len() >= 14 || !word(v)) && !v.contains(' ');
        return if secret {
            found(input, name.key, a, b, true)
        } else {
            Vec::new()
        };
    }
    if input[from..].starts_with(['[', '(', '{', '<']) {
        return bracketed(input, from, name.key);
    }
    if m.is_empty() {
        return Vec::new();
    }
    // "A temporary password is generated for root@localhost: a;b(c"
    if m.as_str().contains("generated for") && m.as_str().contains(':') {
        let len = input[from..]
            .find(char::is_whitespace)
            .unwrap_or(input.len() - from);
        return found(input, name.key, from, from + len, true);
    }
    let len = input[from..]
        .find(|c: char| c.is_whitespace() || "\"'`,;<>()[]{}|".contains(c))
        .unwrap_or(input.len() - from);
    let v = input[from..from + len].trim_end_matches(['.', ':', '!', '?']);
    let command = input[..name.start]
        .trim_end()
        .rsplit(char::is_whitespace)
        .next();
    let sets = matches!(command, Some("setx" | "setenv" | "ENV" | "ARG" | "export"));
    if telling(v) || odd_word(v) || sets || name.key.ends_with("pin") {
        return found(input, name.key, from, from + v.len(), true);
    }
    Vec::new()
}

/// A bare word of a sentence that is no word: `x1y2z3w4`, but not `120000ms`, `a=1` or `v1.2.3`.
pub(crate) fn telling(v: &str) -> bool {
    static NOT: OnceLock<Regex> = OnceLock::new();
    let not = NOT.get_or_init(|| {
        re(r"(?i)^(?:v?\d[\d.,:]*[a-z%]{0,3}|\d{4}-\d\d-\d\d.*|0x[0-9a-f]+|[\w\-]+(?:\.[\w\-]+)+|\w*(?:sha|aes|utf|base|oauth|rs|es|hs|x)-?\d+\w{0,4}|[\w\-]+\d{1,2})$")
    });
    let digit = v.bytes().any(|b| b.is_ascii_digit());
    let letter = v.bytes().any(|b| b.is_ascii_alphabetic());
    let code = v.len() >= 6 && v.len() <= 10 && !letter && v.bytes().all(|b| b.is_ascii_digit());
    code || v.len() >= 8
        && digit
        && letter
        && !v.contains(['=', '/', '\\', '@'])
        && (!not.is_match(v) || looks_random(v))
}

/// `[x]`, `{x}`, `[Bearer x]`, `{user=[bob], password=[x]}`, `&{Value:x Expiry:3600}`: what stands
/// between brackets after a secret name.
pub(crate) fn bracketed(input: &str, from: usize, key: &str) -> Ranges {
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    let mut at = from;
    let mut out = Vec::new();
    let mut words: Vec<(usize, usize)> = Vec::new();
    // The name in front of a value, as in `Expiry:3600`
    let mut named: Option<bool> = None;
    let many = holds_many(key) || key.to_ascii_lowercase().ends_with("cookies");
    let limit = from + head(&input[from..]).len();
    while at < limit {
        match bytes[at] {
            b'[' | b'{' | b'(' | b'<' => depth += 1,
            b']' | b'}' | b')' | b'>' => {
                depth -= 1;
                named = None;
                if depth == 0 {
                    break;
                }
            }
            b',' | b';' | b'\n' => named = None,
            b if b.is_ascii_whitespace() || b == b'&' => {}
            b if !b.is_ascii() && input[at..].starts_with(char::is_whitespace) => {}
            _ => {
                let quoted = quoted_span(input, at).filter(|q| q.1 < q.2);
                let (a, b, next) = quoted.unwrap_or_else(|| {
                    let end = input[at..limit]
                        .find(|c: char| c.is_whitespace() || "\"'`,;<>()[]{}=:".contains(c))
                        .map_or(limit, |i| at + i.max(1));
                    (at, end, end)
                });
                let after = input[next..].trim_start();
                let pair = after.starts_with([':', '=']);
                if pair {
                    let label = &input[a..b];
                    let holds = matches!(
                        label.to_ascii_lowercase().as_str(),
                        "value" | "val" | "values" | "key" | "default"
                    );
                    let value = after.trim_start_matches([':', '=', '>', ' ', '"', '\'', '\\']);
                    let value = value
                        .split([',', ' ', '}', '"', '\'', '\\'])
                        .next()
                        .unwrap_or("");
                    let other = !describes(label) && (many || !counts(key) || looks_random(value));
                    named = Some(holds || is_secret_key(label) || other);
                    at = input.len() - after.len();
                    at += bytes[at..]
                        .iter()
                        .take_while(|b| b":=>".contains(b))
                        .count();
                    continue;
                }
                match named {
                    Some(true) => out.extend(found(input, key, a, b, true)),
                    None if quoted.is_some() => out.extend(found(input, key, a, b, true)),
                    None => words.push((a, b)),
                    Some(false) => {}
                }
                named = named.filter(|_| input[next..].starts_with(' ') && !many);
                at = next.max(at + 1);
                continue;
            }
        }
        at += 1;
        while !input.is_char_boundary(at) {
            at += 1;
        }
    }
    let alone = words.len() == 1;
    for (a, b) in words {
        let v = &input[a..b];
        let word = v.bytes().all(|b| b.is_ascii_alphabetic());
        if telling(v) || odd_word(v) || (alone && !(word && v.len() < 12)) {
            out.extend(found(input, key, a, b, true));
        }
    }
    out.sort_unstable();
    out
}

/// A field of a credential that is no secret itself.
pub fn describes(label: &str) -> bool {
    matches!(
        label.to_ascii_lowercase().as_str(),
        "type"
            | "kind"
            | "user"
            | "username"
            | "login"
            | "name"
            | "provider"
            | "scheme"
            | "algo"
            | "alg"
            | "expires"
            | "expiry"
            | "path"
            | "domain"
            | "email"
            | "id"
            | "host"
            | "port"
            | "count"
            | "total"
            | "input"
            | "output"
            | "issuer"
            | "scope"
            | "region"
            | "status"
            | "maxage"
            | "max-age"
            | "namespace"
            | "created"
            | "client"
            | "database"
    ) || crate::keys::is_about(label)
}

/// A literal further on in the statement that names the secret: `.orElse("x")`, `default="x"`,
/// `get('[name="password"]').type("x")`.
pub(crate) fn nearby(input: &str, name: &Name, style: Style, open: Option<char>) -> Ranges {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (fallback, pair) = RE.get_or_init(|| {
        (
            re(concat!(
                r#"(?i)(?:\b(?:env_?-?)?default\w*|or_?else(?:_?get)?|unwrap_or(?:_else)?|OrElse|value_or"#,
                r#"|thenReturn|mock(?:Resolved|Return)Value|toBe|toEqual|isEqualTo|\bfill|\btype|send_?keys"#,
                r#"|typeText|setValue|\bwith|\binto|\breturns?)\s*[(:=]?\s*(?:\|\w*\|\s*|\(\)\s*[-=]>\s*|\[\]byte\(|b)?$"#
            )),
            re(r#"(?:^|[\s,;&({\[])["']?([A-Za-z_][\w.\-]*)["']?\s*(?:=>|[:=])\s*[\[({]*\w*$"#),
        )
    });
    // "arguments to pass into `func`"
    if name.key == "pass" {
        return Vec::new();
    }
    let rest = head(&input[name.end..]);
    let mut at = 0;
    if let Some(q) = open {
        match rest.find(q) {
            Some(i) => at = i + 1,
            None => return Vec::new(),
        }
    } else if rest.starts_with(['"', '\'', '`']) {
        at = 1;
    }
    let mut seen = at;
    while let Some(i) = rest[at..].find(['"', '\'', '`', '\n', ';']) {
        let mark = at + i;
        let gap = &rest[seen..mark];
        if rest[mark..].starts_with(['\n', ';']) {
            return Vec::new();
        }
        let Some((a, b, next)) = quoted_span(input, name.end + mark) else {
            return Vec::new();
        };
        let after = input[next..].trim_start();
        // A key of the next pair
        if after.starts_with(':') || after.starts_with("=>") {
            return Vec::new();
        }
        let default = fallback.is_match(gap);
        if !default && pair.captures(gap).is_some_and(|c| !is_secret_key(&c[1])) {
            return Vec::new();
        }
        let v = &input[a..b];
        let close = style == Style::Code || gap.len() <= 60;
        if b < next
            && close
            && (default || looks_random(v))
            && !value_is_harmless(name.key, v, true)
        {
            return vec![(a, b)];
        }
        if next >= name.end + rest.len() {
            return Vec::new();
        }
        at = next - name.end;
        seen = at;
    }
    Vec::new()
}

/// The text without percent signs, `\u0022`, `&quot;` and `\/`, if it has any of them.
pub(crate) fn decoded(input: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let bytes = input.as_bytes();
    let hex = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_hexdigit);
    let coded = bytes.iter().enumerate().any(|(i, b)| match b {
        b'%' => hex(i + 1) && hex(i + 2),
        b'\\' => matches!(bytes.get(i + 1), Some(b'/' | b'u')),
        b'&' => matches!(bytes.get(i + 1), Some(b'#' | b'q' | b'l' | b'a')),
        _ => false,
    });
    if !coded {
        return None;
    }
    let code = RE.get_or_init(|| {
        re(r"%([0-9A-Fa-f]{2})|\\+u00([0-9A-Fa-f]{2})|\\(/)|&(quot|lt|gt|amp|apos);|&#(\d{2,3});|&#x([0-9A-Fa-f]{2});")
    });
    let out = code.replace_all(input, |c: &regex::Captures| {
        let hex = c.get(1).or(c.get(2)).or(c.get(6));
        let code = hex
            .and_then(|m| u8::from_str_radix(m.as_str(), 16).ok())
            .or_else(|| c.get(5).and_then(|m| m.as_str().parse().ok()))
            .filter(u8::is_ascii);
        if let Some(b) = code {
            return char::from(b).to_string();
        }
        let named = c.get(3).or(c.get(4)).map_or("", |m| m.as_str());
        let sign = match named {
            "/" => "/",
            "quot" => "\"",
            "apos" => "'",
            "lt" => "<",
            "gt" => ">",
            "amp" => "&",
            _ => &c[0],
        };
        sign.to_string()
    });
    match out {
        // A form writes a space as `+`
        Cow::Owned(s) if s != input => Some(s.replace(":+\"", ": \"")),
        _ => None,
    }
}

/// `p@ss` → `p%40ss`
pub(crate) fn percent(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 8);
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
