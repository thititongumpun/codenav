use crate::debloat::{estimate_value_bytes, measure_fat_fields};
use crate::detect::detect_format;
use crate::model::{Format, Level, Record, RecordBody};
use crate::signal::{detect_json_signal, detect_text_signal};
use crate::timestamp::{extract_json_timestamp, extract_text_timestamp, parse_logcat_ts};
use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::ops::ControlFlow;
use std::sync::OnceLock;

const MAX_JSONL_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXT_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STACK_LINES: usize = 200;
const MAX_STACK_BYTES: usize = 64 * 1024;
const MAX_PENDING_LOGCAT_THREADS: usize = 64;

#[derive(Debug, Default, Clone)]
pub struct StreamOutcome {
    pub format: Option<Format>,
    pub records: u64,
    pub corrupt_records: usize,
    pub first_corrupt: Option<String>,
    pub partial: bool,
}

/// Reader that prepends an already-peeked prefix buffer before reading from `inner`.
pub struct PrefixReader<R> {
    prefix: Vec<u8>,
    pos: usize,
    inner: R,
}

impl<R: Read> PrefixReader<R> {
    pub fn new(prefix: Vec<u8>, inner: R) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl<R: Read> Read for PrefixReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let n = (self.prefix.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.prefix[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

/// Stream records from an already-peeked reader, invoking `cb` for every framed record.
pub fn stream_records<R: Read, F>(
    stream_name: &str,
    peek: Vec<u8>,
    rest: R,
    full_mode: bool,
    mut cb: F,
) -> io::Result<StreamOutcome>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let format = detect_format(&peek);
    let mut outcome = StreamOutcome {
        format: Some(format),
        ..Default::default()
    };

    let reader = PrefixReader::new(peek, rest);
    match format {
        Format::JsonArray => {
            stream_json_array(stream_name, reader, full_mode, &mut outcome, &mut cb)?;
        }
        Format::Jsonl => {
            stream_jsonl(stream_name, reader, &mut outcome, &mut cb)?;
        }
        Format::Logcat => {
            stream_logcat(stream_name, reader, &mut outcome, &mut cb)?;
        }
        Format::Text => {
            stream_text(stream_name, reader, &mut outcome, &mut cb)?;
        }
    }

    Ok(outcome)
}

// ============================================================================
// 1. TRUE STREAMING JSON ARRAY (`[...]`) — O(1) record RAM
// ============================================================================

const EARLY_STOP_SENTINEL: &str = "__LOGNAV_EARLY_STOP__";

struct BoundedValueSeed {
    max_scalar_bytes: usize,
}

impl<'de> DeserializeSeed<'de> for BoundedValueSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        deserializer.deserialize_any(BoundedValueVisitor {
            max_scalar_bytes: self.max_scalar_bytes,
        })
    }
}

struct BoundedValueVisitor {
    max_scalar_bytes: usize,
}

impl<'de> Visitor<'de> for BoundedValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Value::String(cap_scalar_string(v, self.max_scalar_bytes)))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        if v.len() <= self.max_scalar_bytes {
            Ok(Value::String(v))
        } else {
            Ok(Value::String(cap_scalar_string(&v, self.max_scalar_bytes)))
        }
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut vec = Vec::new();
        while let Some(elem) = seq.next_element_seed(BoundedValueSeed {
            max_scalar_bytes: self.max_scalar_bytes,
        })? {
            vec.push(elem);
        }
        Ok(Value::Array(vec))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut obj = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let val = map.next_value_seed(BoundedValueSeed {
                max_scalar_bytes: self.max_scalar_bytes,
            })?;
            obj.insert(key, val);
        }
        Ok(Value::Object(obj))
    }
}

fn cap_scalar_string(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...<truncated {}B>", &s[..end], s.len())
}

struct JsonArrayStreamSeed<'a, F> {
    stream_name: &'a str,
    max_scalar_bytes: usize,
    outcome: &'a mut StreamOutcome,
    cb: &'a mut F,
}

