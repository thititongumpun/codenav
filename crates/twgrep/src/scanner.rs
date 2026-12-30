use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ignore::{DirEntry, WalkBuilder, WalkState};

use crate::slots::{feature_path, Hit};
use crate::variants::{Match, Matcher, VariantPattern};

pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

const ALLOWED_EXTS: &[&str] = &[
    "java", "kt", "kts", "py", "ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "vue", "svelte",
    "go", "rs", "rb", "php", "cs", "swift", "scala", "dart", "c", "cc", "cpp", "h", "hpp", "ex", "exs",
    "sql", "prisma", "graphql", "gql", "proto", "yml", "yaml", "json", "jsonc", "toml", "sh",
];

/// Source types that are not searched. Files of these types that name a feature are counted, so
/// that a `?` is not read as "nowhere in the repo".
const NOTED_EXTS: &[&str] = &[
    "xml", "html", "properties", "gradle", "groovy", "tf", "erb", "haml", "slim", "twig", "hbs", "ejs",
    "lua", "pl", "r", "jl", "hs", "clj", "erl", "ml", "fs", "vb", "m", "mm", "zig", "nix",
];

const SKIP_DIRS: &[&str] = &[
    "target",
    "build",
    "node_modules",
    ".git",
    ".codegraph",
    "dist",
    ".next",
    "vendor",
    ".venv",
    "coverage",
    "__pycache__",
];

const SKIP_FILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
];

#[derive(Debug)]
pub struct ScanResult {
    pub hits: Vec<Hit>,
    pub files_scanned: usize,
    pub skipped_files: usize,
    /// Folders skipped by name, those named like a queried feature first. Tool folders
    /// such as `.git` and `__pycache__` are left out.
    pub skipped_dirs: Vec<String>,
    /// Folders with a skipped name that were scanned because a queried feature has that name.
    pub feature_dirs: Vec<String>,
    /// Matches dropped because they were the language's own keyword (`return 1`).
    pub keyword_uses: usize,
    /// Files of an unsupported type that contain a feature name, by extension.
    pub unsearched: BTreeMap<String, usize>,
    pub scan_ms: u64,
}

/// `src/vendor` can be the source of a feature called Vendor.
fn is_feature_dir(name: &str, matcher: &Matcher) -> bool {
    matcher
        .matches(name.as_bytes())
        .iter()
        .any(|m| m.start == 0 && m.end == name.len())
}

fn is_dependency_or_build_output(dir: &Path) -> bool {
    ["modules.txt", "autoload.php", "CACHEDIR.TAG", "classes"]
        .iter()
        .any(|marker| dir.join(marker).exists())
}

fn should_skip_file(name: &str) -> bool {
    SKIP_FILES.contains(&name)
}

fn lower_ext(path: &Path) -> String {
    let ext = path.extension().and_then(|e| e.to_str());
    ext.unwrap_or("").to_ascii_lowercase()
}

struct SharedTotals {
    hits: Vec<Hit>,
    files_scanned: usize,
    skipped_files: usize,
    keyword_uses: usize,
    unsearched: BTreeMap<String, usize>,
}

struct WorkerState {
    totals: Arc<Mutex<SharedTotals>>,
    hits: Vec<Hit>,
    files_scanned: usize,
    skipped_files: usize,
    keyword_uses: usize,
    unsearched: BTreeMap<String, usize>,
    masked: Vec<u8>,
}

impl Drop for WorkerState {
    fn drop(&mut self) {
        if let Ok(mut totals) = self.totals.lock() {
            totals.hits.append(&mut self.hits);
            totals.files_scanned += self.files_scanned;
            totals.skipped_files += self.skipped_files;
            totals.keyword_uses += self.keyword_uses;
            for (ext, n) in std::mem::take(&mut self.unsearched) {
                *totals.unsearched.entry(ext).or_insert(0) += n;
            }
        }
    }
}

/// Scan `root` in parallel across all configured extensions using `ignore` + `aho-corasick`.
/// Comments are masked to spaces (preserving byte offsets and line numbers) before matching,
/// while hit snippets are pulled from the original unmasked lines.
pub fn scan_repo(root: &Path, patterns: &[VariantPattern]) -> Result<ScanResult, String> {
    scan(root, patterns, true)
}

