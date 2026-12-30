//! Secrets that do not stand on the line that names them.

use crate::keys::{is_name_field, is_value_field, looks_random, value_is_harmless};
use crate::loose::{describes, telling};
use crate::{is_secret_key, is_secret_source, re, secret_source_line, style_of, text, Style, MASK};
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Follows the lines of a file in order: YAML block scalars, `"""` strings, `value: x` below
/// `name: DB_PASSWORD`, `key: x` below `jwt:`.
#[derive(Default)]
pub struct Blocks {
    open: Option<Open>,
    /// The secret that an entry like `- name: DB_PASSWORD` is about, and its indentation
    name: Option<(usize, String)>,
    /// The mappings around a line, each with its indentation
    parents: Vec<(usize, String)>,
    code: bool,
    /// In a Kubernetes `Secret` every name counts
    all: bool,
}

enum Open {
    /// Until a line that is not indented deeper than this
    Indent(usize),
    Until(&'static str),
}

struct Entry<'a> {
    /// Where its name starts; an open section of a TOML file has 0, so its lines count from 1
    column: usize,
    name: &'a str,
    lead: &'a str,
    value: &'a str,
}

impl Blocks {
    /// The masked line, if it belongs to a secret that an earlier line names.
    pub fn mask(&mut self, line: &str) -> Option<String> {
        let lead = &line[..line.len() - line.trim_start().len()];
        let held = |rest: &str| Some(format!("{lead}{MASK}{rest}"));
        match self.open {
            Some(Open::Indent(n)) if line.trim().is_empty() || lead.len() > n => {
                return held("").filter(|_| !line.trim().is_empty());
            }
            Some(Open::Indent(_)) => self.open = None,
            Some(Open::Until(end)) => {
                let Some(at) = line.find(end) else {
                    return held("").filter(|_| !line.trim().is_empty());
                };
                self.open = None;
                return held(&line[at..]).filter(|_| !line[..at].trim().is_empty());
            }
            None => {}
        }
        let trimmed = line.trim();
        // [api_keys]
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let section = section.trim_matches(['[', ']', ' ']);
            if !section.contains([',', '"', '\'', ' ']) {
                self.parents = vec![(0, section.to_string())];
            }
            return None;
        }
        // Most lines name nothing: do not run the patterns on them
        if !trimmed.contains([':', '=']) || trimmed.starts_with(['#', '/']) {
            return None;
        }
        self.look(line, trimmed);
        let entry = entry(line)?;
        if self
            .name
            .as_ref()
            .is_some_and(|(n, _)| entry.column < *n || trimmed.starts_with("- "))
        {
            self.name = None;
        }
        while self.parents.last().is_some_and(|(n, _)| *n >= entry.column) {
            self.parents.pop();
        }
        let value = entry.value.trim_end().trim_end_matches(',');
        if value.is_empty() || matches!(value, "{" | "[") {
            let path = match self.parents.last() {
                Some((_, parent)) => format!("{parent}.{}", entry.name),
                None => entry.name.to_string(),
            };
            if path.len() < 200 && !(self.code && value.is_empty()) {
                self.parents.push((entry.column, path));
            }
            return None;
        }
        let bare = value.trim_matches(['"', '\'']);
        if is_name_field(entry.name) && is_secret_key(bare) {
            self.name = Some((entry.column, bare.to_string()));
            return None;
        }
        let quoted = value.starts_with(['"', '\'', '`']) && value.len() > bare.len() + 1;
        let secret = |name: &str| {
            !value_is_harmless(name, bare, true)
                && (!self.code || quoted && !value.contains(['+', '(']))
        };
        let mask = || {
            let end = &entry.value[value.len()..];
            let q = value.get(..1).filter(|_| quoted).unwrap_or("");
            Some(format!("{}{q}{MASK}{q}{end}", entry.lead))
        };
        if let Some((_, name)) = self.name.as_ref().filter(|_| is_value_field(entry.name)) {
            return mask().filter(|_| secret(name));
        }
        if is_secret_key(entry.name) || describes(entry.name) && !matches!(entry.name, "default") {
            return None;
        }
        let path = format!("{}.{}", self.parents.last()?.1, entry.name);
        // `tokens` are also the colours of a design
        let certain = !self.code || !path.contains("tokens.") || looks_random(bare);
        mask().filter(|_| certain && is_secret_key(&path) && secret(&path))
    }

    fn look(&mut self, line: &str, trimmed: &str) {
        static BLOCK: OnceLock<Regex> = OnceLock::new();
        let ends = trimmed.ends_with(['|', '>', '-', '+']) || trimmed.contains(" #");
        if ends || trimmed.contains("\"\"\"") || trimmed.contains("'''") {
            let block = BLOCK.get_or_init(|| {
                re(
                    r#"^\s*(?:-\s+)?(?:\w+\s+)*["']?([\w.\-]+)["']?(?:\s*:\s*\w+)?\s*[:=]\s*(?:([|>][+-]?\d*[+-]?\s*(?:#.*)?)$|[a-z]?("""|''')(.*)$)"#,
                )
            });
            let named = |name: &str| {
                let below = self.name.is_some() && is_value_field(name);
                self.all && !matches!(name, "data" | "stringData") || below || is_secret_key(name)
            };
            if let Some(c) = block.captures(line).filter(|c| named(&c[1])) {
                let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
                let end = match c.get(3).map(|m| m.as_str()) {
                    Some("\"\"\"") => "\"\"\"",
                    _ => "'''",
                };
                self.open = match c.get(4) {
                    None => Some(Open::Indent(indent)),
                    Some(m) if !m.as_str().contains(end) => Some(Open::Until(end)),
                    _ => None,
                };
            }
        }
    }
}

