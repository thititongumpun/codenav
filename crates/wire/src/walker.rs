use crate::model::Lang;
use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use ignore::{WalkBuilder, WalkState};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MB cap to keep RSS < 64 MB

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".codegraph",
    "target",
    "node_modules",
    "build",
    "dist",
    ".next",
    "__pycache__",
    ".venv",
    "venv",
    "vendor",
    ".idea",
    ".gradle",
    ".mvn",
    "coverage",
    ".cache",
];

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub abs_path: PathBuf,
    pub display_path: String,
    pub lang: Lang,
}

/// Classify a file path into a supported `Lang`, or `None` to skip.
pub fn detect_lang(path: &Path) -> Option<Lang> {
    let file_name = path.file_name()?.to_str()?;
    let lower_name = file_name.to_ascii_lowercase();

    // Skip lockfiles & minified noise
    if matches!(
        lower_name.as_str(),
        "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "cargo.lock" | "composer.lock"
    ) || lower_name.ends_with(".min.js")
    {
        return None;
    }

    // Dockerfile / Dockerfile.* / *.dockerfile
    if lower_name == "dockerfile"
        || lower_name.starts_with("dockerfile.")
        || lower_name.ends_with(".dockerfile")
    {
        return Some(Lang::Dockerfile);
    }

    // .env / .env.* / *.env
    if lower_name == ".env" || lower_name.starts_with(".env.") || lower_name.ends_with(".env") {
        return Some(Lang::Env);
    }

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "java" => Some(Lang::Java),
        "kt" | "kts" => Some(Lang::Kotlin),
        "py" => Some(Lang::Python),
        "ts" | "tsx" | "mts" | "cts" => Some(Lang::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => Some(Lang::JavaScript),
        "go" => Some(Lang::Go),
        "rs" => Some(Lang::Rust),
        "yml" | "yaml" => Some(Lang::Yaml),
        "toml" => Some(Lang::Toml),
        "properties" => Some(Lang::Properties),
        "sql" => Some(Lang::Sql),
        "json" => Some(Lang::Json),
        _ => None,
    }
}

pub fn is_config_lang(lang: Lang) -> bool {
    matches!(
        lang,
        Lang::Yaml | Lang::Toml | Lang::Properties | Lang::Env | Lang::Dockerfile | Lang::Json
    )
}

/// Validate that every `--root` path exists before scanning.
pub fn validate_roots(roots: &[PathBuf]) -> Result<(), String> {
    for root in roots {
        if !root.exists() {
            return Err(format!("root path does not exist: {}", root.display()));
        }
    }
    Ok(())
}

struct LocalFileBatch<'a> {
    buf: Vec<SourceFile>,
    out: &'a Mutex<Vec<SourceFile>>,
}

impl Drop for LocalFileBatch<'_> {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            if let Ok(mut guard) = self.out.lock() {
                guard.append(&mut self.buf);
            }
        }
    }
}

