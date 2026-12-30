//! Secret masking shared by `wire`, `twgrep`, `cw` and `lognav`: what these tools print goes to an
//! AI agent, so a credential must not get there. Names stay, values become `<redacted>`.
//!
//! Mask before you truncate: half a token or an open quote is harder to recognise.

mod blocks;
mod files;
mod keys;
mod loose;
mod shapes;
mod sql;

pub use blocks::{Announced, Blocks, FileMask};
pub use files::{is_plain_value, is_secret_file, is_secret_source};
pub use keys::{is_card_field, is_name_field, is_secret_key, is_value_field};
pub use loose::describes;

use aho_corasick::{AhoCorasick, MatchKind};
use keys::value_is_harmless;
use regex::Regex;
use shapes::{Hints, CODED, INSERT, PREFIX, SHAPES, UPDATE};
use std::borrow::Cow;
use std::sync::OnceLock;

pub const MASK: &str = "<redacted>";

/// The message of a panic can quote the text that a program was working on, so print only where it
/// happened.
pub fn quiet_panics() {
    std::panic::set_hook(Box::new(|info| {
        let at = info
            .location()
            .map_or(String::new(), |l| format!(" at {l}"));
        eprintln!("internal error{at}; please report it, without the input if that is private");
    }));
}

/// How a value without quotes is read after a secret name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Program source: only quoted literals are values, `password = readPassword()` stays.
    Code,
    /// Log text: a bare word is a value.
    Log,
    /// One `key = value` line of a config file: the value runs to the end of the line.
    Config,
}

/// The style that fits a file, by its name.
pub fn style_of(path: &str) -> Style {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let env = name == ".env" || name.starts_with(".env.") || name.starts_with("dockerfile");
    match ext {
        _ if env => Style::Config,
        "env" | "yaml" | "yml" | "properties" | "ini" | "toml" | "conf" | "cfg" | "config"
        | "cnf" | "tfvars" | "hcl" | "npmrc" | "netrc" => Style::Config,
        "json" | "jsonc" | "json5" | "xml" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat"
        | "cmd" | "txt" | "md" | "log" | "csv" | "http" | "rest" => Style::Log,
        _ => Style::Code,
    }
}

/// Mask every secret in a piece of text.
pub fn text(input: &str, style: Style) -> Cow<'_, str> {
    let mut learned = Vec::new();
    text_learning(input, style, &mut learned)
}

/// Like [`text`], and add the masked values to `learned`, so that the caller can remove them from
/// the rest of the same record with a [`Known`].
pub fn text_learning<'a>(input: &'a str, style: Style, learned: &mut Vec<String>) -> Cow<'a, str> {
    let known = learned.len();
    let mut out = Cow::Borrowed(input);
    if hint().is_match(input) {
        if let Some(s) = mask_named(input, style, learned) {
            out = Cow::Owned(s);
        }
    }
    let hints = Hints::of(input);
    if hints.bits & PREFIX != 0 {
        if let Some(s) = mask_prefixed(&out, learned) {
            out = Cow::Owned(s);
        }
    }
    if hints.bits & INSERT != 0 {
        if let Some(s) = sql::mask_insert(&out, learned) {
            out = Cow::Owned(s);
        }
    }
    if hints.bits & UPDATE != 0 {
        sql::learn_update(input, learned);
    }
    for (i, shape) in SHAPES.iter().enumerate() {
        if hints.bits & 1 << i != 0 {
            if let Cow::Owned(s) = shape.mask(&out, hints.digits, learned) {
                out = Cow::Owned(s);
            }
        }
    }
    if out.lines().any(|l| key_material_in(l).is_some()) {
        let mask = |l: &str| match key_material_in(l) {
            Some(lead) => format!("{}{MASK}", &l[..lead]),
            None => l.to_string(),
        };
        out = Cow::Owned(out.lines().map(mask).collect::<Vec<_>>().join("\n"));
    }
    // {\u0022password\u0022:\u0022x\u0022}, ?next=%2Fcb%3Ftoken%3Dx, https:\/\/user:x@host
    let coded = hints.bits & CODED != 0;
    if let Some(plain) = coded.then(|| loose::decoded(input)).flatten() {
        let from = learned.len();
        text_learning(&plain, style, learned);
        let coded: Vec<String> = learned[from..].iter().map(|v| loose::percent(v)).collect();
        learned.extend(coded);
        if let Cow::Owned(s) = Known::of(&learned[from..], 4).mask(&out) {
            out = Cow::Owned(s);
        }
    }
    if learned.len() > known {
        if let Cow::Owned(s) = Known::new(&learned[known..]).mask(&out) {
            out = Cow::Owned(s);
        }
    }
    out
}

/// Mask the value of one named field.
pub fn value<'a>(key: &str, value: &'a str, style: Style) -> Cow<'a, str> {
    if is_secret_key(key) && !value_is_harmless(key, value, true) {
        return Cow::Borrowed(MASK);
    }
    text(value, style)
}

/// Mask a line of a secret store (`.env`, a Kubernetes `Secret`): there every value counts as a
/// secret, whatever its name, unless it is plainly a setting such as a port or a flag.
pub fn secret_source_line(line: &str) -> Cow<'_, str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE
        .get_or_init(|| re(r#"^(\s*(?:-\s+)?(?:export\s+)?["']?[\w.\-/]+["']?\s*[=:]\s*)(\S.*)$"#));
    match re.captures(line) {
        Some(c) if secret_source_value(&c[2]) == MASK => {
            let (_, [name, _]) = c.extract();
            Cow::Owned(format!("{name}{MASK}"))
        }
        Some(_) => text(line, Style::Config),
        None if line.trim().len() >= 16 && !line.trim().contains(' ') => Cow::Borrowed(MASK),
        None => text(line, Style::Config),
    }
}

/// The same for a value alone.
pub fn secret_source_value(value: &str) -> Cow<'_, str> {
    if is_plain_value(value.trim_end()) || has_userinfo(value) {
        return text(value, Style::Config);
    }
    Cow::Borrowed(MASK)
}