/// `name: x`, `- name: x`, `"name": "x",`, `name = x`
fn entry(line: &str) -> Option<Entry<'_>> {
    let start = line
        .trim_start_matches([' ', '\t'])
        .trim_start_matches("- ");
    let start = start.trim_start_matches(' ');
    let lead = line.len() - start.len();
    let quote = start.bytes().next().filter(|b| matches!(b, b'"' | b'\''));
    let name = &start[usize::from(quote.is_some())..];
    let len = name.find(|c: char| !(c.is_alphanumeric() || "_-./".contains(c)))?;
    let rest = &name[len..];
    let rest = rest
        .strip_prefix(['"', '\''])
        .unwrap_or(rest)
        .trim_start_matches(' ');
    let value = rest.strip_prefix([':', '='])?;
    if len == 0 || value.starts_with(['=', ':', '>', '/']) {
        return None;
    }
    let value = value.trim_start_matches([' ', '\t']);
    Some(Entry {
        column: lead + 1,
        name: &name[..len],
        lead: &line[..line.len() - value.len()],
        value,
    })
}

/// A secret that the line above announces: `Your new password is:`, or a statement whose bound
/// values follow, `[SQL: INSERT INTO users (password) VALUES (?)]` and `[parameters: ('x',)]`.
#[derive(Default)]
pub struct Announced {
    /// For how many lines it is still expected
    left: u8,
    /// The statement, masked, and the same count for it
    sql: Option<(String, u8)>,
}

impl Announced {
    pub fn mask(&mut self, line: &str) -> Option<String> {
        let t = line.trim();
        if let Some((sql, left)) = self.sql.take() {
            if t.contains("arameters") && t.len() < 4000 {
                let joined = format!("{sql} {line}");
                let clean = text(&joined, Style::Log);
                let tail = clean
                    .get(sql.len() + 1..)
                    .filter(|_| clean.starts_with(&sql));
                return tail.filter(|t| *t != line).map(str::to_string);
            }
            self.sql = (left > 1).then_some((sql, left - 1));
        }
        let bound = t.contains(['?', '$', '%', '@', ':']) && t.len() < 4000;
        if bound && has_statement(t) && names_a_secret(t) {
            self.sql = Some((text(line, Style::Log).into_owned(), 3));
        }
        if self.left > 0 && !t.is_empty() {
            self.left = 0;
            let word = t.trim_start_matches("- ");
            if telling(word) && !word.contains(char::is_whitespace) {
                return Some(line.replace(word, MASK));
            }
        }
        if t.ends_with(':') && t.len() < 160 {
            let word = |w: &str| is_secret_key(w.trim_matches(|c: char| !c.is_alphanumeric()));
            if t.split_whitespace().any(word) {
                self.left = 3;
                return None;
            }
        }
        self.left = self.left.saturating_sub(1);
        None
    }
}

