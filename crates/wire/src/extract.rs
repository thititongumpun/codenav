use crate::expr::{
    env_name, has, matching_brace, named_arg, object_prop, param_names, parse_template, re,
    split_array_or_single, split_commas, strip_outer_call_args, LocalVar, Piece, Scopes, Style,
};
use crate::format::{is_secret, mask_secret_value};
use crate::indirection::{is_block_scalar, is_compose_path, strip_yaml_comment, IndirectionIndex};
use crate::lex::{Lexed, Lit};
use crate::model::{ContractKind, Hit, Lang, Role, UnresolvedHit};
use crate::mounts::{join_prefix, Mount, Mounts, Prefix};
use crate::normalize::{
    detect_dynamic_prefix_route, join_route_paths, normalize_route, normalize_table,
    route_has_literal_segment, split_http_verb,
};
use crate::sql::{self, HOLE};
use crate::walker::SourceFile;
use aho_corasick::AhoCorasick;
use regex::Regex;
use serde_json::Value as JsonValue;
use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

mod go;
mod java;
mod js;
pub(crate) use js::new_clients;
mod python;
mod rust;

#[derive(Debug, Default)]
pub struct FileExtractions {
    pub hits: Vec<Hit>,
    pub unresolved: Vec<UnresolvedHit>,
}

/// Start of `raw_anchor` for `import.meta.env.DEV` and `env!("OUT_DIR")`.
pub const BUILT_IN_ENV: &str = "built-in ";

const HTTP_VERBS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"];

/// `"get"`, `["GET", "POST"]`, `RequestMethod.PUT`, `http.MethodGet`; empty when some part of it is no known verb.
fn verbs_of(expr: &str) -> Vec<String> {
    let expr = expr.trim();
    let tuple = expr.strip_prefix('(').and_then(|e| e.strip_suffix(')'));
    let verbs = split_array_or_single(tuple.unwrap_or(expr)).into_iter().map(|item| {
        let name = leaf(&item).trim_matches(['"', '\'', '`']);
        let name = name.strip_prefix("Method").unwrap_or(name);
        Some(name.to_ascii_uppercase()).filter(|v| HTTP_VERBS.contains(&v.as_str()))
    });
    verbs.collect::<Option<Vec<_>>>().unwrap_or_default()
}

/// `method` of the options `{ method: "POST" }` of a request; `None` when they do not name one.
fn method_option(options: &str) -> Option<Vec<String>> {
    match object_prop(options, "method").or_else(|| object_prop(options, "type")) {
        Some(m) => Some(verbs_of(&m)),
        None if options.starts_with('{') && !options.contains("...") => None,
        None => Some(Vec::new()), // `fetch(url, options)`
    }
}

enum ResolvedExpr {
    Exact {
        value: String,
        raw: String,
        via: Option<String>,
    },
    Dynamic {
        partial_route: Option<String>,
        reason: String,
    },
}

const STD_SKIP_INTERFACES: &[&str] = &[
    "Serializable",
    "Comparable",
    "Cloneable",
    "Runnable",
    "AutoCloseable",
    "Closeable",
    "Iterable",
    "Comparator",
    "Object",
    "Exception",
    "RuntimeException",
    "Error",
    "BaseModel",
    "Enum",
    "Protocol",
    "ABC",
    "TypedDict",
    "NamedTuple",
    "Default",
    "Debug",
    "Display",
    "Clone",
    "Copy",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "Hash",
    "From",
    "Into",
    "TryFrom",
    "TryInto",
    "Drop",
    "Send",
    "Sync",
    "Iterator",
    "Serialize",
    "Deserialize",
    "Deref",
    "AsRef",
    "AsMut",
    "DerefMut",
    "FromStr",
    "ToString",
    "FromIterator",
    "IntoIterator",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Extend",
    "Borrow",
    "Index",
    "IndexMut",
    "Add",
    "AddAssign",
    "Sub",
    "SubAssign",
    "Mul",
    "Div",
    "Neg",
    "Not",
    "Future",
    "Read",
    "Write",
    "BufRead",
    "Seek",
    "BaseSettings",
    "Model",
    "TestCase",
    "IntEnum",
    "StrEnum",
    "Flag",
    "Generic",
];

/// Extract all contract hits and unresolved dynamic contract sites from a single file.
pub fn extract_file(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
) -> FileExtractions {
    let mut out = extract_raw(sf, content, indirection);
    // The one place every line of source passes on its way to the output.
    let style = redact::style_of(&sf.display_path);
    let clean = |s: &mut String| *s = redact::text(s, style).replace(HOLE, "*");
    // A URL stands here without the quotes that mark a literal in source
    let name = |s: &mut String| {
        let style = if s.contains('?') { redact::Style::Log } else { style };
        *s = redact::text(s, style).replace(HOLE, "*");
    };
    // Mask before cutting: half a secret is harder to recognise
    let snippet = |s: &mut String| {
        clean(s);
        if s.len() > 140 {
            *s = format!("{}...", head(s, 137));
        }
    };
    for h in &mut out.hits {
        snippet(&mut h.snippet);
        name(&mut h.anchor);
        name(&mut h.raw_anchor);
        h.via.as_mut().map(clean);
    }
    for u in &mut out.unresolved {
        snippet(&mut u.snippet);
        u.partial_anchor.as_mut().map(name);
        clean(&mut u.reason);
    }
    out
}

fn extract_raw(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
) -> FileExtractions {
    let run: fn(&mut Extractor) = match sf.lang {
        Lang::Java | Lang::Kotlin => java::extract,
        Lang::Python => python::extract,
        Lang::TypeScript | Lang::JavaScript => js::extract,
        Lang::Go => go::extract,
        Lang::Rust => rust::extract,
        Lang::Sql => {
            let mut out = FileExtractions::default();
            extract_sql(sf, content, &mut out);
            return out;
        }
        Lang::Json => {
            let mut out = FileExtractions::default();
            extract_json(sf, content, &mut out);
            return out;
        }
        Lang::Yaml | Lang::Properties | Lang::Env | Lang::Dockerfile | Lang::Toml => {
            let mut out = FileExtractions::default();
            extract_config_file(sf, content, &mut out);
            return out;
        }
    };
    let lx = Lexed::new(content, sf.lang);
    let mut ex = Extractor::new(sf, &lx, indirection);
    run(&mut ex);
    ex.inline_sql();
    ex.out
}

/// The routers one file creates and mounts, before they are linked to other files.
pub(crate) fn mounts_of(sf: &SourceFile, content: &str, indirection: &IndirectionIndex) -> Mounts {
    let lx = Lexed::new(content, sf.lang);
    let mut ex = Extractor::new(sf, &lx, indirection);
    match sf.lang {
        Lang::Python => python::mounts(&ex),
        Lang::TypeScript | Lang::JavaScript => js::mounts(&ex),
        Lang::Go => go::mounts(&mut ex),
        Lang::Rust => rust::mounts(&ex),
        _ => Mounts::default(),
    }
}