/// `scheme://user:password@host`: only the password has to go, the address is useful.
fn has_userinfo(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| re(r#"^["']?[a-z][a-z0-9+.\-]*://[^\s:@/]*:[^\s@]+@[^\s?]*$"#))
        .is_match(value)
}

/// Values that were masked in one place of a record, to be masked in the rest of it too.
pub struct Known(Option<AhoCorasick>);

impl Known {
    pub fn new(learned: &[String]) -> Self {
        // A one-time code has six digits; anything shorter is in too many other texts
        Self::of(learned, 6)
    }

    fn of(learned: &[String], shortest: usize) -> Self {
        let telling = |v: &&String| {
            v.len() >= 8 && *v != MASK || v.len() >= shortest && (shortest < 6 || has_digit(v))
        };
        let mut values: Vec<&String> = learned.iter().filter(telling).collect();
        values.sort_unstable();
        values.dedup();
        let search = (!values.is_empty()).then(|| {
            AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                .build(values)
        });
        Self(search.and_then(Result::ok))
    }

    pub fn mask<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let Some(search) = self.0.as_ref().filter(|s| s.is_match(input)) else {
            return Cow::Borrowed(input);
        };
        let mut out = String::with_capacity(input.len());
        search.replace_all_with(input, &mut out, |m, found, out| {
            let part_of_a_word = input[..m.start()].ends_with(|c: char| c.is_ascii_alphanumeric())
                || input[m.end()..].starts_with(|c: char| c.is_ascii_alphanumeric());
            let short = found.len() < 8;
            out.push_str(if short && part_of_a_word { found } else { MASK });
            true
        });
        Cow::Owned(out)
    }
}

/// Cheap test for text that can hold a named secret at all.
fn hint() -> &'static AhoCorasick {
    static WORDS: OnceLock<AhoCorasick> = OnceLock::new();
    WORDS.get_or_init(|| {
        #[rustfmt::skip]
        let words = [
            "pass", "pwd", "secret", "token", "key", "cred", "auth", "cookie", "otp", "cvv", "cvc", "sess", "jwt",
            "card", "ssn", "citizen", "national", "identified", "salt", "pin", "pw", "psw", "psk", "pword", "pepper",
            "tkn", "phrase", "mnemonic", "code", "assertion", "saml", "bearer", "sid", "dpop", "sonar", "signature",
            "answer", "contrase", "clave", "senha", "mdp", "kennwort", "密码", "密碼", "パスワード", "รหัสผ่าน",
            // The only other letters that fold to an ASCII one, `s` and `k`
            "\u{17f}", "\u{212a}",
        ];
        let search = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(words);
        search.expect("a few short words")
    })
}

/// A run of name characters. Whether it names a secret is decided by [`is_secret_key`].
fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| re(r"[Cc]ontraseña|[A-Za-z_][A-Za-z0-9_.\-]*|รหัสผ่าน|密码|密碼|パスワード"))
}

/// Remember a masked value. Of a header such as `Bearer x1y2z3` or `sid=x1y2z3; theme=dark` the
/// parts that look random count too.
pub fn learn(val: &str, learned: &mut Vec<String>) {
    let parts = |c: char| c.is_whitespace() || c == ';';
    if val.contains(parts) {
        for word in val.split(parts).filter(|w| has_digit(w)) {
            learned.push(word.to_string());
            learned.extend(word.split_once('=').map(|(_, v)| v.to_string()));
        }
    } else if let Some((_, v)) = val.split_once('=') {
        learned.push(v.to_string());
    }
    learned.push(val.to_string());
}

fn has_digit(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_digit())
}

/// The first or the last bytes of a text, so that no pattern walks through a very long line.
fn head(s: &str) -> &str {
    let mut end = s.len().min(400);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn tail(s: &str) -> &str {
    let mut from = s.len().saturating_sub(200);
    while !s.is_char_boundary(from) {
        from += 1;
    }
    &s[from..]
}

fn mask_named(input: &str, style: Style, learned: &mut Vec<String>) -> Option<String> {
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    let mut quotes = OpenQuote::default();
    while let Some(m) = name_re().find_at(input, at) {
        at = m.end();
        // `.` and `-` can close a sentence: `the token.`
        let key = m.as_str().trim_end_matches(['.', '-']);
        let key = key.strip_suffix(".equals").unwrap_or(key);
        let mut name = Name {
            start: m.start(),
            end: m.start() + key.len(),
            key,
        };
        let before = &input[..name.start];
        let joined;
        if let Some(whole) = Name::of_parts(input, &name) {
            joined = whole;
            name.end = name.start + joined.len();
            name.key = &joined;
            // "Jwt:Key", "authtoken_token"."key"
        } else if before.ends_with('\\') && key.len() > 1 && key.starts_with(['n', 'r', 't']) {
            // `x=1\npass=y` in one line
            name.start += 1;
            name.key = &key[1..];
        } else if style == Style::Log && before.ends_with(' ') {
            // `API key: x`
            if let Some(whole) = Name::of_words(before, key) {
                joined = whole;
                name.key = &joined;
            }
        }
        if !is_secret_key(name.key) && !key.eq_ignore_ascii_case("identified") {
            continue;
        }
        let open = match style {
            Style::Code => quotes.at(input, name.start),
            _ => None,
        };
        let mut values = values_after(input, &name, style, open);
        if values.is_empty() && style != Style::Code {
            values = loose::prose(input, &name);
        }
        if values.is_empty() && style != Style::Config {
            values = loose::nearby(input, &name, style, open);
        }
        for (from, to) in values {
            let val = &input[from..to];
            if from < copied || val.is_empty() {
                continue;
            }
            learn(val, learned);
            out.push_str(&input[copied..from]);
            out.push_str(MASK);
            copied = to;
            at = at.max(to);
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&input[copied..]);
    Some(out)
}

struct Name<'a> {
    start: usize,
    end: usize,
    key: &'a str,
}

impl Name<'_> {
    /// `"Jwt:Key"`, `"authtoken_token"."key"`: the parts of one name.
    fn of_parts(input: &str, name: &Name) -> Option<String> {
        if !input[..name.start].ends_with(['"', '\'', '`', '[']) {
            return None;
        }
        let rest = &input[name.end..];
        let parts = |c: char| c.is_ascii_alphanumeric() || "_-.:".contains(c);
        let len = rest.find(|c| !parts(c)).unwrap_or(rest.len());
        let whole = &input[name.start..name.end + len];
        if rest.starts_with(':') && !whole.contains("::") && rest[len..].starts_with(['"', '\'']) {
            return whole[name.end - name.start + 1..]
                .starts_with(|c: char| c.is_ascii_alphabetic())
                .then(|| whole.to_string());
        }
        let quoted = ["\".\"key\"", "`.`key`", "].[key]"];
        let column = quoted.iter().find(|q| rest.starts_with(**q))?;
        let holds =
            is_secret_key(name.key) || name.key.ends_with("tokens") || name.key.contains("secret");
        holds.then(|| format!("{}{}", name.key, &column[..column.len() - 1]))
    }

    /// `API key` as `API_key`, if the two words are one name.
    fn of_words(before: &str, last: &str) -> Option<String> {
        let last = last.to_ascii_lowercase();
        if !matches!(last.as_str(), "key" | "keys" | "phrase" | "code" | "word") {
            return None;
        }
        let word = before
            .trim_end()
            .rsplit(|c: char| !c.is_ascii_alphanumeric());
        let word = word.into_iter().next().filter(|w| !w.is_empty())?;
        let gap = before.len() - before.trim_end().len();
        Some(format!("{word}_{last}")).filter(|n| gap == 1 && is_secret_key(n))
    }
}

