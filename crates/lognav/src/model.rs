use crate::timestamp::{format_ts, Ts};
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
        let s = s.trim();
        match s.to_ascii_uppercase().as_str() {
            "F" | "A" => Some(Level::Fatal),
            "E" => Some(Level::Error),
            "W" => Some(Level::Warn),
            "I" => Some(Level::Info),
            "D" => Some(Level::Debug),
            "T" | "V" => Some(Level::Trace),
            _ => Level::from_word(s),
        }
    }

    /// Level names used by common loggers, any case. Single letters are not words.
    pub fn from_word(s: &str) -> Option<Level> {
        if !(3..=13).contains(&s.len()) {
            return None;
        }
        match s.to_ascii_uppercase().as_str() {
            "FATAL" | "FATA" | "FTL" | "CRITICAL" | "CRIT" | "PANIC" | "DPANIC" | "EMERG"
            | "EMERGENCY" | "ALERT" => Some(Level::Fatal),
            "ERROR" | "ERR" | "ERRO" | "SEVERE" | "FAIL" => Some(Level::Error),
            "WARN" | "WARNING" | "WRN" => Some(Level::Warn),
            "INFO" | "INF" | "NOTICE" | "INFORMATION" | "INFORMATIONAL" => Some(Level::Info),
            "DEBUG" | "DEBU" | "DBG" | "DBUG" => Some(Level::Debug),
            "TRACE" | "TRC" | "TRCE" | "VERBOSE" => Some(Level::Trace),
            _ => None,
        }
    }

    /// Syslog severity 0 (emergency) to 7 (debug).
    pub fn from_syslog(sev: i64) -> Option<Level> {
        match sev {
            0..=2 => Some(Level::Fatal),
            3 => Some(Level::Error),
            4 => Some(Level::Warn),
            5 | 6 => Some(Level::Info),
            7 => Some(Level::Debug),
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
    /// Set when the signature is `message + varying error text`: the part without the error.
    pub group: Option<String>,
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
        /// Fields found inside the line: logfmt pairs or a JSON object after a transport prefix.
        attrs: Option<Value>,
    },
}

#[derive(Debug, Clone)]
pub struct Record {
    pub stream: String,
    pub index: u64,
    pub sep: char,
    pub raw_bytes: usize,
    pub ts: Option<Ts>,
    pub ts_field: Option<String>,
    pub level: Level,
    /// Physical lines from the first to the last one of this record.
    pub lines: u64,
    pub body: RecordBody,
    pub signal: Option<Signal>,
}

impl Record {
    pub fn handle(&self) -> String {
        ParsedHandle::format_handle(&self.stream, self.sep, self.index)
    }

    /// Structured fields of the record, whatever the line looked like on disk.
    pub fn fields(&self) -> Option<&Value> {
        match &self.body {
            RecordBody::Json { value, .. } => Some(value),
            RecordBody::Text { attrs, .. } => attrs.as_ref(),
            RecordBody::Logcat { .. } => None,
        }
    }

    /// ` <time>` to print before the record, or nothing when the printed record already shows it.
    pub fn ts_tag(&self, shown_fields: Option<&[String]>) -> String {
        let Some(ts) = self.ts else {
            return String::new();
        };
        let visible = match (&self.body, &self.ts_field) {
            (RecordBody::Json { value, .. }, Some(f)) => {
                value.get(f).is_some_and(Value::is_string)
                    && shown_fields.map_or(true, |fields| fields.contains(f))
            }
            _ => true,
        };
        if visible {
            String::new()
        } else {
            format!(" {}", format_ts(ts))
        }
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
                if let Some(v) = self.fields().and_then(|v| lookup_dot_path(v, field)) {
                    return Some(value_to_compact_str(v));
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
                RecordBody::Text { msg, raw, attrs } => {
                    if let Some(v) = attrs.as_ref().and_then(|a| lookup_dot_path(a, field)) {
                        return Some(value_to_compact_str(v));
                    }
                    match field {
                        "msg" | "message" => Some(msg.clone()),
                        "raw" | "line" => Some(raw.clone()),
                        _ => None,
                    }
                }
            },
        }
    }
}

pub fn lookup_dot_path<'a>(val: &'a Value, path: &str) -> Option<&'a Value> {
    // Flat dotted keys (`"log.level": …`) win over nesting
    if let Some(v) = val.get(path) {
        return Some(v);
    }
    if val.is_object() && !path.contains('.') {
        return None;
    }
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
    /// Credential files (`.env`, `id_rsa`, …): never opened
    pub secret: usize,
    pub corrupt: usize,
    pub partial: usize,
    /// Code and documents found by a folder walk
    pub source: usize,
    /// Dependency, version control and cache folders that a walk did not enter
    pub folders: usize,
}

/// Formats stream names and handles so long absolute paths aren't repeated on every line
/// inside the 4 KB budget. Short relative paths are printed as typed, so their handles work
/// in `show` as they are; anything else is relative to `base` (see `resolve`).
#[derive(Debug, Clone)]
pub struct DisplayRoot {
    base: Option<PathBuf>,
    /// Directories of the given paths
    dirs: Vec<PathBuf>,
}

impl DisplayRoot {
    pub fn from_paths(paths: &[String]) -> Self {
        let files: Vec<&Path> = paths.iter().filter(|p| *p != "-").map(Path::new).collect();
        let short = |p: &&Path| {
            let max = if p.is_dir() { 24 } else { 40 };
            p.is_relative() && p.as_os_str().len() <= max
        };
        let dirs: Vec<PathBuf> = files
            .iter()
            .map(|p| {
                if p.is_dir() {
                    p.to_path_buf()
                } else {
                    p.parent().unwrap_or(Path::new("")).to_path_buf()
                }
            })
            .collect();
        if files.iter().all(short) {
            return Self { base: None, dirs };
        }
        // A shared `/` is not worth a base
        let base = common_path_prefix(&dirs).filter(|c| c.parent().is_some());
        Self { base, dirs }
    }

    /// The directory printed handles are relative to, when they were shortened.
    pub fn base(&self) -> Option<&Path> {
        self.base.as_deref()
    }

    pub fn format_stream(&self, stream: &str) -> String {
        let (file, member) = stream.split_at(stream.find('!').unwrap_or(stream.len()));
        let shown = self
            .base
            .as_ref()
            .and_then(|base| Path::new(file).strip_prefix(base).ok())
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| rel.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.strip_prefix("./").unwrap_or(file).to_string());
        shown + member
    }

    pub fn format_handle(&self, stream: &str, sep: char, index: u64) -> String {
        ParsedHandle::format_handle(&self.format_stream(stream), sep, index)
    }

    /// Turn a printed stream name back into a path that can be opened.
    pub fn resolve(&self, stream: &str) -> String {
        let (file, member) = stream.split_at(stream.find('!').unwrap_or(stream.len()));
        if self.base.is_none() && Path::new(file).exists() {
            return stream.to_string();
        }
        self.base
            .iter()
            .chain(&self.dirs)
            .map(|dir| dir.join(file))
            .find(|p| p.exists())
            .map_or_else(
                || stream.to_string(),
                |p| p.to_string_lossy().into_owned() + member,
            )
    }
}

/// Quote a word for a copy-pasteable shell command.
pub fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_alphanumeric() || "-_./:#=@%+,".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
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