/// Start of `s`, at most `max` bytes: enough for a snippet, however long the line is.
pub(crate) fn head(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// One line, not cut yet: [`extract_file`] does that when the secrets are masked.
fn clean_snippet(line: &str) -> String {
    let line = head(line.trim_start(), 2000);
    let t = if line.contains('\n') {
        std::borrow::Cow::Owned(line.split_whitespace().collect::<Vec<_>>().join(" "))
    } else {
        std::borrow::Cow::Borrowed(line.trim())
    };
    t.into_owned()
}

fn new_hit(
    sf: &SourceFile,
    role: Role,
    kind: ContractKind,
    anchor: &str,
    line: usize,
    snippet: &str,
) -> Hit {
    Hit {
        role,
        kind,
        anchor: anchor.to_string(),
        raw_anchor: anchor.to_string(),
        lang: sf.lang,
        file: sf.display_path.clone(),
        line,
        symbol: None,
        snippet: clean_snippet(snippet),
        via: None,
        host: None,
        verbs: Vec::new(),
    }
}

/// Host of an absolute `http(s)`/`ws(s)` URL.
fn url_host(url: &str) -> Option<String> {
    let caps = re!(r"^(?i)(?:https?|wss?)://(?:[^/@\s]*@)?([^/?#\s]+)").captures(url.trim())?;
    Some(caps.get(1).unwrap().as_str().to_ascii_lowercase())
}

fn is_absolute_url(s: &str) -> bool {
    re!(r"^(?i)(?:https?|wss?)://").is_match(s)
}

/// `axios.create({ baseURL: X })`, `httpx.Client(base_url=X)`: a variable that calls below its base URL.
struct Client {
    name: String,
    /// Where the name is valid
    span: (usize, usize),
    /// Starts with a `HOLE` when it is there but unknown.
    base: String,
}

/// Base of a client that is made more than once: its path is not simply below an unknown base.
pub(crate) const SEVERAL_BASES: &str = "\u{1}\u{1}";

/// Base URL of the client called `name` at `at`; `None` when the file has none of that name.
fn client_base(clients: &[Client], name: &str, at: usize) -> Option<String> {
    let named = || clients.iter().filter(|c| c.name == name);
    if let Some(c) = named()
        .filter(|c| c.span.0 <= at && at < c.span.1)
        .max_by_key(|c| c.span.0)
    {
        return Some(c.base.clone());
    }
    // `this.http = axios.create(...)` in a constructor, used in the methods beside it
    let first = named().next()?;
    Some(if named().all(|c| c.base == first.base) {
        first.base.clone()
    } else {
        SEVERAL_BASES.to_string()
    })
}

/// Everything one source-code extractor needs: the lexed file, resolution tables, and the output.
struct Extractor<'a> {
    sf: &'a SourceFile,
    lx: &'a Lexed,
    /// Source lines with comments blanked.
    lines: Vec<&'a str>,
    ix: &'a IndirectionIndex,
    vars: Scopes,
    /// Source ranges whose string literals are not SQL (JPQL).
    not_sql: Vec<(usize, usize)>,
    /// Bytes read behind brackets that never close; see [`Extractor::arg_spans`].
    wasted: Cell<usize>,
    /// See [`Extractor::is_reassigned`].
    reassigned: OnceCell<HashSet<&'a str>>,
    /// Nesting of `new URL(new URL(...))` while resolving.
    depth: Cell<usize>,
    /// The last answer of [`Extractor::chain_base`] and the `.` it was asked about.
    last_chain: Cell<Option<(usize, (&'a str, usize))>>,
    /// HTTP verbs of the route site being read, for [`Hit::verbs`].
    verbs: Vec<String>,
    out: FileExtractions,
}

impl<'a> Extractor<'a> {
    fn new(sf: &'a SourceFile, lx: &'a Lexed, ix: &'a IndirectionIndex) -> Self {
        Self {
            sf,
            lx,
            lines: lx.code.lines().collect(),
            ix,
            vars: Scopes::default(),
            not_sql: Vec::new(),
            wasted: Cell::new(0),
            reassigned: OnceCell::new(),
            depth: Cell::new(0),
            last_chain: Cell::new(None),
            verbs: Vec::new(),
            out: FileExtractions::default(),
        }
    }

    /// Every full prefix of a router of this file, mounts in other files included.
    fn prefixes(&self, router: &str, own: &str) -> Vec<Prefix> {
        self.ix.mounts.prefixes(self.sf, router, own)
    }

    /// Value of a mount path or router prefix, and the constants it came from. `None` when it is not a known string.
    fn known_path(&self, expr: &str) -> Option<(String, Option<String>)> {
        match self.resolve(expr, true) {
            ResolvedExpr::Exact { value, via, .. } => Some((value, via)),
            ResolvedExpr::Dynamic { .. } => None,
        }
    }

    /// A router or client prefix that is there but may not be known: the unknown part is a `HOLE`,
    /// so that every route under it ends up unresolved instead of losing its prefix.
    fn prefix_path(&self, expr: &str) -> (String, Option<String>) {
        match self.resolve(expr, true) {
            ResolvedExpr::Exact { value, via, .. } => (value, via),
            ResolvedExpr::Dynamic { partial_route, .. } => (
                format!("{}{}", HOLE, partial_route.unwrap_or_default()),
                None,
            ),
        }
    }

    /// Reports a route below an unknown prefix as unresolved. `false`: `full` is completely known.
    fn unknown_prefix(&mut self, role: Role, full: &str, line: usize, snippet: &str) -> bool {
        let Some((_, tail)) = full.rsplit_once(HOLE) else {
            return false;
        };
        let partial = normalize_route(tail);
        let what = if role == Role::Call {
            "the client's base URL"
        } else {
            "the route prefix"
        };
        self.unresolved(
            role,
            ContractKind::Route,
            route_has_literal_segment(&partial).then_some(partial),
            line,
            format!("{} is not a known string", what),
            snippet,
        );
        true
    }

    // --- source access -----------------------------------------------------

    /// Byte ranges of the top-level arguments of the call whose `(` ends at `open`, and the offset of its `)`.
    fn arg_spans(&self, open: usize) -> (Vec<(usize, usize)>, usize) {
        // Inside a string (HTML or a script embedded in a literal) the mask is blank: track quotes by hand.
        let embedded = open > 0 && self.lx.in_string(open - 1);
        let src = if embedded {
            self.lx.code.as_bytes()
        } else {
            self.lx.mask.as_bytes()
        };
        // Half-written source: after enough brackets without an end, only look nearby.
        let exhausted = self.wasted.get() > 1_000_000 + 16 * src.len();
        let limit = if embedded || exhausted {
            src.len().min(open + 2000)
        } else {
            src.len()
        };
        let mut spans = Vec::new();
        let (mut start, mut depth, mut quote, mut i) = (open, 0, 0u8, open);
        while i < limit {
            let c = src[i];
            if quote != 0 {
                if c == b'\\' {
                    i += 1;
                } else if c == quote {
                    quote = 0;
                }
            } else {
                match c {
                    b'"' | b'\'' | b'`' if embedded => quote = c,
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' if depth == 0 => {
                        if !self.lx.code[start..i].trim().is_empty() {
                            spans.push((start, i));
                        }
                        return (spans, i);
                    }
                    b')' | b']' | b'}' => depth -= 1,
                    b',' if depth == 0 => {
                        spans.push((start, i));
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        self.wasted
            .set(self.wasted.get() + limit.saturating_sub(open));
        // Unbalanced source: use the rest of the line.
        let end = self.lx.code[open..]
            .find('\n')
            .map_or(self.lx.code.len(), |p| open + p);
        (vec![(open, end)], end)
    }

    fn args(&self, open: usize) -> (Vec<String>, usize) {
        let (spans, close) = self.arg_spans(open);
        let args = spans
            .iter()
            .map(|&(s, e)| self.lx.code[s..e].trim().to_string())
            .collect();
        (args, close)
    }

    /// End of the innermost `{...}` around `at`; `usize::MAX` at the top level of the file.
    fn block_end(&self, at: usize) -> usize {
        let end = self.arg_spans(at).1;
        if matches!(self.lx.mask.as_bytes().get(end), Some(b')' | b']' | b'}')) {
            end
        } else {
            usize::MAX
        }
    }

    /// Trimmed line, joined with its continuation lines up to `end`.
    fn snippet(&self, idx: usize, end: usize) -> String {
        let last = (self.lx.line_of(end) - 1)
            .min(idx + 6)
            .min(self.lines.len() - 1);
        let parts: Vec<&str> = self.lines[idx..=last.max(idx)]
            .iter()
            .map(|l| head(l.trim(), 2000))
            .filter(|l| !l.is_empty())
            .collect();
        clean_snippet(&parts.join(" "))
    }

    fn rhs(&self, from: usize) -> &'a str {
        self.lx.rhs(from)
    }

    fn line_text(&self, line: usize) -> &'a str {
        self.lines.get(line - 1).copied().unwrap_or("").trim()
    }

    /// Identifier directly before the `.` at `dot`, on whatever line: `this.http⏎  .get(` -> `http`.
    fn receiver_before(&self, dot: usize) -> Option<&'a str> {
        let head = self.lx.mask[..dot].trim_end();
        let from = head
            .bytes()
            .rposition(|c| !(c.is_ascii_alphanumeric() || c == b'_' || c == b'$'))
            .map_or(0, |p| p + 1);
        (from < head.len()).then(|| &self.lx.code[from..head.len()])
    }

    /// Offset after the `(` of a call whose name ends at `at`, past type arguments over any number of lines.
    fn call_open(&self, at: usize) -> Option<usize> {
        // `<script>` in a template literal: the mask has blanked its brackets
        let text = if self.lx.in_string(at) { &self.lx.code } else { &self.lx.mask };
        let b = text.as_bytes();
        let skip = |mut i: usize| {
            while b.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            i
        };
        let mut i = skip(at);
        if b.get(i) == Some(&b'<') {
            let mut depth = 0;
            for (n, c) in b[i..].iter().take(4000).enumerate() {
                match c {
                    b'<' => depth += 1,
                    b'>' if b[i + n - 1] != b'=' => depth -= 1,
                    b';' if depth > 0 && self.sf.lang != Lang::TypeScript => return None,
                    _ => {}
                }
                if depth == 0 {
                    i = skip(i + n + 1);
                    break;
                }
            }
        }
        (b.get(i) == Some(&b'(')).then_some(i + 1)
    }

    /// First identifier of the call chain that ends just before the `.` at `dot`: `a.b().c` -> `a`, with its offset.
    fn chain_base(&self, dot: usize) -> Option<(&'a str, usize)> {
        let found = self.walk_chain(dot);
        if let Some(base) = found {
            self.last_chain.set(Some((dot, base)));
        }
        found
    }

    fn walk_chain(&self, dot: usize) -> Option<(&'a str, usize)> {
        let b = self.lx.mask.as_bytes();
        let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
        let mut i = dot;
        loop {
            // The next call of a chain that is thousands of calls long
            if let Some((_, base)) = self.last_chain.get().filter(|(d, _)| *d == i) {
                return Some(base);
            }
            while i > 0 && b[i - 1].is_ascii_whitespace() {
                i -= 1;
            }
            while i > 0 && matches!(b[i - 1], b')' | b']' | b'>') {
                let mut depth = 0;
                // Inside `(...)` a `>` is an arrow or a comparison, not a bracket.
                let generic = b[i - 1] == b'>';
                while i > 0 {
                    i -= 1;
                    match b[i] {
                        b')' | b']' => depth += 1,
                        b'(' | b'[' => depth -= 1,
                        b'>' if generic => depth += 1,
                        b'<' if generic => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                }
                while i > 0 && b[i - 1].is_ascii_whitespace() {
                    i -= 1;
                }
            }
            let end = i;
            while i > 0 && ident(b[i - 1]) {
                i -= 1;
            }
            if i == end {
                return None;
            }
            let start = i;
            let mut j = i;
            while j > 0 && b[j - 1].is_ascii_whitespace() {
                j -= 1;
            }
            let base = &self.lx.code[start..end];
            if j > 0 && b[j - 1] == b'.' {
                i = j - 1;
            } else if j > 1 && b[j - 1] == b':' && b[j - 2] == b':' {
                i = j - 2;
            } else {
                return Some((base, start));
            }
        }
    }

    /// The receiver of the method whose `.` is at `dot`: the name before it, else the start of the chain.
    fn receiver(&self, dot: usize) -> Option<&'a str> {
        self.receiver_before(dot)
            .or_else(|| self.chain_base(dot).map(|(name, _)| name))
    }

    /// Variable assigned by the statement whose right side starts at `at`: `const x = new Foo()...` -> `x`.
    fn assigned_name(&self, at: usize) -> Option<&'a str> {
        let mut from = at.saturating_sub(200);
        while !self.lx.code.is_char_boundary(from) {
            from += 1;
        }
        let caps = re!(r"([A-Za-z_$][\w$]*)\s*(?::[^=;\n]*)?:?=\s*(?:await\s+)?(?:new\s+)?$")
            .captures(&self.lx.code[from..at])?;
        let m = caps.get(1)?;
        Some(&self.lx.code[from + m.start()..from + m.end()])
    }

    // --- scopes ------------------------------------------------------------

    /// Leave blocks closed by the braces that start this line (`} else {`).
    fn close_leading(&mut self, from: usize, to: usize) -> usize {
        let b = self.lx.mask.as_bytes();
        let mut i = from;
        while i < to
            && (b[i].is_ascii_whitespace() || matches!(b[i], b'}' | b')' | b']' | b';' | b','))
        {
            if b[i] == b'}' {
                self.vars.pop();
            }
            i += 1;
        }
        i
    }

    /// Enter the blocks opened in `from..to`; returns how many `}` are left to close after the line is read.
    fn open_blocks(&mut self, from: usize, to: usize) -> usize {
        let mask = self.lx.mask.as_str();
        let mut closing = 0;
        // Minified bundles: block parameters are not worth tracking.
        let minified = to - from > 5000;
        let (mut open, mut closed) = (Vec::new(), Vec::new());
        for (i, c) in mask.as_bytes()[from..to].iter().enumerate() {
            match c {
                b'{' => open.push(i),
                b'}' => {
                    closed.extend(open.pop());
                    closing += 1;
                }
                _ => {}
            }
        }
        // `for (const { a } of xs) {`: the end of the line closes the pattern, so that goes on top.
        for i in open.into_iter().chain(closed) {
            let params = if minified {
                Vec::new()
            } else {
                crate::expr::block_params(mask, from + i, self.sf.lang)
            };
            self.vars.push(0, params);
        }
        let line = &mask[from..to];
        if !minified && line.contains('=') && line.find([';', '{', '(', ')', ':', '>']).is_some_and(|p| line[p..].contains('=')) {
            // `let u = "/a"; if (b) { u = "/b"; }`: either value may hold afterwards
            for (at, name) in assignments(line, self.sf.lang) {
                let name = name.trim_start_matches("this.").trim_start_matches("self.");
                if at > 0 && self.vars.get(name).is_some() {
                    self.vars.assign(name, LocalVar::Opaque);
                }
            }
        }
        closing
    }

    /// Does some block of the file give `name`, written after one of `owners`, another value?
    fn is_reassigned(&self, name: &str, owners: &[&str]) -> bool {
        let names = self.reassigned.get_or_init(|| {
            let mask = self.lx.mask.as_str();
            let (mut depth, mut last) = (0, 0);
            let in_block = |(at, name)| {
                for c in mask[last..at].bytes() {
                    depth += i32::from(c == b'{') - i32::from(c == b'}');
                }
                last = at;
                (depth > 0).then_some(name)
            };
            assignments(mask, self.sf.lang).filter_map(in_block).collect()
        });
        !names.is_empty() && owners.iter().any(|o| names.contains(format!("{}{}", o, name).as_str()))
    }

    fn close_blocks(&mut self, n: usize) {
        for _ in 0..n {
            self.vars.pop();
        }
    }

    /// Record `name = rhs` when the value is a string; otherwise the name becomes opaque.
    fn bind(&mut self, name: &str, rhs: &str, declares: bool) {
        let mut values = Vec::new();
        self.each_value(rhs, &mut |ex| values.push(ex.value_of(name, rhs)));
        let value = one_of(values);
        if declares {
            self.vars.declare(name, value);
        } else {
            self.vars.assign(name, value);
        }
    }

    /// `url += "/x"`, `url.push_str("/x")`, and assignments behind a condition on one line.
    /// `true` when the line is one of these.
    fn other_assignment(&mut self, text: &str, start: usize) -> bool {
        let rhs = |ex: &Self, caps: &regex::Captures| {
            ex.rhs(start + caps.get(0).map_or(0, |m| m.end())).trim()
        };
        if let Some(caps) =
            re!(r"^(?:this\.|self\.)?([A-Za-z_$][\w$]*)\s*\+=").captures(text)
        {
            let sum = format!("{} + ({})", &caps[1], rhs(self, &caps).trim_end_matches(';'));
            let value = self.value_of("", &sum);
            self.vars.assign(&caps[1], value);
            return true;
        }
        if self.sf.lang == Lang::Rust {
            if let Some(caps) = re!(r"^([a-z_]\w*)\.push(?:_str)?\s*\(").captures(text) {
                let (args, _) = self.args(start + caps[0].len());
                let sum = format!("{} + ({})", &caps[1], args.join(","));
                let value = self.value_of("", &sum);
                self.vars.assign(&caps[1], value);
                return true;
            }
        }
        // `if (x) url = "/b";`, `if x: url = "/b"`: either value may hold afterwards
        let conditional = re!(r"^(?:\}\s*)?(?:if|elif|else|for|while|try|with|case)\b");
        if conditional.is_match(text) {
            let assigned = re!(r"(?:[{;):]|\belse)\s*([A-Za-z_$][\w$]*)\s*\+?=[^=>]");
            for caps in assigned.captures_iter(&self.lx.mask[start..start + text.len()]) {
                self.vars.assign(&caps[1], LocalVar::Opaque);
            }
        }
        false
    }

    /// `.get(list).post(auth, add)` from `at` on; empty when another verb may be answered too.
    fn chained_verbs(&self, mut at: usize) -> Vec<String> {
        let mask = self.lx.mask.as_str();
        let mut verbs = Vec::new();
        while let Some(c) = re!(r"^\s*(\.?)\s*(?:\w+::)*(\w+)\s*(?:::<[^()]*>\s*)?\(").captures(mask.get(at..).unwrap_or("")) {
            if c[1].is_empty() && mask[..at].ends_with(')') {
                break; // the next statement
            }
            let found = verbs_of(c[2].trim_end_matches("_service"));
            if found.is_empty() && !matches!(&c[2], "to" | "to_async" | "layer" | "route_layer" | "with_state" | "wrap") {
                return found;
            }
            verbs.extend(found);
            at = self.arg_spans(at + c[0].len()).1 + 1;
        }
        verbs
    }

    /// Hides outer names behind the parameters of `x => f(x)` and `(x) -> f(x)` on this line: they have no block.
    /// `true` when a scope was opened; the caller closes it after the line.
    fn open_lambdas(&mut self, start: usize, end: usize) -> bool {
        if !matches!(
            self.sf.lang,
            Lang::TypeScript | Lang::JavaScript | Lang::Java
        ) || end - start > 5000
        {
            return false;
        }
        let mask = self.lx.mask.as_str();
        // `xs.map((x) =>` with its body on this line
        let before = mask[..start].trim_end();
        let from = if before.ends_with("=>") || before.ends_with("->") {
            before.rfind('\n').map_or(0, |p| p + 1)
        } else {
            start
        };
        if !has(&mask[from..end], &["->", "=>"]) {
            return false;
        }
        let mut names = Vec::new();
        for caps in re!(r"(?:\(([^()]*)\)|([A-Za-z_$][\w$]*))\s*[=-]>\s*([^\s{]|$)")
            .captures_iter(&mask[from..end])
        {
            let params = caps.get(1).or(caps.get(2)).map_or("", |m| m.as_str());
            names.extend(param_names(params, self.sf.lang));
        }
        let opened = !names.is_empty();
        if opened {
            self.vars.push(0, names);
        }
        opened
    }

    fn value_of(&self, name: &str, rhs: &str) -> LocalVar {
        let rhs = rhs.trim().trim_end_matches(';').trim_end();
        // `req = Request(url)`: later `urlopen(req)`
        if let Some(ResolvedExpr::Exact { value, via, .. }) = self.resolve_url_wrapper(rhs) {
            return LocalVar::Exact { value, via };
        }
        // A page or a script built up line by line is not a contract name.
        const MAX_VALUE: usize = 2000;
        if rhs.len() > 2 * MAX_VALUE {
            return LocalVar::Opaque;
        }
        let is_partial = || {
            self.reference_text(rhs)
                .is_some_and(|(v, _)| v.contains(HOLE))
        };
        if parse_template(rhs, self.sf.lang)
            .is_some_and(|t| t.pieces.iter().any(|p| matches!(p, Piece::Lit(_))))
            || is_partial()
        {
            match self.resolve(rhs, false) {
                ResolvedExpr::Exact { value, .. } if value.len() > MAX_VALUE => LocalVar::Opaque,
                ResolvedExpr::Exact { value, via, .. } => LocalVar::Exact { value, via },
                ResolvedExpr::Dynamic { partial_route: known, reason: why } => match self.resolve(rhs, true) {
                    ResolvedExpr::Exact { value, via, .. }
                        if value.starts_with('/') || is_absolute_url(&value) =>
                    {
                        LocalVar::Exact { value, via }
                    }
                    ResolvedExpr::Dynamic {
                        partial_route,
                        reason,
                    } => LocalVar::DynamicRoute {
                        partial_route,
                        reason,
                        topic: known.map(|k| (k, why)),
                    },
                    // `"lamps." + env`: known in part, whatever it is used for
                    _ => match parse_template(rhs, self.sf.lang) {
                        Some(t) => {
                            let (value, _, via) = self.template_text(&t.pieces, false);
                            LocalVar::Exact { value, via }
                        }
                        None => LocalVar::Opaque,
                    },
                },
            }
        } else {
            match self.reference(rhs) {
                Some((value, via)) if rhs != name => LocalVar::Exact { value, via },
                _ => self
                    .env_default(rhs)
                    .map_or(LocalVar::Opaque, |(value, via)| LocalVar::Default { value, via }),
            }
        }
    }

    // --- expressions -------------------------------------------------------

    /// Python `os.getenv("QUEUE", "lamps")`, `os.environ.get("QUEUE") or "lamps"`: the literal, unless it is a secret.
    fn env_default(&self, expr: &str) -> Option<(String, String)> {
        if self.sf.lang != Lang::Python || !expr.contains("env") {
            return None;
        }
        let caps = re!(r#"^(?:os\.)?(?:environ\.get|getenv)\(\s*['"]?([\w.]+)['"]?\s*(?:,\s*['"]([^'"]*)['"]\s*)?,?\s*\)(?:\s*or\s+['"]([^'"]*)['"])?$"#).captures(expr)?;
        let value = caps.get(2).or(caps.get(3)).map_or("", |m| m.as_str());
        // several settings that differ: the default is not the likely one either
        let is_set = self.ix.config_by_key.get(&caps[1]).is_some_and(|e| e.iter().any(|e| !e.value.is_empty()));
        let is_secret = is_secret(&caps[1], value) || redact::is_secret_key(&caps[1]);
        let is_name = !value.is_empty() && !is_set && !is_secret;
        is_name.then(|| (value.to_string(), format!("env {} (default)", &caps[1])))
    }

    /// Runs `f` once, or once per value of a loop variable that `expr` mentions.
    fn each_value(&mut self, expr: &str, f: &mut dyn FnMut(&mut Self)) {
        self.each_value_within(expr, 2, f);
    }

    fn each_value_within(&mut self, expr: &str, depth: usize, f: &mut dyn FnMut(&mut Self)) {
        let Some((name, values)) = self.vars.list_in(expr).filter(|_| depth > 0) else {
            return f(self);
        };
        for value in values {
            self.vars.push(usize::MAX, Vec::new());
            self.vars.declare(&name, value);
            self.each_value_within(expr, depth - 1, f);
            self.vars.pop();
        }
    }

    /// Value of a plain reference: local variable, constant, or environment variable with a definition in the repo.
    fn reference(&self, expr: &str) -> Option<(String, Option<String>)> {
        self.reference_text(expr).filter(|(v, _)| !v.contains(HOLE))
    }

    /// Like `reference`, for a constant that is only partly known: `"/api/" + VERSION + "/lamps"`.
    fn reference_text(&self, expr: &str) -> Option<(String, Option<String>)> {
        let clean = strip_reference_noise(expr);
        match self.vars.get(clean) {
            Some(LocalVar::Exact { value, via }) => {
                return Some((
                    value.clone(),
                    via.clone().or_else(|| Some(format!("local {}", clean))),
                ));
            }
            Some(_) => return None,
            None => {}
        }
        // `function f(Topics) { Topics.CREATED }`, `this.topics.CREATED`: not the module's object
        if matches!(self.sf.lang, Lang::TypeScript | Lang::JavaScript) {
            if let Some((owner, _)) = clean.split_once('.') {
                if self.vars.shadows(owner) || expr.trim_start().starts_with("this.") {
                    return None;
                }
            }
        }
        if let Some(c) = self
            .ix
            .lookup_const_scoped(clean, &self.sf.display_path, self.sf.lang)
        {
            let via = format!("const {} ({}:{})", clean, c.file, c.line);
            // `static final String TOPIC = "${app.topic}"`
            if matches!(c.lang, Lang::Java | Lang::Kotlin) && c.value.contains("${") {
                let (value, from) = self
                    .ix
                    .resolve_placeholder(&c.value, &self.sf.display_path)
                    .unwrap_or((c.value.clone(), String::new()));
                let value = re!(r"\$\{(?:[^{}]|\{[^{}]*\})*\}").replace_all(&value, HOLE.to_string());
                let via = join_vias(Some(via), Some(from).filter(|f| !f.is_empty()));
                return Some((value.into_owned(), via));
            }
            return Some((c.value.clone(), Some(via)));
        }
        let is_env_style = clean.contains('_')
            && clean
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        let key = env_name(clean).or(is_env_style.then_some(clean))?;
        let entry = self.ix.lookup_config_exact(key, &self.sf.display_path)?;
        if entry.value.is_empty() || entry.value.contains("${") {
            return None;
        }
        Some((
            entry.value.clone(),
            Some(format!("config {} ({}:{})", key, entry.file, entry.line)),
        ))
    }

    /// Resolve a string literal, template, concatenation, format call, placeholder, or constant reference.
    fn resolve(&self, raw_expr: &str, is_route: bool) -> ResolvedExpr {
        let expr = strip_reference_noise(raw_expr);
        if expr.is_empty() {
            return ResolvedExpr::Dynamic {
                partial_route: None,
                reason: "empty expression".to_string(),
            };
        }
        if is_route {
            if let Some(r) = self.resolve_url_wrapper(expr) {
                return r;
            }
        }
        if let Some(t) = parse_template(expr, self.sf.lang) {
            return self.resolve_template(expr, t.pieces, t.style, t.raw, is_route);
        }
        if let Some(LocalVar::DynamicRoute {
            partial_route,
            reason,
            topic,
        }) = self.vars.get(expr)
        {
            let known = topic.as_ref().map(|(known, why)| (Some(known), why));
            let known = if is_route { Some((partial_route.as_ref(), reason)) } else { known };
            if let Some((partial, reason)) = known {
                return ResolvedExpr::Dynamic {
                    partial_route: partial.cloned(),
                    reason: format!("{} (via `{}`)", reason, expr),
                };
            }
        }
        match self.reference_text(expr) {
            Some((value, via)) if value.contains(HOLE) => self.resolve_text(
                expr,
                value,
                Some(expr.to_string()),
                via,
                Style::Concat,
                expr.to_string(),
                is_route,
            ),
            Some((value, via)) => ResolvedExpr::Exact {
                value,
                raw: expr.to_string(),
                via,
            },
            None => {
                let default = match self.vars.get(expr) {
                    Some(LocalVar::Default { value, via }) => Some((value.clone(), via.clone())),
                    _ => self.env_default(expr),
                };
                match default.filter(|_| !is_route) {
                    Some((value, via)) => ResolvedExpr::Exact {
                        value,
                        raw: expr.to_string(),
                        via: Some(via),
                    },
                    None => ResolvedExpr::Dynamic {
                        partial_route: None,
                        reason: format!("unresolved dynamic expression `{}`", clean_snippet(expr)),
                    },
                }
            }
        }
    }

    /// `new URL(path, base)`, `new Request(url, init)`, `URI.create(url)`: the URL is the first argument.
    fn resolve_url_wrapper(&self, expr: &str) -> Option<ResolvedExpr> {
        if let Some(sum) = uri_builder_sum(expr) {
            return Some(self.resolve(&sum, true));
        }
        let m = re!(r"^(?:new\s+)?(?:(?:java\.net\.)?URI\.create|(?:Uri|HttpUrl)\.(?:parse|get)|URL|URI|Url|Request|(?:urllib\.request\.)?Request)\s*\(").find(expr)?;
        let args = split_commas(strip_outer_call_args(&expr[m.end()..]));
        let depth = self.depth.get();
        if depth > 8 {
            return None;
        }
        self.depth.set(depth + 1);
        let first = self.resolve(args.first()?, true);
        self.depth.set(depth);
        if let (ResolvedExpr::Exact { value, raw, via }, Some(base)) = (&first, args.get(1)) {
            if m.as_str().contains("URL") && value.starts_with('/') {
                if let ResolvedExpr::Exact { value: b, .. } = self.resolve(base, true) {
                    if let Some(host) = url_host(&b) {
                        let value = format!("http://{}{}", host, value);
                        return Some(ResolvedExpr::Exact {
                            value,
                            raw: raw.clone(),
                            via: via.clone(),
                        });
                    }
                }
            }
        }
        Some(first)
    }

    fn resolve_template(
        &self,
        expr: &str,
        pieces: Vec<Piece>,
        style: Style,
        raw: String,
        is_route: bool,
    ) -> ResolvedExpr {
        let (text, leading, via) = self.template_text(&pieces, is_route);
        self.resolve_text(expr, text, leading, via, style, raw, is_route)
    }

    /// Text with a `HOLE` for each unknown part, the expression behind a hole at its start, and what the values came from.
    fn template_text(
        &self,
        pieces: &[Piece],
        is_route: bool,
    ) -> (String, Option<String>, Option<String>) {
        let mut text = String::new();
        let mut vias: Vec<String> = Vec::new();
        let mut leading: Option<String> = None;
        let mut after_value = false; // previous piece was resolved from a reference
        for (i, piece) in pieces.iter().enumerate() {
            let resolved = match piece {
                Piece::Lit(l) => {
                    // `BASE + "lamps"`: a base URL without its trailing slash
                    let glued = after_value
                        && is_route
                        && l.starts_with(|c: char| c.is_ascii_alphanumeric());
                    if glued
                        && (text.starts_with('/') || is_absolute_url(&text))
                        && !text.ends_with(['/', '=', '?', '&'])
                    {
                        text.push('/');
                    }
                    text.push_str(l);
                    after_value = false;
                    continue;
                }
                Piece::Expr(e) => self.reference_text(e).or_else(|| match self.vars.get(strip_reference_noise(e)) {
                    // `const api = `${BASE}/v1`; fetch(`${api}/lamps`)`
                    Some(LocalVar::DynamicRoute { partial_route: Some(p), reason, .. })
                        if is_route && i == 0 && has_whole_base(reason) =>
                    {
                        Some((format!("{}{}", HOLE, p), None))
                    }
                    _ => None,
                }),
                Piece::Placeholder(p) => self
                    .ix
                    .resolve_placeholder(&format!("${{{}}}", p), &self.sf.display_path)
                    .filter(|(v, _)| !v.contains("${"))
                    .map(|(v, via)| (v, Some(via))),
            };
            match resolved {
                Some((value, via)) => {
                    if let (0, true, Piece::Expr(e)) = (i, value.starts_with(HOLE), piece) {
                        leading = Some(e.clone());
                    }
                    text.push_str(&value);
                    vias.extend(via);
                    after_value = true;
                }
                None => {
                    if i == 0 {
                        leading = Some(match piece {
                            Piece::Expr(e) | Piece::Placeholder(e) => e.clone(),
                            Piece::Lit(_) => String::new(),
                        });
                    }
                    text.push(HOLE);
                    after_value = false;
                }
            }
        }
        (text, leading, (!vias.is_empty()).then(|| vias.join(", ")))
    }

    /// The value of `text`, whose `HOLE`s are unknown. `leading` names the hole it starts with.
    #[allow(clippy::too_many_arguments)]
    fn resolve_text(
        &self,
        expr: &str,
        text: String,
        leading: Option<String>,
        via: Option<String>,
        style: Style,
        raw: String,
        is_route: bool,
    ) -> ResolvedExpr {
        if !is_route {
            if !text.contains(HOLE) {
                return ResolvedExpr::Exact {
                    value: text,
                    raw,
                    via,
                };
            }
            let reason = match style {
                Style::Literal => format!("unresolved placeholder `{}`", raw),
                Style::Concat => format!("dynamic topic concatenation `{}`", clean_snippet(expr)),
                Style::Format => format!("dynamic format topic `{}`", raw),
            };
            return ResolvedExpr::Dynamic {
                partial_route: extract_partial_topic_pattern(&text.replace(HOLE, "*")),
                reason,
            };
        }

        let Some(lead) = leading.filter(|_| text.starts_with(HOLE)) else {
            return ResolvedExpr::Exact {
                value: fill_route_holes(&text, style),
                raw,
                via,
            };
        };
        let rest = &text[HOLE.len_utf8()..];
        // `${scheme}://${host}/lamps`, `location.protocol + "//" + location.host + "/lamps"`: the path comes after the host
        let has_host = |r: &&str| r.split('/').next().is_some_and(|host| host.contains([HOLE, '@']));
        let authority = rest.strip_prefix("://").or(rest.strip_prefix("//").filter(has_host));
        let path = authority.map_or(rest, |a| a.find('/').map_or("", |p| &a[p..]));
        let suffix = path
            .find('/')
            .map(|p| normalize_route(&fill_route_holes(&path[p..], style)))
            .filter(|s| route_has_literal_segment(s));
        // `${base}/lamps`, but not `${x}lamps/new` or `${base}${path}/new`: the path has to start after the base
        let base_is_whole = path.starts_with('/');
        let named = if lead.is_empty() {
            String::new()
        } else {
            format!(" (`{}`)", clean_snippet(&lead))
        };
        let reason = match style {
            _ if !base_is_whole => format!("dynamic URL interpolation `{}`", raw),
            Style::Concat => format!("dynamic URL concatenation{}", named),
            Style::Format => {
                if let Some(s) = suffix
                    .as_deref()
                    .filter(|s| is_qualified_api_route(s))
                {
                    let via = (!lead.is_empty()).then(|| format!("format base `{}`", lead));
                    return ResolvedExpr::Exact {
                        value: s.to_string(),
                        raw,
                        via,
                    };
                }
                format!("dynamic format URL{}", named)
            }
            Style::Literal => format!("dynamic base URL interpolation{}", named),
        };
        ResolvedExpr::Dynamic {
            partial_route: suffix,
            reason,
        }
    }

    // --- output ------------------------------------------------------------

    fn hit(
        &mut self,
        role: Role,
        kind: ContractKind,
        anchor: &str,
        line: usize,
        snippet: &str,
    ) -> &mut Hit {
        let mut hit = new_hit(self.sf, role, kind, anchor, line, snippet);
        if kind == ContractKind::Route {
            hit.verbs = self.verbs.clone();
        }
        self.out.hits.push(hit);
        self.out.hits.last_mut().unwrap()
    }

    fn unresolved(
        &mut self,
        role: Role,
        kind: ContractKind,
        partial: Option<String>,
        line: usize,
        reason: String,
        snippet: &str,
    ) {
        self.out.unresolved.push(UnresolvedHit {
            role_hint: role,
            kind,
            partial_anchor: partial,
            lang: self.sf.lang,
            file: self.sf.display_path.clone(),
            line,
            reason,
            snippet: clean_snippet(snippet),
            verbs: match kind {
                ContractKind::Route => self.verbs.clone(),
                _ => Vec::new(),
            },
        });
    }

    fn env_read(&mut self, key: &str, line: usize) {
        let snippet = self.line_text(line);
        self.hit(Role::ConfigRead, ContractKind::Env, key, line, snippet);
    }

    /// The variable just read is set by the build tool, not by anybody's configuration.
    fn is_built_in(&mut self) {
        if let Some(h) = self.out.hits.last_mut() {
            h.raw_anchor = format!("{}{}", BUILT_IN_ENV, h.anchor);
        }
    }

    /// `getEnv("LAMP_URL", "x")`, `must_env("LAMP_URL")`: the project's own reader names the variable.
    fn env_helpers(&mut self, text: &str, line: usize) {
        if !re!(r"(?i)env").is_match(text) {
            return;
        }
        for caps in re!(r#"\b((?i:get|must|require|read|lookup|load|parse)\w*(?i:env)\w*|(?i:env)_?(?i:or|str|int|bool)\w*)\(\s*["']([A-Z][A-Z0-9_]+)["']"#).captures_iter(text) {
            // the language's own functions are read elsewhere
            if !matches!(&caps[1], "getenv" | "Getenv") {
                self.env_read(&caps[2], line);
            }
        }
    }

    fn table_def(&mut self, name: &str, line: usize) {
        let snippet = self.line_text(line);
        self.hit(
            Role::TableDef,
            ContractKind::Table,
            &normalize_table(name),
            line,
            snippet,
        )
        .raw_anchor = name.to_string();
    }

    fn di_impl(&mut self, iface: &str, class: &str, line: usize) {
        if STD_SKIP_INTERFACES.contains(&iface) {
            return;
        }
        let snippet = self.line_text(line);
        self.hit(Role::DiImpl, ContractKind::Di, iface, line, snippet)
            .symbol = Some(class.to_string());
    }

    /// Server route: one hit per prefix the router is mounted under.
    fn serve(
        &mut self,
        expr: &str,
        prefixes: &[Prefix],
        line: usize,
        snippet: &str,
        symbol: Option<String>,
    ) {
        match self.resolve(expr, true) {
            ResolvedExpr::Exact { value, raw, via } => {
                // Go 1.22: `mux.HandleFunc("GET /lamps", h)`
                let in_path = split_http_verb(&value).0.filter(|_| self.verbs.is_empty());
                self.verbs.extend(in_path.map(str::to_ascii_uppercase));
                for prefix in prefixes {
                    if !is_valid_server_route_arg(&value, !prefix.path.is_empty()) {
                        continue;
                    }
                    let mut full = join_route_paths(&prefix.path, &value);
                    if self.unknown_prefix(Role::Serve, &full, line, snippet) {
                        continue;
                    }
                    // A trailing `/*` in a route pattern matches the whole subtree.
                    if raw.ends_with("/*") && full.ends_with("/*") {
                        full.push('*');
                    }
                    let h = self.hit(
                        Role::Serve,
                        ContractKind::Route,
                        &normalize_route(&full),
                        line,
                        snippet,
                    );
                    h.raw_anchor = join_route_paths(&prefix.path, &raw);
                    h.symbol = symbol.clone();
                    h.via = join_vias(via.clone(), prefix.via());
                }
                if in_path.is_some() {
                    self.verbs.clear();
                }
            }
            ResolvedExpr::Dynamic {
                partial_route,
                reason,
            } => {
                self.unresolved(
                    Role::Serve,
                    ContractKind::Route,
                    partial_route,
                    line,
                    reason,
                    snippet,
                );
            }
        }
    }

    fn http_call(&mut self, url_arg: &str, line: usize, snippet: &str, base: Option<&str>) {
        self.http_call_impl(url_arg, line, snippet, base, true, false);
    }

    /// For call shapes that are only sometimes HTTP: report nothing unless the URL is known.
    fn http_call_if_url(&mut self, url_arg: &str, line: usize, snippet: &str) {
        self.http_call_impl(url_arg, line, snippet, None, false, true);
    }

    fn http_call_impl(
        &mut self,
        url_arg: &str,
        line: usize,
        snippet: &str,
        base: Option<&str>,
        promote_dynamic_base: bool,
        only_known: bool,
    ) {
        self.each_value(url_arg, &mut |ex| {
            ex.http_call_one(url_arg, line, snippet, base, promote_dynamic_base, only_known);
        });
    }

    fn http_call_one(
        &mut self,
        url_arg: &str,
        line: usize,
        snippet: &str,
        base: Option<&str>,
        promote_dynamic_base: bool,
        only_known: bool,
    ) {
        const ROUTE: ContractKind = ContractKind::Route;
        match self.resolve(url_arg, true) {
            ResolvedExpr::Exact { value, raw, via } => {
                let full = match base {
                    Some(b) if !is_absolute_url(&value) => join_route_paths(b, &value),
                    // `fetch("api/lamps")`: relative to the page or to a base that is set elsewhere
                    _ if !only_known
                        && matches!(self.sf.lang, Lang::JavaScript | Lang::TypeScript)
                        && re!(r"^[\w-]+(?:/[\w*.:-]*)+(?:\?.*)?$").is_match(&value) =>
                    {
                        format!("/{}", value)
                    }
                    _ => value,
                };
                // `axios.create({ baseURL: import.meta.env.VITE_KITES })`: an unknown base, then a path
                let below = full.trim_start_matches('/').strip_prefix(HOLE).filter(|p| p.starts_with('/') && !p.contains(HOLE));
                if let Some(path) = below.map(normalize_route).filter(|p| route_has_literal_segment(p)) {
                    let h = self.hit(Role::Call, ROUTE, &path, line, snippet);
                    h.raw_anchor = raw;
                    h.via = Some("base URL of the client, not a known string".to_string());
                    return;
                }
                if self.unknown_prefix(Role::Call, &full, line, snippet) {
                    return;
                }
                let (_, target) = split_http_verb(full.trim());
                if !target.starts_with('/') && !is_absolute_url(target) {
                    return;
                }
                let norm = normalize_route(&full);
                // `/*`, `/*/*`: no literal segment, so nothing was verified.
                if norm.contains('*') && !route_has_literal_segment(&norm) {
                    if !only_known {
                        let reason = format!(
                            "all-wildcard dynamic URL `{}` (no literal route segments)",
                            raw
                        );
                        self.unresolved(Role::Call, ROUTE, Some(norm), line, reason, snippet);
                    }
                    return;
                }
                let host = url_host(target);
                let h = self.hit(Role::Call, ROUTE, &norm, line, snippet);
                h.raw_anchor = raw;
                h.via = via;
                h.host = host;
            }
            ResolvedExpr::Dynamic {
                partial_route,
                reason,
            } => {
                if only_known {
                    return;
                }
                if let (true, Some(suffix)) = (
                    promote_dynamic_base && has_whole_base(&reason),
                    &partial_route,
                ) {
                    let h = self.hit(Role::Call, ROUTE, suffix, line, snippet);
                    h.raw_anchor = url_arg.to_string();
                    h.via = Some(format!("base `{}`", reason.split('`').nth(1).unwrap_or("?")));
                    return;
                }
                self.unresolved(Role::Call, ROUTE, partial_route, line, reason, snippet);
            }
        }
    }

    fn topic(&mut self, arg: &str, role: Role, line: usize, snippet: &str) {
        self.each_value(arg, &mut |ex| ex.topic_one(arg, role, line, snippet));
    }

    fn topic_one(&mut self, arg: &str, role: Role, line: usize, snippet: &str) {
        match self.resolve(arg, false) {
            ResolvedExpr::Exact { value, raw, via } => {
                let h = self.hit(role, ContractKind::Topic, &value, line, snippet);
                h.raw_anchor = raw;
                h.via = via;
            }
            ResolvedExpr::Dynamic {
                partial_route,
                reason,
            } => {
                self.unresolved(
                    role,
                    ContractKind::Topic,
                    partial_route,
                    line,
                    reason,
                    snippet,
                );
            }
        }
    }

    /// `topics = [variable]`: the literals are plain config, but an unknown name must not vanish.
    fn dynamic_topic_list(&mut self, items: &str, line: usize, snippet: &str) {
        for item in split_commas(items) {
            if let ResolvedExpr::Dynamic { reason, .. } = self.resolve(&item, false) {
                self.unresolved(
                    Role::Consume,
                    ContractKind::Topic,
                    None,
                    line,
                    format!("dynamic topic list: {}", reason),
                    snippet,
                );
            }
        }
    }

    // --- SQL inside string literals ----------------------------------------

    /// One pass over every string literal, shared by all languages: adjacent and `+`-joined
    /// literals become one text, and each table keeps the line it is written on.
    fn inline_sql(&mut self) {
        let mut i = 0;
        while i < self.lx.lits.len() {
            let first = i;
            i += 1;
            while i < self.lx.lits.len() && self.joins(self.lx.lits[i - 1], self.lx.lits[i]) {
                i += 1;
            }
            let group = &self.lx.lits[first..i];
            let skipped = self
                .not_sql
                .iter()
                .any(|&(s, e)| s <= group[0].start && group[0].start < e);
            if skipped
                || group
                    .iter()
                    .map(|l| l.body_end - l.body_start)
                    .sum::<usize>()
                    < 10
            {
                continue;
            }
            let text = SqlText::build(self, group);
            for r in sql::table_refs_if_sql(&text.text) {
                self.table_ref(&text, r);
            }
        }
    }

    fn joins(&self, a: Lit, b: Lit) -> bool {
        // A Python line ends with `\` inside an expression.
        let between = self.lx.mask[a.end..b.start].trim().trim_end_matches('\\');
        let between = between.trim_end();
        if between.is_empty() {
            return self.sf.lang == Lang::Python;
        }
        // `sb.append("...").append("...")`, `sql += "..."`
        if let Some(variable) = continues_text(between) {
            let mut from = a.start.saturating_sub(300);
            while !self.lx.mask.is_char_boundary(from) {
                from += 1;
            }
            return variable.is_empty()
                || self.lx.mask[from..a.start]
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|w| w == variable);
        }
        // `"..." + expr + "..."`
        between == "+"
            || between.len() < 200
                && between.starts_with('+')
                && between.ends_with('+')
                && !between.contains([';', ',', '='])
                && between.matches('(').count() == between.matches(')').count()
    }

    fn table_ref(&mut self, text: &SqlText, r: sql::TableRef) {
        let line = self.lx.line_of(text.source_offset(r.start));
        let snippet = self.line_text(line);
        // Interpolated parts: `{TABLE}` may be a constant, `{schema}.lamps` still names the table.
        let name = self.fill_holes(text, r.start, &r.name);
        let name = known_table_parts(&name);
        if name.is_empty() || name.contains('*') {
            let partial = (!name.is_empty()).then(|| normalize_table(&name));
            self.unresolved(
                r.role,
                ContractKind::Table,
                partial,
                line,
                "interpolated table name".to_string(),
                snippet,
            );
        } else {
            let anchor = normalize_table(&name);
            self.hit(r.role, ContractKind::Table, &anchor, line, snippet)
                .raw_anchor = name;
        }
    }

    /// Replace each hole run in `name` with the constant it stands for, or `*`.
    fn fill_holes(&self, text: &SqlText, start: usize, name: &str) -> String {
        if !name.contains(HOLE) {
            return name.to_string();
        }
        let mut exprs = text.holes.iter().skip_while(|(at, _)| *at < start);
        let mut out = String::new();
        let mut in_hole = false;
        for c in name.chars() {
            if c != HOLE {
                out.push(c);
            } else if !in_hole {
                match exprs.next().and_then(|(_, e)| self.reference(e)) {
                    Some((v, _)) => out.push_str(&v),
                    None => out.push('*'),
                }
            }
            in_hole = c == HOLE;
        }
        out
    }
}

/// One value as it is, several as a [`LocalVar::OneOf`] when something is known of them.
fn one_of(mut values: Vec<LocalVar>) -> LocalVar {
    match values.len() {
        1 => values.remove(0),
        2..=64 if values.iter().any(|v| !matches!(v, LocalVar::Opaque)) => LocalVar::OneOf(values),
        _ => LocalVar::Opaque,
    }
}

/// `(offset, name)` of each `name = value` that is a statement: not a declaration, a default value or a named argument.
fn assignments<'a>(mask: &'a str, lang: Lang) -> impl Iterator<Item = (usize, &'a str)> {
    let found = re!(r"(?:\b(?:this|self)\.)?[A-Za-z_$][\w$]*[ \t]*(?:\+|\|\||\?\?)?=(?:[^=>]|$)")
        .find_iter(mask);
    let is_js = matches!(lang, Lang::TypeScript | Lang::JavaScript);
    let is_statement = move |m: &regex::Match| {
        let before = mask[..m.start()].trim_end();
        let starts_line = before.is_empty() || mask[before.len()..m.start()].contains('\n');
        // Only what is near: a bundle is one long line.
        let near = before.char_indices().rev().take(200).last().map_or(0, |(i, _)| i);
        let before = &before[near..];
        let line = &before[before.rfind('\n').map_or(0, |p| p + 1)..];
        match before.bytes().last() {
            None | Some(b';' | b')') => true,
            // JSX: `<A key={x} url="..">`
            Some(b'}') => starts_line || !is_js,
            // `({ url = "/a" }) =>`, `const { url = "/a" } = props`
            Some(b'{') if is_js => {
                let owner = before[..before.len() - 1].trim_end();
                !owner.ends_with(['(', ',', '[', '=', ':'])
                    && !re!(r"\b(?:const|let|var)$").is_match(owner)
            }
            Some(b'{') => true,
            Some(b'>') => before.ends_with("=>") || before.ends_with("->"),
            Some(b':') => re!(r"\b(?:case\b[^;{}]*|default\s*):$").is_match(line),
            // `b && (url = "/a")`
            Some(b'(') => before[..before.len() - 1].trim_end().ends_with(['&', '|', '?', '(']),
            Some(b',' | b'[' | b'=' | b'<' | b'.' | b'+' | b'&' | b'|' | b'?') => false,
            _ => starts_line || re!(r"\belse$").is_match(line),
        }
    };
    let name = |m: regex::Match<'a>| m.as_str().split([' ', '\t', '+', '|', '?', '=']).next().unwrap_or("");
    found.filter(is_statement).map(move |m| (m.start(), name(m)))
}

