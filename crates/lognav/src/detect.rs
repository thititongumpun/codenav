use crate::model::Format;
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

/// Extensions that are always skipped before inflating/reading.
const BINARY_EXTENSIONS: &[&str] = &[
    "apk", "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "heic", "tiff", "tif", "bin", "so",
    "dex", "odex", "vdex", "art", "class", "jar", "aar", "war", "ear", "pdf", "mp4", "mkv", "avi",
    "mov", "mp3", "wav", "ogg", "flac", "m4a", "pmtiles", "mbtiles", "sqlite", "sqlite3", "db",
    "woff", "woff2", "ttf", "otf", "eot", "exe", "dll", "dylib", "o", "a", "lib", "pyc", "pyo",
    "wasm", "7z", "rar", "xz", "bz2", "zst", "lz4", "tar", "iso", "img", "dmg", "deb", "rpm",
    "svgz", "pb", "parquet", "avro", "orc", "hprof", "prof",
];

/// Extensions known to be text/log formats (don't reject purely for an embedded corrupt NUL line).
const KNOWN_TEXT_EXTENSIONS: &[&str] = &[
    "json",
    "jsonl",
    "ndjson",
    "log",
    "txt",
    "out",
    "err",
    "csv",
    "tsv",
    "xml",
    "yaml",
    "yml",
    "md",
    "ini",
    "conf",
    "cfg",
    "toml",
    "properties",
    "stacktrace",
    "trace",
    "logcat",
];

/// Code and documents: a folder of logs has none, a repository is full of them.
const SOURCE_EXTENSIONS: &[&str] = &[
    "py", "pyi", "pyx", "ipynb", "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "map",
    "vue", "svelte", "astro", "css", "scss", "sass", "less", "html", "htm", "svg", "java", "kt",
    "kts", "scala", "groovy", "gradle", "go", "rs", "c", "h", "cc", "cpp", "cxx", "hh", "hpp", "m",
    "mm", "cs", "vb", "fs", "swift", "dart", "rb", "erb", "php", "pl", "pm", "lua", "ex", "exs",
    "erl", "hs", "clj", "sh", "bash", "zsh", "ps1", "bat", "sql", "proto", "graphql", "tf", "md",
    "mdx", "rst", "adoc", "tex",
];

/// Folders of version control, installed packages and tool caches. `build`, `out`, `dist` and
/// other hidden folders can hold real logs, so they are not here.
const SKIPPED_FOLDERS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "bower_components",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
];

pub fn is_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SOURCE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

pub fn is_skipped_folder(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    // Maven keeps test reports in `target`; Cargo's own one has this file
    SKIPPED_FOLDERS.contains(&name) || (name == "target" && path.join(".rustc_info.json").exists())
}

pub fn is_binary_path(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let lower = base.to_ascii_lowercase();

    // Handle split APK chunks like `foo.apk.3of5`, `base.apk.1of4`, `foo.bin.2of3`
    if lower.contains(".apk.") {
        if let Some(after) = lower.split(".apk.").nth(1) {
            if is_chunk_suffix(after) {
                return true;
            }
        }
    }

    // Check final extension
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if BINARY_EXTENSIONS.contains(&ext) {
            return true;
        }
        // Also handle `<binary_ext>.<NofM>`
        if is_chunk_suffix(ext) {
            let prefix = &lower[..lower.len() - ext.len() - 1];
            if let Some((_, prev_ext)) = prefix.rsplit_once('.') {
                if BINARY_EXTENSIONS.contains(&prev_ext) {
                    return true;
                }
            }
        }
    }
    false
}

fn is_chunk_suffix(s: &str) -> bool {
    if let Some((a, b)) = s.split_once("of") {
        return !a.is_empty()
            && !b.is_empty()
            && a.bytes().all(|c| c.is_ascii_digit())
            && b.bytes().all(|c| c.is_ascii_digit());
    }
    false
}

pub fn is_known_text_path(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let lower = base.to_ascii_lowercase();
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if KNOWN_TEXT_EXTENSIONS.contains(&ext) {
            return true;
        }
    }
    false
}

pub fn is_zip_path(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".zip")
}

pub fn is_gz_path(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".gz") || lower.ends_with(".gzip")
}

pub fn has_zip_magic(peek: &[u8]) -> bool {
    peek.len() >= 4
        && peek[0] == 0x50
        && peek[1] == 0x4B
        && ((peek[2] == 0x03 && peek[3] == 0x04)
            || (peek[2] == 0x05 && peek[3] == 0x06)
            || (peek[2] == 0x07 && peek[3] == 0x08))
}

pub fn has_gz_magic(peek: &[u8]) -> bool {
    peek.len() >= 2 && peek[0] == 0x1F && peek[1] == 0x8B
}

