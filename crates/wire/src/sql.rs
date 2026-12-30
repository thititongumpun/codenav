//! Clause-aware scan for table references in SQL text (not a full parser).

use crate::expr::re;
use crate::model::Role;

/// Stands for an interpolated (unknown) part inside SQL text assembled from source literals.
pub const HOLE: char = '\u{1}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRef {
    /// Dotted name without quotes, original case.
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Quoted,
    Str,
    Num,
    Op(u8),
    /// `;`, `$$` or a T-SQL `GO` line.
    Sep,
}

#[derive(Clone, Copy)]
enum Use {
    Plain,
    /// `UPDATE x`: may name an alias.
    Target,
    /// `JOIN a.b ON ..`: a table, never an array of the row `a`.
    Joined,
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    kind: Kind,
    start: usize,
    end: usize,
}

/// Words that end a table reference, so they are neither a table name nor an alias.
const CLAUSE_WORDS: &[&str] = &[
    "SELECT",
    "WHERE",
    "SET",
    "VALUES",
    "VALUE",
    "FROM",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "CROSS",
    "NATURAL",
    "STRAIGHT_JOIN",
    "ARRAY",
    "ON",
    "USING",
    "AS",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "TRUE",
    "FALSE",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "GROUP",
    "ORDER",
    "BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "FETCH",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "MINUS",
    "ALL",
    "DISTINCT",
    "INTO",
    "TABLE",
    "IF",
    "EXISTS",
    "ONLY",
    "LATERAL",
    "UNNEST",
    "DUAL",
    "WINDOW",
    "FOR",
    "RETURNING",
    "TABLESAMPLE",
    "QUALIFY",
    "FINAL",
    "SAMPLE",
    "PREWHERE",
    "WITH",
    "LOOP",
    "PIVOT",
    "UNPIVOT",
    "FORCE",
    "USE",
    "IGNORE",
    "GO",
    "BEGIN",
    "DO",
    "PARTITION",
    "CONNECT",
    "START",
    "OUTPUT",
    "DEFAULT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "CURRENT",
    "LIKE",
    "MATCHED",
    "OPTION",
    "WAITFOR",
    "DECLARE",
    "RETURN",
    "EXEC",
    "EXECUTE",
    "PRINT",
    "ADD",
    "RENAME",
    "MODIFY",
    "CLUSTER",
    "CASCADE",
    "RESTRICT",
    "STDIN",
    "STDOUT",
];

/// Clause words that are also legal table names: `FROM sample`, but `FROM lamps SAMPLE 10`.
const SOFT_WORDS: &[&str] = &[
    "VALUE", "FINAL", "SAMPLE", "LOOP", "START", "OUTPUT", "OPTION", "CLUSTER", "MATCHED",
    "MODIFY", "RENAME", "PRINT", "FORCE", "IGNORE", "WINDOW", "PARTITION", "PIVOT", "UNPIVOT",
    "QUALIFY", "FETCH",
];

const ARTICLES: &[&str] = &[
    "A", "AN", "THE", "YOUR", "MY", "THIS", "THAT", "THESE", "ANY", "SOME", "ONE", "ITS", "OUR",
    "EACH", "EVERY",
];

struct Scanner<'a> {
    sql: &'a str,
    toks: Vec<Tok>,
    /// Per token: index after the `)` that matches a `(`.
    after: Vec<usize>,
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == HOLE as u8 || b >= 0x80
}

/// Length of a template hole at the start of `s`: `${x}`, `$(x)` or `{{ x }}`.
fn template_hole(s: &str) -> Option<usize> {
    if !s.starts_with(['$', '{']) {
        return None;
    }
    re!(r"^(?:\$\{[^{}\n]*\}|\$\([\w.]+\)|\{\{[^{}\n]*\}\})")
        .find(s)
        .map(|m| m.end())
}

/// End of the word at `i`; a template hole is part of the word around it.
fn word_end(sql: &str, mut i: usize) -> usize {
    let b = sql.as_bytes();
    while i < b.len() {
        match b[i] {
            b'$' | b'{' => match template_hole(&sql[i..]) {
                Some(n) => i += n,
                None if b[i] == b'$' => i += 1,
                None => break,
            },
            c if is_word_byte(c) => i += 1,
            _ => break,
        }
    }
    i
}