/// Source between two literals that one variable collects: `).append(`, `); sb.append(`, `; sql +=`.
/// Returns that variable, empty in a chain.
fn continues_text(between: &str) -> Option<&str> {
    if between.len() > 200 {
        return None;
    }
    re!(r"^(?:\)\s*(?:;\s*(?P<a>\w+)\s*)?\.append\(|;?\s*(?P<b>[A-Za-z_]\w*)\s*\+=)$")
        .captures(between)
        .map(|c| c.name("a").or(c.name("b")).map_or("", |m| m.as_str()))
}

/// SQL assembled from source literals, with a map back to source offsets.
struct SqlText {
    text: String,
    /// `(offset in text, offset in source)`, ascending.
    map: Vec<(usize, usize)>,
    /// `(offset in text, source expression)` for each interpolation.
    holes: Vec<(usize, String)>,
}

impl SqlText {
    fn build(ex: &Extractor, group: &[Lit]) -> Self {
        let mut t = SqlText {
            text: String::new(),
            map: Vec::new(),
            holes: Vec::new(),
        };
        for (i, lit) in group.iter().enumerate() {
            if i > 0 {
                let between = ex.lx.code[group[i - 1].end..lit.start]
                    .trim()
                    .trim_matches('+')
                    .trim();
                let between = between.trim_end_matches('\\').trim();
                if !between.is_empty() && continues_text(between).is_none() {
                    t.hole(between, 1);
                }
            }
            t.literal(&ex.lx.code, lit, ex.sf.lang);
        }
        // `"SELECT * FROM " + table`
        let rest = &ex.lx.code[group[group.len() - 1].end..];
        if let Some(c) = re!(r"^\s*\+\s*([A-Za-z_][\w.]*)").captures(rest) {
            t.hole(&c[1], 1);
        }
        t
    }