/// Sniff first 512 bytes for binary content (`\0` or >20% non-UTF8 / binary control bytes).
pub fn sniff_is_binary(peek: &[u8], path_hint: &str) -> bool {
    if peek.is_empty() {
        return false;
    }
    let sample = &peek[..peek.len().min(512)];
    // UTF-16 text has a BOM and a NUL in nearly every pair
    if sample.starts_with(&[0xFF, 0xFE]) || sample.starts_with(&[0xFE, 0xFF]) {
        return false;
    }

    // Check common binary magic headers regardless of extension
    if sample.starts_with(b"\x89PNG\r\n\x1a\n")
        || sample.starts_with(b"\xff\xd8\xff")
        || sample.starts_with(b"%PDF-")
        || sample.starts_with(b"\x7fELF")
        || sample.starts_with(b"\xca\xfe\xba\xbe")
        || sample.starts_with(b"dex\n")
        || sample.starts_with(b"SQLite format 3\0")
        || sample.starts_with(b"GIF87a")
        || sample.starts_with(b"GIF89a")
    {
        return true;
    }

    // Known text/log extensions are allowed even if they contain corrupt NUL bytes later or inside a line.
    if is_known_text_path(path_hint) {
        return false;
    }

    // Unknown extension: reject if NUL present in first 512 bytes
    if memchr::memchr(0, sample).is_some() {
        return true;
    }

    // Check fraction of invalid UTF-8 / control bytes
    let mut bad = 0usize;
    let mut i = 0;
    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            // Allow tab, LF, CR, ESC (ANSI), FF, BS, and printable ASCII
            if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x1B | 0x0C | 0x08) {
                bad += 1;
            }
            i += 1;
        } else {
            // Validate UTF-8 sequence
            match std::str::from_utf8(&sample[i..]) {
                Ok(_) => break,
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        i += valid;
                    } else if let Some(err_len) = e.error_len() {
                        bad += err_len;
                        i += err_len;
                    } else {
                        // Incomplete trailing multibyte char at 512-byte boundary -> ignore
                        break;
                    }
                }
            }
        }
    }
    bad * 5 > sample.len()
}

fn logcat_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\d{2}-\d{2}\s+\d{2}:\d{2}:\d{2}\.\d{3}\s+\d+\s+\d+\s+[VDIWEFA]\s+").unwrap()
    })
}

/// Auto-detect stream format by peeking up to 8 KiB (skipping UTF-8 BOM & leading whitespace).
pub fn detect_format(peek: &[u8]) -> Format {
    let mut data = peek;
    // Strip UTF-8 BOM
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        data = &data[3..];
    }
    // Trim leading ASCII whitespace
    while let Some(&first) = data.first() {
        if first.is_ascii_whitespace() {
            data = &data[1..];
        } else {
            break;
        }
    }
    if data.is_empty() {
        return Format::Text;
    }

    // Check JSON Array (`[...]`) carefully so `[INFO]`, `[2026-01-01]`, `[main]` are NEVER misclassified!
    if data[0] == b'[' && looks_like_json_array(data) {
        return Format::JsonArray;
    }

    // Pretty-printed objects, or one object that wraps the record list
    if data[0] == b'{' && looks_like_json_document(data) {
        return Format::JsonArray;
    }

    // Check JSONL: first non-empty line starts with '{' and parses as JSON (or multiple lines start with '{')
    if data[0] == b'{' && looks_like_jsonl(data) {
        return Format::Jsonl;
    }

    // Check Android logcat on first several lines
    if let Ok(text) = std::str::from_utf8(data) {
        let re = logcat_line_re();
        let mut checked = 0;
        let mut matched = 0;
        for line in text.lines().take(15) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("--------- beginning of") {
                continue;
            }
            checked += 1;
            if re.is_match(trimmed) {
                matched += 1;
            }
            if checked >= 5 {
                break;
            }
        }
        if matched >= 1 && (matched * 2 >= checked) {
            return Format::Logcat;
        }
    } else {
        // Lossy check for logcat
        let text = String::from_utf8_lossy(data);
        let re = logcat_line_re();
        for line in text.lines().take(10) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("--------- beginning of") {
                continue;
            }
            if re.is_match(trimmed) {
                return Format::Logcat;
            }
        }
    }

    // Even if line 1 is corrupt (e.g. NUL bytes) in a JSONL file, check subsequent lines for JSON objects
    if has_jsonl_lines_after_prefix(data) {
        return Format::Jsonl;
    }

    Format::Text
}