/// A pattern that is built when it is first used: a short run needs only a few of them.
struct Lazy(&'static str, OnceLock<Regex>);

const fn lazy(pattern: &'static str) -> Lazy {
    Lazy(pattern, OnceLock::new())
}

impl std::ops::Deref for Lazy {
    type Target = Regex;
    fn deref(&self) -> &Regex {
        self.1.get_or_init(|| re(self.0))
    }
}

struct Links {
    /// Between a name and its value: `=`, `:`, `":`, `"] =`, `: String =`, `, `, `(`
    op: Lazy,
    typed: Lazy,
    pair: Lazy,
    argument: Lazy,
    otherwise: Lazy,
    call: Lazy,
    quoted_only: Lazy,
    entry: Lazy,
    spaced: Lazy,
    /// Inside a value: `Some(`, `process.env.X ||`, `+`, `os.getenv("X",`, `{"value":`
    wrapper: Lazy,
    fallback: Lazy,
    branch: Lazy,
    joined: Lazy,
    lookup: Lazy,
    member: Lazy,
    element: Lazy,
    after_name: Lazy,
}

fn links() -> &'static Links {
    static RE: Links = Links {
        op: lazy(
            r#"^\\*["'`]?\)?\]?(?:\s*\{\s*get;[^{}]*\})?\s*(?:by\s+lazy\s*\{|=>|:=|%3[DdAa]|\?\?=|\|\|=|[=!]==?|[=:]|：|->|→|⇒)\s*"#,
        ),
        typed: lazy(r#"^\??\s*:?\s*[&\w<>\[\]()' |?.*]{1,60}?\s*=\s*"#),
        // {"name": "DB_PASSWORD", "value": "…"}, <add key="Password" value="…"/>
        pair: lazy(
            r#"^\\*["'`]?(?:,\w+)*\\*["'`]?\s*[,;]?\s*(?:-\s+)?(?:\\*["']?\w+\\*["']?\s*[:=]\s*\\*["']?[\w./\-]*\\*["']?\s*[,;]?\s+){0,3}\\*["']?(?i:(?:\w*_?)?value|values|val|input|example|(?:env[_\-]?)?default(?:_?value)?|content)\\*["']?\s*[:=]\s*"#,
        ),
        argument: lazy(r#"^\\*["'`]\s*(?:,|a\d+=)\s*"#),
        // env.TOKEN || "x", getenv("TOKEN") or "x"
        otherwise: lazy(
            r#"^\\*["'`]?[\])]*\s*(?:\|\||\?\?|\?:|\{|(?i:or|to|like)\b|(?i:in)\s*\()\s*"#,
        ),
        call: lazy(r"^(?:\.equals)?\(\s*"),
        // PASSWORD 'x', IDENTIFIED BY 'x', --password x
        quoted_only: lazy(r"^\s+(?i:with\s+\w+\s+)?(?i:by\s+)?(?i:(?:values|password)\s+)?"),
        // <entry key="db.password">x</entry>
        entry: lazy(r#"^\\*["'][^<>]*>\s*(?:<value>\s*)?([^<>]+)</"#),
        // db.password x
        spaced: lazy(r"^[ \t]+([^\s=:#][^\r\n]*)"),
        wrapper: lazy(
            r"^(?:(?:await\s+|new\s+|[&*])*(?:(?i:string|secret(?:str|string)?(?:::\w+)?|some|ok|optional\.of|(?:arc|box|rc|cstring|cow)::\w+|(?:std::)?string::from|(?:\w+(?:::|\.|->))*(?:md5|sha\d*|hash\w*|digest|encode\w*|decode\w*|encrypt\w*|decrypt\w*|make|quote\w*|str|getbytes|generate_password_hash|set|setof|listof|of|field|option|column|optional)|\[\]\w+|\(\)\s*[-=]>|buffer\.from|\[\]byte|bytes|bytearray|crypt|atob|btoa|(?:base64\.)?\w*b64\w*|textencoder\(\)\.encode))?\s*[({]\s*)+",
        ),
        fallback: lazy(r#"^(?:[^"'`\n;,]|"[^"\n]*"|'[^'\n]*')*?(?:\|\||\?\?)\s*"#),
        branch: lazy(
            r#"^(?:[^"'`\n;,]|"[^"\n]*"|'[^'\n]*')*?(?:\|\||\?\?|\?:|\bor\b|\belse\b|\s\?\s|\s:\s)\s*"#,
        ),
        joined: lazy(
            r"^\)*\s*(?:(\+|\.|\|\||\?\?|\bor\b|->|=>|→|\bto\b)\s*(?:[A-Za-z_][\w.]*(?:\(\))?\s*\+\s*)?)?",
        ),
        lookup: lazy(
            r#"^[\w.:]*(?i:env|environ|property|default|config|setting)\w*(?:\.get)?\(\s*(?:"[^"\n]*"|'[^'\n]*')\s*,\s*"#,
        ),
        element: lazy(r"^(?:\s[^<>]*)?>(?:<(?:Value|value)>)?(?:<!\[CDATA\[)?"),
        after_name: lazy(
            r#"^(?:</(?:name|key)>\s*<(?:value|string)>(?:<string>)?|::|\]|\\*"(?:;[^\r\n\\]*)?(?:(?:\\r)?\\n|\r?\n){2})"#,
        ),
        member: lazy(r#"^\{[^{}]*?\\*["']?\b(?i:value|val|default|plaintext)\\*["']?\s*[:=]\s*"#),
    };
    &RE
}

/// The byte ranges of the values that belong to a secret name. `open` is the quote of the literal
/// that the name stands in, if it is in program source.
fn values_after(
    input: &str,
    name: &Name,
    mut style: Style,
    open: Option<char>,
) -> Vec<(usize, usize)> {
    let Name { start, end, key } = *name;
    let rest = &input[end..];
    let before = tail(&input[..start]);
    let l = links();

    // ${NAME:default}
    if before.ends_with("${") {
        let close = rest.find('}').unwrap_or(rest.len());
        let lead = rest[..close].len() - rest[..close].trim_start_matches([':', '-', '=']).len();
        if lead == 0 || lead == close {
            return Vec::new();
        }
        return found(input, key, end + lead, end + close, true);
    }
    // "…?password=x": inside a literal there are no variables, so a bare word is a value
    if let Some(quote) = open {
        let value = l.op.find(rest).map_or(rest, |m| &rest[m.end()..]);
        if !rest.starts_with(quote) {
            if value.starts_with(quote) {
                return Vec::new();
            }
            style = Style::Log;
        }
    }

    // <password>x</password>
    if let Some(element) = l.element.find(rest).filter(|_| {
        let tag = before.strip_suffix(':').unwrap_or("");
        let tag = tag.trim_end_matches(|c: char| c.is_ascii_alphanumeric());
        let open = before.strip_suffix('<').or(tag.strip_suffix('<'));
        // List<Token>, parse::<Token>
        open.is_some_and(|b| !b.ends_with(|c: char| c.is_ascii_alphanumeric() || c == ':'))
    }) {
        let from = end + element.end();
        let to = input[from..]
            .find(['<', ']'])
            .map_or(input.len(), |i| from + i);
        let cut = to == input.len() && style != Style::Code;
        if cut || input[to..].starts_with("</") || input[to..].starts_with("]]") {
            return found(input, key, from, to, true);
        }
        return Vec::new();
    }
    // <name>password</name><value>x</value>, ::set-output name=token::x, name="password"\r\n\r\nx
    if before.ends_with(['>', '=', '"']) {
        if let Some(m) = l.after_name.find(head(rest)) {
            let from = end + m.end();
            let to = input[from..]
                .find(['<', '\r', '\n', '\\'])
                .map_or(input.len(), |i| from + i);
            return found(input, key, from, to, true);
        }
    }
    if let Some(value) = entry_text(before, rest) {
        return found(input, key, end + value.start(), end + value.end(), true);
    }
    if style == Style::Code && open.is_none() {
        if let Some(from) = in_step(input, name) {
            return expression(input, from, key, style);
        }
    }
    // syn::token::Comma
    if rest.starts_with("::") {
        return Vec::new();
    }
    if let Some(m) = l.pair.find(rest) {
        return one_value(input, end + m.end(), key, style);
    }
    if let Some(m) = l.op.find(rest) {
        let from = end + m.end();
        // `password: String = "x"`: the type stands where the value would
        if quoted_span(input, from).is_none() {
            let typed = l.typed.find(head(rest)).map(|t| end + t.end());
            if let Some(from) = typed.filter(|&f| quoted_span(input, f).is_some()) {
                return expression(input, from, key, style);
            }
        }
        if matches!(m.as_str().trim(), "==" | "===" | "!=" | "!==") && style == Style::Code {
            return quoted_value(input, from, key);
        }
        if let Some((a, b)) = connection_value(before, &input[from..], key) {
            return found(input, key, from + a, from + b, true);
        }
        return one_value(input, from, key, style);
    }
    // [redis-server, --requirepass, x]
    if let Some(value) = rest.strip_prefix(", ").filter(|_| before.ends_with('-')) {
        let len = value.find([',', ']', ' ', '\n']).unwrap_or(value.len());
        return found(input, key, end + 2, end + 2 + len, true);
    }
    if style == Style::Code {
        // `var token string = "x"`
        if let Some(t) = l.typed.find(head(rest)) {
            return expression(input, end + t.end(), key, style);
        }
    }
    let flag = before.ends_with('-');
    if let Some(m) = l.argument.find(rest) {
        // Setenv("TOKEN", "x"), setHeader("X-Api-Key", "x"), ["--password", "x"]
        let mut from = end + m.end();
        // StringP("password", "p", "x")
        if let Some((a, b, next)) = quoted_span(input, from) {
            let short = b - a == 1 || (b - a == 2 && input[a..].starts_with('-'));
            let more = input[next..].len() - input[next..].trim_start_matches([',', ' ']).len();
            if short && more > 0 {
                from = next + more;
                if let Some(m) = l.pair.find(&input[next..]) {
                    from = next + m.end();
                }
            }
        }
        return match quoted_span(input, from) {
            Some((a, b, next)) if !is_list_of_names(before, key, flag, input, (a, b, next)) => {
                found(input, key, a, b, true)
            }
            Some(_) => Vec::new(),
            None => expression(input, from, key, style),
        };
    }
    if let Some(m) = l.otherwise.find(rest) {
        // token IN ('a', 'b')
        if m.as_str().trim_end().ends_with('(') {
            return loose::bracketed(input, end + m.as_str().trim_end().len() - 1, key);
        }
        let value = quoted_value(input, end + m.end(), key);
        if !value.is_empty() {
            return value;
        }
    }
    // put(SslConfigs.KEY_PASSWORD, "x")
    let constant = key.rsplit('.').next().unwrap_or(key);
    let constant = constant.len() > 3 && !constant.bytes().any(|b| b.is_ascii_lowercase());
    let first = before.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == ':');
    let first = constant && open.is_none() && first.ends_with('(');
    if let Some(value) = rest.strip_prefix(',').filter(|_| first) {
        let from = input.len() - value.trim_start().len();
        if input[from..].starts_with(['"', '\'']) {
            return quoted_value(input, from, key);
        }
    }
    if let Some(m) = l.call.find(rest) {
        if m.as_str().starts_with('.') || keys::is_setter(key) {
            return expression(input, end + m.end(), key, style);
        }
        return Vec::new();
    }
    if style == Style::Config {
        if let Some(value) = l.spaced.captures(rest).and_then(|c| c.get(1)) {
            let lead = before.rsplit('\n').next().unwrap_or("").trim();
            let env = matches!(lead, "ENV" | "ARG" | "export");
            let one_word = !value.as_str().trim_end().contains(char::is_whitespace);
            let setting = has_digit(value.as_str())
                || key.contains(['.', '_'])
                || matches!(key, "requirepass" | "masterauth");
            if env || (lead.is_empty() && one_word && setting) {
                return found(input, key, end + value.start(), end + value.end(), true);
            }
        }
    }
    if let Some(m) = l.quoted_only.find(rest) {
        let from = end + m.end();
        if flag {
            return one_value(input, from, key, Style::Log);
        }
        let by = key.eq_ignore_ascii_case("identified");
        if by && !m.as_str().to_ascii_lowercase().contains("by") {
            return Vec::new();
        }
        if input[from..].starts_with(['\'', '$']) || by {
            let literal = quoted_value(input, from, key);
            // IDENTIFIED BY x, but not "identified by the scanner"
            let sql = key == "IDENTIFIED"
                || before.contains("alter user")
                || before.contains("create user");
            if by && literal.is_empty() && sql {
                return one_value(input, from, key, Style::Log);
            }
            return literal;
        }
    }
    Vec::new()
}

/// `user, password = "bob", "x"`: where the value of the name starts.
fn in_step(input: &str, name: &Name) -> Option<usize> {
    let line = input[..name.start].rfind('\n').map_or(0, |i| i + 1);
    let plain = |c: char| c.is_ascii_alphanumeric() || "_., ".contains(c);
    let lead = &input[line..name.start];
    let rest = &input[name.end..];
    let equals = rest.find('=').filter(|&i| rest[..i].chars().all(plain))?;
    let place = lead.matches(',').count();
    if !lead.chars().all(plain) || place + rest[..equals].matches(',').count() == 0 {
        return None;
    }
    let mut at = name.end + equals + 1;
    for _ in 0..place {
        let from = input.len() - input[at..].trim_start().len();
        let next = quoted_span(input, from).map_or(from, |q| q.2);
        at = next
            + input[next..]
                .find([',', '\n'])
                .filter(|&i| input[next + i..].starts_with(','))?
            + 1;
    }
    Some(input.len() - input[at..].trim_start().len())
}

/// `["token", "order_id"]` lists names, `["X-Api-Key", "x"]` and `f("token", "x")` hold a value.
fn is_list_of_names(
    before: &str,
    key: &str,
    flag: bool,
    input: &str,
    (from, to, next): (usize, usize, usize),
) -> bool {
    // {"kind": "Secret", "metadata": …}
    if input[next..].trim_start().starts_with(':') {
        return true;
    }
    let opened = before.trim_end_matches(['"', '\'', '`', '\\']).trim_end();
    let name = |b: u8| b.is_ascii_lowercase() || b == b'_';
    !flag
        && !is_header(key)
        && opened.ends_with(['[', '{', ','])
        && input[from..to].bytes().all(name)
}

/// `X-Api-Key`, `Cookie`: a name that only a header has.
pub fn is_header(name: &str) -> bool {
    let known = ["cookie", "authorization"];
    let capital = name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.contains(|c: char| c.is_ascii_lowercase());
    is_secret_key(name)
        && (capital || name.contains('-') || known.contains(&name.to_ascii_lowercase().as_str()))
}

/// The text of `<entry key="db.password">x</entry>`. Of a `<string name="password">` only text
/// that is no label: those are what an app shows to its users.
fn entry_text<'a>(before: &str, rest: &'a str) -> Option<regex::Match<'a>> {
    let attribute = before
        .trim_end_matches(['"', '\'', '\\'])
        .strip_suffix('=')?;
    if !attribute.ends_with("key") && !attribute.ends_with("name") && !attribute.ends_with("id") {
        return None;
    }
    let text = links().entry.captures(head(rest))?.get(1)?;
    let tag = attribute.rsplit('<').next()?.split_whitespace().next()?;
    let setting = ["entry", "property", "prop", "add", "param", "parameter"].contains(&tag);
    (setting || has_digit(text.as_str())).then_some(text)
}

/// `…;Password=two words;Encrypt=True`, `…;PWD={x};…`: a connection string has its own rules.
fn connection_value(before: &str, rest: &str, key: &str) -> Option<(usize, usize)> {
    let key = key.to_ascii_lowercase();
    if !before.trim_end().ends_with(';') || !(key.ends_with("pwd") || key.ends_with("password")) {
        return None;
    }
    let line = &rest[..rest.find(['\n', '"', '\'']).unwrap_or(rest.len())];
    if line.starts_with('{') {
        return line.find('}').map(|i| (1, i));
    }
    let to = line.find(';')?;
    let next = line[to + 1..].split('=').next()?;
    let pair = next.len() < line.len() - to - 1
        && next.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ');
    pair.then_some((0, to))
}

/// The quote of the literal that is still open at a position, on its line. Positions must grow.
#[derive(Default)]
struct OpenQuote {
    seen: usize,
    open: Option<char>,
    escaped: bool,
}

impl OpenQuote {
    fn at(&mut self, input: &str, position: usize) -> Option<char> {
        for c in input[self.seen..position].chars() {
            match (c, self.open) {
                ('\n', _) => (self.open, self.escaped) = (None, false),
                _ if self.escaped => self.escaped = false,
                ('\\', _) => self.escaped = true,
                ('"' | '\'' | '`', None) => self.open = Some(c),
                (c, Some(q)) if c == q => self.open = None,
                _ => {}
            }
        }
        self.seen = position;
        self.open
    }
}

/// The range of a value, if it gives something away. Of `${NAME:default}` only the default does.
fn found(input: &str, key: &str, from: usize, to: usize, explicit: bool) -> Vec<(usize, usize)> {
    static DEFAULT: OnceLock<Regex> = OnceLock::new();
    let default = DEFAULT.get_or_init(|| re(r"^\$\{[\w.\-]+:[-=]?(.+)\}$"));
    let val = &input[from..to];
    if let Some(d) = default.captures(val).and_then(|c| c.get(1)) {
        if value_is_harmless(key, d.as_str(), explicit) {
            return Vec::new();
        }
        return vec![(from + d.start(), from + d.end())];
    }
    if value_is_harmless(key, val, explicit) {
        return Vec::new();
    }
    vec![(from, to)]
}

/// The quoted literal at `from`, without its quotes. An open quote runs to the end.
fn quoted_span(input: &str, from: usize) -> Option<(usize, usize, usize)> {
    let rest = &input[from..];
    // $$…$$ in SQL, r#"…"# in Rust
    let raw = rest.trim_start_matches(['b', 'r']);
    let hashes = raw.len() - raw.trim_start_matches('#').len();
    if let Some(body) = rest.strip_prefix("$$") {
        let to = body.find("$$")?;
        return Some((from + 2, from + 2 + to, from + 4 + to));
    }
    if hashes > 0 && raw.len() < rest.len() && raw[hashes..].starts_with('"') {
        let open = input.len() - raw.len() + hashes + 1;
        let end = format!("\"{}", &raw[..hashes]);
        let to = input[open..].find(&end).map_or(input.len(), |i| open + i);
        return Some((open, to, (to + end.len()).min(input.len())));
    }
    // f"…", b'…', @"…", $"…"
    let prefix = rest
        .bytes()
        .take(2)
        .take_while(|b| {
            matches!(
                b,
                b'f' | b'b' | b'r' | b'u' | b'@' | b'$' | b'N' | b'E' | b'X'
            )
        })
        .count();
    let body = &rest[prefix..];
    let slashes = body.bytes().take_while(|&b| b == b'\\').count();
    let quote = body[slashes..].chars().next()?;
    if !matches!(quote, '"' | '\'' | '`') {
        return None;
    }
    let triple: String = std::iter::repeat_n(quote, 3).collect();
    let opening = if slashes == 0 && body.starts_with(&triple) {
        3
    } else {
        slashes + 1
    };
    let open = from + prefix + opening;
    let bytes = input.as_bytes();
    let mut i = open;
    let mut run = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            run += 1;
        } else {
            if b == quote as u8 {
                if opening == 3 && slashes == 0 {
                    if input[i..].starts_with(&triple) {
                        return Some((open, i, i + 3));
                    }
                } else if run <= slashes && (run == slashes || run == 0) {
                    // 'it''s'
                    if slashes > 0 || i == open || bytes.get(i + 1) != Some(&b) {
                        return Some((open, i - run, i + 1));
                    }
                    i += 1;
                }
            }
            run = 0;
        }
        i += 1;
    }
    Some((open, input.len(), input.len()))
}

