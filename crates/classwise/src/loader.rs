use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use ignore::WalkBuilder;
use serde::Serialize;
use zip::ZipArchive;

use crate::classfile::{parse_class_with_mode, ClassFile, ParseMode};

const SKIP_DIRS: &[&str] = &[".git", "node_modules", ".codegraph"];

/// Maximum uncompressed size allowed for a single `.class` entry inside a JAR (16 MB).
pub const MAX_CLASS_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum cumulative uncompressed bytes read across all JAR entries (128 MB).
pub const MAX_TOTAL_JAR_BYTES: u64 = 128 * 1024 * 1024;

/// Initial `Vec::with_capacity` cap so untrusted ZIP headers cannot trigger OOM.
const MAX_INITIAL_CAPACITY: u64 = 64 * 1024;

/// Deterministic freshness state of a compiled `.class` file relative to its `.java` source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Staleness {
    Fresh,
    Stale,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct LoadedClass {
    pub class: ClassFile,
    /// Display path of the `.class` file (or `foo.jar!/pkg/Foo.class`)
    pub location: String,
    pub source_path: Option<String>,
    pub staleness: Staleness,
}

pub struct WorkspaceIndex {
    pub classes: Vec<LoadedClass>,
    pub scan_ms: u64,
    pub jar_files_scanned: usize,
    pub parse_errors: usize,
    /// (what it is, path) for input that may hold classes but was not read.
    pub not_scanned: Vec<(&'static str, String)>,
    /// There are archives, and the caller asked not to read them.
    pub jars_left_out: bool,
}

/// Splits `x.jar!/META-INF/versions/9/p/A.class` into the base entry's location and release 9.
/// Locations outside a versioned folder are release 0.
pub fn split_release(location: &str) -> (String, u32) {
    const VERSIONS: &str = "META-INF/versions/";
    let split = location.split_once(VERSIONS).and_then(|(before, rest)| {
        let (release, entry) = rest.split_once('/')?;
        Some((format!("{before}{entry}"), release.parse().ok()?))
    });
    split.unwrap_or_else(|| (location.to_string(), 0))
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn should_skip_jar(path: &Path) -> bool {
    let name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n.to_ascii_lowercase(),
        None => return false,
    };
    name == "gradle-wrapper.jar"
        || name.ends_with("-sources.jar")
        || name.ends_with("-javadoc.jar")
}

pub fn load_workspace(
    root: &Path,
    include_jars: bool,
    mode: ParseMode<'_>,
) -> Result<WorkspaceIndex, String> {
    if !root.exists() {
        return Err(format!("root path does not exist: {}", root.display()));
    }

    let start = Instant::now();
    let mut class_entries: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
    let mut jar_paths: Vec<PathBuf> = Vec::new();
    // Map: filename (e.g. `OrderService.java`) -> Vec<(normalized_rel_path, mtime)>
    let mut java_by_name: HashMap<String, Vec<(String, Option<SystemTime>)>> = HashMap::new();

    let mut not_scanned: Vec<(&'static str, String)> = Vec::new();
    let skipped_modules: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let skipped = Arc::clone(&skipped_modules);

    let walker = WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_str().unwrap_or("");
                if name == "node_modules" {
                    if let Ok(mut paths) = skipped.lock() {
                        paths.push(entry.path().to_path_buf());
                    }
                }
                return !SKIP_DIRS.contains(&name);
            }
            true
        })
        .build();

    let mut unreadable = 0usize;
    for entry in walker {
        let Ok(entry) = entry else {
            unreadable += 1;
            continue;
        };
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if entry.path_is_symlink() && entry.depth() > 0 {
            if path.is_dir() || matches!(ext.as_str(), "class" | "jar" | "war" | "ear") {
                not_scanned.push(("symlink(s)", relative(root, path)));
            }
            continue;
        }
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        match ext.as_str() {
            "class" => {
                let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
                class_entries.push((path.to_path_buf(), mtime));
            }
            "jar" | "war" | "ear" if !should_skip_jar(path) => {
                jar_paths.push(path.to_path_buf());
            }
            "java" => {
                let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
                let rel = relative(root, path);
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    java_by_name
                        .entry(name.to_string())
                        .or_default()
                        .push((rel, mtime));
                }
            }
            _ => {}
        }
    }

    let (mut classes, mut parse_errors) =
        parse_loose_classes(root, &class_entries, &java_by_name, mode);
    parse_errors += unreadable;
    if let Ok(paths) = skipped_modules.lock() {
        not_scanned.extend(paths.iter().map(|p| ("node_modules folder(s)", relative(root, p))));
    }

    let mut jar_files_scanned = 0usize;
    let mut total_jar_bytes = 0u64;

    if include_jars {
        let mut unread_from = None;
        'jars: for (jar_index, jar_path) in jar_paths.iter().enumerate() {
            if total_jar_bytes >= MAX_TOTAL_JAR_BYTES {
                unread_from = Some(jar_index);
                break;
            }
            let file = match File::open(jar_path) {
                Ok(f) => f,
                Err(_) => {
                    parse_errors += 1;
                    continue;
                }
            };
            let mut archive = match ZipArchive::new(file) {
                Ok(a) => a,
                Err(_) => {
                    parse_errors += 1;
                    continue;
                }
            };
            jar_files_scanned += 1;
            let jar_rel = relative(root, jar_path);

            for idx in 0..archive.len() {
                let remaining = MAX_TOTAL_JAR_BYTES.saturating_sub(total_jar_bytes);
                if remaining == 0 {
                    unread_from = Some(jar_index);
                    break 'jars;
                }
                let mut item = match archive.by_index(idx) {
                    Ok(i) => i,
                    Err(_) => {
                        parse_errors += 1;
                        continue;
                    }
                };
                let name = item.name().to_string();
                if (name.ends_with(".jar") || name.ends_with(".war"))
                    && !should_skip_jar(Path::new(&name))
                {
                    not_scanned.push(("nested jar(s)", format!("{jar_rel}!/{name}")));
                }
                if !name.ends_with(".class") || name == "module-info.class" {
                    continue;
                }

                let entry_cap = MAX_CLASS_ENTRY_BYTES.min(remaining);
                let init_cap = item.size().min(entry_cap).min(MAX_INITIAL_CAPACITY) as usize;
                let mut bytes = Vec::with_capacity(init_cap);
                let read_limit = entry_cap.saturating_add(1);
                if item.by_ref().take(read_limit).read_to_end(&mut bytes).is_err() {
                    parse_errors += 1;
                    continue;
                }
                let read_len = bytes.len() as u64;
                if read_len > MAX_CLASS_ENTRY_BYTES {
                    parse_errors += 1;
                    continue;
                }
                if read_len > remaining {
                    unread_from = Some(jar_index);
                    break 'jars;
                }
                total_jar_bytes += read_len;

                match parse_class_with_mode(&bytes, mode) {
                    Ok(cf) => classes.push(LoadedClass {
                        class: cf,
                        location: format!("{jar_rel}!/{name}"),
                        source_path: None,
                        staleness: Staleness::Unknown,
                    }),
                    Err(_) => parse_errors += 1,
                }
            }
        }
        if let Some(from) = unread_from {
            not_scanned.extend(jar_paths[from..].iter().map(|p| {
                ("jar(s) not fully read, 128 MB class limit reached", relative(root, p))
            }));
        }
    }

    classes.sort_by(|a, b| a.class.this_class.cmp(&b.class.this_class));

    Ok(WorkspaceIndex {
        classes,
        scan_ms: start.elapsed().as_millis() as u64,
        jar_files_scanned,
        parse_errors,
        not_scanned,
        jars_left_out: !include_jars && !jar_paths.is_empty(),
    })
}