fn has_statement(line: &str) -> bool {
    ["INSERT ", "insert ", "UPDATE ", "update "]
        .iter()
        .any(|s| line.contains(s))
}

/// Masks single lines of one file, for tools that quote source lines.
pub struct FileMask {
    style: Style,
    secret_source: bool,
    /// Lines whose secret is named on another line, by their index
    held: HashMap<usize, String>,
}

impl FileMask {
    pub fn new(path: &str, content: &str) -> Self {
        let secret_source = is_secret_source(path, content);
        let style = style_of(path);
        let mut blocks = Blocks {
            code: style == Style::Code,
            all: secret_source,
            ..Blocks::default()
        };
        let mut held = HashMap::new();
        let mut open: Option<String> = None;
        let mut before = "";
        for (i, line) in content.lines().enumerate() {
            if line.len() > 2000 {
                (open, before) = (None, "");
                continue;
            }
            if let Some(masked) = blocks.mask(line) {
                held.insert(i, masked);
            } else if !secret_source {
                // - value: x
                //   name: DB_PASSWORD
                if let (Some((_, name)), Some(above)) = (&blocks.name, entry(before)) {
                    let bare = above.value.trim_matches(['"', '\'', ',']);
                    let same = entry(line).is_some_and(|e| e.column == above.column);
                    if same && is_value_field(above.name) && !value_is_harmless(name, bare, true) {
                        held.insert(i - 1, format!("{}{MASK}", above.lead));
                    }
                }
                if let Some(masked) = continued(&mut open, line, style) {
                    held.insert(i, masked);
                }
            }
            before = line;
        }
        Self {
            style,
            secret_source,
            held,
        }
    }

    /// `index` counts the lines of the file from 0.
    pub fn line(&self, index: usize, line: &str) -> String {
        if let Some(masked) = self.held.get(&index) {
            return masked.clone();
        }
        if self.secret_source {
            return secret_source_line(line).into_owned();
        }
        text(line, self.style).into_owned()
    }
}

/// `setPassword(` and `"x")` on the next line: read the two as one. `open` holds a statement that
/// names a secret and goes on.
fn continued(open: &mut Option<String>, line: &str, style: Style) -> Option<String> {
    let item = |s: &'_ str| s.strip_prefix("- ").unwrap_or(s).to_string();
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(['#', '*']) || trimmed.starts_with("//") {
        return None;
    }
    let mut masked = None;
    let mut whole = item(trimmed);
    if let Some(before) = open.take() {
        let joined = format!("{before} {whole}");
        let clean = text(&joined, style);
        let tail = clean
            .get(before.len() + 1..)
            .filter(|_| clean.starts_with(&before));
        if let Some(tail) = tail.filter(|t| *t != whole) {
            let lead = &line[..line.len() - line.trim_start().len()];
            let dash = if whole.len() < trimmed.len() {
                "- "
            } else {
                ""
            };
            masked = Some(format!("{lead}{dash}{tail}"));
        }
        whole = clean.into_owned();
    }
    let t = trimmed.trim_end();
    let flag = t
        .trim_start_matches(['-', ' ', '"', '\''])
        .trim_end_matches(['"', '\'', ',']);
    let flag = t.starts_with(['-', '"', '\'']) && t.contains("--") && is_secret_key(flag);
    let goes_on = t.ends_with(['=', '(', '[', ',', '|', '?', '\\', '+', ':'])
        || (style == Style::Code && t.ends_with(" or"))
        || t.to_ascii_lowercase().ends_with("values");
    // In a config file a `:` opens a mapping, which `Blocks` follows
    let goes_on = goes_on && !(style == Style::Config && t.ends_with([':', '|']));
    if (goes_on || flag) && whole.len() < 600 && names_a_secret(&whole) {
        // `--password \` and its value on the next line
        *open = Some(whole.trim_end_matches('\\').trim_end().to_string());
    }
    masked
}

fn names_a_secret(line: &str) -> bool {
    crate::hint().is_match(line)
        && crate::name_re()
            .find_iter(line)
            .any(|m| is_secret_key(m.as_str().trim_end_matches(['.', '-'])))
}