impl<'de, 'a, F> DeserializeSeed<'de> for JsonArrayStreamSeed<'a, F>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, 'a, F> Visitor<'de> for JsonArrayStreamSeed<'a, F>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON array of log records")
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut row: u64 = 0;
        while let Some(val) = seq.next_element_seed(BoundedValueSeed {
            max_scalar_bytes: self.max_scalar_bytes,
        })? {
            row += 1;
            self.outcome.records += 1;
            let raw_bytes = estimate_value_bytes(&val);
            let rec = build_json_record(self.stream_name, row, '#', raw_bytes, val);
            if matches!((self.cb)(rec), ControlFlow::Break(())) {
                return Err(de::Error::custom(EARLY_STOP_SENTINEL));
            }
        }
        Ok(())
    }
}

/// Strip leading UTF-8 BOM from a `BufRead` before handing to `serde_json::Deserializer`.
struct BomStrippingReader<R> {
    inner: R,
    checked_bom: bool,
    pending: [u8; 3],
    pending_pos: usize,
    pending_len: usize,
}

impl<R: Read> BomStrippingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            checked_bom: false,
            pending: [0; 3],
            pending_pos: 0,
            pending_len: 0,
        }
    }
}

impl<R: Read> Read for BomStrippingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.checked_bom {
            self.checked_bom = true;
            let mut n = 0;
            while n < 3 {
                let r = self.inner.read(&mut self.pending[n..3])?;
                if r == 0 {
                    break;
                }
                n += r;
            }
            if n == 3 && self.pending == [0xEF, 0xBB, 0xBF] {
                self.pending_len = 0;
            } else {
                self.pending_len = n;
            }
        }
        if self.pending_pos < self.pending_len {
            let n = (self.pending_len - self.pending_pos).min(buf.len());
            buf[..n].copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + n]);
            self.pending_pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

fn stream_json_array<R: Read, F>(
    stream_name: &str,
    reader: R,
    full_mode: bool,
    outcome: &mut StreamOutcome,
    cb: &mut F,
) -> io::Result<()>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let buf_reader = BufReader::with_capacity(64 * 1024, BomStrippingReader::new(reader));
    let mut de = serde_json::Deserializer::from_reader(buf_reader);
    let max_scalar_bytes = if full_mode {
        32 * 1024 * 1024
    } else {
        4 * 1024 * 1024
    };

    let seed = JsonArrayStreamSeed {
        stream_name,
        max_scalar_bytes,
        outcome,
        cb,
    };

    match seed.deserialize(&mut de) {
        Ok(()) => Ok(()),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains(EARLY_STOP_SENTINEL) {
                Ok(())
            } else {
                // Truncated or malformed JSON array: preserve all records emitted so far
                outcome.corrupt_records += 1;
                outcome.partial = true;
                if outcome.first_corrupt.is_none() {
                    outcome.first_corrupt = Some(format!(
                        "{stream_name}#{}: {msg}",
                        outcome.records + 1
                    ));
                }
                Ok(())
            }
        }
    }
}

// ============================================================================
// 2. JSONL / NDJSON STREAMING (with NUL/corrupt line resync at next '\n')
// ============================================================================

fn stream_jsonl<R: Read, F>(
    stream_name: &str,
    reader: R,
    outcome: &mut StreamOutcome,
    cb: &mut F,
) -> io::Result<()>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut br = BufReader::with_capacity(64 * 1024, reader);
    let mut buf = Vec::with_capacity(4096);
    let mut line_no: u64 = 0;

    loop {
        buf.clear();
        let (n, overflow) = read_line_bounded(&mut br, &mut buf, MAX_JSONL_LINE_BYTES)?;
        if n == 0 && !overflow {
            break;
        }
        line_no += 1;

        if overflow {
            outcome.corrupt_records += 1;
            if outcome.first_corrupt.is_none() {
                outcome.first_corrupt = Some(format!(
                    "{stream_name}:{line_no} (line exceeds {}B cap)",
                    MAX_JSONL_LINE_BYTES
                ));
            }
            continue;
        }

        let mut slice: &[u8] = &buf;
        if line_no == 1 && slice.starts_with(&[0xEF, 0xBB, 0xBF]) {
            slice = &slice[3..];
        }
        while slice.ends_with(b"\n") || slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        if slice.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }

        // Check for NUL bytes (corrupt binary/NUL line -> resync at next '\n', never abort!)
        if memchr::memchr(0, slice).is_some() {
            outcome.corrupt_records += 1;
            if outcome.first_corrupt.is_none() {
                outcome.first_corrupt = Some(format!(
                    "{stream_name}:{line_no} (corrupt NUL bytes, {}B)",
                    slice.len()
                ));
            }
            continue;
        }

        match serde_json::from_slice::<Value>(slice) {
            Ok(val) => {
                outcome.records += 1;
                let rec = build_json_record(stream_name, line_no, ':', slice.len(), val);
                if matches!(cb(rec), ControlFlow::Break(())) {
                    break;
                }
            }
            Err(e) => {
                outcome.corrupt_records += 1;
                if outcome.first_corrupt.is_none() {
                    outcome.first_corrupt = Some(format!("{stream_name}:{line_no} ({e})"));
                }
            }
        }
    }

    Ok(())
}