fn looks_like_json_array(data: &[u8]) -> bool {
    // data[0] == b'['
    let mut rest = &data[1..];
    while let Some(&b) = rest.first() {
        if b.is_ascii_whitespace() {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    let Some(&next) = rest.first() else {
        return false;
    };
    match next {
        b']' => true, // empty JSON array `[]`
        b'{' => {
            // Confirm after `{` and whitespace we see `"` or `}` (standard JSON object)
            let mut inner = &rest[1..];
            while let Some(&b) = inner.first() {
                if b.is_ascii_whitespace() {
                    inner = &inner[1..];
                } else {
                    break;
                }
            }
            matches!(inner.first(), Some(b'"') | Some(b'}'))
        }
        b'"' => {
            // Could be `["a", "b"]` — verify closing quote followed by `,` or `]` (or truncated long string)
            let mut i = 1;
            let mut escaped = false;
            while i < rest.len() {
                let b = rest[i];
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    let after = skip_ws(&rest[i + 1..]);
                    return matches!(after.first(), Some(b',') | Some(b']'));
                } else if b == b'\n' || b == b'\r' {
                    return false;
                }
                i += 1;
            }
            false
        }
        b'[' => looks_like_json_array(rest),
        b't' => {
            rest.starts_with(b"true")
                && matches!(skip_ws(&rest[4..]).first(), Some(b',') | Some(b']'))
        }
        b'f' => {
            rest.starts_with(b"false")
                && matches!(skip_ws(&rest[5..]).first(), Some(b',') | Some(b']'))
        }
        b'n' => {
            rest.starts_with(b"null")
                && matches!(skip_ws(&rest[4..]).first(), Some(b',') | Some(b']'))
        }
        b'-' | b'0'..=b'9' => {
            // Number token MUST be followed by `,` or `]` (prevents `[2026-11-21]` or `[1234] msg`)
            let mut i = 0;
            if rest[i] == b'-' {
                i += 1;
            }
            let start_digits = i;
            while i < rest.len() && rest[i].is_ascii_digit() {
                i += 1;
            }
            if i == start_digits {
                return false;
            }
            if i < rest.len() && rest[i] == b'.' {
                i += 1;
                while i < rest.len() && rest[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < rest.len() && (rest[i] == b'e' || rest[i] == b'E') {
                i += 1;
                if i < rest.len() && (rest[i] == b'+' || rest[i] == b'-') {
                    i += 1;
                }
                while i < rest.len() && rest[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let after = skip_ws(&rest[i..]);
            match after.first() {
                Some(b',') => true,
                // `[0] vite ready`, `[   12.3] kernel message`
                Some(b']') => {
                    let line = &after[1..memchr::memchr(b'\n', after).unwrap_or(after.len())];
                    trim_ascii(line).is_empty()
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn skip_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    s
}

/// JSON objects that do not fit one line each. A config dump followed by log lines is not one.
fn looks_like_json_document(data: &[u8]) -> bool {
    let first_line = &data[..memchr::memchr(b'\n', data).unwrap_or(data.len())];
    let one_line = serde_json::from_slice::<serde_json::Value>(trim_ascii(first_line));
    if let Ok(v) = one_line {
        // `{"logs":[{…}]}` alone in the file
        return trim_ascii(&data[first_line.len()..]).is_empty()
            && crate::framer::WRAPPER_KEYS
                .iter()
                .any(|k| v[*k][0].is_object());
    }
    let starts_wrapper = || {
        let head =
            String::from_utf8_lossy(&first_line[..first_line.len().min(64)]).replace(' ', "");
        crate::framer::WRAPPER_KEYS
            .iter()
            .any(|k| head.starts_with(&format!("{{\"{k}\":[{{")))
    };
    if first_line.len() == data.len() {
        return starts_wrapper();
    }
    if !matches!(skip_ws(&data[1..]).first(), Some(b'"')) {
        return false;
    }
    let mut values = serde_json::Deserializer::from_slice(data).into_iter::<serde_json::Value>();
    let all_json = values.all(|v| match v {
        Ok(v) => v.is_object() || v.is_array(),
        Err(e) => e.is_eof(),
    });
    // Broken first line of a JSONL file: the lines after it parse on their own
    all_json && !has_jsonl_lines_after_prefix(data)
}

fn looks_like_jsonl(data: &[u8]) -> bool {
    // Check if the first line is a valid JSON object (or starts with `{"` even if >8 KiB single line)
    let first_line = match memchr::memchr(b'\n', data) {
        Some(pos) => &data[..pos],
        None => data,
    };
    let trimmed = trim_ascii(first_line);
    if serde_json::from_slice::<serde_json::Value>(trimmed).is_ok() {
        return true;
    }
    // Single very long JSONL line (> 8 KiB) that was truncated by the peek buffer:
    // starts with `{"` or `{ "`
    if memchr::memchr(b'\n', data).is_none() {
        let after = skip_ws(&trimmed[1..]);
        if matches!(after.first(), Some(b'"')) {
            return true;
        }
    }
    false
}

fn has_jsonl_lines_after_prefix(data: &[u8]) -> bool {
    let mut json_lines = 0;
    let mut non_empty = 0;
    for line in data.split(|&b| b == b'\n').take(12) {
        let trimmed = trim_ascii(line);
        if trimmed.is_empty() {
            continue;
        }
        non_empty += 1;
        if trimmed.starts_with(b"{") && serde_json::from_slice::<serde_json::Value>(trimmed).is_ok()
        {
            json_lines += 1;
        }
    }
    json_lines >= 2 && json_lines * 2 >= non_empty
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}
