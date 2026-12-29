use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use ignore::WalkBuilder;
use zip::ZipArchive;

use crate::classfile::{parse_class, ClassFile};

const SKIP_DIRS: &[&str] = &[".git", "node_modules", ".codegraph"];

#[derive(Debug, Clone)]
pub struct LoadedClass {
    pub class: ClassFile,
    /// Display path of the `.class` file (or `foo.jar!/pkg/Foo.class`)
    pub location: String,
    pub source_path: Option<String>,
    pub stale: bool,
}

pub struct WorkspaceIndex {
    pub classes: Vec<LoadedClass>,
    pub scan_ms: u64,
    pub jar_files_scanned: usize,
    pub parse_errors: usize,
}

pub fn load_workspace(root: &Path) -> Result<WorkspaceIndex, String> {
    let start = Instant::now();
    let mut class_paths: Vec<PathBuf> = Vec::new();
    let mut jar_paths: Vec<PathBuf> = Vec::new();
    // Map: normalized suffix (e.g. `com/example/OrderService.java`) or filename -> Vec<(PathBuf, SystemTime)>
    let mut java_by_suffix: HashMap<String, (PathBuf, Option<SystemTime>)> = HashMap::new();
    let mut java_by_name: HashMap<String, Vec<(PathBuf, Option<SystemTime>)>> = HashMap::new();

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
            "class" => class_paths.push(path.to_path_buf()),
            "jar" => jar_paths.push(path.to_path_buf()),
            "java" => {
                let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
                java_by_suffix.insert(rel.clone(), (path.to_path_buf(), mtime));
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    java_by_name
                        .entry(name.to_string())
                        .or_default()
                        .push((path.to_path_buf(), mtime));
                }
            }
            _ => {}
        }
    }

    let mut classes = Vec::new();
    let mut parse_errors = 0usize;

    for path in &class_paths {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(_) => {
                parse_errors += 1;
                continue;
            }
        };
        let cf = match parse_class(&bytes) {
            Ok(c) => c,
            Err(_) => {
                parse_errors += 1;
                continue;
            }
        };
        let class_mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
        let (source_path, stale) = find_source_and_staleness(
            root,
            &cf,
            class_mtime,
            &java_by_suffix,
            &java_by_name,
        );
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        classes.push(LoadedClass {
            class: cf,
            location: rel,
            source_path,
            stale,
        });
    }

    let mut jar_files_scanned = 0usize;
    for jar_path in &jar_paths {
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
            let mut item = match archive.by_index(idx) {
                Ok(i) => i,
                Err(_) => continue,
            };
            let name = item.name().to_string();
            if !name.ends_with(".class") || name == "module-info.class" {
                continue;
            }
            let mut bytes = Vec::with_capacity(item.size() as usize);
            if item.read_to_end(&mut bytes).is_err() {
                parse_errors += 1;
                continue;
            }
            match parse_class(&bytes) {
                Ok(cf) => classes.push(LoadedClass {
                    class: cf,
                    location: format!("{jar_rel}!/{name}"),
                    source_path: None,
                    stale: false,
                }),
                Err(_) => parse_errors += 1,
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

fn find_source_and_staleness(
    root: &Path,
    cf: &ClassFile,
    class_mtime: Option<SystemTime>,
    java_by_suffix: &HashMap<String, (PathBuf, Option<SystemTime>)>,
    java_by_name: &HashMap<String, Vec<(PathBuf, Option<SystemTime>)>>,
) -> (Option<String>, bool) {
    let sf = match &cf.source_file {
        Some(s) => s,
        None => return (None, false),
    };

    let pkg_prefix = cf
        .this_class
        .rsplit_once('/')
        .map(|(pkg, _)| format!("{pkg}/{sf}"))
        .unwrap_or_else(|| sf.clone());

    // Prefer exact package+SourceFile suffix match (e.g. `src/main/java/com/example/Foo.java`)
    let matched = java_by_suffix
        .iter()
        .find(|(rel, _)| *rel == &pkg_prefix || rel.ends_with(&format!("/{pkg_prefix}")))
        .map(|(_, entry)| entry.clone())
        .or_else(|| {
            // Fall back to unique filename match
            java_by_name.get(sf).and_then(|list| {
                if list.len() == 1 {
                    Some(list[0].clone())
                } else {
                    None
                }
            })
        });

    match matched {
        Some((src_path, java_mtime)) => {
            let stale = match (java_mtime, class_mtime) {
                (Some(jm), Some(cm)) => jm > cm,
                _ => false,
            };
            let rel = src_path
                .strip_prefix(root)
                .unwrap_or(&src_path)
                .to_string_lossy()
                .replace('\\', "/");
            (Some(rel), stale)
        }
        None => (None, false),
    }
}
