//! Pure helpers for source expressions: argument lists, string templates, and lexical scopes.

use crate::lex::{Lexed, Lit};
use crate::model::Lang;
use crate::mounts::Prefix;
use crate::pyclients::PyClass;
use std::collections::HashMap;

/// Compile a regex once per call site.
/// `\b` becomes ASCII: the Unicode one makes the regex crate drop its fast engine on any non-ASCII line.
macro_rules! re {
    ($pat:expr) => {{
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| redact::re(&$pat))
    }};
}
pub(crate) use re;

/// Is one of `words` in `text`? Asked before a regex that cannot match without one of them.
pub fn has(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

// ---------------------------------------------------------------------------
// Splitting
// ---------------------------------------------------------------------------

/// Split on `sep` outside quotes and brackets. `angle` also treats `<...>` as brackets (type lists).
fn split_top_level(s: &str, sep: char, angle: bool) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0i32;
    for ch in s.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' && q != '`' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
        } else {
            match ch {
                '"' | '\'' | '`' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '<' if angle => depth += 1,
                '>' if angle && !cur.ends_with('-') => depth -= 1,
                c if c == sep && depth == 0 => {
                    parts.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    parts
}

pub fn split_commas(s: &str) -> Vec<String> {
    split_top_level(s, ',', false)
}

/// Items of `["a", "b"]`, `{"a", "b"}`, or the single expression itself.
pub fn split_array_or_single(raw: &str) -> Vec<String> {
    let t = raw.trim();
    let bracketed =
        t.starts_with('{') && t.ends_with('}') || t.starts_with('[') && t.ends_with(']');
    let inner = if bracketed { &t[1..t.len() - 1] } else { t };
    split_commas(inner)
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `Foo<A, B>, pkg.Bar(x) by y` -> `Foo`, `Bar`.
pub fn split_type_names(list: &str) -> Vec<String> {
    split_top_level(list, ',', true)
        .iter()
        .filter_map(|t| {
            let base = t.trim().split(['<', '(', '[', ' ', '\n', '{']).next()?;
            let name = base.rsplit(['.', ':']).next()?.trim();
            (!name.is_empty() && !t.contains('=')).then(|| name.to_string())
        })
        .collect()
}

/// `name = value` (Python, annotations) or `name: value` (object literals) among split arguments.
pub fn named_arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().find_map(|a| {
        let a = a.trim();
        let rest = a.strip_prefix(name)?.trim_start();
        let value = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':'))?;
        (!value.starts_with('=')).then(|| value.trim())
    })
}

/// Value of `name` in an object literal `{ name: value, ... }`, including the `{ name }` shorthand.
pub fn object_prop(obj: &str, name: &str) -> Option<String> {
    let inner = obj.trim().strip_prefix('{')?;
    let props = split_commas(inner.strip_suffix('}').unwrap_or(inner));
    if let Some(v) = named_arg(&props, name) {
        return Some(v.to_string());
    }
    let quoted = format!("\"{}\"", name);
    named_arg(&props, &quoted).map(str::to_string).or_else(|| {
        props
            .iter()
            .any(|p| p.trim() == name)
            .then(|| name.to_string())
    })
}

/// Text up to the `)` that closes an already opened call.
pub fn strip_outer_call_args(after_open_paren: &str) -> &str {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in after_open_paren.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => quote = Some(ch),
            '(' => depth += 1,
            ')' if depth == 0 => return &after_open_paren[..idx],
            ')' => depth -= 1,
            _ => {}
        }
    }
    after_open_paren
}