/// Without `snippets` every hit has an empty snippet, never the unmasked line.
pub fn scan(root: &Path, patterns: &[VariantPattern], snippets: bool) -> Result<ScanResult, String> {
    let start = Instant::now();

    if !root.exists() {
        return Err(format!("root path does not exist: {}", root.display()));
    }
    if !root.is_dir() {
        return Err(format!("root path is not a directory: {}", root.display()));
    }

    if patterns.is_empty() {
        return Ok(ScanResult {
            hits: Vec::new(),
            files_scanned: 0,
            skipped_files: 0,
            skipped_dirs: Vec::new(),
            feature_dirs: Vec::new(),
            keyword_uses: 0,
            unsearched: BTreeMap::new(),
            scan_ms: 0,
        });
    }

    let matcher = Arc::new(Matcher::new(patterns)?);
    let root_arc = Arc::new(root.to_path_buf());
    let totals = Arc::new(Mutex::new(SharedTotals {
        hits: Vec::new(),
        files_scanned: 0,
        skipped_files: 0,
        keyword_uses: 0,
        unsearched: BTreeMap::new(),
    }));
    let noted_dirs = Arc::new(Mutex::new(Vec::new()));

    let walker = WalkBuilder::new(root)
        .standard_filters(true)
        .hidden(false)
        .filter_entry({
            let matcher = Arc::clone(&matcher);
            let root = Arc::clone(&root_arc);
            let noted_dirs = Arc::clone(&noted_dirs);
            move |entry| {
                if entry.depth() == 0 || !entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    return true;
                }
                let name = entry.file_name().to_str().unwrap_or("");
                if !SKIP_DIRS.contains(&name) {
                    return true;
                }
                let is_feature = is_feature_dir(name, &matcher);
                let scanned = is_feature && !is_dependency_or_build_output(entry.path());
                if !name.starts_with(['.', '_']) {
                    if let Ok(mut dirs) = noted_dirs.lock() {
                        dirs.push((scanned, !is_feature, relative(entry.path(), &root)));
                    }
                }
                scanned
            }
        })
        .build_parallel();

    walker.run(|| {
        let matcher = Arc::clone(&matcher);
        let root_arc = Arc::clone(&root_arc);
        let mut state = WorkerState {
            totals: Arc::clone(&totals),
            hits: Vec::new(),
            files_scanned: 0,
            skipped_files: 0,
            keyword_uses: 0,
            unsearched: BTreeMap::new(),
            masked: Vec::new(),
        };

        Box::new(move |entry_res| {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => return WalkState::Continue,
            };
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                return WalkState::Continue;
            }
            let file_name = entry.file_name().to_str().unwrap_or("");
            if should_skip_file(file_name) {
                return WalkState::Continue;
            }
            let path = entry.path();
            let ext = lower_ext(path);
            if !ALLOWED_EXTS.contains(&ext.as_str()) {
                let small = || entry.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES);
                if NOTED_EXTS.contains(&ext.as_str())
                    && small()
                    && fs::read(path).is_ok_and(|c| !matcher.matches(&c).is_empty())
                {
                    *state.unsearched.entry(ext).or_insert(0) += 1;
                }
                return WalkState::Continue;
            }

            let rel_path = relative(path, &root_arc);
            let (_, owners) = feature_path(&rel_path, &matcher);
            let first_hit = state.hits.len();
            scan_content(&mut state, &entry, &rel_path, &ext, &matcher, snippets);
            for m in owners {
                if state.hits[first_hit..].iter().all(|h| h.feature != m.variant.feature) {
                    state.hits.push(Hit {
                        file: rel_path.clone(),
                        line: 1,
                        feature: m.variant.feature.clone(),
                        matched_text: rel_path[m.start..m.end].to_string(),
                        pattern: m.variant.pattern.clone(),
                        snippet: String::new(),
                        path_match: true,
                    });
                }
            }

            WalkState::Continue
        })
    });

    let mut totals = totals
        .lock()
        .map_err(|_| "scanner mutex poisoned".to_string())?;
    let mut hits = std::mem::take(&mut totals.hits);
    hits.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.feature.cmp(&b.feature))
    });

    let mut noted_dirs = noted_dirs
        .lock()
        .map_err(|_| "scanner mutex poisoned".to_string())?;
    noted_dirs.sort_by_key(|(_, other, dir)| (*other, dir.matches('/').count(), dir.clone()));
    let (scanned, skipped): (Vec<_>, Vec<_>) = noted_dirs.drain(..).partition(|(scanned, ..)| *scanned);

    Ok(ScanResult {
        hits,
        files_scanned: totals.files_scanned,
        skipped_files: totals.skipped_files,
        skipped_dirs: skipped.into_iter().map(|(.., dir)| dir).collect(),
        feature_dirs: scanned.into_iter().map(|(.., dir)| dir).collect(),
        keyword_uses: totals.keyword_uses,
        unsearched: std::mem::take(&mut totals.unsearched),
        scan_ms: start.elapsed().as_millis() as u64,
    })
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn scan_content(
    state: &mut WorkerState,
    entry: &DirEntry,
    rel_path: &str,
    ext: &str,
    matcher: &Matcher,
    snippets: bool,
) {
    let path = entry.path();
    let content = match entry.metadata() {
        Ok(meta) if meta.len() <= MAX_FILE_BYTES => fs::read(path).ok(),
        _ => None,
    };
    let Some(content) = content else {
        state.skipped_files += 1;
        return;
    };
    state.files_scanned += 1;

    // Fast pre-check before copying/masking or splitting lines (masking only removes hits).
    if !matcher.is_candidate(&content) {
        return;
    }

    let style = comment_style_for_ext(ext);
    let search_buf: &[u8] = if style == CommentStyle::None {
        &content
    } else {
        state.masked.clear();
        state.masked.extend_from_slice(&content);
        mask_comments(&mut state.masked, style);
        &state.masked
    };

    let mut mask = None;
    for (idx, (raw_line, masked_line)) in content
        .split(|&b| b == b'\n')
        .zip(search_buf.split(|&b| b == b'\n'))
        .enumerate()
    {
        let raw_trimmed = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let masked_trimmed = masked_line.strip_suffix(b"\r").unwrap_or(masked_line);
        // Keep the longest match per feature on each line, the leftmost if equal.
        let mut best_by_feature: BTreeMap<&str, Match> = BTreeMap::new();
        let mut last_keyword = None;
        for m in matcher.matches(masked_trimmed) {
            if is_keyword_use(masked_trimmed, m.start, m.end, ext) {
                // Several variants of one feature can match the same word
                let used = Some((m.start, &m.variant.feature));
                state.keyword_uses += usize::from(last_keyword != used);
                last_keyword = used;
                continue;
            }
            let rank = |m: &Match| (m.end - m.start, std::cmp::Reverse(m.start));
            let best = best_by_feature.entry(&m.variant.feature).or_insert(m);
            let spelled_exactly = m.variant.pattern.as_bytes() == &masked_trimmed[m.start..m.end];
            if rank(&m) > rank(best) || (rank(&m) == rank(best) && spelled_exactly) {
                *best = m;
            }
        }
        if best_by_feature.is_empty() {
            continue;
        }

        let snippet = if snippets {
            // Mask before cutting: half a secret is harder to recognise
            let mask = mask.get_or_insert_with(|| {
                redact::FileMask::new(rel_path, &String::from_utf8_lossy(&content))
            });
            truncate_snippet(&mask.line(idx, &String::from_utf8_lossy(raw_trimmed)), 120)
        } else {
            String::new()
        };
        for m in best_by_feature.into_values() {
            state.hits.push(Hit {
                file: rel_path.to_string(),
                line: idx + 1,
                feature: m.variant.feature.clone(),
                matched_text: String::from_utf8_lossy(&raw_trimmed[m.start..m.end]).to_string(),
                pattern: m.variant.pattern.clone(),
                snippet: snippet.clone(),
                path_match: false,
            });
        }
    }
}