    fn hole(&mut self, expr: &str, len: usize) {
        self.holes.push((self.text.len(), expr.trim().to_string()));
        self.text.extend(std::iter::repeat_n(HOLE, len));
    }

    /// Append a literal byte for byte, blanking escapes and marking interpolations.
    fn literal(&mut self, code: &str, lit: &Lit, lang: Lang) {
        self.map.push((self.text.len(), lit.body_start));
        let body = &code[lit.body_start..lit.body_end];
        let template = code.as_bytes()[lit.body_start - 1] == b'`'
            && matches!(lang, Lang::TypeScript | Lang::JavaScript);
        let mut i = 0;
        while i < body.len() {
            let rest = &body[i..];
            let ch = rest.chars().next().unwrap();
            if ch == '\\' && !lit.raw {
                let n = rest.chars().nth(1).map_or(0, char::len_utf8);
                let keep = matches!(rest.as_bytes().get(1), Some(b'"' | b'\'' | b'`'));
                self.text.push_str(if keep { &rest[1..2] } else { " " });
                // An escaped newline or `\n` separates words; keep offsets aligned.
                self.text.extend(std::iter::repeat_n(' ', n));
                i += 1 + n;
                continue;
            }
            let braces = |at: usize| {
                matching_brace(&rest[at..]).map(|e| (rest[at + 1..at + e].to_string(), at + e + 1))
            };
            let hole = match ch {
                '$' if rest.starts_with("${") && (template || lang == Lang::Kotlin) => braces(1),
                '$' if lang == Lang::Kotlin => re!(r"^\$([A-Za-z_]\w*)")
                    .captures(rest)
                    .map(|c| (c[1].to_string(), c[0].len())),
                '{' if !template && !rest.starts_with("{{") => {
                    re!(r"^\{([^{}\n'\x22:]*)[^{}\n]*\}")
                        .captures(rest)
                        .map(|c| (c[1].to_string(), c[0].len()))
                }
                '%' => re!(r"^%(?:\((\w+)\))?[svdq]\b")
                    .captures(rest)
                    .map(|c| (c.get(1).map_or("", |m| m.as_str()).to_string(), c[0].len())),
                _ => None,
            };
            if let Some((expr, len)) = hole {
                self.hole(&expr, len);
                i += len;
                continue;
            }
            self.text.push(ch);
            i += ch.len_utf8();
        }
    }