fn parse_loose_classes(
    root: &Path,
    class_entries: &[(PathBuf, Option<SystemTime>)],
    java_by_name: &HashMap<String, Vec<(String, Option<SystemTime>)>>,
    mode: ParseMode<'_>,
) -> (Vec<LoadedClass>, usize) {
    if class_entries.is_empty() {
        return (Vec::new(), 0);
    }

    let worker_count = if class_entries.len() < 32 {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8)
            .min(class_entries.len())
    };

    if worker_count <= 1 {
        return parse_class_chunk(root, class_entries, java_by_name, mode);
    }

    let chunk_size = class_entries.len().div_ceil(worker_count);
    let mut all_classes = Vec::with_capacity(class_entries.len());
    let mut total_errors = 0usize;

    std::thread::scope(|scope| {
        let handles: Vec<_> = class_entries
            .chunks(chunk_size)
            .map(|chunk| scope.spawn(move || parse_class_chunk(root, chunk, java_by_name, mode)))
            .collect();

        for handle in handles {
            match handle.join() {
                Ok((mut part_classes, part_errors)) => {
                    all_classes.append(&mut part_classes);
                    total_errors += part_errors;
                }
                Err(_) => {
                    total_errors += 1;
                }
            }
        }
    });

    (all_classes, total_errors)
}