/// Reserved words that a one-word feature (`Return`, `Import`, `Order` in SQL) can collide with.
fn keywords_for_ext(ext: &str) -> &'static [&'static str] {
    match ext {
        _ if is_js(ext) => &[
            "await", "break", "case", "catch", "class", "const", "continue", "debugger", "default",
            "delete", "else", "enum", "export", "extends", "finally", "function", "implements",
            "import", "instanceof", "interface", "private", "protected", "public", "return",
            "static", "super", "switch", "throw", "typeof", "void", "while", "with", "yield",
        ],
        "java" => &[
            "abstract", "assert", "break", "case", "catch", "class", "continue", "default", "else",
            "enum", "extends", "final", "finally", "implements", "import", "instanceof",
            "interface", "native", "package", "private", "protected", "public", "return", "static",
            "super", "switch", "synchronized", "throw", "throws", "transient", "void", "volatile",
            "while",
        ],
        "kt" | "kts" => &[
            "break", "class", "continue", "else", "import", "interface", "object", "package",
            "return", "super", "throw", "typealias", "when", "while",
        ],
        "py" => &[
            "assert", "async", "await", "break", "class", "continue", "elif", "else", "except",
            "finally", "from", "global", "import", "lambda", "nonlocal", "pass", "raise", "return",
            "while", "with", "yield",
        ],
        "go" => &[
            "break", "case", "chan", "const", "continue", "default", "defer", "else", "func",
            "goto", "import", "interface", "package", "range", "return", "select", "struct",
            "switch", "type",
        ],
        "rs" => &[
            "async", "await", "break", "const", "continue", "crate", "else", "enum", "extern",
            "impl", "loop", "match", "move", "return", "static", "struct", "super", "trait",
            "type", "unsafe", "where", "while",
        ],
        "sh" => &["case", "else", "export", "function", "return", "select", "then", "until", "while"],
        "sql" => &[
            "alter", "create", "default", "delete", "drop", "execute", "from", "function", "grant",
            "group", "index", "insert", "into", "join", "order", "return", "returning", "returns",
            "revoke", "select", "table", "trigger", "union", "update", "values", "view", "where",
            "with",
        ],
        "rb" | "ex" | "exs" => &[
            "begin", "break", "case", "class", "defmodule", "else", "elsif", "import", "module",
            "raise", "redo", "require", "rescue", "retry", "return", "super", "unless", "until",
            "when", "while", "yield",
        ],
        "php" | "cs" | "swift" | "scala" | "dart" | "c" | "cc" | "cpp" | "h" | "hpp" => &[
            "abstract", "await", "break", "case", "catch", "class", "const", "continue", "default",
            "defer", "delete", "else", "enum", "extends", "extension", "final", "finally", "foreach",
            "func", "function", "guard", "implements", "import", "include", "interface", "internal",
            "namespace", "override", "package", "private", "protected", "protocol", "public",
            "repeat", "require", "return", "static", "struct", "super", "switch", "template",
            "throw", "throws", "trait", "typedef", "union", "using", "virtual", "void", "while",
            "yield",
        ],
        _ => &[],
    }
}