fn quoted_value(input: &str, from: usize, key: &str) -> Vec<(usize, usize)> {
    match quoted_span(input, from) {
        Some((a, b, _)) => found(input, key, a, b, true),
        None => Vec::new(),
    }
}

/// The literals that make up a value: `"a" + "b"`, `env.X || "c"`, `Some("d")`.
fn expression(input: &str, from: usize, key: &str, style: Style) -> Vec<(usize, usize)> {
    let l = links();
    let end = |re: &Regex, at: usize| re.find(head(&input[at..])).map_or(at, |m| at + m.end());
    let literal = |at: usize| quoted_span(input, end(&l.wrapper, at));
    let mut out = Vec::new();
    let mut at = from;
    loop {
        if let Some((a, b, next)) = literal(at) {
            out.extend(found(input, key, a, b, true));
            let Some(c) = l.joined.captures(head(&input[next..])) else {
                return out;
            };
            // "a" "b" is one string in Python and C, and two in a log
            let after = next + c[0].len();
            if (style != Style::Code && c.get(1).is_none()) || literal(after).is_none() {
                return out;
            }
            at = after;
            continue;
        }
        let more = match style {
            Style::Code => end(&l.lookup, at).max(end(&l.branch, at)),
            _ => end(&l.fallback, at),
        };
        if more == at {
            return out;
        }
        at = more;
    }
}

