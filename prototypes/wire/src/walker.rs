use crate::model::Lang;
use ignore::WalkBuilder;
use std::fs;
use std::path::{Path, PathBuf};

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
    if lower_name == ".env"
        || lower_name.starts_with(".env.")
        || lower_name.ends_with(".env")
    {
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

/// Walk one or more roots using `ignore::WalkBuilder`, respecting `.gitignore` and skipping heavy build dirs.
pub fn walk_roots(roots: &[PathBuf]) -> Vec<SourceFile> {
    let mut files = Vec::new();
    let multi_root = roots.len() > 1;

    for root in roots {
        let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        let root_label = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(".")
            .to_string();

        let mut builder = WalkBuilder::new(&canonical_root);
        builder
            .hidden(false) // Must visit `.env` and `.env.*`!
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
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

        for entry in builder.build().flatten() {
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                continue;
            }
            let path = entry.path();
            let Some(lang) = detect_lang(path) else {
                continue;
            };
            if let Ok(meta) = entry.metadata() {
                if meta.len() > MAX_FILE_BYTES {
                    continue;
                }
            }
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
            files.push(SourceFile {
                abs_path: path.to_path_buf(),
                display_path,
                lang,
            });
        }
    }

    files.sort_by(|a, b| a.display_path.cmp(&b.display_path));
    files.dedup_by(|a, b| a.abs_path == b.abs_path);
    files
}

/// Read a UTF-8 text file safely, skipping binary files.
pub fn read_text_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let probe_len = bytes.len().min(512);
    if bytes[..probe_len].contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Fast case-insensitive substring prefilter for Stage 1.
pub fn content_matches_any_needle(content: &str, needles: &[String]) -> bool {
    if needles.is_empty() {
        return true;
    }
    // Fast exact pass first (avoids allocating lowercase copy on most hits)
    for needle in needles {
        if !needle.is_empty() && content.contains(needle.as_str()) {
            return true;
        }
    }
    let lower = content.to_ascii_lowercase();
    for needle in needles {
        if !needle.is_empty() && lower.contains(&needle.to_ascii_lowercase()) {
            return true;
        }
    }
    false
}