/// A name per root: the folder name, with as many parent folders as it takes to tell the roots apart.
fn root_labels(roots: &[PathBuf]) -> Vec<String> {
    let canonical: Vec<PathBuf> = roots
        .iter()
        .map(|r| fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();
    let tail = |p: &Path, n: usize| {
        let parts: Vec<_> = p.iter().map(|s| s.to_string_lossy()).collect();
        parts[parts.len().saturating_sub(n)..].join("/")
    };
    let short = |i: usize| {
        let name = roots[i].file_name().and_then(|s| s.to_str());
        name.unwrap_or(".").to_string()
    };
    (0..roots.len())
        .map(|i| {
            let same = |n: usize| {
                (0..roots.len()).any(|j| {
                    canonical[j] != canonical[i] && tail(&canonical[j], n) == tail(&canonical[i], n)
                })
            };
            match (1..32).find(|&n| !same(n)) {
                Some(n) if n > 1 => tail(&canonical[i], n).trim_start_matches('/').to_string(),
                _ => short(i),
            }
        })
        .collect()
}

/// Walk one or more roots using parallel `ignore::WalkBuilder`, respecting `.gitignore` and skipping heavy build dirs.
/// Also returns the source files that are too big to read.
pub fn walk_roots(roots: &[PathBuf]) -> (Vec<SourceFile>, Vec<String>) {
    let too_big: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let collected: Mutex<Vec<SourceFile>> = Mutex::new(Vec::new());
    let multi_root = roots.len() > 1;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);

    for (root, root_label) in roots.iter().zip(root_labels(roots)) {
        let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());

        let mut builder = WalkBuilder::new(&canonical_root);
        builder
            .hidden(false) // Must visit `.env` and `.env.*`!
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .threads(threads)
            .filter_entry(|entry| {
                if entry.depth() == 0 {
                    return true;
                }
                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    if let Some(name) = entry.file_name().to_str() {
                        if SKIP_DIRS.contains(&name) {
                            return false;
                        }
                    }
                }
                true
            });

        builder.build_parallel().run(|| {
            let mut batch = LocalFileBatch {
                buf: Vec::new(),
                out: &collected,
            };
            let canonical_root = canonical_root.clone();
            let root_label = root_label.clone();
            let too_big = &too_big;
            Box::new(move |entry_res| {
                if let Ok(entry) = entry_res {
                    if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                        let path = entry.path();
                        if let Some(lang) = detect_lang(path) {
                            let within_cap = entry
                                .metadata()
                                .map(|m| m.len() <= MAX_FILE_BYTES)
                                .unwrap_or(true);
                            let rel = path
                                .strip_prefix(&canonical_root)
                                .unwrap_or(path)
                                .to_string_lossy()
                                .replace('\\', "/");
                            let display_path = if multi_root {
                                format!("{}/{}", root_label, rel)
                            } else {
                                rel
                            };
                            if !within_cap {
                                // Big JSON is data, not a connector config.
                                if lang != Lang::Json {
                                    if let Ok(mut names) = too_big.lock() {
                                        names.push(display_path);
                                    }
                                }
                            } else {
                                batch.buf.push(SourceFile {
                                    abs_path: path.to_path_buf(),
                                    display_path,
                                    lang,
                                });
                            }
                        }
                    }
                }
                WalkState::Continue
            })
        });
    }

    let mut files = collected.into_inner().unwrap_or_default();
    files.sort_by(|a, b| a.display_path.cmp(&b.display_path));
    let mut seen = HashSet::new();
    files.retain(|f| seen.insert(f.abs_path.clone()));
    let mut too_big = too_big.into_inner().unwrap_or_default();
    too_big.sort();
    (files, too_big)
}

/// Apply `f` to every file on a few threads; results keep the order of `files`.
pub fn par_map<T: Send>(
    files: &[SourceFile],
    f: impl Fn(&SourceFile) -> Option<T> + Sync,
) -> Vec<T> {
    if files.len() <= 2 {
        return files.iter().filter_map(f).collect();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = files
            .chunks(files.len().div_ceil(threads))
            .map(|chunk| s.spawn(move || chunk.iter().filter_map(f).collect::<Vec<T>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    })
}

/// Read a text file safely, skipping binary files. A byte that is not UTF-8 (a Latin-1 comment) does not hide the file.
pub fn read_text_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let probe_len = bytes.len().min(512);
    if bytes[..probe_len].contains(&0) {
        return None;
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    match text.strip_prefix('\u{feff}') {
        Some(rest) => Some(rest.to_string()),
        None => Some(text),
    }
}

/// Precompiled SIMD zero-allocation ASCII case-insensitive multi-needle matcher for Stage 1 prefiltering.
pub struct NeedleMatcher {
    ac: Option<AhoCorasick>,
}

impl NeedleMatcher {
    pub fn new(needles: &[String]) -> Self {
        let non_empty: Vec<&str> = needles
            .iter()
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        if non_empty.is_empty() {
            return Self { ac: None };
        }
        let ac = AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build(&non_empty)
            .ok();
        Self { ac }
    }

    pub fn is_match(&self, haystack: &str) -> bool {
        match &self.ac {
            Some(ac) => ac.is_match(haystack),
            None => true,
        }
    }
}

/// Fast SIMD case-insensitive substring prefilter for Stage 1 (zero heap allocation on haystack).
pub fn content_matches_any_needle(content: &str, needles: &[String]) -> bool {
    NeedleMatcher::new(needles).is_match(content)
}