    fn source_offset(&self, at: usize) -> usize {
        let i = self.map.partition_point(|(t, _)| *t <= at).max(1) - 1;
        let (t, s) = self.map[i];
        s + (at - t)
    }
}

/// `&url`, `await x`, `this.x`, `self.x`, `x as string` -> the bare reference.
fn strip_reference_noise(expr: &str) -> &str {
    let mut e = expr.trim();
    for p in ["await ", "&mut ", "&", "this.", "self."] {
        e = e.strip_prefix(p).unwrap_or(e).trim_start();
    }
    if !e.ends_with(['!', ')']) && !e.contains("as") {
        return e;
    }
    match re!(r"^([\w$.]+)(?:!|\s+as\s+\w+|\.toString\(\)|\.as_str\(\)|\.clone\(\))$").captures(e) {
        Some(c) => &e[..c.get(1).unwrap().end()],
        None => e,
    }
}

/// Spring: `UriComponentsBuilder.fromHttpUrl(base).path("/a").pathSegment(id)` -> `base + "/a" + "/" + id`
fn uri_builder_sum(expr: &str) -> Option<String> {
    let m = re!(r"^UriComponentsBuilder\s*\.\s*from(?:HttpUrl|UriString)\s*\(").find(expr)?;
    let base = strip_outer_call_args(&expr[m.end()..]);
    let mut sum = base.to_string();
    let mut rest = &expr[m.end() + base.len()..];
    while let Some(c) = re!(r"^\)\s*\.\s*(\w+)\s*\(").captures(rest) {
        let args = strip_outer_call_args(&rest[c[0].len()..]);
        match &c[1] {
            "path" => sum = format!("{} + {}", sum, args),
            "pathSegment" => {
                for segment in split_commas(args) {
                    sum = format!("{} + \"/\" + {}", sum, segment);
                }
            }
            _ => {}
        }
        rest = &rest[c[0].len() + args.len()..];
    }
    Some(sum)
}

