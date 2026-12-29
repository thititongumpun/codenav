use serde::Serialize;
use serde_json::Value;
use std::fmt;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    JsonArray,
    Jsonl,
    Logcat,
    Text,
}

impl Format {
    pub fn sep(self) -> char {
        match self {
            Format::JsonArray => '#',
            Format::Jsonl | Format::Logcat | Format::Text => ':',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    Unknown = 0,
    Trace = 1,
    Debug = 2,
    Info = 3,
    Warn = 4,
    Error = 5,
    Fatal = 6,
}

impl Level {
    pub fn parse_str(s: &str) -> Option<Level> {
        match s.trim().to_ascii_uppercase().as_str() {
            "F" | "FATAL" | "CRITICAL" | "CRIT" | "PANIC" | "EMERG" | "ALERT" | "A" => {
                Some(Level::Fatal)
            }
            "E" | "ERR" | "ERROR" | "SEVERE" => Some(Level::Error),
            "W" | "WARN" | "WARNING" => Some(Level::Warn),
            "I" | "INFO" | "NOTICE" => Some(Level::Info),
            "D" | "DEBUG" => Some(Level::Debug),
            "T" | "TRACE" | "V" | "VERBOSE" => Some(Level::Trace),
            _ => None,
        }
    }

    pub fn as_short(self) -> &'static str {
        match self {
            Level::Fatal => "F",
            Level::Error => "E",
            Level::Warn => "W",
            Level::Info => "I",
            Level::Debug => "D",
            Level::Trace => "T",
            Level::Unknown => "-",
        }
    }

    pub fn as_name(self) -> &'static str {
        match self {
            Level::Fatal => "FATAL",
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
            Level::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_short())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHandle {
    pub stream: String,
    pub sep: char,
    pub index: u64,
}

impl ParsedHandle {
    pub fn parse(s: &str) -> Option<Self> {
        // Scan from the right for '#' or ':' followed strictly by 1+ ASCII digits.
        let bytes = s.as_bytes();
        let mut i = bytes.len();
        if i == 0 {
            return None;
        }
        while i > 0 && bytes[i - 1].is_ascii_digit() {
            i -= 1;
        }
        if i == bytes.len() || i == 0 {
            return None;
        }
        let sep = bytes[i - 1] as char;
        if sep != '#' && sep != ':' {
            return None;
        }
        let stream = &s[..i - 1];
        if stream.is_empty() {
            return None;
        }
        let index: u64 = s[i..].parse().ok()?;
        if index == 0 {
            return None;
        }
        Some(ParsedHandle {
            stream: stream.to_string(),
            sep,
            index,
        })
    }

    pub fn format_handle(stream: &str, sep: char, index: u64) -> String {
        format!("{stream}{sep}{index}")
    }
}

#[derive(Debug, Clone)]
pub struct Signal {
    pub level: Level,
    pub kind: &'static str,
    pub signature: String,
    pub sample: String,
}

#[derive(Debug, Clone)]
pub enum RecordBody {
    Json {
        value: Value,
        fat_fields: Vec<(String, usize)>,
    },
    Logcat {
        pid: String,
        tid: String,
        tag: String,
        msg: String,
        raw: String,
    },
    Text {
        msg: String,
        raw: String,
    },
}

#[derive(Debug, Clone)]
pub struct Record {
    pub stream: String,
    pub index: u64,
    pub sep: char,
    pub raw_bytes: usize,
    pub ts_ms: Option<i64>,
    pub ts_has_year: bool,
    pub ts_field: Option<String>,
    pub level: Level,
    pub body: RecordBody,
    pub signal: Option<Signal>,
}

impl Record {
    pub fn handle(&self) -> String {
        ParsedHandle::format_handle(&self.stream, self.sep, self.index)
    }

    pub fn text_for_search(&self) -> String {
        match &self.body {
            RecordBody::Json { value, .. } => value.to_string(),
            RecordBody::Logcat { raw, .. } => raw.clone(),
            RecordBody::Text { raw, .. } => raw.clone(),
        }
    }

    pub fn get_field_str(&self, field: &str) -> Option<String> {
        match field {
            "level" | "lvl" => {
                if let RecordBody::Json { value, .. } = &self.body {
                    if let Some(v) = lookup_dot_path(value, field) {
                        return Some(value_to_compact_str(v));
                    }
                }
                if self.level != Level::Unknown {
                    return Some(self.level.as_name().to_string());
                }
                None
            }
            "stream" | "path" => Some(self.stream.clone()),
            _ => match &self.body {
                RecordBody::Json { value, .. } => {
                    lookup_dot_path(value, field).map(value_to_compact_str)
                }
                RecordBody::Logcat {
                    pid, tid, tag, msg, ..
                } => match field {
                    "pid" => Some(pid.clone()),
                    "tid" => Some(tid.clone()),
                    "tag" => Some(tag.clone()),
                    "msg" | "message" => Some(msg.clone()),
                    _ => None,
                },
                RecordBody::Text { msg, raw } => match field {
                    "msg" | "message" => Some(msg.clone()),
                    "raw" | "line" => Some(raw.clone()),
                    _ => None,
                },
            },
        }
    }
}

pub fn lookup_dot_path<'a>(val: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = val;
    for part in path.split('.') {
        match cur {
            Value::Object(map) => {
                cur = map.get(part)?;
            }
            Value::Array(arr) => {
                let idx: usize = part.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

pub fn value_to_compact_str(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct SkippedCounts {
    pub dup: usize,
    pub binary: usize,
    pub corrupt: usize,
    pub partial: usize,
}

/// Formats stream names and handles relative to the user's input root(s) so long
/// absolute paths aren't repeated on every line inside the 4 KB budget.
#[derive(Debug, Clone)]
pub struct DisplayRoot {
    single_file: bool,
    base_prefix: Option<PathBuf>,
}

impl DisplayRoot {
    pub fn from_paths(paths: &[String]) -> Self {
        let non_stdin: Vec<&str> = paths
            .iter()
            .map(String::as_str)
            .filter(|p| *p != "-")
            .collect();
        if non_stdin.is_empty() {
            return Self {
                single_file: false,
                base_prefix: None,
            };
        }
        if non_stdin.len() == 1 {
            let p = Path::new(non_stdin[0]);
            if p.is_dir() {
                return Self {
                    single_file: false,
                    base_prefix: Some(p.to_path_buf()),
                };
            }
            return Self {
                single_file: true,
                base_prefix: p
                    .parent()
                    .filter(|par| !par.as_os_str().is_empty())
                    .map(Path::to_path_buf),
            };
        }

        let dirs: Vec<PathBuf> = non_stdin
            .iter()
            .map(|raw| {
                let p = Path::new(raw);
                if p.is_dir() {
                    p.to_path_buf()
                } else {
                    p.parent().unwrap_or_else(|| Path::new("")).to_path_buf()
                }
            })
            .collect();
        let common = common_path_prefix(&dirs).filter(|c| {
            let mut comps = c.components();
            match comps.next() {
                None => false,
                Some(Component::RootDir) | Some(Component::Prefix(_)) => comps.next().is_some(),
                Some(_) => true,
            }
        });
        Self {
            single_file: false,
            base_prefix: common,
        }
    }

    pub fn format_stream(&self, stream: &str) -> String {
        if stream == "<stdin>" {
            return stream.to_string();
        }
        let (file_part, archive_suffix) = match stream.find('!') {
            Some(pos) => (&stream[..pos], &stream[pos..]),
            None => (stream, ""),
        };

        let rel_file = if self.single_file {
            Path::new(file_part)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_part.to_string())
        } else if let Some(ref base) = self.base_prefix {
            if let Ok(stripped) = Path::new(file_part).strip_prefix(base) {
                let s = stripped.to_string_lossy();
                if s.is_empty() {
                    Path::new(file_part)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| file_part.to_string())
                } else {
                    s.into_owned()
                }
            } else {
                file_part.to_string()
            }
        } else {
            file_part.to_string()
        };

        if archive_suffix.is_empty() {
            rel_file
        } else {
            format!("{rel_file}{archive_suffix}")
        }
    }

    pub fn format_handle(&self, stream: &str, sep: char, index: u64) -> String {
        let rel = self.format_stream(stream);
        ParsedHandle::format_handle(&rel, sep, index)
    }

    pub fn format_corrupt(&self, raw: &str) -> String {
        if let Some(ref base) = self.base_prefix {
            let base_str = base.to_string_lossy();
            let trimmed = base_str.trim_end_matches(['/', '\\']);
            if !trimmed.is_empty() {
                if let Some(rest) = raw.strip_prefix(trimmed) {
                    if let Some(after_sep) =
                        rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\'))
                    {
                        return after_sep.to_string();
                    }
                }
            }
        }
        raw.to_string()
    }
}

fn common_path_prefix(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let mut prefix: Vec<Component<'_>> = first.components().collect();
    for p in &paths[1..] {
        let comps: Vec<Component<'_>> = p.components().collect();
        let mut keep = 0;
        while keep < prefix.len() && keep < comps.len() && prefix[keep] == comps[keep] {
            keep += 1;
        }
        prefix.truncate(keep);
        if prefix.is_empty() {
            return None;
        }
    }
    let mut out = PathBuf::new();
    for c in prefix {
        out.push(c.as_os_str());
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}
