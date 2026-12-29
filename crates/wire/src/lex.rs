//! Minimal string/comment lexer shared by every source-code extractor.

use crate::model::Lang;

/// A string literal. `start..end` covers prefix and quotes, `body_start..body_end` the content.
#[derive(Debug, Clone, Copy)]
pub struct Lit {
    pub start: usize,
    pub end: usize,
    pub body_start: usize,
    pub body_end: usize,
    /// Backslash is an ordinary character (`r"..."`, Go backticks, Kotlin `"""`).
    pub raw: bool,
    /// Python f-string.
    pub fstring: bool,
}

/// Source text with comments blanked (`code`) and also string contents blanked (`mask`).
/// Both keep every byte offset and newline of the original.
#[derive(Debug, Default)]
pub struct Lexed {
    pub code: String,
    pub mask: String,
    pub lits: Vec<Lit>,
    line_starts: Vec<usize>,
}

impl Lexed {
    pub fn new(content: &str, lang: Lang) -> Self {
        let (comments, lits) = scan(content.as_bytes(), lang);
        let mut code = content.as_bytes().to_vec();
        for &(s, e) in &comments {
            blank(&mut code[s..e]);
        }
        let mut mask = code.clone();
        for l in &lits {
            blank(&mut mask[l.body_start..l.body_end]);
        }
        let mut line_starts = vec![0];
        line_starts.extend(
            content
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        );
        // Blanking always covers whole characters because every boundary is an ASCII delimiter.
        Self {
            code: String::from_utf8(code).unwrap_or_else(|_| content.to_string()),
            mask: String::from_utf8(mask).unwrap_or_else(|_| content.to_string()),
            lits,
            line_starts,
        }
    }

    /// 1-based line of a byte offset.
    pub fn line_of(&self, offset: usize) -> usize {
        self.line_starts.partition_point(|&s| s <= offset)
    }

    pub fn line_start(&self, line_idx: usize) -> usize {
        self.line_starts
            .get(line_idx)
            .copied()
            .unwrap_or(self.code.len())
    }

    /// Right side of an assignment that starts at `from`, over as many lines as brackets or `+` continue it.
    pub fn rhs(&self, from: usize) -> &str {
        let mask = self.mask.as_str();
        let from = from.min(mask.len());
        let (mut depth, mut end) = (0i32, from);
        for (n, line) in mask[from..].split_inclusive('\n').enumerate() {
            for (i, c) in line.bytes().enumerate() {
                match c {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth -= 1,
                    _ => {}
                }
                if depth < 0 || c == b';' && depth == 0 {
                    return &self.code[from..end + i];
                }
            }
            end += line.len();
            let joined = self.in_string(end.saturating_sub(1))
                || line.trim_end().ends_with(['+', '=', '\\'])
                || line.trim().is_empty()
                || mask[end..].trim_start().starts_with(['+', '.']);
            if depth == 0 && !joined || n > 12 {
                break;
            }
        }
        &self.code[from..end]
    }

    /// True when `offset` is inside a string literal's content.
    pub fn in_string(&self, offset: usize) -> bool {
        let i = self.lits.partition_point(|l| l.body_end <= offset);
        self.lits.get(i).is_some_and(|l| l.body_start <= offset)
    }
}