/// Turn unknown parts of a URL into `*` wildcards.
pub(crate) fn fill_route_holes(text: &str, style: Style) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != HOLE {
            out.push(c);
            continue;
        }
        if out.contains('?') || out.ends_with('*') {
            continue;
        }
        // `"http://localhost:" + port`: still inside the host
        let host_only = re!(r"^(?i)\w+://[^/]*[^/]$").is_match(&out);
        let glued = out.ends_with(|c: char| c.is_ascii_alphanumeric());
        let is_last = chars.peek().is_none();
        if is_last && (host_only && !out.ends_with(':') || style == Style::Concat && glued) {
            out.push('/');
        } else if glued && is_last && out.contains('/') {
            continue; // `/lamps${query}`: a query string, not a path segment
        }
        out.push('*');
    }
    out
}

/// `[via a, b]`
fn join_vias(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{}, {}", a, b)),
        (a, b) => a.or(b),
    }
}

/// Does this reason of [`Extractor::resolve_text`] stand for `unknown base + "/a/path"`?
fn has_whole_base(reason: &str) -> bool {
    ["dynamic URL concatenation", "dynamic base URL", "dynamic format URL"]
        .iter()
        .any(|r| reason.starts_with(r))
}

/// `a.b.c` -> `c`
fn leaf(dotted: &str) -> &str {
    dotted.rsplit(['.', ':']).next().unwrap_or(dotted)
}