/// Reserved words that a name of two or three letters (`New`, `Add` in SQL) can collide with. They
/// are no part of `keywords_for_ext`, whose words may stand before a leading keyword: `def import`.
fn short_keywords_for_ext(ext: &str) -> &'static [&'static str] {
    match ext {
        _ if is_js(ext) => &["as", "do", "for", "if", "in", "let", "new", "of", "try", "var"],
        "kt" | "kts" => &["as", "do", "for", "fun", "if", "in", "is", "try", "val", "var"],
        "py" => &["and", "as", "def", "del", "for", "if", "in", "is", "not", "or", "try"],
        "go" => &["for", "go", "if", "map", "var"],
        "rs" => &["as", "dyn", "fn", "for", "if", "in", "let", "mod", "mut", "pub", "ref", "use"],
        "sh" => &["do", "for", "if", "in"],
        "sql" => &[
            "add", "all", "and", "any", "as", "asc", "by", "end", "for", "if", "in", "is", "key", "not",
            "on", "or", "set", "top",
        ],
        "rb" | "ex" | "exs" => &["and", "def", "do", "end", "for", "if", "in", "not", "or"],
        "java" | "php" | "cs" | "swift" | "scala" | "dart" | "c" | "cc" | "cpp" | "h" | "hpp" => {
            &["as", "do", "for", "if", "int", "new", "try", "use", "var"]
        }
        _ => &[],
    }
}

/// Keywords that start a statement or an expression, so a plain word never stands before them:
/// `app export --all`, `<li>Start a return</li>` and `fun import()` use the word as a name.
const LEADING_KEYWORDS: &[&str] = &[
    "assert", "break", "case", "continue", "default", "defer", "delete", "export", "function", "guard",
    "import", "include", "match", "package", "pass", "raise", "repeat", "require", "retry", "return",
    "select", "switch", "throw", "until", "while", "yield",
];

fn is_js(ext: &str) -> bool {
    matches!(ext, "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs" | "vue" | "svelte")
}