fn parse_class_chunk(
    root: &Path,
    chunk: &[(PathBuf, Option<SystemTime>)],
    java_by_name: &HashMap<String, Vec<(String, Option<SystemTime>)>>,
    mode: ParseMode<'_>,
) -> (Vec<LoadedClass>, usize) {
    let mut classes = Vec::with_capacity(chunk.len());
    let mut errors = 0usize;

    for (path, class_mtime) in chunk {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        let cf = match parse_class_with_mode(&bytes, mode) {
            Ok(c) => c,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        let rel = relative(root, path);
        let (source_path, staleness) =
            find_source_and_staleness(root, &rel, &cf, *class_mtime, java_by_name);
        classes.push(LoadedClass {
            class: cf,
            location: rel,
            source_path,
            staleness,
        });
    }

    (classes, errors)
}

/// The package a `.java` file declares, slashed; empty for the default package.
fn java_package(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    // Comments (a licence header) and annotations may stand before the declaration
    while let Some(after) = if rest.starts_with("/*") {
        rest.split_once("*/")
    } else if rest.starts_with("//") || rest.starts_with('@') {
        rest.split_once('\n')
    } else {
        None
    } {
        rest = after.1.trim_start();
    }
    let declared = rest
        .strip_prefix("package")
        .filter(|r| r.starts_with(char::is_whitespace))
        .and_then(|r| r.split(';').next())
        .unwrap_or_default();
    Some(declared.trim().replace('.', "/"))
}

fn find_source_and_staleness(
    root: &Path,
    class_rel: &str,
    cf: &ClassFile,
    class_mtime: Option<SystemTime>,
    java_by_name: &HashMap<String, Vec<(String, Option<SystemTime>)>>,
) -> (Option<String>, Staleness) {
    let sf = match &cf.source_file {
        Some(s) => s,
        None => return (None, Staleness::Unknown),
    };

    // O(1) lookup by filename; only inspect the few candidates sharing this name.
    let candidates = match java_by_name.get(sf) {
        Some(list) => list,
        None => return (None, Staleness::Unknown),
    };

    let package = cf.this_class.rsplit_once('/').map_or("", |(pkg, _)| pkg);
    let pkg_path = format!("{package}/{sf}");
    let pkg_suffix = format!("/{pkg_path}");

    let mut matched: Vec<_> = candidates
        .iter()
        .filter(|(rel, _)| !package.is_empty() && (rel == &pkg_path || rel.ends_with(&pkg_suffix)))
        .collect();
    if matched.is_empty() {
        // The folder does not name the package, so only the file itself can confirm it.
        matched = candidates
            .iter()
            .filter(|(rel, _)| java_package(&root.join(rel)).as_deref() == Some(package))
            .collect();
    }

    // Modules can hold the same class: take the source nearest to the .class, or none on a tie.
    let shared_folders = |rel: &str| {
        rel.split('/')
            .zip(class_rel.split('/'))
            .take_while(|(a, b)| a == b)
            .count()
    };
    let nearest = matched.iter().map(|(rel, _)| shared_folders(rel)).max();
    matched.retain(|(rel, _)| Some(shared_folders(rel)) == nearest);

    let states: Vec<Staleness> = matched
        .iter()
        .map(|(_, java_mtime)| match (*java_mtime, class_mtime) {
            (Some(jm), Some(cm)) if jm > cm => Staleness::Stale,
            (Some(_), Some(_)) => Staleness::Fresh,
            _ => Staleness::Unknown,
        })
        .collect();
    // On a tie the path stays open, but the state is known when all candidates agree.
    let agreed = states.first().filter(|first| states.iter().all(|s| s == *first));
    let path = match matched[..] {
        [(rel, _)] => Some(rel.clone()),
        _ => None,
    };
    (path, agreed.copied().unwrap_or(Staleness::Unknown))
}