fn one_value(input: &str, from: usize, key: &str, style: Style) -> Vec<(usize, usize)> {
    let rest = &input[from..];
    if quoted_span(input, from).is_some() {
        return expression(input, from, key, style);
    }
    if let Some(m) = links().member.find(head(rest)) {
        // "token": {"value": "x"}
        return one_value(input, from + m.end(), key, style);
    }
    if style != Style::Code && rest.starts_with(['[', '{', '(', '<', '&']) {
        if rest.starts_with("{{") || rest.starts_with(MASK) {
            return found(input, key, from, from + bare_len(rest, key), true);
        }
        if !rest.starts_with('&') || rest.starts_with("&{") {
            return loose::bracketed(input, from, key);
        }
    }
    if style == Style::Code && keys::holds_many(key) && !rest.starts_with(['[', '{']) {
        // map[string]string{"acme": "x"}, new Set(["x"])
        let kind = |c: char| c.is_ascii_alphanumeric() || "_.[]<>* ".contains(c);
        let len = rest.find(|c| !kind(c)).unwrap_or(0);
        if len > 0 && rest[len..].starts_with(['{', '(']) && !rest[..len].contains("get") {
            let first = rest[len..].trim_start_matches(['{', '(', '[']);
            if first.starts_with(['"', '\'', '`']) {
                return one_value(input, from + len, key, style);
            }
        }
    }
    if rest.starts_with(['[', '{']) {
        // "tokens": ["a", "b"]
        let mut out = Vec::new();
        let mut at = from + 1;
        loop {
            let skip = input[at..]
                .bytes()
                .take_while(|b| b.is_ascii_whitespace() || *b == b',')
                .count();
            match quoted_span(input, at + skip) {
                Some((a, b, next)) if !input[next..].trim_start().starts_with(':') => {
                    out.extend(found(input, key, a, b, true));
                    at = next;
                }
                _ if out.is_empty() && rest.starts_with("[]byte") => {
                    return expression(input, from, key, style);
                }
                // API_KEYS = {"acme": "x"}
                _ if out.is_empty() && keys::holds_many(key) => {
                    let mut values = loose::bracketed(input, from, key);
                    let own = key.to_ascii_lowercase().ends_with("tokens");
                    values.retain(|&(a, b)| {
                        let v = &input[a..b];
                        input[..a].ends_with(['"', '\'', '`']) && (!own || keys::looks_random(v))
                    });
                    return values;
                }
                _ => return out,
            }
        }
    }
    if style == Style::Code {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let ends = rest[digits..].starts_with([';', ',', ')', '}', ' ', '\n']);
        if digits >= 4 && (ends || digits == rest.len()) && !keys::counts(key) {
            return vec![(from, from + digits)];
        }
        return expression(input, from, key, style);
    }
    let len = match style {
        Style::Config => rest.find(['\n', '\r']).unwrap_or(rest.len()),
        _ => bare_len(rest, key),
    };
    let mut len = len;
    // DB_PASSWORD=ab"cd"ef in a shell
    while style == Style::Log && len > 0 && rest[len..].starts_with(['"', '\'']) {
        let closed = quoted_span(input, from + len).filter(|q| q.1 < q.2);
        let outside = OpenQuote::default().at(input, from + len).is_none();
        let Some((_, _, next)) = closed.filter(|_| outside && !rest[..len].ends_with('(')) else {
            break;
        };
        len = next - from + bare_len(&input[next..], key);
    }
    let val = rest[..len].trim_end();
    // password=System.getenv("DB_PASSWORD") is code, also in a log; password: Some("x") is not
    if val.ends_with('(') && rest[len..].starts_with(['"', '\'']) {
        let call = val.trim_end_matches('(');
        if keys::is_setter(call) && !links().lookup.is_match(rest) && !call.contains("env") {
            return quoted_value(input, from + len, key);
        }
        return expression(input, from, key, style);
    }
    // Token(x), Token { value: "x" }, Optional[x]
    let kind = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
    if style == Style::Log && rest.starts_with(|c: char| c.is_ascii_uppercase()) {
        let body = rest[kind..].trim_start_matches(' ');
        if body.starts_with(['(', '{', '[']) && !body.starts_with("()") {
            return loose::bracketed(input, input.len() - body.len(), key);
        }
    }
    // "invalid token: expired" is a sentence, "token=expired" is not
    let prose = style == Style::Log && input[..from].ends_with(": ");
    let out = found(input, key, from, from + val.len(), !prose);
    if out.is_empty() {
        // password: null -> x
        let next = rest[len..].trim_start();
        if let Some(new) = next.strip_prefix("->").or(next.strip_prefix("=>")) {
            return one_value(input, input.len() - new.trim_start().len(), key, style);
        }
        return expression(input, from, key, style);
    }
    // password: x -> y
    let next = rest[len..].trim_start();
    let mut out = out;
    if let Some(new) = next.strip_prefix("->").or(next.strip_prefix("=>")) {
        out.extend(one_value(
            input,
            input.len() - new.trim_start().len(),
            key,
            style,
        ));
    }
    out
}