fn is_function_literal(arg: &str) -> bool {
    arg.contains("=>") || arg.starts_with("function") || arg.starts_with("async ")
}

fn find_next_method_name(lines: &[&str], start_idx: usize, lang: Lang) -> Option<String> {
    static RE_JAVA_METHOD: OnceLock<Regex> = OnceLock::new();
    static RE_PY_DEF: OnceLock<Regex> = OnceLock::new();
    static RE_RS_FN: OnceLock<Regex> = OnceLock::new();
    static RE_TS_METHOD: OnceLock<Regex> = OnceLock::new();

    let re = match lang {
        Lang::Java | Lang::Kotlin => RE_JAVA_METHOD.get_or_init(|| {
            Regex::new(r"\b(?:fun\s+|(?:public|private|protected|suspend|override|static|final)\s+[\w<>\[\], ?]+\s+)([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap()
        }),
        Lang::Python => RE_PY_DEF.get_or_init(|| {
            Regex::new(r"\b(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap()
        }),
        Lang::Rust => RE_RS_FN.get_or_init(|| {
            Regex::new(r"\b(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
        }),
        Lang::TypeScript | Lang::JavaScript => RE_TS_METHOD.get_or_init(|| {
            Regex::new(r"(?:async\s+)?(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap()
        }),
        _ => return None,
    };

    let end = (start_idx + 5).min(lines.len());
    for line in &lines[start_idx..end] {
        let t = line.trim();
        if t.is_empty() || t.starts_with('@') || t.starts_with('#') || t.starts_with("//") {
            continue;
        }
        if let Some(c) = re.captures(t) {
            let name = c.get(1).unwrap().as_str();
            if matches!(lang, Lang::TypeScript | Lang::JavaScript)
                && matches!(name, "if" | "for" | "while" | "switch" | "catch" | "return")
            {
                continue;
            }
            return Some(name.to_string());
        }
    }
    None
}

fn extract_partial_topic_pattern(raw: &str) -> Option<String> {
    static RE_PH: OnceLock<Regex> = OnceLock::new();
    static RE_BRACE: OnceLock<Regex> = OnceLock::new();
    static RE_PCT: OnceLock<Regex> = OnceLock::new();
    let re_ph = RE_PH.get_or_init(|| Regex::new(r"\$\{[^}]+\}").unwrap());
    let re_brace = RE_BRACE.get_or_init(|| Regex::new(r"\{[^}]*\}").unwrap());
    let re_pct = RE_PCT.get_or_init(|| Regex::new(r"%[sdvfuxXo]").unwrap());

    let s = re_ph.replace_all(raw, "*");
    let s = re_brace.replace_all(&s, "*");
    let s = re_pct.replace_all(&s, "*");
    let has_literal = s
        .split(['.', '-', '_', '*', '/'])
        .any(|p| p.trim().len() >= 2 && p.chars().all(|c| c.is_ascii_alphanumeric()));
    if has_literal {
        Some(s.to_string())
    } else {
        None
    }
}

fn is_qualified_api_route(normalized_route: &str) -> bool {
    let segs: Vec<&str> = normalized_route
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 2 {
        return false;
    }
    let first = segs[0].to_ascii_lowercase();
    let has_api_prefix = matches!(first.as_str(), "api" | "v1" | "v2" | "v3" | "v4");
    let has_domain = segs
        .iter()
        .any(|s| !crate::normalize::is_generic_route_segment(s));
    has_api_prefix && has_domain
}

fn looks_like_contract_const_value(val: &str) -> bool {
    if val.is_empty() || val.len() > 200 || val.chars().any(|c| c.is_whitespace()) {
        return false;
    }
    if val.starts_with('/') || val.starts_with("http://") || val.starts_with("https://") {
        return val.len() >= 2;
    }
    // Topic-like or env-like identifier with separator (`.`, `-`, `_`)
    (val.contains('.') || val.contains('-') || val.contains('_'))
        && val.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '/' | '{' | '}')
        })
}

fn is_non_route_receiver(obj: &str) -> bool {
    let lower = obj.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "header"
            | "headers"
            | "hdr"
            | "query"
            | "q"
            | "values"
            | "form"
            | "postform"
            | "env"
            | "os"
            | "viper"
            | "map"
            | "dict"
            | "params"
            | "searchparams"
            | "pathparams"
            | "queryparams"
            | "cookies"
            | "cookie"
            | "store"
            | "cache"
            | "config"
            | "cfg"
            | "settings"
            | "options"
            | "opts"
            | "ctx"
            | "context"
            | "meta"
            | "metadata"
            | "attr"
            | "attrs"
            | "props"
            | "properties"
            | "state"
            | "storage"
            | "localstorage"
            | "sessionstorage"
            | "formdata"
            | "flags"
            | "redis"
            | "rdb"
            | "db"
            | "kv"
            | "bucket"
            | "axios"
            | "api"
            | "client"
            | "httpclient"
            | "ky"
            | "got"
    )
}

/// Returns true if `path` looks like an HTTP server route registration pattern:
/// starts with `/`, or is a Go 1.22+ ServeMux `METHOD /...` / `METHOD host/...` pattern,
/// or is empty when combined with a non-empty router prefix. Rejects bare header/dict keys
/// like `"Authorization"`, `"X-Hub-Key"`, `"Content-Type"`, `"after"` as well as full URLs.
fn is_valid_server_route_arg(path: &str, has_prefix: bool) -> bool {
    let p = path.trim();
    if p.is_empty() {
        return has_prefix;
    }
    if p.starts_with("http://") || p.starts_with("https://") {
        return false;
    }
    if p.starts_with('/') {
        return true;
    }
    let (verb, rest) = split_http_verb(p);
    verb.is_some() && !rest.starts_with("http://") && !rest.starts_with("https://")
}

fn is_go_sprintf_file_path(fmt_str: &str) -> bool {
    let lower = fmt_str.to_ascii_lowercase();
    [
        ".txt", ".json", ".yaml", ".yml", ".log", ".csv", ".pem", ".crt", ".key", ".sql", ".html",
        ".xml", ".go", ".md", ".toml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

// ============================================================================
// JSON Extractor (Debezium & Kafka Connect)
// ============================================================================

fn extract_json(sf: &SourceFile, content: &str, out: &mut FileExtractions) {
    static AC_JSON_KEYS: OnceLock<AhoCorasick> = OnceLock::new();
    let ac = AC_JSON_KEYS.get_or_init(|| {
        AhoCorasick::new([
            "\"connector.class\"",
            "\"table.include.list\"",
            "\"table.whitelist\"",
            "\"topics\"",
            "\"topics.regex\"",
        ])
        .unwrap()
    });
    if !ac.is_match(content) {
        return;
    }

    let Ok(val) = serde_json::from_str::<JsonValue>(content) else {
        return;
    };
    let Some(root_obj) = val.as_object() else {
        return;
    };

    // Debezium / Kafka Connect configs can have properties at root OR nested under `"config": { ... }`
    let cfg_obj = root_obj
        .get("config")
        .and_then(|v| v.as_object())
        .unwrap_or(root_obj);

    let connector_class = cfg_obj
        .get("connector.class")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let connector_name = root_obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let is_debezium = connector_class.to_ascii_lowercase().contains("debezium")
        || cfg_obj.contains_key("table.include.list")
        || cfg_obj.contains_key("table.whitelist");

    let topic_prefix = cfg_obj
        .get("topic.prefix")
        .or_else(|| cfg_obj.get("database.server.name"))
        .and_then(|v| v.as_str());

    if is_debezium {
        if let Some(table_list) = cfg_obj
            .get("table.include.list")
            .or_else(|| cfg_obj.get("table.whitelist"))
            .and_then(|v| v.as_str())
        {
            let line = find_json_key_line(content, "table.include.list")
                .or_else(|| find_json_key_line(content, "table.whitelist"))
                .unwrap_or(1);

            for raw_tbl in table_list
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                let snippet = format!("table.include.list: {}", raw_tbl);
                // Entries are regular expressions: `public\\.orders` is a plain name, `public\\.log_.*` is not.
                let name = raw_tbl.replace("\\.", ".");
                if name.contains(['*', '+', '?', '(', '[', '|', '^', '$', '\\']) {
                    out.unresolved.push(UnresolvedHit {
                        role_hint: Role::Cdc,
                        kind: ContractKind::Table,
                        partial_anchor: Some(normalize_table(
                            &re!(r"\(.*\)|\[[^\]]*\][*+?]?|\\\w[*+?]?|\.?[*+?]")
                                .replace_all(&name, "*"),
                        )),
                        lang: Lang::Json,
                        file: sf.display_path.clone(),
                        line,
                        reason: format!("regex table include `{}`", raw_tbl),
                        snippet,
                        verbs: Vec::new(),
                    });
                    continue;
                }
                let mut h = new_hit(
                    sf,
                    Role::Cdc,
                    ContractKind::Table,
                    &normalize_table(&name),
                    line,
                    &snippet,
                );
                h.raw_anchor = raw_tbl.to_string();
                h.symbol = connector_name.clone();
                out.hits.push(h);

                if let Some(prefix) = topic_prefix {
                    let topic = format!("{}.{}", prefix, name);
                    let snippet = format!("topic.prefix ({}) + table ({})", prefix, name);
                    let mut h = new_hit(sf, Role::Cdc, ContractKind::Topic, &topic, line, &snippet);
                    h.symbol = connector_name.clone();
                    h.via = Some("Debezium CDC topic".to_string());
                    out.hits.push(h);
                }
            }
        }
    }

    // `topics` is an ordinary word; only a connector config makes it a Kafka topic list.
    if connector_class.is_empty() {
        return;
    }
    // Kafka Connect sink/source `topics`
    if let Some(topics_str) = cfg_obj.get("topics").and_then(|v| v.as_str()) {
        let line = find_json_key_line(content, "topics").unwrap_or(1);
        for raw_t in topics_str.split(',') {
            let t = raw_t.trim();
            if t.is_empty() {
                continue;
            }
            out.hits.push(Hit {
                role: Role::Consume,
                kind: ContractKind::Topic,
                anchor: t.to_string(),
                raw_anchor: t.to_string(),
                lang: Lang::Json,
                file: sf.display_path.clone(),
                line,
                symbol: connector_name.clone(),
                snippet: format!("topics: {}", t),
                via: None,
                host: None,
                verbs: Vec::new(),
            });
        }
    }

    if let Some(topics_regex) = cfg_obj.get("topics.regex").and_then(|v| v.as_str()) {
        let line = find_json_key_line(content, "topics.regex").unwrap_or(1);
        out.unresolved.push(UnresolvedHit {
            role_hint: Role::Consume,
            kind: ContractKind::Topic,
            partial_anchor: Some(topics_regex.to_string()),
            lang: Lang::Json,
            file: sf.display_path.clone(),
            line,
            reason: format!("regex topic subscription `{}`", topics_regex),
            snippet: format!("topics.regex: {}", topics_regex),
            verbs: Vec::new(),
        });
    }
}

fn find_json_key_line(content: &str, key: &str) -> Option<usize> {
    let needle = format!("\"{}\"", key);
    content
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains(&needle))
        .map(|(i, _)| i + 1)
}