// ---------------------------------------------------------------------------
// String templates
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Lit(String),
    /// Runtime expression.
    Expr(String),
    /// Spring `${key}` / `${key:default}`.
    Placeholder(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Style {
    Literal,
    Concat,
    Format,
}

#[derive(Debug)]
pub struct Template {
    pub pieces: Vec<Piece>,
    pub style: Style,
    /// What the source calls the value: literal body, format string, or the whole expression.
    pub raw: String,
}

/// Break a string expression into literal text and runtime parts. `None` when it is not one.
pub fn parse_template(expr: &str, lang: Lang) -> Option<Template> {
    template_at(expr, lang, 0)
}

/// Generated code nests brackets thousands deep; no contract name does.
const MAX_NESTING: usize = 32;

fn template_at(expr: &str, lang: Lang, depth: usize) -> Option<Template> {
    if depth > MAX_NESTING {
        return None;
    }
    let expr = strip_parens(expr);
    if let Some(rest) = expr.strip_prefix("String::from(") {
        return template_at(strip_outer_call_args(rest), lang, depth + 1);
    }
    for open in [
        "fmt.Sprintf(",
        "format!(",
        "String.format(",
        "string.Format(",
    ] {
        if let Some(rest) = expr.strip_prefix(open) {
            let args = split_commas(strip_outer_call_args(rest));
            let (_, raw, _) = leading_literal(args.first()?.trim(), lang)?;
            let mode = if open == "format!(" { '{' } else { '%' };
            return Some(Template {
                pieces: format_pieces(&raw, &args[1..], mode),
                style: Style::Format,
                raw,
            });
        }
    }

    let parts = split_top_level(expr, '+', false);
    if parts.len() > 1 {
        let mut pieces = Vec::new();
        for part in &parts {
            let part = part.trim();
            match template_at(part, lang, depth + 1) {
                Some(t) => pieces.extend(t.pieces),
                None => pieces.push(Piece::Expr(part.to_string())),
            }
        }
        return Some(Template {
            pieces,
            style: Style::Concat,
            raw: expr.to_string(),
        });
    }

    let (pieces, raw, rest) = leading_literal(expr, lang)?;
    let rest = rest.trim();
    if let Some(args) = rest.strip_prefix(".format(") {
        let args = split_commas(strip_outer_call_args(args));
        return Some(Template {
            pieces: format_pieces(&raw, &args, '{'),
            style: Style::Format,
            raw,
        });
    }
    if let Some(args) = rest.strip_prefix('%') {
        let args = split_commas(strip_parens(args.trim()));
        return Some(Template {
            pieces: format_pieces(&raw, &args, '%'),
            style: Style::Format,
            raw,
        });
    }
    if let Some(args) = rest.strip_prefix(".formatted(") {
        let args = split_commas(strip_outer_call_args(args));
        return Some(Template {
            pieces: format_pieces(&raw, &args, '%'),
            style: Style::Format,
            raw,
        });
    }
    // A method that keeps the text; `"/a".concat(b)` and `"a,b".split(",")` are other values.
    let same_text = re!(r"^\.(?:to_string|to_owned|into|as_str|as_bytes|parse|trim\w*|strip|dedent|encode|getBytes|toString|intern|replace\w*|to(?:Lower|Upper)Case|lower|upper|toHttpUrl\w*|toUri|toRegex|r)\b");
    (rest.is_empty() || same_text.is_match(rest) || rest.starts_with("as ")).then_some(Template {
        pieces,
        style: Style::Literal,
        raw,
    })
}

/// `(expr)` -> `expr` when the parentheses wrap the whole text.
fn strip_parens(expr: &str) -> &str {
    let mut t = expr.trim();
    for _ in 0..MAX_NESTING {
        match t.strip_prefix('(') {
            Some(rest) if strip_outer_call_args(rest).len() + 1 == rest.len() => {
                t = rest[..rest.len() - 1].trim();
            }
            _ => break,
        }
    }
    t
}

/// Literal at the very start of `expr` (with Python's adjacent literals merged) and what follows it.
fn leading_literal(expr: &str, lang: Lang) -> Option<(Vec<Piece>, String, &str)> {
    if !expr.starts_with(['"', '\'', '`', 'r', 'R', 'f', 'F', 'b', 'B', 'u', 'U']) {
        return None;
    }
    let lx = Lexed::new(expr, lang);
    let mut pieces = Vec::new();
    let mut raw = String::new();
    let mut end = 0;
    for lit in &lx.lits {
        let adjacent = lit.start == end
            || lang == Lang::Python
                && end > 0
                && expr[end..lit.start]
                    .trim_matches(['\\', ' ', '\n', '\t', '\r'])
                    .is_empty();
        if !adjacent || end > 0 && lang != Lang::Python {
            break;
        }
        pieces.extend(literal_pieces(expr, lit, lang));
        raw.push_str(&expr[lit.body_start..lit.body_end]);
        end = lit.end;
    }
    (end > 0).then(|| (pieces, raw.replace("\\${", "${"), &expr[end..]))
}

/// Interpolated pieces of one literal, following the rules of its language.
pub fn literal_pieces(src: &str, lit: &Lit, lang: Lang) -> Vec<Piece> {
    let body = &src[lit.body_start..lit.body_end];
    let quote = src.as_bytes()[lit.body_start - 1];
    let mut out = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    let b = body.as_bytes();
    while i < b.len() {
        let rest = &body[i..];
        let braced = |open: usize| {
            let end = matching_brace(&rest[open..])?;
            Some((rest[open + 1..open + end].to_string(), open + end + 1))
        };
        let hit: Option<(Piece, usize)> = match lang {
            Lang::TypeScript | Lang::JavaScript if quote == b'`' && rest.starts_with("${") => {
                braced(1).map(|(e, n)| (Piece::Expr(e), n))
            }
            Lang::Kotlin if rest.starts_with("\\${") => {
                braced(2).map(|(e, n)| (Piece::Placeholder(e), n))
            }
            Lang::Kotlin if rest.starts_with("${") => braced(1).map(|(e, n)| (Piece::Expr(e), n)),
            Lang::Kotlin if rest.starts_with('$') => {
                let name: String = rest[1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                (!name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit())).then(|| {
                    let n = name.len() + 1;
                    (Piece::Expr(name), n)
                })
            }
            Lang::Java if rest.starts_with("${") => {
                braced(1).map(|(e, n)| (Piece::Placeholder(e), n))
            }
            Lang::Python if lit.fstring && rest.starts_with("{{") => {
                text.push('{');
                i += 2;
                continue;
            }
            Lang::Python if lit.fstring && rest.starts_with('{') => {
                braced(0).map(|(e, n)| (Piece::Expr(strip_format_spec(&e).to_string()), n))
            }
            _ => None,
        };
        if let Some((piece, len)) = hit {
            if !text.is_empty() {
                out.push(Piece::Lit(std::mem::take(&mut text)));
            }
            out.push(piece);
            i += len;
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        // `\/` and `\"` are the only escapes that matter in contract names.
        if !(ch == '\\' && !lit.raw && matches!(b.get(i + 1), Some(b'/' | b'"' | b'\''))) {
            text.push(ch);
        }
        i += ch.len_utf8();
    }
    if !text.is_empty() || out.is_empty() {
        out.push(Piece::Lit(text));
    }
    out
}

/// Index of the `}` matching the `{` at the start of `s`.
pub fn matching_brace(s: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s.bytes().enumerate() {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Drop `!r` and `:04d` from an f-string field, but not the `:` in `d["a:b"]`.
fn strip_format_spec(field: &str) -> &str {
    let mut depth = 0;
    for (i, c) in field.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ':' | '!' if depth == 0 && !field[i..].starts_with("!=") => return field[..i].trim(),
            _ => {}
        }
    }
    field.trim()
}

/// Replace `%s`-style (`mode == '%'`) or `{}`-style fields with the matching argument.
fn format_pieces(fmt: &str, args: &[String], mode: char) -> Vec<Piece> {
    let re = if mode == '%' {
        re!(r"%(?:%|(?:\((?P<name>\w+)\))?[-+ #0-9.\[\]]*[a-zA-Z])")
    } else {
        re!(r"\{(?P<name>\w*)[^{}]*\}")
    };
    let mut out = Vec::new();
    let mut last = 0;
    let mut next = 0;
    for m in re.captures_iter(fmt) {
        let whole = m.get(0).unwrap();
        if whole.as_str() == "%%" {
            continue;
        }
        if whole.start() > last {
            out.push(Piece::Lit(fmt[last..whole.start()].to_string()));
        }
        last = whole.end();
        let name = m.name("name").map_or("", |n| n.as_str());
        let arg = if name.is_empty() {
            next += 1;
            args.get(next - 1).map(|a| a.trim().to_string())
        } else if let Ok(n) = name.parse::<usize>() {
            args.get(n).map(|a| a.trim().to_string())
        } else {
            Some(named_arg(args, name).unwrap_or(name).to_string())
        };
        out.push(Piece::Expr(arg.unwrap_or_default()));
    }
    if last < fmt.len() || out.is_empty() {
        out.push(Piece::Lit(fmt[last..].to_string()));
    }
    out
}

/// Environment variable read by an expression such as `process.env.X` or `os.getenv("X", "d")`.
pub fn env_name(expr: &str) -> Option<&str> {
    let re = re!(
        r#"^(?:(?:process\.env|import\.meta\.env)(?:\.|\[\s*['"])|(?:os\.)?environ(?:\.get\(|\[)\s*['"]|(?:os\.)?getenv\(\s*['"]|(?:os\.Getenv|System\.getenv)\(\s*")([A-Za-z_][A-Za-z0-9_]*)"#
    );
    re.captures(expr).map(|c| c.get(1).unwrap().as_str())
}

// ---------------------------------------------------------------------------
// Local variables
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum LocalVar {
    Exact {
        value: String,
        via: Option<String>,
    },
    DynamicRoute {
        partial_route: Option<String>,
        reason: String,
        /// The known part of the text and why the rest is not known, for uses that are no URL.
        topic: Option<(String, String)>,
    },
    /// `os.getenv("QUEUE", "lamps")` without a setting in the repo: good for a queue name, not for a base URL.
    Default {
        value: String,
        via: String,
    },
    /// Loop variable over literals: `for p in ("/a", "/b"):`
    OneOf(Vec<LocalVar>),
    /// Instance of a Python class that sends requests: `(file, class)`, see [`crate::pyclients`].
    PyClient(PyClass),
    /// Router or route group with its full prefixes (Go).
    Router(Vec<Prefix>),
    /// Bound here, value unknown (parameter, call result): it hides outer names.
    Opaque,
}

/// Lexical scopes: one per `{` block, or per indented block in Python.
#[derive(Debug, Default)]
pub struct Scopes {
    root: HashMap<String, LocalVar>,
    stack: Vec<Scope>,
    /// Some name was ever a `OneOf`
    has_lists: bool,
    /// Blocks below `MAX_DEPTH`: they share the scope of the last one that has its own.
    deeper: usize,
}

/// Every lookup walks the stack, and in broken source no block ever closes.
const MAX_DEPTH: usize = 100;

#[derive(Debug, Default)]
struct Scope {
    /// Indentation of the line that opened it in Python, unused elsewhere.
    marker: usize,
    /// `if`, `for`, `with` in Python: its names belong to the function around it.
    soft: bool,
    names: HashMap<String, LocalVar>,
    /// Names of an outer scope that this block changes. Outside of it, either value may hold.
    assigned: Vec<String>,
}

impl Scopes {
    pub fn depth(&self) -> usize {
        self.stack.len() + self.deeper
    }

    pub fn get(&self, name: &str) -> Option<&LocalVar> {
        self.stack
            .iter()
            .rev()
            .find_map(|s| s.names.get(name))
            .or_else(|| self.root.get(name))
    }

    /// True when a function or block below module level binds `name`.
    pub fn shadows(&self, name: &str) -> bool {
        self.stack.iter().any(|s| s.names.contains_key(name))
    }

    /// The first name in `expr` that stands for each of several values.
    pub fn list_in(&self, expr: &str) -> Option<(String, Vec<LocalVar>)> {
        if !self.has_lists {
            return None;
        }
        re!(r"[A-Za-z_]\w*").find_iter(expr).find_map(|m| match self.get(m.as_str()) {
            Some(LocalVar::OneOf(values)) => Some((m.as_str().to_string(), values.clone())),
            _ => None,
        })
    }

    pub fn declare(&mut self, name: &str, v: LocalVar) {
        self.has_lists |= matches!(v, LocalVar::OneOf(_));
        let names = match self.stack.last_mut() {
            Some(s) => {
                if s.soft && !s.names.contains_key(name) {
                    s.assigned.push(name.to_string());
                }
                &mut s.names
            }
            None => &mut self.root,
        };
        names.insert(name.to_string(), v);
    }

    /// `name = value` without a declaration changes the scope that already owns the name.
    pub fn assign(&mut self, name: &str, v: LocalVar) {
        let owner = self.stack.iter().rposition(|s| s.names.contains_key(name));
        let is_outer = match owner {
            Some(i) => i + 1 < self.stack.len(),
            None => !self.stack.is_empty() && self.root.contains_key(name),
        };
        if is_outer {
            if let Some(top) = self.stack.last_mut() {
                top.assigned.push(name.to_string());
            }
        }
        match self.stack.last_mut() {
            Some(top) => top.names.insert(name.to_string(), v),
            None => self.root.insert(name.to_string(), v),
        };
    }

    pub fn push(&mut self, marker: usize, params: Vec<String>) {
        if self.stack.len() >= MAX_DEPTH {
            self.deeper += 1;
            return;
        }
        self.stack.push(Scope {
            marker,
            names: params.into_iter().map(|p| (p, LocalVar::Opaque)).collect(),
            ..Default::default()
        });
    }

    /// A Python block: the names it binds stay visible after it.
    pub fn push_soft(&mut self, marker: usize, names: Vec<String>) {
        self.push(marker, Vec::new());
        if let Some(top) = self.stack.last_mut() {
            top.soft = true;
        }
        for n in names {
            self.declare(&n, LocalVar::Opaque);
        }
    }

    pub fn pop(&mut self) {
        if self.deeper > 0 {
            self.deeper -= 1;
            return;
        }
        let Some(mut scope) = self.stack.pop() else {
            return;
        };
        for name in std::mem::take(&mut scope.assigned) {
            let Some(value) = scope.names.remove(&name) else {
                continue;
            };
            let old = self.get(&name);
            let same = match (&value, old) {
                (LocalVar::Exact { value: a, .. }, Some(LocalVar::Exact { value: b, .. })) => {
                    a == b
                }
                (LocalVar::Router(_), _) => true,
                (LocalVar::PyClient(a), Some(LocalVar::PyClient(b))) => a == b,
                (LocalVar::OneOf(_), _) => false, // after the loop only the last one is left
                (_, None) => scope.soft,
                _ => false,
            };
            let merged = if same { value } else { LocalVar::Opaque };
            // The next block out is the one that changes the name now.
            if scope.soft && old.is_none() {
                self.declare(&name, merged);
            } else {
                self.assign(&name, merged);
            }
        }
    }

    pub fn marker(&self) -> Option<usize> {
        self.stack.last().map(|s| s.marker)
    }
}

/// Names bound by `for (...) {`, `catch (...) {`, `try (...) {`, or by a Kotlin lambda that starts at `open`.
fn header_names(header: &str) -> Vec<String> {
    let mut out = Vec::new();
    let ident = re!(r"[A-Za-z_$][\w$]*");
    // `for (const x of xs)`, `for (const [a, b] of xs)`, `for (String x : xs)`, `for ((a, b) in xs)`
    let bound = re!(
        r"^\(\s*(?:(?:const|let|var|final|val)\s+)?(?:\[([^\]]*)\]|\{([^}]*)\}|\(([^)]*)\)|(?:[\w.$]+(?:<[^:]*>)?(?:\[\])?\s+)?([A-Za-z_$][\w$]*))(?:\s*:\s*[\w.<>?]+)?\s*(?:\bof\b|\bin\b|:|=|\))"
    );
    if let Some(caps) = bound.captures(header) {
        let list = caps.iter().skip(1).flatten().next().map_or("", |m| m.as_str());
        out.extend(ident.find_iter(list).map(|m| m.as_str().to_string()));
    }
    out
}

/// Names bound by the function, loop or lambda whose body opens at `open` in `mask`; empty for other blocks.
pub fn block_params(mask: &str, open: usize, lang: Lang) -> Vec<String> {
    let mut names = params_before(mask, open, lang);
    if lang == Lang::Kotlin {
        // `topics.forEach { topic -> ... }`
        if let Some(c) = re!(r"^\{\s*\(?\s*(\w+(?:\s*:\s*[\w.<>?]+)?(?:\s*,\s*\w+)*)\s*\)?\s*->")
            .captures(&mask[open..])
        {
            names.extend(param_names(&c[1], lang));
        }
    }
    names
}

/// True when the function that starts `sig` has no body in it: every closed `{...}` is a type or a default value.
fn awaits_body(sig: &str, lang: Lang) -> bool {
    let mut depth = 0;
    let mut is_type = true;
    for (i, c) in sig.char_indices() {
        match c {
            '(' | '[' | '{' => {
                if c == '{' && depth == 0 {
                    // `interface{}`, `f(): { a: string }`, `Promise<{ a: string }>`
                    let before = sig[..i].trim_end();
                    is_type = before.ends_with([':', '|', '&', '<', ',', '=', '?'])
                        || ["interface", "struct", "extends"].iter().any(|w| before.ends_with(w));
                }
                depth += 1;
            }
            ')' | ']' | '}' => {
                depth -= 1;
                // Kotlin: `fun f(x: T) = xs.map { it }.forEach {`
                let goes_on = is_type || sig[i + 1..].trim_start().starts_with(['.', '?']);
                if depth < 0 || c == '}' && depth == 0 && !goes_on {
                    return false;
                }
            }
            // `var f func(path string)`: a Go signature and its `{` share a line
            '\n' if depth == 0 && lang == Lang::Go => return false,
            _ => {}
        }
    }
    depth == 0
}

fn params_before(mask: &str, open: usize, lang: Lang) -> Vec<String> {
    let mut from = open.saturating_sub(600);
    while !mask.is_char_boundary(from) {
        from += 1;
    }
    let head = &mask[from..open];
    let keyword = match lang {
        Lang::Go => "func",
        Lang::Rust => "fn ",
        Lang::Kotlin => "fun ",
        _ => "function",
    };
    if let Some(p) = head.rfind(keyword) {
        let sig = &head[p..];
        if awaits_body(sig, lang) && !sig.contains(';') && !sig.contains("=>") {
            return param_names(&sig[sig.find('(').unwrap_or(sig.len())..], lang);
        }
    }
    if lang == Lang::Rust {
        // `for topic in topics {`, `if let Some(topic) = ... {`
        let header = &head[head.rfind(['{', '}', ';']).map_or(0, |p| p + 1)..];
        let bound = re!(r"\b(?:for\s+([^=]+?)\s+in|let\s+([^=]+?)\s*=)");
        return bound
            .captures_iter(header)
            .filter_map(|c| c.get(1).or(c.get(2)))
            .flat_map(|m| re!(r"\b[a-z_]\w*").find_iter(m.as_str()))
            .map(|m| m.as_str().to_string())
            .collect();
    }
    if lang == Lang::Go {
        return Vec::new();
    }
    // `name(params) {`, `(params): T => {`, `param => {`
    let trimmed = head.trim_end();
    let arrow = trimmed
        .strip_suffix("=>")
        .or_else(|| trimmed.strip_suffix("->").filter(|_| lang == Lang::Java))
        .map(str::trim_end);
    let sig = arrow.unwrap_or(trimmed);
    if arrow.is_some() && !sig.ends_with(')') {
        if let Some(m) = re!(r"([A-Za-z_$][\w$]*)$").find(sig) {
            if !sig[..m.start()].trim_end().ends_with(':') {
                return vec![m.as_str().to_string()];
            }
        }
    }
    let Some(close) = sig.rfind(')') else {
        return Vec::new();
    };
    if sig[close..].contains([';', '{', '}', '=']) {
        return Vec::new();
    }
    let mut depth = 0;
    let Some(start) = sig[..=close].char_indices().rev().find_map(|(i, c)| {
        depth += match c {
            ')' => 1,
            '(' => -1,
            _ => 0,
        };
        (depth == 0).then_some(i)
    }) else {
        return Vec::new();
    };
    let callee = re!(r"([A-Za-z_$][\w$]*)\s*$")
        .find(&sig[..start])
        .map_or("", |m| m.as_str().trim());
    if matches!(callee, "for" | "catch" | "try" | "using") {
        return header_names(&sig[start..=close]);
    }
    if matches!(
        callee,
        "if" | "while" | "switch" | "when" | "with" | "synchronized"
    ) {
        return Vec::new();
    }
    param_names(&sig[start..=close], lang)
}

/// Identifiers a parameter list may bind. Types may slip in for Java and Go, which is harmless.
pub fn param_names(params: &str, lang: Lang) -> Vec<String> {
    let inner = params.trim().trim_start_matches('(');
    let ident = re!(r"[A-Za-z_$][\w$]*");
    let mut out = Vec::new();
    for part in split_commas(inner) {
        let bound = match lang {
            Lang::Java | Lang::Go => part.as_str(),
            _ if part.trim_start().starts_with('{') => part.as_str(),
            _ => part.split([':', '=']).next().unwrap_or(""),
        };
        out.extend(ident.find_iter(bound).map(|m| m.as_str().to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates() {
        let lit = |s: &str| Piece::Lit(s.to_string());
        let ex = |s: &str| Piece::Expr(s.to_string());
        let p = |e: &str, l| parse_template(e, l).map(|t| (t.pieces, t.style));
        assert_eq!(
            p("\"a\" + \"b\"", Lang::Java),
            Some((vec![lit("a"), lit("b")], Style::Concat))
        );
        assert_eq!(
            p("(f\"/a/{x!r}\" f'/{y[\"k:v\"]:>3}')", Lang::Python),
            Some((
                vec![lit("/a/"), ex("x"), lit("/"), ex("y[\"k:v\"]")],
                Style::Literal
            ))
        );
        assert_eq!(
            p("`/a/${f({a: 1})}?`", Lang::JavaScript),
            Some((vec![lit("/a/"), ex("f({a: 1})"), lit("?")], Style::Literal))
        );
        assert_eq!(
            p("\"/a/%s/%d\" % (x, y)", Lang::Python),
            Some((vec![lit("/a/"), ex("x"), lit("/"), ex("y")], Style::Format))
        );
        assert_eq!(
            p("format!(\"{}/a/{id}\", base)", Lang::Rust),
            Some((vec![ex("base"), lit("/a/"), ex("id")], Style::Format))
        );
        assert_eq!(p("\"a\" if x else \"b\"", Lang::Python), None);
        assert_eq!(p("name", Lang::Go), None);
    }

    #[test]
    fn params() {
        let p = |s: &str, l| block_params(s, s.len(), l);
        assert_eq!(
            p("function b(topic: string, n = 1) ", Lang::TypeScript),
            ["topic", "n"]
        );
        assert_eq!(
            p("x(({ topic }: P): void => ", Lang::TypeScript),
            ["topic", "P"]
        );
        assert_eq!(p("topic => ", Lang::JavaScript), ["topic"]);
        assert!(p("function b(topic) { if (topic) ", Lang::JavaScript).is_empty());
        assert!(p("function b(topic) { x }\nif (topic) ", Lang::JavaScript).is_empty());
        assert_eq!(p("function b(topic): { a: string } ", Lang::TypeScript), ["topic"]);
        let go = p("func f(o struct{ A int }, topic string) interface{} ", Lang::Go);
        assert!(go.contains(&"topic".to_string()));
        assert!(p("var f func(topic string)\n\tif x ", Lang::Go).is_empty());
        assert!(p("func (s *S) F(topic string) error ", Lang::Go).contains(&"topic".to_string()));
    }
}