/// Where a value without quotes ends in running text.
fn bare_len(rest: &str, key: &str) -> usize {
    static HEADER: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (auth, cookie) = HEADER.get_or_init(|| {
        (
            re(r#"^[A-Za-z][\w\-]*\s+[^\s"'\\,]+(?:,\s*\w+=(?:"[^"]*"|[^\s,"'\\\]\[]+))*"#),
            re(r#"^[^=;\s"']+=(?:"[^"\s]*"|[^;\s"']*)(?:;\s*[^=;\s"']+(?:=(?:"[^"\s]*"|[^;\s"']*))?)*"#),
        )
    });
    let lower = key.to_ascii_lowercase();
    if lower.ends_with("authorization") {
        if let Some(m) = auth.find(rest) {
            // "Authorization: denied for bob" is a sentence, not a header
            let word = m.as_str().split_whitespace().nth(1).unwrap_or("");
            if m.as_str().bytes().any(|b| b.is_ascii_digit() || b == b'=')
                || m.len() >= 24
                || keys::odd_word(word)
            {
                return m.end();
            }
        }
    }
    if lower.ends_with("cookie") {
        if let Some(m) = cookie.find(rest) {
            return m.end();
        }
    }
    // Something masked a part of it before
    if let Some(left) = rest.strip_prefix(MASK) {
        return MASK.len() + bare_len(left, key);
    }
    // `${NAME:-default}`, `$(command)`, `{{ name }}`
    for (open, close) in [("${{", "}}"), ("${", "}"), ("$(", ")"), ("{{", "}}")] {
        if rest.starts_with(open) {
            return rest.find(close).map_or(rest.len(), |i| i + close.len());
        }
    }
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        let next = rest[i + c.len_utf8()..].chars().next();
        // `pa\!ss` in a shell, but not the end of a string that stands in another one
        let ends = |n: char| "\\\"'`nrt".contains(n);
        if std::mem::take(&mut escaped) || (c == '\\' && next.is_some_and(|n| !ends(n))) {
            escaped = c == '\\' && next.is_some_and(|n| !ends(n)) && !escaped;
            continue;
        }
        let closes = next.is_none_or(|n| !n.is_ascii_alphanumeric());
        match c {
            _ if c.is_whitespace() => return i,
            '"' | '\'' | '`' | '\\' | '<' => return i,
            '>' if closes => return i,
            '}' | ')' | ']' if closes => return i,
            // `a=1,b=2` ends a value; `pa,ss` does not
            ',' | ';' | '&' if closes || starts_pair(&rest[i + 1..]) => return i,
            _ => {}
        }
    }
    rest.len()
}

fn starts_pair(s: &str) -> bool {
    let name = s
        .bytes()
        .take_while(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']' | b'%')
        })
        .count();
    name > 0 && matches!(s.as_bytes().get(name), Some(b'=' | b':'))
}