/// True for the language's own `return`, `import` and so on, which say nothing about a feature.
/// Names that merely contain or reuse the word (`'/return'`, `return_url`, `{ return: x }`,
/// a TS method `delete(id)`) are not keyword uses.
fn is_keyword_use(line: &[u8], start: usize, end: usize, ext: &str) -> bool {
    let is_js = is_js(ext);
    let text = &line[start..end];
    let keywords = keywords_for_ext(ext);
    let Some(word) = keywords.iter().chain(short_keywords_for_ext(ext)).find(|k| {
        k.as_bytes() == text || (ext == "sql" && k.as_bytes().eq_ignore_ascii_case(text))
    }) else {
        return false;
    };
    if start > 0 && b"_-./'\"`#$".contains(&line[start - 1]) {
        return false;
    }
    // T-SQL `[Order]`, and words of a SQL string: `VALUES ('view order')`
    let quotes = || line[..start].iter().filter(|b| **b == b'\'').count();
    if (line[..start].ends_with(b"[") && line.get(end) == Some(&b']'))
        || (ext == "sql" && quotes() % 2 == 1)
    {
        return false;
    }
    if LEADING_KEYWORDS.contains(word) && ext != "sql" {
        let before = line[..start].iter().rposition(|b| !b.is_ascii_whitespace());
        let before = &line[..before.map_or(0, |i| i + 1)];
        let word_start = before.iter().rposition(|b| !is_ident_byte(*b));
        let prev = &before[word_start.map_or(0, |i| i + 1)..];
        let leads = |k: &&str| k.as_bytes() == prev;
        let from_import = *word == "import" && before.windows(5).any(|w| w == b"from ");
        if prev.first().is_some_and(u8::is_ascii_alphabetic)
            && !keywords.iter().any(leads)
            && !["and", "async", "do", "for", "if", "in", "not", "of", "or", "then"].iter().any(leads)
            && !from_import
        {
            return false;
        }
    }
    match line.get(end) {
        Some(b) if b.is_ascii_alphanumeric() => false,
        Some(b'<') if line.get(end + 1) == Some(&b'/') => false,
        Some(b'<') if is_js && ["delete", "export", "default", "import"].contains(word) => false,
        Some(b'_' | b',') => false,
        Some(b'-') => !line.get(end + 1).is_some_and(u8::is_ascii_alphabetic),
        Some(b':') => ["default", "else", "finally", "try"].contains(word),
        Some(b'?') if is_js => false,
        Some(b'(') if is_js => match *word {
            "delete" | "export" | "default" => false,
            "import" => line.get(end + 1).is_some_and(|b| b"'\"`".contains(b)),
            _ => true,
        },
        _ => true,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommentStyle {
    None,
    CStyle(CStyleOpts),
    Hash(HashStyle),
    Sql,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CStyleOpts {
    nested_block: bool,
    single_quote: bool,
    backtick: bool,
    backtick_escapes: bool,
    triple_double: bool,
    triple_double_escapes: bool,
    rust_raw_and_lifetimes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HashStyle {
    Python,
    Yaml,
    Toml,
    Shell,
}

fn comment_style_for_ext(ext: &str) -> CommentStyle {
    match ext {
        "java" => CommentStyle::CStyle(CStyleOpts {
            nested_block: false,
            single_quote: true,
            backtick: false,
            backtick_escapes: false,
            triple_double: true,
            triple_double_escapes: true,
            rust_raw_and_lifetimes: false,
        }),
        "kt" | "kts" => CommentStyle::CStyle(CStyleOpts {
            nested_block: true,
            single_quote: true,
            backtick: false,
            backtick_escapes: false,
            triple_double: true,
            triple_double_escapes: false,
            rust_raw_and_lifetimes: false,
        }),
        _ if is_js(ext) => CommentStyle::CStyle(CStyleOpts {
            nested_block: false,
            single_quote: true,
            backtick: true,
            backtick_escapes: true,
            triple_double: false,
            triple_double_escapes: false,
            rust_raw_and_lifetimes: false,
        }),
        "go" => CommentStyle::CStyle(CStyleOpts {
            nested_block: false,
            single_quote: true,
            backtick: true,
            backtick_escapes: false,
            triple_double: false,
            triple_double_escapes: false,
            rust_raw_and_lifetimes: false,
        }),
        "rs" => CommentStyle::CStyle(CStyleOpts {
            nested_block: true,
            single_quote: true,
            backtick: false,
            backtick_escapes: false,
            triple_double: false,
            triple_double_escapes: false,
            rust_raw_and_lifetimes: true,
        }),
        // shortcut: PHP `#` comments and C# `@"\"` strings are read as code; add them if they show up
        "php" | "cs" | "swift" | "scala" | "dart" | "c" | "cc" | "cpp" | "h" | "hpp" | "proto" | "prisma" => {
            CommentStyle::CStyle(CStyleOpts {
                nested_block: matches!(ext, "swift" | "scala" | "dart"),
                single_quote: true,
                backtick: false,
                backtick_escapes: false,
                triple_double: matches!(ext, "cs" | "swift" | "scala" | "dart"),
                triple_double_escapes: true,
                rust_raw_and_lifetimes: false,
            })
        }
        "jsonc" => CommentStyle::CStyle(CStyleOpts {
            nested_block: false,
            single_quote: false,
            backtick: false,
            backtick_escapes: false,
            triple_double: false,
            triple_double_escapes: false,
            rust_raw_and_lifetimes: false,
        }),
        "py" => CommentStyle::Hash(HashStyle::Python),
        "yml" | "yaml" => CommentStyle::Hash(HashStyle::Yaml),
        "toml" | "rb" | "ex" | "exs" | "graphql" | "gql" => CommentStyle::Hash(HashStyle::Toml),
        "sh" => CommentStyle::Hash(HashStyle::Shell),
        "sql" => CommentStyle::Sql,
        _ => CommentStyle::None,
    }
}

/// Mask comments in-place with ASCII spaces while preserving `\n`, `\r`, and exact byte length.
fn mask_comments(bytes: &mut [u8], style: CommentStyle) {
    match style {
        CommentStyle::None => {}
        CommentStyle::CStyle(opts) => mask_c_style(bytes, opts),
        CommentStyle::Hash(hash_style) => mask_hash_style(bytes, hash_style),
        CommentStyle::Sql => mask_sql(bytes),
    }
}

#[inline]
fn mask_range(bytes: &mut [u8], start: usize, end: usize) {
    for b in &mut bytes[start..end] {
        if *b != b'\n' && *b != b'\r' {
            *b = b' ';
        }
    }
}

#[inline]
fn find_line_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
        i += 1;
    }
    i
}

#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_quoted_escaped(
    bytes: &[u8],
    start: usize,
    quote: u8,
    allow_escape: bool,
    stop_on_newline: bool,
) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if allow_escape && b == b'\\' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
            } else {
                i = (i + 2).min(bytes.len());
            }
            continue;
        }
        if b == quote {
            return i + 1;
        }
        if stop_on_newline && b == b'\n' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_quoted_doubled(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_triple_quoted(bytes: &[u8], start: usize, quote: u8, allow_escape: bool) -> usize {
    let delim = [quote, quote, quote];
    let mut i = start + 3;
    while i < bytes.len() {
        if allow_escape && bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i..].starts_with(&delim) {
            let mut end = i + 3;
            // Kotlin raw strings like `"""foo""""` close on the trailing run of quotes.
            if !allow_escape {
                while end < bytes.len() && bytes[end] == quote {
                    end += 1;
                }
            }
            return end;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_rust_raw_string(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && is_ident_byte(bytes[start - 1]) {
        return None;
    }
    let mut i = start;
    match bytes.get(i)? {
        b'r' => i += 1,
        b'b' | b'c' if bytes.get(i + 1) == Some(&b'r') => i += 2,
        _ => return None,
    }
    let mut hashes = 0usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

#[inline]
fn utf8_char_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else {
        4
    }
}

fn skip_rust_char_or_lifetime(bytes: &[u8], start: usize) -> usize {
    let next = match bytes.get(start + 1) {
        Some(&b) => b,
        None => return start + 1,
    };
    if next == b'\\' {
        let mut i = (start + 3).min(bytes.len());
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => return i + 1,
                b'\n' => return start + 1,
                _ => i += 1,
            }
        }
        return start + 1;
    }
    let close_idx = start + 1 + utf8_char_len(next);
    if bytes.get(close_idx) == Some(&b'\'') {
        close_idx + 1
    } else {
        start + 1
    }
}

fn mask_block_comment(bytes: &mut [u8], start: usize, nested: bool) -> usize {
    let mut i = start + 2;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if nested && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    mask_range(bytes, start, i);
    i
}

fn mask_c_style(bytes: &mut [u8], opts: CStyleOpts) {
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // shortcut: `\/\/` only occurs in a regex literal, where it is not a comment. Quotes and
        // `[/*]` in a regex are still misread; track regex literals if that shows up.
        if b == b'/' && i > 0 && bytes[i - 1] == b'\\' {
            i += 1;
            continue;
        }
        if b == b'/' {
            match bytes.get(i + 1) {
                Some(&b'/') => {
                    let end = find_line_end(bytes, i + 2);
                    mask_range(bytes, i, end);
                    i = end;
                    continue;
                }
                Some(&b'*') => {
                    i = mask_block_comment(bytes, i, opts.nested_block);
                    continue;
                }
                _ => {}
            }
        } else if opts.rust_raw_and_lifetimes && (b == b'r' || b == b'b' || b == b'c') {
            if let Some(end) = skip_rust_raw_string(bytes, i) {
                i = end;
                continue;
            }
        } else if b == b'"' {
            if opts.triple_double && bytes[i..].starts_with(b"\"\"\"") {
                i = skip_triple_quoted(bytes, i, b'"', opts.triple_double_escapes);
            } else {
                // Rust allows raw newlines inside normal double-quoted strings.
                let stop_on_newline = !opts.rust_raw_and_lifetimes;
                i = skip_quoted_escaped(bytes, i, b'"', true, stop_on_newline);
            }
            continue;
        } else if b == b'\'' && opts.single_quote {
            if opts.rust_raw_and_lifetimes {
                i = skip_rust_char_or_lifetime(bytes, i);
            } else {
                i = skip_quoted_escaped(bytes, i, b'\'', true, true);
            }
            continue;
        } else if b == b'`' && opts.backtick {
            i = skip_quoted_escaped(bytes, i, b'`', opts.backtick_escapes, false);
            continue;
        }
        i += 1;
    }
}