/// End of the quoted text whose content starts at `i`. `escapes`: the dialect has `\'`.
fn string_end(b: &[u8], mut i: usize, mut escapes: bool) -> usize {
    while i < b.len() {
        match b[i] {
            b'\\' if escapes => i += 2,
            b'\\' if b.get(i + 1) == Some(&b'\'') => {
                // `'C:\'` or `'it\'s'`? The dialect is unknown: it is a closing quote when the list goes on after it.
                const GOES_ON: [&[u8]; 9] = [
                    b"AND ", b"OR ", b"AS ", b"THEN ", b"ELSE ", b"END ", b"ORDER ", b"GROUP ",
                    b"LIMIT ",
                ];
                let rest = &b[i + 2..];
                let blanks = rest.iter().take_while(|c| c.is_ascii_whitespace()).count();
                let after = &rest[blanks..];
                // Then the next quote of the line opens a string, and no word ends just before it: `5\') wide', 'x'`.
                let mut line = rest.iter().take_while(|c| **c != b'\n');
                let quote = line.position(|c| *c == b'\'').unwrap_or(0);
                let word = rest[..quote].iter().rev().take_while(|c| is_word_byte(**c)).count();
                let is_prefix = word == 1 && b"NEXBnexb".contains(&rest[quote - 1]);
                let ends = (word == 0 || is_prefix)
                    && after.first().map_or(true, |c| {
                        b",);|:=".contains(c)
                            || rest[0] == b'\n'
                            || blanks > 0 && GOES_ON.iter().any(|w| after.starts_with(w))
                    });
                // `\'n`: nothing but an escape, so the others of this string are too.
                escapes = !ends && rest.first().is_some_and(|c| is_word_byte(*c));
                i += if ends { 1 } else { 2 };
            }
            b'\'' if b.get(i + 1) == Some(&b'\'') => i += 2,
            b'\'' => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

fn tokenize(sql: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    // Backticks are MySQL, where a backslash always escapes.
    let backslash = sql.contains('`');
    tokenize_into(sql, 0, backslash, 0, &mut out);
    out
}

/// Tokens of `sql[i..]`, up to its end.
fn tokenize_into(sql: &str, mut i: usize, backslash: bool, nesting: usize, out: &mut Vec<Tok>) {
    let b = sql.as_bytes();
    let mut statement = out.len();
    let until = |from: usize, close: &[u8]| {
        b[from.min(b.len())..]
            .windows(close.len())
            .position(|w| w == close)
            .map_or(b.len(), |p| from + p + close.len())
    };
    // A quoted name never spans lines, so an odd quote cannot swallow the rest of the file.
    let quoted = |from: usize, close: u8| {
        b[from..]
            .iter()
            .take_while(|c| **c != b'\n')
            .position(|c| *c == close)
            .map(|p| from + p + 1)
    };
    while i < b.len() {
        let c = b[i];
        let start = i;
        let next = b.get(i + 1).copied().unwrap_or(0);
        let kind = match c {
            _ if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b'-' if next == b'-' => {
                i = until(i, b"\n");
                continue;
            }
            // MySQL comment; `#temp` is a T-SQL table and never starts a line.
            b'#' if next == b' '
                || b[..i]
                    .iter()
                    .rev()
                    .find(|c| !matches!(c, b' ' | b'\t'))
                    .map_or(true, |c| *c == b'\n') =>
            {
                i = until(i, b"\n");
                continue;
            }
            b'{' if next == b'%' => {
                i = until(i + 2, b"%}");
                continue;
            }
            b'/' if next == b'*' => {
                i = until(i + 2, b"*/");
                continue;
            }
            b'\'' => {
                i = string_end(b, i + 1, backslash);
                Kind::Str
            }
            // Postgres `E'it\'s'`, Oracle `q'[it's]'`
            b'e' | b'E' if next == b'\'' => {
                i = string_end(b, i + 2, true);
                Kind::Str
            }
            b'q' | b'Q' if next == b'\'' && b.get(i + 2).is_some_and(u8::is_ascii_punctuation) => {
                let close = match b[i + 2] {
                    b'[' => b']',
                    b'(' => b')',
                    b'{' => b'}',
                    b'<' => b'>',
                    c => c,
                };
                i = until(i + 3, &[close, b'\'']);
                Kind::Str
            }
            b'"' | b'`' => match quoted(i + 1, c) {
                Some(end) => {
                    i = end;
                    Kind::Quoted
                }
                None => {
                    i += 1;
                    Kind::Op(c)
                }
            },
            // `[name]` in T-SQL; `ARRAY[1]`, `x[1]` elsewhere never start with a letter after a word.
            b'[' if (next.is_ascii_alphabetic() || next == b'_')
                && !out
                    .last()
                    .is_some_and(|t: &Tok| t.end == start && t.kind == Kind::Word)
                && quoted(i + 1, b']').is_some() =>
            {
                i = quoted(i + 1, b']').unwrap_or(i + 1);
                Kind::Quoted
            }
            b'$' if next == b'$' || next.is_ascii_alphabetic() || next == b'_' => {
                let tag = b[i + 1..]
                    .iter()
                    .position(|c| !c.is_ascii_alphanumeric() && *c != b'_')
                    .filter(|n| b[i + 1 + n] == b'$')
                    .map(|n| &sql[i..i + n + 2]);
                let body = tag.and_then(|t| {
                    let from = i + t.len();
                    sql[from..].find(t).map(|p| (from, from + p, t.len()))
                });
                match (tag, body) {
                    (_, Some((from, to, len))) => {
                        i = to + len;
                        // A function body is SQL; anything else between the tags is a string.
                        let is_code = nesting < 8
                            && (sql[from..to].contains(';')
                                || re!(r"^(?i)\s*(?:select|with|insert|update|delete|merge)\s")
                                    .is_match(&sql[from..to]));
                        if is_code {
                            let sep = |at, end| Tok {
                                kind: Kind::Sep,
                                start: at,
                                end,
                            };
                            out.push(sep(start, from));
                            tokenize_into(&sql[..to], from, backslash, nesting + 1, out);
                            out.push(sep(to, i));
                            continue;
                        }
                        Kind::Str
                    }
                    (Some(t), None) => {
                        i += t.len();
                        Kind::Sep
                    }
                    (None, _) => {
                        i = word_end(sql, i);
                        Kind::Word
                    }
                }
            }
            b';' => {
                i += 1;
                // `COPY t FROM stdin;` is followed by rows of data up to a `\.` line.
                let is = |t: &Tok, w: &str| sql[t.start..t.end].eq_ignore_ascii_case(w);
                if out.get(statement).is_some_and(|t| is(t, "COPY"))
                    && out[statement..].iter().any(|t| is(t, "STDIN"))
                {
                    let end = until(i, b"\n\\.");
                    if b[..end].ends_with(b"\n\\.") {
                        i = end;
                    }
                }
                statement = out.len() + 1;
                Kind::Sep
            }
            _ if c.is_ascii_digit() => {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i < b.len() && is_word_byte(b[i]) {
                    i = word_end(sql, i);
                    Kind::Word
                } else {
                    Kind::Num
                }
            }
            // `@var`, `:param` and `#temp` are never repository tables.
            b'@' | b':' | b'#' if is_word_byte(next) => {
                i += 1;
                while i < b.len() && is_word_byte(b[i]) {
                    i += 1;
                }
                Kind::Str
            }
            _ if is_word_byte(c) || template_hole(&sql[i..]).is_some() => {
                i = word_end(sql, i);
                let blank = |c: &&u8| !matches!(c, b' ' | b'\t' | b'\r');
                let newline = |c: Option<&u8>| c.map_or(true, |c| *c == b'\n');
                if sql[start..i].eq_ignore_ascii_case("GO")
                    && newline(b[..start].iter().rev().find(blank))
                    && newline(b[i..].iter().find(blank))
                {
                    Kind::Sep
                } else {
                    Kind::Word
                }
            }
            _ => {
                i += 1;
                Kind::Op(c)
            }
        };
        i = i.min(b.len());
        out.push(Tok {
            kind,
            start,
            end: i,
        });
    }
}

impl<'a> Scanner<'a> {
    fn new(sql: &'a str) -> Self {
        let toks = tokenize(sql);
        let mut after = vec![toks.len(); toks.len()];
        let mut open = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            match t.kind {
                Kind::Op(b'(') => open.push(i),
                Kind::Op(b')') => {
                    if let Some(o) = open.pop() {
                        after[o] = i + 1;
                    }
                }
                _ => {}
            }
        }
        Self { sql, toks, after }
    }

    fn text(&self, i: usize) -> &'a str {
        self.toks.get(i).map_or("", |t| &self.sql[t.start..t.end])
    }

    fn is(&self, i: usize, word: &str) -> bool {
        self.toks.get(i).is_some_and(|t| t.kind == Kind::Word)
            && self.text(i).eq_ignore_ascii_case(word)
    }

    fn any(&self, i: usize, words: &[&str]) -> bool {
        words.iter().any(|w| self.is(i, w))
    }

    fn op(&self, i: usize, c: u8) -> bool {
        self.toks.get(i).is_some_and(|t| t.kind == Kind::Op(c))
    }

    fn skip(&self, mut i: usize, words: &[&str]) -> usize {
        while self.any(i, words) {
            i += 1;
        }
        i
    }

    fn prev(&self, i: usize, words: &[&str]) -> bool {
        i > 0 && self.any(i - 1, words)
    }

    /// Index after the `)` matching the `(` at `i`.
    fn after_parens(&self, i: usize) -> usize {
        self.after.get(i).copied().unwrap_or(self.toks.len())
    }

    /// Index after a T-SQL `TOP (n) [PERCENT]` at `i`.
    fn after_top(&self, i: usize) -> usize {
        if self.is(i, "TOP") && self.op(i + 1, b'(') {
            self.skip(self.after_parens(i + 1), &["PERCENT"])
        } else {
            i
        }
    }

    /// Index after a T-SQL table hint at `i`: `WITH (HOLDLOCK)`.
    fn after_hint(&self, i: usize) -> usize {
        if self.is(i, "WITH") && self.op(i + 1, b'(') {
            self.after_parens(i + 1)
        } else {
            i
        }
    }

    fn is_clause_word(&self, i: usize) -> bool {
        self.any(i, CLAUSE_WORDS)
    }

    /// Dotted table name at token `i`: `(name, index after it)`.
    fn name(&self, i: usize) -> Option<(TableRef, usize)> {
        let first = self.toks.get(i)?;
        if self.is_clause_word(i) && !self.any(i, SOFT_WORDS) {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        let mut j = i;
        loop {
            let t = self.toks.get(j)?;
            let raw = &self.sql[t.start..t.end];
            match t.kind {
                Kind::Quoted => parts.push(raw[1..raw.len() - 1].to_string()),
                Kind::Word => {
                    let mut part = raw.to_string();
                    // BigQuery project ids may contain hyphens without quotes: `acme-ops-1.ds.t`.
                    while self.op(j + 1, b'-')
                        && self.toks[j + 1].start == self.toks[j].end
                        && self.toks.get(j + 2).is_some_and(|n| {
                            matches!(n.kind, Kind::Word | Kind::Num)
                                && n.start == self.toks[j + 1].end
                        })
                    {
                        part.push('-');
                        part.push_str(self.text(j + 2));
                        j += 2;
                    }
                    parts.push(part);
                }
                _ => break,
            }
            j += 1;
            if !self.op(j, b'.') {
                break;
            }
            while self.op(j, b'.') {
                j += 1;
            }
        }
        if parts.is_empty() {
            return None;
        }
        let end = self.toks[j - 1].end;
        let r = TableRef {
            name: parts.join("."),
            start: first.start,
            end,
            role: Role::Query,
        };
        Some((r, j))
    }

    /// `[AS] alias` after a table: `(alias, index after it)`.
    fn alias(&self, i: usize) -> (Option<&'a str>, usize) {
        let j = if self.is(i, "AS") { i + 1 } else { i };
        let ok = match self.toks.get(j).map(|t| t.kind) {
            Some(Kind::Word) => !self.is_clause_word(j),
            Some(Kind::Quoted) => true,
            _ => false,
        };
        if ok {
            (Some(self.text(j)), j + 1)
        } else {
            (None, i)
        }
    }

    fn refs(&self) -> Vec<TableRef> {
        let mut out = Vec::new();
        let mut from = 0;
        while from < self.toks.len() {
            let to = (from..self.toks.len())
                .find(|&j| self.toks[j].kind == Kind::Sep)
                .unwrap_or(self.toks.len());
            self.statement(from, to, &mut out);
            from = to + 1;
        }
        out
    }

    fn statement(&self, from: usize, to: usize, out: &mut Vec<TableRef>) {
        let revoke = (from..to.min(from + 3)).any(|i| self.is(i, "REVOKE"));
        let has_set = |i: usize| (i..to).any(|j| self.is(j, "SET"));
        let using_is_table = (from..to).any(|i| self.any(i, &["MERGE", "DELETE"]));
        let mut ctes: Vec<(&str, usize)> = Vec::new();
        let mut aliases: Vec<(&str, usize)> = Vec::new();
        let mut funcs: Vec<bool> = Vec::new(); // per open paren: is it a FROM-argument function?
        let mut found: Vec<(TableRef, usize, Use)> = Vec::new();
        let mut in_with = false;

        let mut i = from;
        while i < to {
            match self.toks[i].kind {
                Kind::Op(b'(') => funcs.push(self.prev(
                    i,
                    &[
                        "EXTRACT",
                        "SUBSTRING",
                        "SUBSTR",
                        "TRIM",
                        "OVERLAY",
                        "POSITION",
                        "DATE_PART",
                    ],
                )),
                Kind::Op(b')') => {
                    funcs.pop();
                }
                Kind::Word => self.keyword(
                    i,
                    revoke || funcs.last() == Some(&true),
                    using_is_table,
                    &has_set,
                    &mut found,
                    &mut aliases,
                ),
                _ => {}
            }
            // `WITH [RECURSIVE] x [(cols)] AS [NOT MATERIALIZED] ( ... ), y AS (`
            if self.is(i, "WITH") {
                in_with = true;
            }
            if in_with
                && self.toks[i].kind != Kind::Str
                && (self.prev(i, &["WITH", "RECURSIVE"]) || i > from && self.op(i - 1, b','))
            {
                let cols = if self.op(i + 1, b'(') {
                    self.after_parens(i + 1)
                } else {
                    i + 1
                };
                if self.is(cols, "AS") {
                    let body = self.skip(cols + 1, &["NOT", "MATERIALIZED"]);
                    if self.op(body, b'(') {
                        let recursive = (from..i).any(|j| self.is(j, "RECURSIVE"));
                        let visible = if recursive {
                            i
                        } else {
                            self.after_parens(body)
                        };
                        ctes.push((unquote(self.text(i)), visible));
                    }
                }
            }
            i += 1;
        }

        for (r, tok, how) in found {
            let first = r.name.split('.').next().unwrap_or("");
            let dotted = first.len() < r.name.len();
            let same = |a: &str| unquote(a).eq_ignore_ascii_case(first);
            let is_cte = !dotted && ctes.iter().any(|(n, visible)| *visible <= tok && same(n));
            // `UPDATE l SET .. FROM lamps l`, or an array of an earlier table: `FROM lamps l, l.parts`.
            // `FROM audit.log audit` names a schema.
            let is_alias = aliases.iter().any(|(a, at)| {
                same(a)
                    && match how {
                        Use::Target => !dotted,
                        Use::Joined => false,
                        Use::Plain => dotted && *at < tok && !self.is_schema(*at, a),
                    }
            });
            if !is_cte && !is_alias {
                out.push(r);
            }
        }
    }

    /// Is the alias at token `at` also the schema of its own table (`audit.log audit`)?
    fn is_schema(&self, at: usize, alias: &str) -> bool {
        let mut i = if self.prev(at, &["AS"]) { at - 1 } else { at };
        while i > 1 && self.op(i - 2, b'.') {
            i -= 2;
        }
        i > 0 && i < at && unquote(self.text(i - 1)).eq_ignore_ascii_case(unquote(alias))
    }

    fn keyword(
        &self,
        i: usize,
        from_is_not_a_clause: bool,
        using_is_table: bool,
        has_set: &dyn Fn(usize) -> bool,
        found: &mut Vec<(TableRef, usize, Use)>,
        aliases: &mut Vec<(&'a str, usize)>,
    ) {
        let alias = |next: usize| {
            let (name, after) = self.alias(next);
            (name.map(|n| (n, after - 1)), after)
        };
        let mut one = |at: usize, role: Role, how: Use| -> usize {
            match self.name(at) {
                Some((mut r, next)) => {
                    r.role = role;
                    found.push((r, at, how));
                    next
                }
                None => at,
            }
        };
        let word = self.text(i).to_ascii_uppercase();
        match word.as_str() {
            "FROM" | "USING" | "JOIN" => {
                let skip = match word.as_str() {
                    "FROM" => {
                        from_is_not_a_clause
                            || self.prev(i, &["DISTINCT", "FETCH"])
                            || i > 1 && self.is(i - 2, "FETCH") // FETCH NEXT FROM cursor
                    }
                    "USING" => !using_is_table || self.op(i + 1, b'('),
                    _ => self.prev(i, &["ARRAY"]),
                };
                if skip {
                    return;
                }
                let mut j = i + 1;
                loop {
                    j = self.skip(j, &["ONLY", "LATERAL"]);
                    // JPQL: `JOIN FETCH c.parts`
                    if word == "JOIN" && self.is(j, "FETCH") && !self.is_clause_word(j + 1) {
                        j += 1;
                    }
                    let mut next = j;
                    let known = found.len();
                    if self.op(j, b'(') {
                        next = self.after_parens(j);
                    } else if let Some((r, after)) = self.name(j) {
                        if self.op(after, b'(') {
                            next = self.after_parens(after); // table function: FROM f(...)
                        } else {
                            found.push((r, j, Use::Plain));
                            next = after;
                        }
                    } else if self.any(j, &["UNNEST", "TABLE"]) && self.op(j + 1, b'(') {
                        next = self.after_parens(j + 1);
                    }
                    if next == j {
                        break;
                    }
                    let (name, after) = alias(next);
                    aliases.extend(name);
                    if self.is(after, "ON") {
                        found[known..].iter_mut().for_each(|f| f.2 = Use::Joined);
                    }
                    if word == "JOIN" || !self.op(after, b',') {
                        break;
                    }
                    j = after + 1;
                }
            }
            "INTO" => {
                let top = (i.saturating_sub(5)..i).find(|&j| self.after_top(j) == i);
                let head = top.unwrap_or(i);
                let verb = (head.saturating_sub(4)..head)
                    .rev()
                    .take_while(|&j| self.toks[j].kind == Kind::Word)
                    .any(|j| self.any(j, &["INSERT", "MERGE", "REPLACE", "COPY"]));
                if verb {
                    let next = one(self.skip(i + 1, &["TABLE"]), Role::Query, Use::Plain);
                    aliases.extend(alias(next).0);
                }
            }
            // T-SQL: `MERGE TOP (10) lamps WITH (HOLDLOCK) AS t USING ...`
            "MERGE" => {
                let at = self.after_top(i + 1);
                let (name, after) = alias(self.name(at).map_or(i, |n| self.after_hint(n.1)));
                if self.is(after, "USING") {
                    one(at, Role::Query, Use::Plain);
                    aliases.extend(name);
                }
            }
            // `ALTER TABLE a RENAME TO b`; `RENAME COLUMN a TO b` has a word in between.
            "RENAME" if self.is(i + 1, "TO") => {
                let table = (i.saturating_sub(12)..i)
                    .rev()
                    .take_while(|&j| self.toks[j].kind != Kind::Sep)
                    .any(|j| self.is(j, "TABLE") && self.prev(j, &["ALTER", "FOREIGN"]));
                if table {
                    one(i + 2, Role::TableDef, Use::Plain);
                }
            }
            "OVERWRITE" if self.prev(i, &["INSERT"]) => {
                one(self.skip(i + 1, &["INTO", "TABLE"]), Role::Query, Use::Plain);
            }
            "UPDATE" => {
                let not_a_statement = self.prev(
                    i,
                    &["FOR", "ON", "BEFORE", "AFTER", "OR", "KEY", "OF", "DO"],
                ) || i > 0 && self.op(i - 1, b',');
                if !not_a_statement && has_set(i) {
                    let next = one(
                        self.skip(i + 1, &["ONLY", "LOW_PRIORITY", "IGNORE"]),
                        Role::Query,
                        Use::Target,
                    );
                    aliases.extend(alias(next).0);
                }
            }
            // MySQL: `RENAME TABLE a TO b, c TO d`
            "TABLE" if self.prev(i, &["RENAME"]) => {
                let mut next = i;
                while next == i || self.op(next, b',') {
                    let at = one(next + 1, Role::Query, Use::Plain);
                    if !self.is(at, "TO") {
                        break;
                    }
                    next = one(at + 1, Role::TableDef, Use::Plain);
                }
            }
            "TABLE" | "VIEW" => {
                const MODIFIERS: &[&str] = &[
                    "OR",
                    "REPLACE",
                    "GLOBAL",
                    "LOCAL",
                    "TEMP",
                    "TEMPORARY",
                    "UNLOGGED",
                    "EXTERNAL",
                    "FOREIGN",
                    "VIRTUAL",
                    "TRANSIENT",
                    "COLUMN",
                    "MATERIALIZED",
                    "RECURSIVE",
                    "FORCE",
                    "SNAPSHOT",
                ];
                let mut v = i;
                while v > 0 && self.any(v - 1, MODIFIERS) {
                    v -= 1;
                }
                let at = self.skip(i + 1, &["IF", "NOT", "EXISTS", "ONLY"]);
                if self.prev(v, &["CREATE", "ALTER"]) {
                    one(at, Role::TableDef, Use::Plain);
                } else if self.prev(v, &["TRUNCATE", "DROP"]) {
                    let role = if self.prev(v, &["DROP"]) {
                        Role::TableDef
                    } else {
                        Role::Query
                    };
                    let mut next = one(at, role, Use::Plain);
                    while self.op(next, b',') {
                        next = one(next + 1, role, Use::Plain);
                    }
                }
            }
            // Part of the schema, like `ALTER TABLE`: an index does not make a table a used one.
            "INDEX" => {
                if let Some(at) = self.indexed_table(i) {
                    one(at, Role::TableDef, Use::Plain);
                }
            }
            "TRUNCATE"
                if !self.op(i + 1, b'(')
                    && !self.is(i + 1, "PARTITION") // of the table in `ALTER TABLE`
                    && !self.prev(i, &["BEFORE", "AFTER", "OR", "ON"]) =>
            {
                one(self.skip(i + 1, &["ONLY"]), Role::Query, Use::Plain); // `TRUNCATE TABLE t` is handled above
            }
            _ => {}
        }
    }

    /// Token of the table in `CREATE [UNIQUE ..] INDEX [name] ON lamps (..)`, for the `INDEX` at `i`.
    fn indexed_table(&self, i: usize) -> Option<usize> {
        let mut v = i;
        while v > 0 && !self.is(v, "CREATE") {
            // a word of the kind of index: `UNIQUE`, `NONCLUSTERED`, `FULLTEXT`
            if i - v > 4 || self.toks[v].kind != Kind::Word {
                return None;
            }
            v -= 1;
        }
        let name = self.skip(i + 1, &["CONCURRENTLY", "IF", "NOT", "EXISTS"]);
        let on = self.name(name).map_or(name, |(_, next)| next);
        let table = self.skip(on + 1, &["ONLY"]);
        let (_, next) = self.name(table).filter(|_| self.is(v, "CREATE") && self.is(on, "ON"))?;
        (self.op(next, b'(') || self.is(next, "USING")).then_some(table)
    }

    /// Does a string literal hold SQL? Prose such as "select a file from disk" must fail.
    fn is_statement(&self) -> bool {
        let mut i = 0;
        while self.op(i, b'(') {
            i += 1;
        }
        let Some(case) = letter_case(self.text(i)) else {
            return false;
        };
        let find = |from: usize, w: &str| (from..self.toks.len()).find(|&j| self.is(j, w));
        let same_case = |j: usize| letter_case(self.text(j)) == Some(case);
        // After a table: end, punctuation, a clause word, or an alias followed by one of those.
        let table_ends_well = |at: usize| {
            let at = self.skip(at, &["ONLY", "LATERAL"]);
            if self.op(at, b'(') {
                return true;
            }
            if self.any(at, ARTICLES) && (at + 1 < self.toks.len()) {
                return false;
            }
            let Some((_, next)) = self.name(at) else {
                return self.any(at, &["UNNEST", "TABLE"]);
            };
            let after = self.alias(next).1;
            self.toks.get(after).map_or(true, |t| {
                !matches!(t.kind, Kind::Word | Kind::Op(b':')) // `.. from database failed: %w`
                    || self.text(after).contains(HOLE)
                    || self.is_clause_word(after)
            })
        };
        // `Delete from lamps where id = 1`, `Insert into lamps (a) values (1)`: no prose goes on like this.
        let is_sure = || {
            let compares =
                |at: usize| (at..at + 5).any(|j| b"=<>".iter().any(|c| self.op(j, *c)));
            find(i, "WHERE").is_some_and(compares)
                || find(i, "SET").is_some_and(|s| self.op(s + 2, b'='))
                || find(i, "VALUES").is_some_and(|v| self.op(v + 1, b'('))
                || self.is(i, "SELECT") && self.op(i + 1, b'*')
        };
        // `create table failed: ...`: prose unless the statement goes on like DDL.
        let ddl_goes_on = |at: usize| {
            let Some((r, next)) = self.name(self.skip(at, &["IF", "NOT", "EXISTS", "ONLY"])) else {
                return false;
            };
            if self.is(i, "DROP") || self.is(i, "TRUNCATE") {
                return !matches!(r.name.as_str(), "failed" | "error" | "name")
                    && self.toks.get(next).map_or(true, |t| {
                        matches!(t.kind, Kind::Sep | Kind::Op(b','))
                            || self.any(next, &["CASCADE", "RESTRICT", "RESTART", "CONTINUE"])
                    });
            }
            self.op(next, b'(')
                || self.text(next).contains(HOLE)
                || self.any(
                    next,
                    &[
                        "AS",
                        "LIKE",
                        "USING",
                        "PARTITION",
                        "WITH",
                        "ON",
                        "ADD",
                        "DROP",
                        "ALTER",
                        "RENAME",
                        "MODIFY",
                        "CHANGE",
                        "OWNER",
                        "SET",
                        "ENABLE",
                        "DISABLE",
                        "ATTACH",
                        "DETACH",
                        "ENGINE",
                        "CONVERT",
                        "VALIDATE",
                    ],
                )
        };
        match self.text(i).to_ascii_uppercase().as_str() {
            _ if case == Case::Title
                && !self.is(i, "SELECT")
                && !(self.any(i, &["INSERT", "UPDATE", "DELETE"]) && is_sure()) =>
            {
                false
            }
            "SELECT" => find(i, "FROM").is_some_and(|f| {
                let prose_item = (i + 1..f).any(|j| {
                    (j == i + 1 || self.op(j - 1, b','))
                        && self.any(j, ARTICLES)
                        && j + 1 < f
                        && self.toks[j + 1].kind == Kind::Word
                        && !self.is(j + 1, "AS")
                });
                // `SELECT * from lamps` is SQL too, but `Select a lamp from the list` is not.
                let mixed = !same_case(f);
                f > i + 1
                    && !(mixed && case == Case::Title && !is_sure())
                    && (case == Case::Upper && !mixed || !prose_item && table_ends_well(f + 1))
            }),
            "WITH" => self.is(i + 1, "RECURSIVE") || self.is(i + 2, "AS") || self.op(i + 2, b'('),
            "MERGE" if find(i, "USING").is_some() && find(i, "WHEN").is_some() => true,
            "INSERT" | "MERGE" | "REPLACE" => (i + 1..i + 4).any(|j| {
                let rows_follow = || {
                    let at = self.skip(j + 1, &["TABLE"]);
                    self.name(at).is_some_and(|(_, next)| {
                        let alias = self.alias(next).1;
                        // `insert into database failed: ...`
                        let prose = alias > next
                            && !self.is(next, "AS")
                            && matches!(self.toks.get(alias), Some(t) if matches!(t.kind, Kind::Op(c) if c != b'('));
                        let next = alias;
                        next < self.toks.len()
                            && !prose
                            && (self.toks[next].kind != Kind::Word
                                || self.text(next).contains(HOLE)
                                || self.is_clause_word(next))
                    })
                };
                self.any(j, &["INTO", "OVERWRITE"])
                    && (case == Case::Upper && same_case(j) || rows_follow())
                    && !self.any(j + 1, ARTICLES)
            }),
            "UPDATE" => find(i, "SET").is_some_and(|s| {
                // `SET ?` takes an object in the MySQL client for Node; `update the set?` is a question.
                let object = self.op(s + 1, b'?') && self.toks[s].end < self.toks[s + 1].start;
                let assigns =
                    |j: usize| object || self.op(j, b'=') || self.text(j).contains(HOLE);
                (same_case(s) || self.name(i + 1).is_some_and(|(_, next)| next == s))
                    && (s..self.toks.len()).any(assigns)
            }),
            "DELETE" => {
                // `delete from database failed` reads like an alias at the end
                let prose = |f: usize| {
                    case != Case::Upper
                        && self.name(f + 1).is_some_and(|(_, next)| {
                            next + 1 == self.toks.len() && self.alias(next).1 > next
                        })
                };
                find(i, "FROM")
                    .is_some_and(|f| f <= i + 2 && table_ends_well(f + 1) && !prose(f))
            }
            "CREATE" | "ALTER" | "DROP" | "TRUNCATE" => {
                let is_index = |j: usize| self.is(j, "INDEX") && self.indexed_table(j).is_some();
                if (i..i + 6).any(is_index) {
                    return true;
                }
                let target = (i..i + 6).find(|&j| self.any(j, &["TABLE", "VIEW"]));
                target.is_some_and(|t| {
                    !self.any(t + 1, ARTICLES)
                        && self.toks.len() > t + 1
                        && (case == Case::Upper && same_case(t) || ddl_goes_on(t + 1))
                }) || self.is(i, "CREATE") && self.toks.iter().any(|t| t.kind == Kind::Sep)
            }
            "BEGIN" | "SET" | "USE" | "DECLARE" | "PRAGMA" | "START" | "DO" | "EXPLAIN"
            | "COPY" | "LOCK" | "IF"
                if case == Case::Upper =>
            {
                self.is(i, "EXPLAIN") || self.toks.iter().any(|t| t.kind == Kind::Sep)
            }
            "JOIN" | "LEFT" | "RIGHT" | "INNER" | "FULL" | "CROSS" if case == Case::Upper => {
                find(i, "JOIN").is_some_and(|j| {
                    j <= i + 2 && (find(j, "ON").is_some() || find(j, "USING").is_some())
                })
            }
            // Sub-select inside a fragment: `id IN (SELECT id FROM t)`.
            _ => (1..self.toks.len()).any(|j| {
                self.op(j - 1, b'(')
                    && self.is(j, "SELECT")
                    && letter_case(self.text(j)) != Some(Case::Title)
                    && find(j, "FROM").is_some_and(|f| {
                        f > j + 1 && letter_case(self.text(f)) == letter_case(self.text(j))
                    })
            }),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Upper,
    Lower,
    Title,
}

fn letter_case(w: &str) -> Option<Case> {
    if w.is_empty() || !w.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_') {
        None
    } else if w.bytes().all(|b| !b.is_ascii_lowercase()) {
        Some(Case::Upper)
    } else if w.bytes().all(|b| !b.is_ascii_uppercase()) {
        Some(Case::Lower)
    } else {
        Some(Case::Title)
    }
}

fn unquote(s: &str) -> &str {
    s.trim_matches(['"', '`', '[', ']'])
}

/// Every table referenced or defined in `sql`, with byte ranges into it.
pub fn table_refs(sql: &str) -> Vec<TableRef> {
    Scanner::new(sql).refs()
}

/// Like [`table_refs`], for text that may not be SQL at all (a string literal in source code).
pub fn table_refs_if_sql(text: &str) -> Vec<TableRef> {
    let s = Scanner::new(text);
    if s.is_statement() {
        s.refs()
    } else {
        Vec::new()
    }
}