fn build_json_record(
    stream_name: &str,
    index: u64,
    sep: char,
    raw_bytes: usize,
    val: Value,
) -> Record {
    // Signal-Before-Prune: inspect full value BEFORE any shrinking!
    let (level, signal, _is_4xx) = detect_json_signal(&val);
    let fat_fields = measure_fat_fields(&val);
    let (ts_ms, ts_has_year, ts_field) = match extract_json_timestamp(&val) {
        Some((ms, hy, field)) => (Some(ms), hy, Some(field)),
        None => (None, true, None),
    };

    Record {
        stream: stream_name.to_string(),
        index,
        sep,
        raw_bytes,
        ts_ms,
        ts_has_year,
        ts_field,
        level,
        body: RecordBody::Json {
            value: val,
            fat_fields,
        },
        signal,
    }
}

// ============================================================================
// 3. ANDROID LOGCAT STREAMING (per-PID/TID stacktrace attachment)
// ============================================================================

fn logcat_parse_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(\d{2}-\d{2}\s+\d{2}:\d{2}:\d{2}\.\d{3})\s+(\d+)\s+(\d+)\s+([VDIWEFA])\s+([^:]+?)\s*:\s?(.*)$",
        )
        .unwrap()
    })
}

struct PendingLogcat {
    start_line: u64,
    ts_ms: Option<i64>,
    level: Level,
    pid: String,
    tid: String,
    tag: String,
    msg: String,
    raw: String,
    extra_lines: usize,
}