fn blank(bytes: &mut [u8]) {
    for b in bytes {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

type Scan = (Vec<(usize, usize)>, Vec<Lit>);

fn scan(b: &[u8], lang: Lang) -> Scan {
    let mut comments = Vec::new();
    let mut lits = Vec::new();
    let is_js = matches!(lang, Lang::TypeScript | Lang::JavaScript);
    let is_py = lang == Lang::Python;
    // Every quote that never closes is searched to the end of the file; the fuel keeps broken files linear.
    let mut fuel = 1_000_000 + 16 * b.len();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if is_py && c == b'#' || !is_py && b[i..].starts_with(b"//") {
            let end = line_end(b, i);
            comments.push((i, end));
            i = end;
        } else if !is_py && b[i..].starts_with(b"/*") {
            let end = find(b, i + 2, b"*/").map_or(b.len(), |e| e + 2);
            comments.push((i, end));
            i = end;
        } else if matches!(c, b'"' | b'\'' | b'`') {
            match literal_at(b, i, lang, &mut fuel) {
                Some(l) => {
                    i = l.end;
                    lits.push(l);
                }
                None => i += 1,
            }
        } else if is_js && c == b'/' {
            i = js_regex_end(b, i).unwrap_or(i + 1);
        } else {
            i += 1;
        }
    }
    (comments, lits)
}

fn line_end(b: &[u8], from: usize) -> usize {
    b[from..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |p| from + p)
}

fn find(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let hay = b.get(from..)?;
    hay.windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// Letters directly before a quote (`rb"`, `f'`), as an offset, when they form a string prefix.
fn prefix_start(b: &[u8], quote: usize, allowed: &[u8]) -> usize {
    let mut s = quote;
    while s > 0 && quote - s < 2 && allowed.contains(&b[s - 1].to_ascii_lowercase()) {
        s -= 1;
    }
    if s > 0 && is_ident(b[s - 1]) {
        quote
    } else {
        s
    }
}

fn literal_at(b: &[u8], i: usize, lang: Lang, fuel: &mut usize) -> Option<Lit> {
    let q = b[i];
    let mut close_quote = |from, close: &[u8], multi_line, holes| {
        close_quote(b, from, close, multi_line, holes, 0, fuel)
    };
    let triple = b.len() >= i + 3 && b[i + 1] == q && b[i + 2] == q;
    let lit = |start, open: usize, close: usize, close_len: usize, raw, fstring| Lit {
        start,
        end: close + close_len,
        body_start: i + open,
        body_end: close,
        raw,
        fstring,
    };
    match lang {
        Lang::Python => {
            if q == b'`' {
                return None;
            }
            let start = prefix_start(b, i, b"rbuft");
            let prefix = b[start..i].to_ascii_lowercase();
            let raw = prefix.contains(&b'r');
            let fstring = prefix.contains(&b'f');
            let (open, close): (usize, &[u8]) = if triple { (3, &[q; 3]) } else { (1, &[q]) };
            // Python 3.12 may reuse the quote inside a field: `f"{d["id"]}"`.
            let end = fstring
                .then(|| close_quote(i + open, close, triple, Holes::Brace))
                .flatten()
                .or_else(|| close_quote(i + open, close, triple, Holes::None))?;
            Some(lit(start, open, end, open, raw, fstring))
        }
        Lang::TypeScript | Lang::JavaScript if q == b'`' => Some(lit(
            i,
            1,
            close_quote(i + 1, b"`", true, Holes::Dollar)?,
            1,
            false,
            false,
        )),
        Lang::Java | Lang::Kotlin if q == b'"' => {
            let kotlin = lang == Lang::Kotlin;
            let holes = if kotlin { Holes::Dollar } else { Holes::None };
            if triple {
                let mut close = close_quote(i + 3, b"\"\"\"", true, holes)?;
                while b.get(close + 3) == Some(&b'"') {
                    close += 1;
                }
                return Some(lit(i, 3, close, 3, kotlin, false));
            }
            Some(lit(
                i,
                1,
                close_quote(i + 1, b"\"", false, holes)?,
                1,
                false,
                false,
            ))
        }
        Lang::Go if q == b'`' => Some(lit(
            i,
            1,
            close_quote(i + 1, b"`", true, Holes::Raw)?,
            1,
            true,
            false,
        )),
        Lang::Rust if q == b'"' => {
            let mut hashes = 0;
            while i > hashes && b[i - 1 - hashes] == b'#' {
                hashes += 1;
            }
            let start = prefix_start(b, i - hashes, b"rbc");
            if b[start..i - hashes].contains(&b'r') {
                let mut close = vec![b'"'];
                close.resize(hashes + 1, b'#');
                return Some(lit(
                    start,
                    1,
                    close_quote(i + 1, &close, true, Holes::Raw)?,
                    hashes + 1,
                    true,
                    false,
                ));
            }
            Some(lit(
                i,
                1,
                close_quote(i + 1, b"\"", true, Holes::None)?,
                1,
                false,
                false,
            ))
        }
        // Lifetimes (`'a`) and apostrophes in prose are not literals: a char is at most `'\u{10FFFF}'`.
        Lang::Rust | Lang::Go | Lang::Java | Lang::Kotlin if q == b'\'' => {
            let close = close_quote(i + 1, b"'", false, Holes::None)?;
            let body = &b[i + 1..close];
            let is_char = body.first() == Some(&b'\\')
                || std::str::from_utf8(body).is_ok_and(|s| s.chars().count() == 1);
            is_char.then(|| lit(i, 1, close, 1, false, false))
        }
        _ if q == b'`' => None,
        _ => Some(lit(
            i,
            1,
            close_quote(i + 1, &[q], false, Holes::None)?,
            1,
            false,
            false,
        )),
    }
}

/// What a literal may contain besides plain text.
#[derive(Clone, Copy, PartialEq)]
enum Holes {
    None,
    /// `${...}`
    Dollar,
    /// `{...}`, with `{{` as an escape.
    Brace,
    /// No holes and no backslash escapes.
    Raw,
}

/// Literals nested in each other's holes; real code stays far below this.
const MAX_NESTING: usize = 32;

/// Offset of the closing quote, or `None` when the literal never closes (then it is not a literal).
fn close_quote(
    b: &[u8],
    from: usize,
    close: &[u8],
    multi_line: bool,
    holes: Holes,
    depth: usize,
    fuel: &mut usize,
) -> Option<usize> {
    let mut i = from;
    while i < b.len() {
        if b[i..].starts_with(close) {
            return Some(i);
        }
        *fuel = fuel.checked_sub(1)?;
        let next = b.get(i + 1);
        match b[i] {
            b'\\' if holes != Holes::Raw => i += 2,
            b'\n' if !multi_line => return None,
            b'$' if holes == Holes::Dollar && next == Some(&b'{') => {
                i = interpolation_end(b, i + 2, true, depth, fuel)?
            }
            b'{' if holes == Holes::Brace && next == Some(&b'{') => i += 2,
            b'{' if holes == Holes::Brace => {
                i = interpolation_end(b, i + 1, multi_line, depth, fuel)?
            }
            _ => i += 1,
        }
    }
    None
}

/// Offset just after the `}` closing a hole whose content starts at `from`.
fn interpolation_end(
    b: &[u8],
    from: usize,
    multi_line: bool,
    nesting: usize,
    fuel: &mut usize,
) -> Option<usize> {
    let mut depth = 1;
    let mut i = from;
    while i < b.len() {
        *fuel = fuel.checked_sub(1)?;
        match b[i] {
            b'\n' if !multi_line => return None,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            // An inner template that never closes leaves the outer one open too: trying both ways is exponential.
            b'`' if nesting >= MAX_NESTING => return None,
            b'`' => i = close_quote(b, i + 1, b"`", true, Holes::Dollar, nesting + 1, fuel)?,
            q @ (b'"' | b'\'') => {
                if let Some(close) =
                    close_quote(b, i + 1, &[q], false, Holes::None, nesting + 1, fuel)
                {
                    i = close;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// True when the `)` at `close` ends the condition of an `if`, `while` or `for`.
fn closes_condition(b: &[u8], close: usize) -> bool {
    let from = close.saturating_sub(400);
    let mut depth = 0;
    let Some(open) = b[from..=close].iter().rposition(|c| {
        match c {
            b')' => depth += 1,
            b'(' => depth -= 1,
            _ => {}
        }
        depth == 0
    }) else {
        return false;
    };
    let head = &b[from..from + open];
    let head = &head[..head
        .iter()
        .rposition(|c| !c.is_ascii_whitespace())
        .map_or(0, |p| p + 1)];
    let start = head
        .iter()
        .rposition(|c| !is_ident(*c) && *c != b'.')
        .map_or(0, |p| p + 1);
    matches!(&head[start..], b"if" | b"while" | b"for")
}

/// End of a JS regex literal starting at `i`, when `/` is in expression position.
fn js_regex_end(b: &[u8], i: usize) -> Option<usize> {
    let before = b[..i].iter().rposition(|c| !c.is_ascii_whitespace());
    let in_expression = match before {
        None => true,
        Some(p) if b"(,=:[!&|?{};+-*%~^".contains(&b[p]) => true,
        // `x => /re/`, but `</p>` in JSX
        Some(p) if b[p] == b'>' => p > 0 && b[p - 1] == b'=',
        Some(p) if b[p] == b')' => closes_condition(b, p),
        Some(p) => {
            let s = b[..=p]
                .iter()
                .rposition(|c| !is_ident(*c))
                .map_or(0, |x| x + 1);
            matches!(&b[s..=p], b"return" | b"typeof" | b"case" | b"in" | b"of")
        }
    };
    if !in_expression {
        return None;
    }
    let mut in_class = false;
    let mut j = i + 1;
    while j < b.len() && b[j] != b'\n' {
        match b[j] {
            b'\\' => j += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(j + 1),
            _ => {}
        }
        j += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bodies(src: &str, lang: Lang) -> Vec<&str> {
        Lexed::new(src, lang)
            .lits
            .iter()
            .map(|l| &src[l.body_start..l.body_end])
            .collect()
    }

    #[test]
    fn literals_and_comments_per_language() {
        assert_eq!(
            bodies("x = rb'a' + f\"b\" # 'c'\n'''d\n'e'''", Lang::Python),
            ["a", "b", "d\n'e"]
        );
        assert_eq!(
            bodies(
                "const re = /['\"`]/g; // 'no'\nf(`a ${g(`b`, '}')} c`); <p>Don't</p>\n'z'",
                Lang::TypeScript
            ),
            ["a ${g(`b`, '}')} c", "z"]
        );
        assert_eq!(
            bodies(
                "fn f<'a>(x: &'a str) { r#\"q\"q\"#; '\"'; \"m\nn\" }",
                Lang::Rust
            ),
            ["q\"q", "\"", "m\nn"]
        );
        assert_eq!(
            bodies("a := `x\ny` + \"z\" // \"n\"", Lang::Go),
            ["x\ny", "z"]
        );
        assert_eq!(
            bodies("\"\"\"t\n\"q\" \"\"\" '\"' \"${a(\"b\")}\"", Lang::Kotlin),
            ["t\n\"q\" ", "\"", "${a(\"b\")}"]
        );
        assert_eq!(
            bodies(
                "f(x => /'/.test(x)); if (g(s)) /`/.exec(s); a = (b) / 2 + 'c' / d;\n<p>it's</p>",
                Lang::JavaScript
            ),
            ["c"]
        );
        assert_eq!(
            bodies(
                "f\"/a/{d[\"id\"]}/b\" f'{{' f\"{\" 'x'\nf\"\"\"{\n'}'\"\"\"",
                Lang::Python
            ),
            ["/a/{d[\"id\"]}/b", "{{", "{", "x", "{\n'}'"]
        );
        let l = Lexed::new("a /* {é} */ \"{\" }\nb", Lang::Java);
        assert_eq!(l.mask.trim_end(), "a            \" \" }\nb");
        assert_eq!((l.line_of(0), l.line_of(l.code.len() - 1)), (1, 2));
    }

    #[test]
    fn unclosed_and_deeply_nested_literals_stay_linear() {
        let start = std::time::Instant::now();
        for src in [
            "`${".repeat(200),
            "a = `x ${ y`\n".repeat(200),
            "`${".repeat(100_000) + &"}`".repeat(100_000),
            "`\\`".repeat(100_000),
        ] {
            Lexed::new(&src, Lang::TypeScript);
        }
        assert!(start.elapsed().as_secs() < 20);
        assert_eq!(
            bodies("a = `x ${ y`;\nb = 'z'", Lang::TypeScript).last(),
            Some(&"z")
        );
    }
}