/// If `bytes[line_start..quote_pos]` consists only of horizontal whitespace plus an optional
/// Python string prefix (`r`, `u`, `f`, `b`, `rf`, `fr`, `rb`, `br`, case-insensitive), return
/// the byte index where the prefix (or quote) begins.
fn python_standalone_prefix_start(bytes: &[u8], line_start: usize, quote_pos: usize) -> Option<usize> {
    let mut p = line_start;
    while p < quote_pos && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let rest = &bytes[p..quote_pos];
    if rest.is_empty() {
        return Some(p);
    }
    if rest.len() <= 2 && rest.iter().all(|c| matches!(c.to_ascii_lowercase(), b'r' | b'u' | b'f' | b'b')) {
        return Some(p);
    }
    None
}

fn next_non_hspace_byte(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    bytes.get(i).copied()
}

fn mask_hash_style(bytes: &mut [u8], style: HashStyle) {
    let mut i = 0usize;
    let mut line_start = 0usize;
    let mut prev_sig_byte: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line_start = i + 1;
            i += 1;
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }

        if style == HashStyle::Shell && b == b'\\' {
            i = (i + 2).min(bytes.len());
            prev_sig_byte = Some(b'\\');
            continue;
        }

        if b == b'#' {
            let is_comment = match style {
                HashStyle::Python | HashStyle::Toml => true,
                HashStyle::Yaml => i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r'),
                HashStyle::Shell => {
                    i == 0
                        || matches!(
                            bytes[i - 1],
                            b' ' | b'\t' | b'\n' | b'\r' | b';' | b'(' | b'|' | b'&'
                        )
                }
            };
            if is_comment {
                let end = find_line_end(bytes, i + 1);
                mask_range(bytes, i, end);
                i = end;
                continue;
            }
        } else if b == b'"' || b == b'\'' {
            if style == HashStyle::Yaml && i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
                // Avoid treating apostrophes in unquoted YAML scalars (e.g. `Don't`) as strings.
                prev_sig_byte = Some(b);
                i += 1;
                continue;
            }

            let is_triple = (b == b'"' && bytes[i..].starts_with(b"\"\"\""))
                || (b == b'\'' && bytes[i..].starts_with(b"'''"));

            if is_triple && matches!(style, HashStyle::Python | HashStyle::Toml) {
                let allow_escape = style == HashStyle::Python || b == b'"';
                let end = skip_triple_quoted(bytes, i, b, allow_escape);
                if style == HashStyle::Python {
                    let prev_allows = !matches!(
                        prev_sig_byte,
                        Some(
                            b'=' | b'('
                                | b'['
                                | b'{'
                                | b','
                                | b'+'
                                | b'-'
                                | b'*'
                                | b'/'
                                | b'\\'
                                | b'%'
                                | b'&'
                                | b'|'
                                | b'^'
                        )
                    );
                    let next_allows = matches!(
                        next_non_hspace_byte(bytes, end),
                        None | Some(b'\n' | b'\r' | b'#' | b';')
                    );
                    if let Some(mask_start) = python_standalone_prefix_start(bytes, line_start, i) {
                        if prev_allows && next_allows {
                            mask_range(bytes, mask_start, end);
                            i = end;
                            continue;
                        }
                    }
                }
                prev_sig_byte = Some(b);
                i = end;
                continue;
            }

            let end = match style {
                HashStyle::Python => skip_quoted_escaped(bytes, i, b, true, true),
                HashStyle::Yaml => {
                    if b == b'\'' {
                        skip_quoted_doubled(bytes, i, b'\'')
                    } else {
                        skip_quoted_escaped(bytes, i, b'"', true, false)
                    }
                }
                HashStyle::Toml => skip_quoted_escaped(bytes, i, b, b == b'"', true),
                HashStyle::Shell => skip_quoted_escaped(bytes, i, b, b == b'"', false),
            };
            prev_sig_byte = Some(b);
            i = end;
            continue;
        }

        prev_sig_byte = Some(b);
        i += 1;
    }
}