fn stream_logcat<R: Read, F>(
    stream_name: &str,
    reader: R,
    outcome: &mut StreamOutcome,
    cb: &mut F,
) -> io::Result<()>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut br = BufReader::with_capacity(64 * 1024, reader);
    let mut buf = Vec::with_capacity(1024);
    let mut line_no: u64 = 0;
    let re = logcat_parse_re();

    // Active pending records keyed by (pid, tid) so interleaved threads never corrupt stacktraces
    let mut pending: HashMap<(String, String), PendingLogcat> = HashMap::new();
    let mut last_key: Option<(String, String)> = None;

    let emit_pending = |p: PendingLogcat, outcome: &mut StreamOutcome, cb: &mut F| -> ControlFlow<()> {
        outcome.records += 1;
        let (level, signal) = detect_text_signal(&p.msg, p.level);
        let raw_bytes = p.raw.len();
        let rec = Record {
            stream: stream_name.to_string(),
            index: p.start_line,
            sep: ':',
            raw_bytes,
            ts_ms: p.ts_ms,
            ts_has_year: false,
            ts_field: None,
            level,
            body: RecordBody::Logcat {
                pid: p.pid,
                tid: p.tid,
                tag: p.tag,
                msg: p.msg,
                raw: p.raw,
            },
            signal,
        };
        cb(rec)
    };

    let mut stopped = false;

    loop {
        buf.clear();
        let (n, overflow) = read_line_bounded(&mut br, &mut buf, MAX_TEXT_LINE_BYTES)?;
        if n == 0 && !overflow {
            break;
        }
        line_no += 1;

        let mut slice: &[u8] = &buf;
        if line_no == 1 && slice.starts_with(&[0xEF, 0xBB, 0xBF]) {
            slice = &slice[3..];
        }
        while slice.ends_with(b"\n") || slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        if slice.is_empty() {
            continue;
        }

        let lossy = String::from_utf8_lossy(slice);
        let clean = strip_ansi(&lossy);
        if clean.trim().is_empty() || clean.starts_with("--------- beginning of") {
            continue;
        }

        if let Some(caps) = re.captures(&clean) {
            let ts_str = &caps[1];
            let pid = caps[2].to_string();
            let tid = caps[3].to_string();
            let lvl_char = &caps[4];
            let tag = caps[5].trim().to_string();
            let msg = caps[6].to_string();
            let level = Level::parse_str(lvl_char).unwrap_or(Level::Unknown);
            let ts_ms = parse_logcat_ts(ts_str);
            let key = (pid.clone(), tid.clone());

            let should_attach = pending.get(&key).is_some_and(|prev| {
                prev.extra_lines < MAX_STACK_LINES
                    && prev.raw.len() < MAX_STACK_BYTES
                    && prev.tag == tag
                    && is_logcat_continuation(&msg, prev)
            });

            if should_attach {
                if let Some(prev) = pending.get_mut(&key) {
                    prev.msg.push('\n');
                    prev.msg.push_str(&msg);
                    prev.raw.push('\n');
                    prev.raw.push_str(&clean);
                    prev.extra_lines += 1;
                }
            } else {
                if let Some(prev) = pending.remove(&key) {
                    if matches!(emit_pending(prev, outcome, cb), ControlFlow::Break(())) {
                        stopped = true;
                        break;
                    }
                }
                // Evict oldest if map grows beyond bound
                if pending.len() >= MAX_PENDING_LOGCAT_THREADS {
                    if let Some(oldest_key) = pending
                        .iter()
                        .min_by_key(|(_, v)| v.start_line)
                        .map(|(k, _)| k.clone())
                    {
                        if let Some(evicted) = pending.remove(&oldest_key) {
                            if matches!(emit_pending(evicted, outcome, cb), ControlFlow::Break(())) {
                                stopped = true;
                                break;
                            }
                        }
                    }
                }
                pending.insert(
                    key.clone(),
                    PendingLogcat {
                        start_line: line_no,
                        ts_ms,
                        level,
                        pid,
                        tid,
                        tag,
                        msg,
                        raw: clean.into_owned(),
                        extra_lines: 0,
                    },
                );
            }
            last_key = Some(key);
        } else {
            // Raw non-header line inside a logcat file: attach to last_key if stacktrace frame
            let attached = if let Some(ref lk) = last_key {
                if let Some(prev) = pending.get_mut(lk) {
                    if prev.extra_lines < MAX_STACK_LINES
                        && prev.raw.len() < MAX_STACK_BYTES
                        && is_stacktrace_continuation(&clean, &prev.msg)
                    {
                        prev.msg.push('\n');
                        prev.msg.push_str(&clean);
                        prev.raw.push('\n');
                        prev.raw.push_str(&clean);
                        prev.extra_lines += 1;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if !attached {
                outcome.records += 1;
                let (level, signal) = detect_text_signal(&clean, Level::Unknown);
                let raw_bytes = clean.len();
                let owned = clean.into_owned();
                let rec = Record {
                    stream: stream_name.to_string(),
                    index: line_no,
                    sep: ':',
                    raw_bytes,
                    ts_ms: extract_text_timestamp(&owned).map(|(ms, _)| ms),
                    ts_has_year: false,
                    ts_field: None,
                    level,
                    body: RecordBody::Text {
                        msg: owned.clone(),
                        raw: owned,
                    },
                    signal,
                };
                if matches!(cb(rec), ControlFlow::Break(())) {
                    stopped = true;
                    break;
                }
            }
        }
    }

    if !stopped && !pending.is_empty() {
        // Flush remaining pending records in ascending start_line order
        let mut ordered: BTreeMap<u64, PendingLogcat> = BTreeMap::new();
        for (_, p) in pending {
            ordered.insert(p.start_line, p);
        }
        for (_, p) in ordered {
            if matches!(emit_pending(p, outcome, cb), ControlFlow::Break(())) {
                break;
            }
        }
    }

    Ok(())
}

fn is_logcat_continuation(msg: &str, prev: &PendingLogcat) -> bool {
    let trimmed = msg.trim_start();
    if msg.starts_with('\t')
        || msg.starts_with("  ")
        || trimmed.starts_with("at ")
        || trimmed.starts_with("Caused by:")
        || trimmed.starts_with("Suppressed:")
        || (trimmed.starts_with("... ") && trimmed.ends_with(" more"))
    {
        return true;
    }
    if prev.level >= Level::Error
        && (prev.tag == "AndroidRuntime" || prev.tag == "System.err")
        && (trimmed.starts_with("Process:") || trimmed.starts_with("PID:"))
    {
        return true;
    }
    false
}

// ============================================================================
// 4. PLAIN TEXT STREAMING (CR progress bars, ANSI strip, multi-line stacktraces)
// ============================================================================

struct PendingText {
    start_line: u64,
    ts_ms: Option<i64>,
    ts_has_year: bool,
    raw: String,
    extra_lines: usize,
    in_py_traceback: bool,
    in_rust_panic: bool,
}

fn stream_text<R: Read, F>(
    stream_name: &str,
    reader: R,
    outcome: &mut StreamOutcome,
    cb: &mut F,
) -> io::Result<()>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut br = BufReader::with_capacity(64 * 1024, reader);
    let mut buf = Vec::with_capacity(4096);
    let mut line_no: u64 = 0;
    let mut pending: Option<PendingText> = None;
    let mut stopped = false;

    let flush = |pending: &mut Option<PendingText>,
                 outcome: &mut StreamOutcome,
                 cb: &mut F|
     -> ControlFlow<()> {
        if let Some(p) = pending.take() {
            outcome.records += 1;
            let (level, signal) = detect_text_signal(&p.raw, Level::Unknown);
            let raw_bytes = p.raw.len();
            let rec = Record {
                stream: stream_name.to_string(),
                index: p.start_line,
                sep: ':',
                raw_bytes,
                ts_ms: p.ts_ms,
                ts_has_year: p.ts_has_year,
                ts_field: None,
                level,
                body: RecordBody::Text {
                    msg: p.raw.clone(),
                    raw: p.raw,
                },
                signal,
            };
            return cb(rec);
        }
        ControlFlow::Continue(())
    };

    loop {
        buf.clear();
        let (n, overflow) = read_line_bounded(&mut br, &mut buf, MAX_TEXT_LINE_BYTES)?;
        if n == 0 && !overflow {
            break;
        }
        line_no += 1;

        let mut slice: &[u8] = &buf;
        if line_no == 1 && slice.starts_with(&[0xEF, 0xBB, 0xBF]) {
            slice = &slice[3..];
        }
        while slice.ends_with(b"\n") || slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        if slice.is_empty() {
            continue;
        }

        // Handle standalone '\r' progress bars cleanly by splitting on '\r'
        let segments: Vec<&[u8]> = if memchr::memchr(b'\r', slice).is_some() {
            slice.split(|&b| b == b'\r').filter(|s| !s.is_empty()).collect()
        } else {
            vec![slice]
        };

        for seg in segments {
            let lossy = String::from_utf8_lossy(seg);
            let clean = strip_ansi(&lossy);
            if clean.trim().is_empty() {
                continue;
            }

            let can_attach = pending.as_ref().is_some_and(|p| {
                p.extra_lines < MAX_STACK_LINES
                    && p.raw.len() < MAX_STACK_BYTES
                    && should_attach_text_continuation(&clean, p)
            });

            if can_attach {
                if let Some(p) = pending.as_mut() {
                    p.raw.push('\n');
                    p.raw.push_str(&clean);
                    p.extra_lines += 1;
                    // End Python traceback once the unindented exception line is attached
                    if p.in_py_traceback
                        && !clean.starts_with(' ')
                        && !clean.starts_with('\t')
                        && !clean.starts_with("Traceback")
                    {
                        p.in_py_traceback = false;
                    }
                }
            } else {
                if matches!(flush(&mut pending, outcome, cb), ControlFlow::Break(())) {
                    stopped = true;
                    break;
                }
                let (ts_ms, ts_has_year) = match extract_text_timestamp(&clean) {
                    Some((ms, hy)) => (Some(ms), hy),
                    None => (None, true),
                };
                let in_py_traceback = clean.contains("Traceback (most recent call last):");
                let in_rust_panic =
                    clean.contains("panicked at") || clean.contains("stack backtrace:");
                pending = Some(PendingText {
                    start_line: line_no,
                    ts_ms,
                    ts_has_year,
                    raw: clean.into_owned(),
                    extra_lines: 0,
                    in_py_traceback,
                    in_rust_panic,
                });
            }
        }

        if stopped {
            break;
        }
    }

    if !stopped {
        let _ = flush(&mut pending, outcome, cb);
    }

    Ok(())
}

fn should_attach_text_continuation(line: &str, prev: &PendingText) -> bool {
    // A line with a timestamp or explicit top-level log level prefix starts a NEW record
    if extract_text_timestamp(line).is_some() {
        return false;
    }
    if starts_with_top_level_prefix(line) {
        return false;
    }

    // Active Python traceback: attach indented frames AND the final `ErrorType: msg` line
    if prev.in_py_traceback {
        return true;
    }

    // Active Rust panic/backtrace (Rust prints the panic message on the line immediately after `panicked at ...:`)
    if prev.in_rust_panic {
        let trimmed = line.trim_start();
        if prev.extra_lines == 0 && !trimmed.is_empty() {
            return true;
        }
        if line.starts_with(' ')
            || line.starts_with('\t')
            || trimmed.starts_with("note:")
            || trimmed.starts_with("stack backtrace:")
        {
            return true;
        }
    }

    is_stacktrace_continuation(line, &prev.raw)
}

fn is_stacktrace_continuation(line: &str, prev_text: &str) -> bool {
    let trimmed = line.trim_start();
    if line.starts_with("\tat ")
        || line.starts_with("    at ")
        || line.starts_with("\t... ")
        || trimmed.starts_with("Caused by:")
        || trimmed.starts_with("Suppressed:")
        || line.starts_with("  File \"")
        || (trimmed.starts_with("... ") && trimmed.ends_with(" more"))
    {
        return true;
    }
    // Indented continuation line when parent looks like an exception/error/panic/traceback
    if (line.starts_with('\t') || line.starts_with("  "))
        && (prev_text.contains("Exception")
            || prev_text.contains("Error")
            || prev_text.contains("Traceback")
            || prev_text.contains("panicked at")
            || prev_text.contains("stack backtrace:")
            || prev_text.contains("ERROR")
            || prev_text.contains("FATAL"))
    {
        return true;
    }
    false
}

fn starts_with_top_level_prefix(line: &str) -> bool {
    if line.starts_with(' ') || line.starts_with('\t') {
        return false;
    }
    let prefixes = [
        "INFO", "WARN", "WARNING", "ERROR", "FATAL", "DEBUG", "TRACE", "[INFO]", "[WARN]",
        "[ERROR]", "[FATAL]", "[DEBUG]", "[TRACE]",
    ];
    for p in prefixes {
        if let Some(rest) = line.strip_prefix(p) {
            if rest.is_empty()
                || rest.starts_with(' ')
                || rest.starts_with('\t')
                || rest.starts_with(':')
                || rest.starts_with('-')
                || rest.starts_with(']')
            {
                return true;
            }
        }
    }
    false
}

// ============================================================================
// Helpers: Bounded line reading & fast ANSI stripping
// ============================================================================

/// Read up to `'\n'` into `buf`, capping allocation at `max_bytes`.
/// Returns `(bytes_stored, overflowed)`. If overflowed, drains until next `'\n'` or EOF.
fn read_line_bounded<R: BufRead>(
    br: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<(usize, bool)> {
    let mut total = 0usize;
    let mut overflow = false;
    loop {
        let avail = br.fill_buf()?;
        if avail.is_empty() {
            return Ok((total, overflow));
        }
        if let Some(nl) = memchr::memchr(b'\n', avail) {
            let take = nl + 1;
            if !overflow {
                if total + take <= max_bytes {
                    buf.extend_from_slice(&avail[..take]);
                    total += take;
                } else {
                    overflow = true;
                }
            }
            br.consume(take);
            return Ok((total, overflow));
        } else {
            let len = avail.len();
            if !overflow {
                if total + len <= max_bytes {
                    buf.extend_from_slice(avail);
                    total += len;
                } else {
                    overflow = true;
                }
            }
            br.consume(len);
        }
    }
}

/// Strip ANSI escape sequences (CSI, OSC, 2-byte ESC) with zero allocation when absent.
pub fn strip_ansi(s: &str) -> std::borrow::Cow<'_, str> {
    if memchr::memchr(0x1B, s.as_bytes()).is_none() {
        return std::borrow::Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI: ESC [ ... final byte 0x40..=0x7E
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC: ESC ] ... BEL (0x07) or ST (ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    // Single char escape
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    std::borrow::Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}