/// `\w`, `\d` and `\b` for ASCII: the Unicode ones make a pattern large and slow to build.
pub fn re(pattern: &str) -> Regex {
    let mut out = String::with_capacity(pattern.len() * 2);
    let mut class = false;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match (chars.next(), class) {
                (Some('w'), true) => out.push_str("0-9A-Za-z_"),
                (Some('w'), false) => out.push_str("[0-9A-Za-z_]"),
                (Some('d'), true) => out.push_str("0-9"),
                (Some('d'), false) => out.push_str("[0-9]"),
                (Some('b'), _) => out.push_str(r"(?-u:\b)"),
                (next, _) => {
                    out.push('\\');
                    out.extend(next);
                }
            },
            _ => {
                class = (class && c != ']') || c == '[';
                out.push(c);
            }
        }
    }
    Regex::new(&out).unwrap()
}

/// Tokens that providers mark with a prefix: the characters that may follow, and how many must.
const PREFIXED: &[(&str, &str, usize)] = &[
    ("AKIA", "A", 12),
    ("ASIA", "A", 12),
    ("AROA", "A", 12),
    ("AIDA", "A", 12),
    ("ghp_", "w", 16),
    ("gho_", "w", 16),
    ("ghu_", "w", 16),
    ("ghs_", "w", 16),
    ("ghr_", "w", 16),
    ("github_pat_", "w", 16),
    ("glpat-", "-", 12),
    ("glptt-", "-", 12),
    ("gldt-", "-", 12),
    ("glrt-", "-", 12),
    ("sk-", "-", 16),
    ("sk_live_", "w", 8),
    ("sk_test_", "w", 8),
    ("sk_", "a", 24),
    ("rk_live_", "w", 8),
    ("rk_test_", "w", 8),
    ("whsec_", "b", 12),
    ("xoxa-", "-", 10),
    ("xoxb-", "-", 10),
    ("xoxe-", "-", 10),
    ("xoxe.", "-", 10),
    ("xoxp-", "-", 10),
    ("xoxr-", "-", 10),
    ("xoxs-", "-", 10),
    ("xapp-", "-", 10),
    ("AIza", "-", 20),
    ("ya29.", "-", 16),
    ("1//0", "-", 20),
    ("GOCSPX-", "-", 12),
    ("EAA", "w", 40),
    ("npm_", "w", 24),
    ("pypi-", "-", 24),
    ("hf_", "w", 24),
    ("SG.", "-", 24),
    ("hvs.", "-", 16),
    ("hvb.", "-", 16),
    ("shpat_", "w", 16),
    ("shpca_", "w", 16),
    ("shppa_", "w", 16),
    ("shpss_", "w", 16),
    ("dckr_pat_", "-", 16),
    ("dckr_oat_", "-", 16),
    ("dop_v1_", "w", 20),
    ("doo_v1_", "w", 20),
    ("dapi", "h", 32),
    ("lin_api_", "w", 16),
    ("PMAK-", "-", 20),
    ("glsa_", "w", 16),
    ("glc_", "b", 20),
    ("sbp_", "w", 20),
    ("sq0atp-", "-", 16),
    ("sq0csp-", "-", 16),
    ("AGE-SECRET-KEY-1", "A", 16),
    ("eyJ", "-", 12),
    ("gsk_", "w", 20),
    ("xai-", "-", 20),
    ("ATATT3", "-", 20),
    ("ATBB", "w", 20),
    ("pplx-", "-", 20),
    ("tvly-", "-", 16),
    ("figd_", "-", 16),
    ("ntn_", "w", 16),
    ("secret_", "w", 32),
    ("pat-na1-", "-", 16),
    ("pat-eu1-", "-", 16),
    ("dp.pt.", "-", 16),
    ("dp.st.", "-", 16),
    ("sntrys_", "b", 16),
    ("sntryu_", "w", 16),
    ("phx_", "w", 16),
    ("phc_", "w", 16),
    ("nvapi-", "-", 16),
    ("pscale_tkn_", "-", 16),
    ("pscale_pw_", "-", 16),
    ("pcsk_", "w", 16),
    ("lsv2_pt_", "w", 16),
    ("lsv2_sk_", "w", 16),
    ("CCIPAT_", "w", 16),
    ("rubygems_", "w", 16),
    ("CLOJARS_", "w", 16),
    ("CFPAT-", "-", 16),
    ("LTAI", "w", 16),
    ("glcbt-", "-", 16),
    ("glagent-", "-", 16),
    ("glft-", "-", 16),
    ("glsoat-", "-", 16),
    ("HRKU-", "-", 16),
    ("mlsn.", "-", 16),
    ("access-sandbox-", "-", 16),
    ("access-production-", "-", 16),
    ("pul-", "w", 32),
    ("vcp_", "w", 20),
    ("xoxd-", "-", 16),
    ("re_", "w", 20),
    ("r8_", "w", 20),
    ("fm2_", "b", 20),
    ("xkeysib-", "-", 20),
    ("lin_oauth_", "w", 16),
    ("tskey-", "-", 16),
    ("rzp_live_", "w", 8),
    ("NRAK-", "-", 16),
    ("shpua_", "w", 16),
    ("ory_at_", "-", 16),
    ("duffel_live_", "-", 16),
    ("jina_", "w", 20),
    ("waka_", "-", 20),
    ("aio_", "w", 20),
    ("key-", "h", 32),
];