// ============================================================================
// SQL Extractor
// ============================================================================

fn extract_sql(sf: &SourceFile, content: &str, out: &mut FileExtractions) {
    let lines: Vec<&str> = content.lines().collect();
    let starts: Vec<usize> = std::iter::once(0)
        .chain(
            content
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        )
        .collect();
    for r in sql::table_refs(content) {
        let line = starts.partition_point(|&s| s <= r.start);
        let snippet = lines.get(line - 1).copied().unwrap_or("");
        // Migration placeholders: `${schema}.lamps` still names the table.
        let name = re!(r"\$\{[^}]*\}|\$\([^)]*\)|\{\{.*?\}\}").replace_all(&r.name, "*");
        let name = known_table_parts(&name);
        if name.contains('*') || name.is_empty() {
            out.unresolved.push(UnresolvedHit {
                role_hint: r.role,
                kind: ContractKind::Table,
                partial_anchor: re!(r#"\bref\(\s*['"](\w+)"#)
                    .captures(&r.name)
                    .map(|c| normalize_table(&c[1]))
                    .or_else(|| (!name.is_empty()).then(|| normalize_table(&name))),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line,
                reason: "interpolated table name".to_string(),
                snippet: clean_snippet(snippet),
                verbs: Vec::new(),
            });
            continue;
        }
        let anchor = normalize_table(&name);
        let mut h = new_hit(sf, r.role, ContractKind::Table, &anchor, line, snippet);
        h.raw_anchor = r.name;
        out.hits.push(h);
    }
}

/// `*.lamps` -> `lamps`: an unknown schema does not hide the table.
fn known_table_parts(name: &str) -> String {
    let parts: Vec<&str> = name
        .split('.')
        .skip_while(|p| p.trim_matches('*').is_empty())
        .collect();
    parts.join(".")
}

// ============================================================================
// Config Files Extractor (YAML, Docker Compose, Properties, .env, Dockerfile, TOML)
// ============================================================================

fn extract_config_file(sf: &SourceFile, content: &str, out: &mut FileExtractions) {
    // Build a file-local IndirectionIndex to reuse exact line-numbered config extraction!
    let mut local_idx = IndirectionIndex::default();
    local_idx.index_file(sf, content);
    let mut entries: Vec<_> = local_idx.config_by_key.values().flatten().collect();
    entries.sort_by(|a, b| (a.line, &a.key).cmp(&(b.line, &b.key)));

    // (line, snippet, text that may contain `${VAR}`)
    let mut texts: Vec<(usize, String, String)> = Vec::new();
    for entry in &entries {
        let shown = format!(
            "{} = {}",
            entry.key,
            local_idx.shown_value(entry)
        );
        out.hits.push(new_hit(
            sf,
            Role::ConfigDef,
            ContractKind::Env,
            &entry.key,
            entry.line,
            &shown,
        ));
        texts.push((entry.line, shown, entry.value.clone()));
    }
    let mut by_line: HashMap<usize, Vec<&str>> = HashMap::new();
    for e in &entries {
        by_line.entry(e.line).or_default().push(&e.key);
    }
    let numbered = || {
        content
            .lines()
            .enumerate()
            .map(|(i, l)| (i + 1, l.trim()))
            .filter(|(_, l)| !l.starts_with('#'))
    };
    if is_compose_path(&sf.display_path) {
        for (line, l) in numbered().filter(|(_, l)| l.starts_with('-')) {
            texts.push((line, l.to_string(), l.to_string()));
            // `- LAMP_MODE`: passed through from the host environment
            let item = l.trim_start_matches('-').trim();
            if by_line
                .get(&line)
                .is_some_and(|keys| keys.contains(&item))
            {
                out.hits.push(new_hit(
                    sf,
                    Role::ConfigRead,
                    ContractKind::Env,
                    item,
                    line,
                    l,
                ));
            }
        }
    }
    if sf.lang == Lang::Dockerfile {
        for (line, l) in numbered() {
            for caps in re!(r"\$\{?([A-Za-z_]\w*)").captures_iter(l) {
                if entries.iter().any(|e| e.key == caps[1] && e.line != line) {
                    out.hits.push(new_hit(
                        sf,
                        Role::ConfigRead,
                        ContractKind::Env,
                        &caps[1],
                        line,
                        l,
                    ));
                }
            }
        }
    }

    if sf.lang == Lang::Yaml && content.contains("run:") {
        let defined: HashSet<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        let reads = script_reads(content, &defined);
        // A secret in a script may be named on the line above
        let mask = (!reads.is_empty()).then(|| redact::FileMask::new(&sf.display_path, content));
        let lines: Vec<&str> = content.lines().collect();
        let mut last = (usize::MAX, String::new()); // a line may have many reads
        for (idx, key, raw) in reads {
            if last.0 != idx {
                last = (idx, mask.as_ref().map_or(String::new(), |m| m.line(idx, lines[idx])));
            }
            let mut h = new_hit(sf, Role::ConfigRead, ContractKind::Env, &key, idx + 1, &last.1);
            h.raw_anchor = raw;
            out.hits.push(h);
        }
    }

    for (line, snippet, text) in texts {
        for (key, raw) in placeholder_keys(&text) {
            let mut h = new_hit(
                sf,
                Role::ConfigRead,
                ContractKind::Env,
                &key,
                line,
                &snippet,
            );
            h.raw_anchor = raw;
            out.hits.push(h);
        }
    }
}

/// Variables read by the scripts of workflow steps, `run: |` and `- run: x`: line index, key, raw form.
/// A name that a script sets itself is not read from outside.
fn script_reads(content: &str, defined: &HashSet<&str>) -> Vec<(usize, String, String)> {
    let lines: Vec<&str> = content.lines().collect();
    let mut scripts: Vec<Vec<(usize, &str)>> = Vec::new();
    let mut next = 0;
    while next < lines.len() {
        let at = next;
        next += 1;
        let Some(caps) = re!(r"^( *(?:- +)*)run:\s+(.+)$").captures(lines[at]) else {
            continue;
        };
        let lead = &caps[1];
        let value = strip_yaml_comment(caps.get(2).unwrap().as_str()).trim();
        if is_block_scalar(value) {
            let is_inside = |l: &&&str| l.trim().is_empty() || l.len() - l.trim_start_matches(' ').len() > lead.len();
            next += lines[next..].iter().take_while(is_inside).count();
            scripts.push((at + 1..next).map(|i| (i, lines[i].trim())).collect());
        } else if lead.contains('-') {
            scripts.push(vec![(at, value)]);
        }
    }

    // `echo "LAMP_TAG=1" >> $GITHUB_ENV` sets it for the steps that follow
    let exported: HashSet<&str> = scripts
        .iter()
        .filter(|s| s.iter().any(|(_, l)| l.contains("GITHUB_ENV")))
        .flatten()
        .flat_map(|(_, l)| re!(r"\b([A-Za-z_]\w*)(?:=|<<)").captures_iter(l))
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    let mut out = Vec::new();
    for script in &scripts {
        let mut own: HashSet<&str> = HashSet::new();
        for (idx, l) in script.iter().filter(|(_, l)| !l.starts_with('#')) {
            let expressions = placeholder_keys(l).into_iter().filter(|(_, raw)| raw.starts_with("${{"));
            out.extend(expressions.map(|(key, raw)| (*idx, key, raw)));
            for part in l.split([';', '&', '|']) {
                // not `${env:X}` of PowerShell, not `${list[0]}`
                for c in re!(r"\$\{([A-Za-z_]\w*)(?:\}|:[-=?+\d ]|[-=?+#%/^,@])").captures_iter(part) {
                    let key = &c[1];
                    // `\${X}`, and `$${X}` of a Makefile: plain text
                    let is_escaped = part[..c.get(0).unwrap().start()].ends_with(['\\', '$']);
                    if !is_escaped && !own.contains(key) && (!exported.contains(key) || defined.contains(key)) {
                        out.push((*idx, key.to_string(), key.to_string()));
                    }
                }
                let set = re!(
                    r#"^[\s({!]*(?:[^\s()]+\)\s*)?(?:(?:export|local|readonly|declare|typeset|then|do|else|if|while|until|!)\s+(?:-\w+\s+)*)*(?:(?:\w+=\S*\s+)?(?:read|mapfile|readarray)\s+(?:-\w+\s+(?:"[^"]*"\s+|'[^']*'\s+)?)*([\w ]+)|for\s+(?:\(\(\s*)?(\w+)|([A-Za-z_]\w*)\+?=)"#
                );
                // `export A=1 B=2`
                if re!(r"^[\s({!]*(?:export|local|readonly|declare|typeset)\s").is_match(part) {
                    let names = re!(r"\s([A-Za-z_]\w*)=").captures_iter(part);
                    own.extend(names.map(|c| c.get(1).unwrap().as_str()));
                }
                if let Some(c) = set.captures(part) {
                    own.extend(c.iter().skip(1).flatten().flat_map(|m| m.as_str().split_whitespace()));
                }
            }
        }
    }
    out
}

/// Keys read by `${KEY}`, `${KEY:-default}`, `${spring.key:default}` and `${{ secrets.KEY }}`, with their raw form.
fn placeholder_keys(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for caps in re!(r"\$\{\{(.*?)\}\}").captures_iter(text) {
        for m in re!(r"\b(?:secrets|vars|env)\.([A-Za-z_]\w*)").captures_iter(&caps[1]) {
            out.push((m[1].to_string(), format!("${{{{ {} }}}}", &m[0])));
        }
    }
    for caps in re!(r"\$\{\s*([A-Za-z_][\w.\-]*)[^${}]*\}?").captures_iter(text) {
        // Shell operators `-`, `?`, `+`, `=` follow a plain variable name; Spring keys may contain hyphens.
        let key = match re!(r"^([A-Z_][A-Z0-9_]*)-").captures(&caps[1]) {
            Some(shell) => shell[1].to_string(),
            None => caps[1].to_string(),
        };
        out.push((key, caps[0].to_string()));
    }
    out
}
