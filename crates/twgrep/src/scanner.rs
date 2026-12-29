use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use aho_corasick::{AhoCorasickBuilder, MatchKind};
use ignore::{WalkBuilder, WalkState};

use crate::slots::Hit;
use crate::variants::{valid_boundaries, VariantPattern};

pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

const ALLOWED_EXTS: &[&str] = &[
    "java", "kt", "kts", "py", "ts", "tsx", "js", "jsx", "go", "rs", "sql", "yml", "yaml", "json",
    "jsonc", "toml", "sh",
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
    pub scan_ms: u64,
}

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

fn should_skip_file(name: &str) -> bool {
    SKIP_FILES.contains(&name)
}

fn is_allowed_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| ALLOWED_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

struct SharedTotals {
    hits: Vec<Hit>,
    files_scanned: usize,
    skipped_files: usize,
}

struct WorkerState {
    totals: Arc<Mutex<SharedTotals>>,
    hits: Vec<Hit>,
    files_scanned: usize,
    skipped_files: usize,
    masked: Vec<u8>,
}

impl Drop for WorkerState {
    fn drop(&mut self) {
        if let Ok(mut totals) = self.totals.lock() {
            totals.hits.append(&mut self.hits);
            totals.files_scanned += self.files_scanned;
            totals.skipped_files += self.skipped_files;
        }
    }
}

/// Scan `root` in parallel across all configured extensions using `ignore` + `aho-corasick`.
/// Comments are masked to spaces (preserving byte offsets and line numbers) before matching,
/// while hit snippets are pulled from the original unmasked lines.
pub fn scan_repo(root: &Path, patterns: &[VariantPattern]) -> Result<ScanResult, String> {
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
            scan_ms: 0,
        });
    }

    // Deduplicate raw pattern strings so shared variants across features keep every owner.
    let mut pattern_to_id: BTreeMap<&str, usize> = BTreeMap::new();
    let mut raw_patterns: Vec<&str> = Vec::new();
    let mut pattern_groups: Vec<Vec<VariantPattern>> = Vec::new();
    for vp in patterns {
        let id = *pattern_to_id.entry(vp.pattern.as_str()).or_insert_with(|| {
            let next_id = raw_patterns.len();
            raw_patterns.push(vp.pattern.as_str());
            pattern_groups.push(Vec::new());
            next_id
        });
        pattern_groups[id].push(vp.clone());
    }

    // MatchKind::Standard is required for find_overlapping_iter.
    let ac = Arc::new(
        AhoCorasickBuilder::new()
            .match_kind(MatchKind::Standard)
            .build(&raw_patterns)
            .map_err(|e| format!("failed to build aho-corasick automaton: {e}"))?,
    );
    let pattern_groups = Arc::new(pattern_groups);
    let root_arc = Arc::new(root.to_path_buf());
    let totals = Arc::new(Mutex::new(SharedTotals {
        hits: Vec::new(),
        files_scanned: 0,
        skipped_files: 0,
    }));

    let walker = WalkBuilder::new(root)
        .standard_filters(true)
        .hidden(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_str().unwrap_or("");
                return !should_skip_dir(name);
            }
            true
        })
        .build_parallel();

    walker.run(|| {
        let ac = Arc::clone(&ac);
        let pattern_groups = Arc::clone(&pattern_groups);
        let root_arc = Arc::clone(&root_arc);
        let mut state = WorkerState {
            totals: Arc::clone(&totals),
            hits: Vec::new(),
            files_scanned: 0,
            skipped_files: 0,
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
            if !is_allowed_file(path) {
                return WalkState::Continue;
            }

            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => {
                    state.skipped_files += 1;
                    return WalkState::Continue;
                }
            };
            if meta.len() > MAX_FILE_BYTES {
                state.skipped_files += 1;
                return WalkState::Continue;
            }

            let content = match fs::read(path) {
                Ok(bytes) => bytes,
                Err(_) => {
                    state.skipped_files += 1;
                    return WalkState::Continue;
                }
            };
            state.files_scanned += 1;

            // Fast pre-check before copying/masking or splitting lines (masking only removes hits).
            if ac.find(&content).is_none() {
                return WalkState::Continue;
            }

            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let style = comment_style_for_ext(ext);
            let search_buf: &[u8] = if style == CommentStyle::None {
                &content
            } else {
                state.masked.clear();
                state.masked.extend_from_slice(&content);
                mask_comments(&mut state.masked, style);
                if ac.find(&state.masked).is_none() {
                    return WalkState::Continue;
                }
                &state.masked
            };

            let rel_path = path
                .strip_prefix(root_arc.as_path())
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");

            for (idx, (raw_line, masked_line)) in content
                .split(|&b| b == b'\n')
                .zip(search_buf.split(|&b| b == b'\n'))
                .enumerate()
            {
                let line_no = idx + 1;
                let raw_trimmed = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
                let masked_trimmed = masked_line.strip_suffix(b"\r").unwrap_or(masked_line);
                // Keep the longest valid boundary match per feature on each line.
                let mut best_by_feature: BTreeMap<&str, (usize, usize, &VariantPattern)> =
                    BTreeMap::new();

                for m in ac.find_overlapping_iter(masked_trimmed) {
                    let m_start = m.start();
                    let m_end = m.end();
                    let m_len = m_end - m_start;
                    for vp in &pattern_groups[m.pattern().as_usize()] {
                        if !valid_boundaries(masked_trimmed, m_start, m_end, vp.kind) {
                            continue;
                        }
                        let replace = match best_by_feature.get(vp.feature.as_str()) {
                            None => true,
                            Some(&(prev_start, prev_end, _)) => {
                                let prev_len = prev_end - prev_start;
                                m_len > prev_len || (m_len == prev_len && m_start < prev_start)
                            }
                        };
                        if replace {
                            best_by_feature.insert(vp.feature.as_str(), (m_start, m_end, vp));
                        }
                    }
                }

                if best_by_feature.is_empty() {
                    continue;
                }

                let snippet = truncate_snippet(&String::from_utf8_lossy(raw_trimmed), 120);
                let mut line_hits: Vec<(usize, &VariantPattern, usize)> = best_by_feature
                    .into_values()
                    .map(|(s, e, vp)| (s, vp, e))
                    .collect();
                line_hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.feature.cmp(&b.1.feature)));

                for (m_start, vp, m_end) in line_hits {
                    let matched_text =
                        String::from_utf8_lossy(&raw_trimmed[m_start..m_end]).to_string();

                    state.hits.push(Hit {
                        file: rel_path.clone(),
                        line: line_no,
                        feature: vp.feature.clone(),
                        matched_text,
                        pattern: vp.pattern.clone(),
                        snippet: snippet.clone(),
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

    Ok(ScanResult {
        hits,
        files_scanned: totals.files_scanned,
        skipped_files: totals.skipped_files,
        scan_ms: start.elapsed().as_millis() as u64,
    })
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
    match ext.to_ascii_lowercase().as_str() {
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
        "ts" | "tsx" | "js" | "jsx" => CommentStyle::CStyle(CStyleOpts {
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
        "toml" => CommentStyle::Hash(HashStyle::Toml),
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