fn mask_prefixed(input: &str, learned: &mut Vec<String>) -> Option<String> {
    static LEADS: OnceLock<AhoCorasick> = OnceLock::new();
    let leads = LEADS.get_or_init(|| {
        let search = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostFirst)
            .build(PREFIXED.iter().map(|p| p.0));
        search.expect("a few short words")
    });
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(m) = leads.find(aho_corasick::Input::new(input).range(at..)) {
        at = m.start() + 1;
        if m.start() > 0 && (bytes[m.start() - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let run = |set: &str| {
            let fits = |b: &u8| match set {
                "A" => b.is_ascii_uppercase() || b.is_ascii_digit(),
                "a" => b.is_ascii_alphanumeric(),
                "h" => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
                "w" => b.is_ascii_alphanumeric() || *b == b'_',
                "b" => b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'/' | b'='),
                _ => b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'),
            };
            bytes[m.end()..].iter().take_while(|b| fits(b)).count()
        };
        let hit = PREFIXED
            .iter()
            .filter(|p| *p.0 == input[m.range()])
            .find_map(|&(_, set, min)| {
                let len = run(set);
                let end = m.end() + len;
                let token = &input[m.end()..end];
                // A token that something else cut off: `ghp_a1B2...`
                let cut = end == input.len()
                    || token.ends_with("..")
                    || input[end..].starts_with(['…', '.']);
                let upper = token.bytes().filter(u8::is_ascii_uppercase).count();
                let lower = token.bytes().filter(u8::is_ascii_lowercase).count();
                // By chance a token can be without a digit
                let odd = set == "A" || (upper >= 3 && upper + lower == len);
                let random = has_digit(token) || (upper > 0 && (len >= 30 || cut || odd));
                // `re_`, `key-` also start other names
                let short = m.len() <= 4 && min >= 20;
                let mixed =
                    !short || set == "h" || keys::looks_random(&token.replace(['.', '-'], ""));
                (random && mixed && (len >= min || (len >= 4 && cut && m.len() > 2 && !short)))
                    .then_some(end)
            });
        if let Some(end) = hit {
            learned.push(input[m.start()..end].to_string());
            out.push_str(&input[copied..m.start()]);
            out.push_str(MASK);
            copied = end;
            at = end;
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&input[copied..]);
    Some(out)
}

/// Where key material starts in a line: the whole line, or what follows a timestamp and a level.
fn key_material_in(line: &str) -> Option<usize> {
    if is_key_material(line) {
        return Some(0);
    }
    let last = line.rsplit(' ').next().unwrap_or(line).trim_end();
    if last.len() < 20 || last.len() == line.len() || !is_key_material(last) {
        return None;
    }
    // The lines of a PEM block have 64 or 76 characters; an identifier can be long too
    let body = last.trim_end_matches('=');
    let block = matches!(last.len(), 60..=80) && last.len() % 4 == 0;
    let random = body.bytes().filter(u8::is_ascii_digit).count() >= 3 && !body.contains('=');
    (random && (block || body.len() < last.len())).then(|| line.trim_end().len() - last.len())
}

/// One line of a PEM or key file: nothing but base64, with every kind of character in it.
fn is_key_material(line: &str) -> bool {
    let t = line.trim_matches(|c: char| c.is_whitespace() || "\"'`+,;\\".contains(c));
    let t = t.trim_end_matches("\\n").trim_end_matches("\\r");
    let long = t.len() >= 40 || (t.len() >= 12 && t.ends_with('='));
    long && t
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        && t.bytes().any(|b| b.is_ascii_uppercase())
        && t.bytes().any(|b| b.is_ascii_lowercase())
        && t.bytes().any(|b| b.is_ascii_digit())
        && t.bytes().filter(|&b| b == b'/').count() < 6
}

#[cfg(test)]
mod tests;
