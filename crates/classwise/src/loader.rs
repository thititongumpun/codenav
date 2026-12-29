use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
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

    let walker = WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_str().unwrap_or("");
                return !SKIP_DIRS.contains(&name);
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let ext = match path.extension().and_then(|e| e.to_str()) {
            Some(e) => e.to_ascii_lowercase(),
            None => continue,
        };
        match ext.as_str() {
            "class" => {
                let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
                class_entries.push((path.to_path_buf(), mtime));
            }
            "jar" if include_jars && !should_skip_jar(path) => {
                jar_paths.push(path.to_path_buf());
            }
            "java" => {
                let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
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

    let mut jar_files_scanned = 0usize;
    let mut total_jar_bytes = 0u64;

    if include_jars {
        'jars: for jar_path in &jar_paths {
            if total_jar_bytes >= MAX_TOTAL_JAR_BYTES {
                parse_errors += 1;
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
            let jar_rel = jar_path
                .strip_prefix(root)
                .unwrap_or(jar_path)
                .to_string_lossy()
                .replace('\\', "/");

            for idx in 0..archive.len() {
                let remaining = MAX_TOTAL_JAR_BYTES.saturating_sub(total_jar_bytes);
                if remaining == 0 {
                    parse_errors += 1;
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
                    parse_errors += 1;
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
    }

    classes.sort_by(|a, b| a.class.this_class.cmp(&b.class.this_class));

    Ok(WorkspaceIndex {
        classes,
        scan_ms: start.elapsed().as_millis() as u64,
        jar_files_scanned,
        parse_errors,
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
        let (source_path, staleness) =
            find_source_and_staleness(&cf, *class_mtime, java_by_name);
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        classes.push(LoadedClass {
            class: cf,
            location: rel,
            source_path,
            staleness,
        });
    }

    (classes, errors)
}

fn find_source_and_staleness(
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

    let pkg_prefix = cf
        .this_class
        .rsplit_once('/')
        .map(|(pkg, _)| format!("{pkg}/{sf}"))
        .unwrap_or_else(|| sf.clone());
    let pkg_suffix = format!("/{pkg_prefix}");

    let matched = candidates
        .iter()
        .find(|(rel, _)| rel == &pkg_prefix || rel.ends_with(&pkg_suffix))
        .or_else(|| {
            if candidates.len() == 1 {
                Some(&candidates[0])
            } else {
                None
            }
        });

    match matched {
        Some((rel, java_mtime)) => {
            let staleness = match (*java_mtime, class_mtime) {
                (Some(jm), Some(cm)) => {
                    if jm > cm {
                        Staleness::Stale
                    } else {
                        Staleness::Fresh
                    }
                }
                _ => Staleness::Unknown,
            };
            (Some(rel.clone()), staleness)
        }
        None => (None, Staleness::Unknown),
    }
}