fn mask_sql(bytes: &mut [u8]) {
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let end = find_line_end(bytes, i + 2);
            mask_range(bytes, i, end);
            i = end;
            continue;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = mask_block_comment(bytes, i, false);
            continue;
        } else if b == b'\'' || b == b'"' {
            i = skip_quoted_doubled(bytes, i, b);
            continue;
        }
        i += 1;
    }
}

fn truncate_snippet(line: &str, max_chars: usize) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        s.push_str("...");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask_str(src: &str, ext: &str) -> String {
        let mut buf = src.as_bytes().to_vec();
        let style = comment_style_for_ext(ext);
        mask_comments(&mut buf, style);
        assert_eq!(buf.len(), src.len(), "byte length must be preserved");
        assert_eq!(
            buf.iter().filter(|&&b| b == b'\n').count(),
            src.bytes().filter(|&b| b == b'\n').count(),
            "line count must be preserved"
        );
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn masks_c_style_comments_and_preserves_strings_and_offsets() {
        let java = "String u = \"http://x.dev\"; // TODO: checkReturnOrder\n/* ReturnOrder\n   block */\nvoid checkCreateOrder() {}\n";
        let out = mask_str(java, "java");
        assert!(out.contains("\"http://x.dev\""));
        assert!(!out.contains("checkReturnOrder"));
        assert!(!out.contains("ReturnOrder"));
        assert!(out.contains("checkCreateOrder"));
        assert_eq!(out.lines().nth(3).unwrap(), "void checkCreateOrder() {}");

        let ts = "const s = `/* not comment ${returnOrder} */`; // returnOrder\n";
        let out_ts = mask_str(ts, "ts");
        assert!(out_ts.contains("${returnOrder}"));
        assert_eq!(out_ts.matches("returnOrder").count(), 1);

        let go = "s := `// keepReturnOrder`\n/* dropReturnOrder */\n";
        let out_go = mask_str(go, "go");
        assert!(out_go.contains("keepReturnOrder"));
        assert!(!out_go.contains("dropReturnOrder"));

        let rs = "fn f<'a>(x: &'a str) -> char { let s = r#\"// keep\"#; 'a' } // dropReturnOrder\n/* outer /* nested */ still comment */\nfn real() {}\n";
        let out_rs = mask_str(rs, "rs");
        assert!(out_rs.contains("r#\"// keep\"#"));
        assert!(!out_rs.contains("dropReturnOrder"));
        assert!(!out_rs.contains("still comment"));
        assert!(out_rs.contains("fn real() {}"));

        let jsonc = "{\n  \"url\": \"https://a//b\", // returnOrder\n  /* returnOrder */\n  \"ok\": true\n}\n";
        let out_jsonc = mask_str(jsonc, "jsonc");
        assert!(out_jsonc.contains("\"https://a//b\""));
        assert!(!out_jsonc.contains("returnOrder"));
        assert!(out_jsonc.contains("\"ok\": true"));

        let kt = "val r = \"\"\"http://keep\"\"\" // returnOrder\n/* a /* b */ c returnOrder */\n";
        let out_kt = mask_str(kt, "kt");
        assert!(out_kt.contains("http://keep"));
        assert!(!out_kt.contains("returnOrder"));
    }

    #[test]
    fn masks_hash_comments_and_python_docstrings_safely() {
        let py = "def f():\n    \"\"\"\n    TODO: implement return_order\n    \"\"\"\n    sql = \"\"\"SELECT return_order FROM orders # keep\"\"\"\n    # Intentionally missing return_order test\n    return sql\n";
        let out_py = mask_str(py, "py");
        assert_eq!(out_py.matches("return_order").count(), 1);
        assert!(out_py.contains("SELECT return_order FROM orders # keep"));
        assert!(!out_py.contains("TODO:"));
        assert!(!out_py.contains("Intentionally missing"));

        let yml = "note: Don't break\ntag: a#b # return_order\n  - orders.created.v1\n";
        let out_yml = mask_str(yml, "yml");
        assert!(out_yml.contains("a#b"));
        assert!(!out_yml.contains("return_order"));
        assert!(out_yml.contains("orders.created.v1"));

        let toml = "k = \"# keep\"\n# drop_return_order\n";
        let out_toml = mask_str(toml, "toml");
        assert!(out_toml.contains("\"# keep\""));
        assert!(!out_toml.contains("drop_return_order"));

        let sh = "echo foo#bar $# # drop_return_order\n";
        let out_sh = mask_str(sh, "sh");
        assert!(out_sh.contains("foo#bar"));
        assert!(!out_sh.contains("drop_return_order"));
    }

    #[test]
    fn masks_sql_comments_and_preserves_strings() {
        let sql = "SELECT '-- keep_return_order', 'it''s fine' -- drop_return_order\n/* also drop_return_order\n   line 2 */\nFROM orders;\n";
        let out = mask_str(sql, "sql");
        assert!(out.contains("keep_return_order"));
        assert!(!out.contains("drop_return_order"));
        assert!(out.contains("FROM orders;"));
    }

    #[test]
    fn allowed_exts_match_comment_masker() {
        for &ext in ALLOWED_EXTS {
            if ext == "json" {
                assert_eq!(comment_style_for_ext(ext), CommentStyle::None);
            } else {
                assert_ne!(
                    comment_style_for_ext(ext),
                    CommentStyle::None,
                    "extension `{ext}` should have a comment masker"
                );
            }
        }
    }

    #[test]
    fn overlapping_matches_keep_valid_boundary_and_shared_features() {
        use crate::variants::PatternKind;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("twgrep-overlap-test-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("orders.ts"),
            "export const fooBarOrders = 1;\nexport const shared_token = 2;\n",
        )
        .unwrap();

        // Longer pattern `fooBarOrders` fails boundary check on `fooBarOrdersX` only if extended;
        // here `fooBarOrder` vs `fooBar` tests non-shadowing, and two features share `shared_token`.
        fs::write(
            dir.join("shadow.ts"),
            "export const alphaBetaExtra = 1;\nexport const shared_token = 2;\n",
        )
        .unwrap();

        let patterns = vec![
            VariantPattern {
                feature: "AlphaBeta".to_string(),
                pattern: "alphaBeta".to_string(),
                kind: PatternKind::PascalOrCamel,
            },
            VariantPattern {
                feature: "AlphaBetaExtraLong".to_string(),
                pattern: "alphaBetaExtra".to_string(),
                kind: PatternKind::PascalOrCamel,
            },
            VariantPattern {
                feature: "FeatOne".to_string(),
                pattern: "shared_token".to_string(),
                kind: PatternKind::Delimited,
            },
            VariantPattern {
                feature: "FeatTwo".to_string(),
                pattern: "shared_token".to_string(),
                kind: PatternKind::Delimited,
            },
        ];

        // Use a case where longer pattern fails boundary (`alphaBetaExtra` followed by `x`)
        fs::write(
            dir.join("shadow2.ts"),
            "export const alphaBetaExtra_x = 1;\n",
        )
        .unwrap();
        // Better: `alphaBeta` followed by `X` (valid) inside `alphaBetaXy` (invalid for `alphaBetaX`).
        fs::write(
            dir.join("shadow3.ts"),
            "export const alphaBetaXy = 1;\n",
        )
        .unwrap();
        let mut patterns2 = patterns;
        patterns2.push(VariantPattern {
            feature: "ShadowLong".to_string(),
            pattern: "alphaBetaX".to_string(),
            kind: PatternKind::PascalOrCamel,
        });

        let res = scan_repo(&dir, &patterns2).unwrap();
        let shadow3_feats: Vec<&str> = res
            .hits
            .iter()
            .filter(|h| h.file == "shadow3.ts")
            .map(|h| h.feature.as_str())
            .collect();
        assert_eq!(shadow3_feats, vec!["AlphaBeta"]);

        let shared_feats: Vec<&str> = res
            .hits
            .iter()
            .filter(|h| h.file == "orders.ts" && h.line == 2)
            .map(|h| h.feature.as_str())
            .collect();
        assert_eq!(shared_feats, vec!["FeatOne", "FeatTwo"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_oversized_files_and_lockfiles_and_noise_dirs() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("twgrep-skip-test-{nanos}"));
        fs::create_dir_all(dir.join("dist")).unwrap();
        fs::create_dir_all(dir.join(".next")).unwrap();
        fs::create_dir_all(dir.join("vendor")).unwrap();
        fs::create_dir_all(dir.join(".venv")).unwrap();
        fs::create_dir_all(dir.join("coverage")).unwrap();
        fs::create_dir_all(dir.join("__pycache__")).unwrap();

        fs::write(dir.join("good.js"), "function createOrder() {}\n").unwrap();
        fs::write(dir.join("package-lock.json"), "{\"createOrder\": 1}\n").unwrap();
        fs::write(dir.join("dist/bundle.js"), "function createOrder() {}\n").unwrap();
        fs::write(dir.join(".next/app.js"), "function createOrder() {}\n").unwrap();
        fs::write(dir.join("vendor/lib.go"), "func createOrder() {}\n").unwrap();
        fs::write(dir.join(".venv/mod.py"), "def createOrder(): pass\n").unwrap();
        fs::write(dir.join("coverage/lcov.js"), "function createOrder() {}\n").unwrap();
        fs::write(dir.join("__pycache__/a.py"), "def createOrder(): pass\n").unwrap();

        // Create an oversized file (> MAX_FILE_BYTES)
        let big = "x".repeat((MAX_FILE_BYTES as usize) + 16);
        fs::write(dir.join("huge.js"), big).unwrap();

        let patterns = crate::variants::expand_feature("CreateOrder");
        let res = scan_repo(&dir, &patterns).unwrap();
        assert_eq!(res.files_scanned, 1);
        assert_eq!(res.skipped_files, 1);
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].file, "good.js");

        let _ = fs::remove_dir_all(&dir);
    }
}
