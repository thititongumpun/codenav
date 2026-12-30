use crate::debloat::{estimate_value_bytes, measure_fat_fields};
use crate::detect::detect_format;
use crate::model::{Format, Level, Record, RecordBody};
use crate::signal::{
    analyze_text, detect_json_signal, detect_text_level, detect_text_signal,
    extract_service_prefix, first_msg_str, is_dotnet_header,
};
use crate::timestamp::{
    extract_json_timestamp, extract_text_timestamp, new_year_shift, parse_timestamp_str, Ts, TsKind,
};
use ::redact::{style_of, Announced, Blocks, Style};
use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::ops::ControlFlow;
use std::sync::OnceLock;

const MAX_JSONL_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXT_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STACK_LINES: usize = 200;
const MAX_STACK_BYTES: usize = 64 * 1024;
const MAX_PENDING_LOGCAT: usize = 256;

#[derive(Debug, Default, Clone)]
pub struct StreamOutcome {
    pub format: Option<Format>,
    pub records: u64,
    pub corrupt_records: usize,
    pub first_corrupt: Option<String>,
    pub partial: bool,
}

impl StreamOutcome {
    fn corrupt(&mut self, describe: impl FnOnce() -> String) {
        self.corrupt_records += 1;
        self.first_corrupt.get_or_insert_with(describe);
    }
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

/// Decodes UTF-16 with a BOM to UTF-8.
struct Utf16Reader<R> {
    inner: R,
    big_endian: Option<bool>,
    raw: Vec<u8>,
    out: VecDeque<u8>,
}

impl<R: Read> Utf16Reader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            big_endian: None,
            raw: Vec::new(),
            out: VecDeque::new(),
        }
    }
}

impl<R: Read> Read for Utf16Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.out.is_empty() {
            let mut chunk = [0u8; 8 * 1024];
            let n = self.inner.read(&mut chunk)?;
            self.raw.extend_from_slice(&chunk[..n]);
            if self.big_endian.is_none() && self.raw.len() >= 2 {
                self.big_endian = Some(self.raw[0] == 0xFE);
                self.raw.drain(..2);
            }
            let be = self.big_endian.unwrap_or(false);
            let mut units: Vec<u16> = self
                .raw
                .as_chunks::<2>().0.iter()
                .map(|p| {
                    if be {
                        u16::from_be_bytes([p[0], p[1]])
                    } else {
                        u16::from_le_bytes([p[0], p[1]])
                    }
                })
                .collect();
            // Keep a surrogate pair together across reads
            if n > 0 && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                units.pop();
            }
            self.raw.drain(..units.len() * 2);
            let text: String = char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            self.out.extend(text.into_bytes());
            if n == 0 {
                break;
            }
        }
        self.out.read(buf)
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
    // PowerShell `>` writes UTF-16
    if peek.starts_with(&[0xFF, 0xFE]) || peek.starts_with(&[0xFE, 0xFF]) {
        let mut reader = Utf16Reader::new(PrefixReader::new(peek, rest));
        let mut head = Vec::new();
        reader.by_ref().take(8 * 1024).read_to_end(&mut head)?;
        let rest: Box<dyn Read + '_> = Box::new(reader);
        return stream_records(stream_name, head, rest, full_mode, cb);
    }

    let format = detect_format(&peek);
    let mut outcome = StreamOutcome {
        format: Some(format),
        ..Default::default()
    };

    // Logs without a year: keep counting up across New Year
    let mut year_shift = 0;
    let mut last: Option<i64> = None;
    let mut cb = |mut rec: Record| {
        if let Some((ms, TsKind::NoYear)) = &mut rec.ts {
            *ms += year_shift;
            if let Some(last) = last {
                let shift = new_year_shift(*ms, last);
                year_shift += shift;
                *ms += shift;
            }
            last = Some(*ms);
        }
        cb(rec)
    };

    let reader = PrefixReader::new(peek, rest);
    match format {
        Format::JsonArray => {
            stream_json_array(stream_name, reader, full_mode, &mut outcome, &mut cb)?;
        }
        Format::Logcat => {
            stream_logcat(stream_name, reader, &mut outcome, &mut cb)?;
        }
        Format::Jsonl | Format::Text => {
            let jsonl = format == Format::Jsonl;
            stream_lines(stream_name, reader, jsonl, 0, &mut outcome, &mut cb)?;
        }
    }

    Ok(outcome)
}

// ============================================================================
// 1. TRUE STREAMING JSON ARRAY (`[...]`) — O(1) record RAM; also pretty-printed objects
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
    /// The first element is made up (see `Resume`).
    skip_first: bool,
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
        deserializer.deserialize_any(self)
    }
}

impl<'de, 'a, F> Visitor<'de> for JsonArrayStreamSeed<'a, F>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON array or object of log records")
    }

    fn visit_seq<A>(mut self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while let Some(val) = seq.next_element_seed(BoundedValueSeed {
            max_scalar_bytes: self.max_scalar_bytes,
        })? {
            if std::mem::take(&mut self.skip_first) {
                continue;
            }
            if self.emit(val).is_break() {
                return Err(de::Error::custom(EARLY_STOP_SENTINEL));
            }
        }
        Ok(())
    }

    fn visit_map<A>(mut self, map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut val = BoundedValueVisitor {
            max_scalar_bytes: self.max_scalar_bytes,
        }
        .visit_map(map)?;
        // `{"logs": [{…}, {…}]}`: the records are inside, unless the object is a record itself
        let is_rows = |v: &Value| v[0].is_object();
        let wrapper = WRAPPER_KEYS
            .iter()
            .find(|k| val.get(**k).is_some_and(is_rows))
            .filter(|_| {
                let (level, signal, _) = detect_json_signal(&val);
                level == Level::Unknown
                    && signal.is_none()
                    && extract_json_timestamp(&val).is_none()
                    && first_msg_str(&val).is_none()
            });
        let mut rows = match wrapper.and_then(|k| val.as_object_mut()?.remove(*k)) {
            Some(Value::Array(rows)) => rows,
            _ => Vec::new(),
        };
        // What was next to the list (`total`, `nextToken`) stays searchable
        if val
            .as_object()
            .is_none_or(|o| rows.is_empty() || !o.is_empty())
        {
            rows.push(val);
        }
        for row in rows {
            if self.emit(row).is_break() {
                return Err(de::Error::custom(EARLY_STOP_SENTINEL));
            }
        }
        Ok(())
    }
}

/// Keys that exporters and log APIs put their record list under.
pub const WRAPPER_KEYS: &[&str] = &[
    "logs",
    "records",
    "Records",
    "entries",
    "events",
    "logEvents",
    "items",
    "hits",
    "results",
    "data",
];

impl<F> JsonArrayStreamSeed<'_, F>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    /// Read an array element by element from memory, much faster than serde_json's own reader.
    /// `Break` when the callback wants no more records, `None` after the closing bracket.
    ///
    /// Everything but plain good elements is left to serde_json, and nothing is read that it would
    /// not read: errors, their positions and byte counts stay the same.
    fn read_elements<R: Read>(
        &mut self,
        reader: &mut LineCountingReader<R>,
    ) -> ControlFlow<(), Option<Resume>> {
        // JSON has no form feed
        const SPACE: &[u8] = b" \t\n\r";
        let first_line = reader.lines;
        reader.column = 0;
        reader.consume(1);
        let mut head = b"[".to_vec();
        loop {
            let mut next = reader.next_byte(SPACE);
            let mut expected = head.len() == 1;
            if let Ok(Some(b']')) = next {
                reader.consume(1);
                return ControlFlow::Continue(None);
            }
            if let (false, Ok(Some(b','))) = (expected, &next) {
                reader.consume(1);
                head.push(b',');
                next = reader.next_byte(SPACE);
                expected = true;
            }
            let made_up = head.len();
            let line = (reader.lines - first_line) as usize + 1;
            let column = reader.column;
            let val = match next {
                Ok(Some(b'{' | b'[')) if expected => self.read_element(reader, &mut head),
                Ok(_) => None,
                Err(e) => {
                    reader.failed = Some(e);
                    None
                }
            };
            let Some(val) = val else {
                return ControlFlow::Continue(Some(Resume {
                    head,
                    made_up,
                    line,
                    column,
                }));
            };
            self.emit(val)?;
            head.clear();
            head.extend(b"[null");
        }
    }

    /// The object or array that starts here, or `None` when serde_json has to look at it. What was
    /// taken from the reader is added to `head`.
    fn read_element<R: Read>(
        &self,
        reader: &mut LineCountingReader<R>,
        head: &mut Vec<u8>,
    ) -> Option<Value> {
        // serde_json allows 127 levels, and the array around this is one
        const MAX_DEPTH: usize = 126;
        // Each part is parsed again with the next one: of a large element that is slower
        const MAX_PART_BYTES: usize = 32 * 1024;
        let start = head.len();
        let (mut depth, mut quoted, mut escaped) = (0, false, false);
        loop {
            let chunk = match reader.inner.fill_buf() {
                Ok(chunk) => chunk,
                Err(e) => {
                    reader.failed = Some(e);
                    return None;
                }
            };
            let mut end = 0;
            while end < chunk.len() {
                if quoted && !escaped {
                    match memchr::memchr2(b'"', b'\\', &chunk[end..]) {
                        Some(skip) => end += skip,
                        None => {
                            end = chunk.len();
                            break;
                        }
                    }
                }
                let byte = chunk[end];
                end += 1;
                match byte {
                    _ if escaped => escaped = false,
                    b'\\' => escaped = true,
                    b'"' => quoted = !quoted,
                    b'{' | b'[' if depth == MAX_DEPTH => return None,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if end == 0 {
                return None;
            }
            head.extend_from_slice(&chunk[..end]);
            reader.consume(end);
            if depth > 0 && head.len() > MAX_PART_BYTES {
                return None;
            }
            // Also for a part of an element: serde_json would not read on after an error in it
            let seed = BoundedValueSeed {
                max_scalar_bytes: self.max_scalar_bytes,
            };
            match seed.deserialize(&mut serde_json::Deserializer::from_slice(&head[start..])) {
                Ok(val) if depth == 0 => return Some(val),
                Err(e) if depth > 0 && e.is_eof() => {}
                _ => return None,
            }
        }
    }

    fn emit(&mut self, val: Value) -> ControlFlow<()> {
        self.outcome.records += 1;
        let raw_bytes = estimate_value_bytes(&val);
        let row = self.outcome.records;
        (self.cb)(build_json_record(
            self.stream_name,
            row,
            '#',
            raw_bytes,
            val,
        ))
    }
}

/// Where serde_json takes over an array of which the first elements are already read.
struct Resume {
    /// `[null,` in place of what was read before, then the start of the next element
    head: Vec<u8>,
    /// Length of that `[null,`
    made_up: usize,
    /// Position in the array of what comes after it
    line: usize,
    column: usize,
}

impl Resume {
    /// The error with its position in the array instead of in `head`.
    fn describe(&self, e: &serde_json::Error) -> String {
        let msg = e.to_string();
        let position = format!(" at line {} column {}", e.line(), e.column());
        let Some(what) = msg.strip_suffix(&position) else {
            return msg;
        };
        let (line, column) = match e.line() {
            1 => (self.line, self.column + e.column() - self.made_up),
            n => (self.line + n - 1, e.column()),
        };
        format!("{what} at line {line} column {column}")
    }
}

/// Counts the lines that a JSON parser reads, so that text after a JSON value gets the right
/// line number.
struct LineCountingReader<R> {
    inner: BufReader<R>,
    lines: u64,
    /// Bytes since the last line break, as far as `consume` took them
    column: usize,
    /// An error of `inner` that the parser has to see
    failed: Option<io::Error>,
}

impl<R: Read> Read for LineCountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // serde_json asks for one byte at a time
        if let ([byte], Some(&next)) = (&mut *buf, self.inner.buffer().first()) {
            *byte = next;
            self.lines += u64::from(next == b'\n');
            self.inner.consume(1);
            return Ok(1);
        }
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        let n = self.inner.read(buf)?;
        self.lines += buf[..n].iter().filter(|b| **b == b'\n').count() as u64;
        Ok(n)
    }
}

impl<R: Read> LineCountingReader<R> {
    fn consume(&mut self, n: usize) {
        let bytes = &self.inner.buffer()[..n];
        self.lines += memchr::memchr_iter(b'\n', bytes).count() as u64;
        self.column = match memchr::memrchr(b'\n', bytes) {
            Some(at) => n - at - 1,
            None => self.column + n,
        };
        self.inner.consume(n);
    }

    /// Skip white space and return the byte after it without consuming that.
    fn next_byte(&mut self, space: &[u8]) -> io::Result<Option<u8>> {
        loop {
            let Some(&b) = self.inner.fill_buf()?.first() else {
                return Ok(None);
            };
            if !space.contains(&b) {
                return Ok(Some(b));
            }
            self.consume(1);
        }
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
    let mut reader = LineCountingReader {
        inner: BufReader::with_capacity(64 * 1024, reader),
        lines: 0,
        column: 0,
        failed: None,
    };
    if reader.inner.fill_buf()?.starts_with(&[0xEF, 0xBB, 0xBF]) {
        reader.inner.consume(3);
    }
    let max_scalar_bytes = if full_mode {
        32 * 1024 * 1024
    } else {
        4 * 1024 * 1024
    };

    // One value, or several (`[…]\n[…]`, `{…}\n{…}`), or a JSON dump with log lines after it
    while let Some(first) = reader.next_byte(b" \t\n\x0C\r")? {
        if !matches!(first, b'[' | b'{') {
            let line_no = reader.lines;
            return stream_lines(stream_name, reader.inner, false, line_no, outcome, cb);
        }
        let mut seed = JsonArrayStreamSeed {
            stream_name,
            max_scalar_bytes,
            skip_first: false,
            outcome,
            cb,
        };
        let mut resume = Resume {
            head: Vec::new(),
            made_up: 0,
            line: 1,
            column: 0,
        };
        if first == b'[' {
            resume = match seed.read_elements(&mut reader) {
                ControlFlow::Continue(Some(resume)) => resume,
                ControlFlow::Continue(None) => continue,
                ControlFlow::Break(()) => return Ok(()),
            };
            seed.skip_first = resume.made_up > 1;
        }
        // The parser stops right after the closing bracket
        let head = std::mem::take(&mut resume.head);
        let mut de = serde_json::Deserializer::from_reader(PrefixReader::new(head, &mut reader));
        if let Err(e) = seed.deserialize(&mut de) {
            let msg = resume.describe(&e);
            if msg.contains(EARLY_STOP_SENTINEL) {
                return Ok(());
            }
            // Truncated or malformed JSON: preserve all records emitted so far
            outcome.partial = true;
            let row = outcome.records + 1;
            outcome.corrupt(|| format!("{stream_name}#{row}: {msg}"));
            if first == b'[' || e.is_eof() {
                return Ok(());
            }
            // A broken object: go on line by line after it
            let mut rest_of_line = Vec::new();
            read_line_bounded(&mut reader.inner, &mut rest_of_line, MAX_TEXT_LINE_BYTES)?;
            let line_no = reader.lines + 1;
            return stream_lines(stream_name, reader.inner, false, line_no, outcome, cb);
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
    let (ts, ts_field) = extract_json_timestamp(&val).unzip();

    Record {
        stream: stream_name.to_string(),
        index,
        sep,
        raw_bytes,
        ts,
        ts_field,
        level,
        lines: 1,
        body: RecordBody::Json {
            value: val,
            fat_fields,
        },
        signal,
    }
}

// ============================================================================
// 2. ANDROID LOGCAT STREAMING (per-PID/TID stacktrace attachment)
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
    ts: Option<Ts>,
    level: Level,
    pid: String,
    tid: String,
    tag: String,
    msg: String,
    raw: String,
    extra_lines: usize,
    last_line: u64,
    /// Its thread has logged something else since, so nothing more can be attached.
    closed: bool,
}

impl PendingLogcat {
    fn attach(&mut self, line_no: u64, msg: &str, raw: &str) {
        self.last_line = line_no;
        self.msg.push('\n');
        self.msg.push_str(msg);
        self.raw.push('\n');
        self.raw.push_str(raw);
        self.extra_lines += 1;
    }

    fn has_room(&self) -> bool {
        !self.closed && self.extra_lines < MAX_STACK_LINES && self.raw.len() < MAX_STACK_BYTES
    }

    fn into_record(self, stream_name: &str) -> Record {
        if self.pid.is_empty() {
            return build_text_record(stream_name, self.start_line, self.last_line, self.raw);
        }
        let (level, signal) = detect_text_signal(&self.msg, self.level);
        Record {
            stream: stream_name.to_string(),
            index: self.start_line,
            sep: ':',
            raw_bytes: self.raw.len(),
            ts: self.ts,
            ts_field: None,
            level,
            lines: self.last_line - self.start_line + 1,
            body: RecordBody::Logcat {
                pid: self.pid,
                tid: self.tid,
                tag: self.tag,
                msg: self.msg,
                raw: self.raw,
            },
            signal,
        }
    }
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

    // Records wait here, in file order, until their thread moves on: interleaved threads never
    // corrupt a stack trace, and records still leave in line order.
    let mut queue: VecDeque<PendingLogcat> = VecDeque::new();

    loop {
        buf.clear();
        let (n, overflow) = read_line_bounded(&mut br, &mut buf, MAX_TEXT_LINE_BYTES)?;
        if n == 0 && !overflow {
            break;
        }
        line_no += 1;

        let lossy = String::from_utf8_lossy(trim_line(&buf, line_no));
        let clean = strip_ansi(&lossy);
        if clean.trim().is_empty() || clean.starts_with("--------- beginning of") {
            continue;
        }

        let next = if let Some(caps) = re.captures(&clean) {
            let (pid, tid, tag, msg) = (&caps[2], &caps[3], caps[5].trim(), &caps[6]);
            let same_thread = queue
                .iter_mut()
                .rev()
                .find(|p| !p.closed && p.pid == pid && p.tid == tid);
            let level = Level::parse_str(&caps[4]).unwrap_or(Level::Unknown);
            if let Some(prev) = same_thread {
                if prev.has_room()
                    && prev.tag == tag
                    && level <= prev.level
                    && is_logcat_continuation(msg, prev)
                {
                    prev.attach(line_no, msg, &clean);
                    continue;
                }
                prev.closed = true;
            }
            PendingLogcat {
                start_line: line_no,
                ts: parse_timestamp_str(&caps[1]),
                level,
                pid: pid.to_string(),
                tid: tid.to_string(),
                tag: tag.to_string(),
                msg: msg.to_string(),
                raw: clean.to_string(),
                extra_lines: 0,
                last_line: line_no,
                closed: false,
            }
        } else {
            // Raw non-header line inside a logcat file: attach if it is a stack frame
            if let Some(prev) = queue.back_mut() {
                if prev.has_room() && is_stacktrace_continuation(&clean, &prev.msg) {
                    prev.attach(line_no, &clean, &clean);
                    continue;
                }
            }
            PendingLogcat {
                start_line: line_no,
                ts: None,
                level: Level::Unknown,
                pid: String::new(),
                tid: String::new(),
                tag: String::new(),
                msg: clean.to_string(),
                raw: clean.into_owned(),
                extra_lines: 0,
                last_line: line_no,
                closed: true,
            }
        };
        queue.push_back(next);

        while queue.front().is_some_and(|p| p.closed) || queue.len() > MAX_PENDING_LOGCAT {
            let Some(done) = queue.pop_front() else {
                break;
            };
            outcome.records += 1;
            if cb(done.into_record(stream_name)).is_break() {
                return Ok(());
            }
        }
    }

    for p in queue {
        outcome.records += 1;
        if cb(p.into_record(stream_name)).is_break() {
            break;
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
// 3. LINE STREAMING: JSONL and plain text, also mixed in one file
//    (CR progress bars, ANSI strip, multi-line stacktraces, NUL/corrupt line resync)
// ============================================================================

struct PendingText {
    start_line: u64,
    last_line: u64,
    raw: String,
    extra_lines: usize,
    in_py_traceback: bool,
    in_rust_panic: bool,
    in_go_panic: bool,
}

fn trim_line(buf: &[u8], line_no: u64) -> &[u8] {
    let mut slice = buf;
    if line_no == 1 {
        slice = slice.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(slice);
    }
    while let [head @ .., b'\n' | b'\r'] = slice {
        slice = head;
    }
    slice
}

fn build_text_record(stream_name: &str, index: u64, last_line: u64, raw: String) -> Record {
    let (level, signal, attrs) = analyze_text(&raw, Level::Unknown);
    let (ts, ts_field) = match extract_text_timestamp(&raw) {
        Some(ts) => (Some(ts), None),
        None => attrs.as_ref().and_then(extract_json_timestamp).unzip(),
    };
    Record {
        stream: stream_name.to_string(),
        index,
        sep: ':',
        raw_bytes: raw.len(),
        ts,
        ts_field,
        level,
        lines: last_line - index + 1,
        body: RecordBody::Text {
            msg: raw.clone(),
            raw,
            attrs,
        },
        signal,
    }
}

fn stream_lines<R: Read, F>(
    stream_name: &str,
    reader: R,
    jsonl: bool,
    mut line_no: u64,
    outcome: &mut StreamOutcome,
    cb: &mut F,
) -> io::Result<()>
where
    F: FnMut(Record) -> ControlFlow<()>,
{
    let mut br = BufReader::with_capacity(64 * 1024, reader);
    let mut buf = Vec::with_capacity(4096);
    let mut pending: Option<PendingText> = None;
    // In a config file a secret can stand below the line that names it
    let mut blocks = (style_of(stream_name) == Style::Config).then(Blocks::default);
    let mut announced = Announced::default();
    let max_line = if jsonl {
        MAX_JSONL_LINE_BYTES
    } else {
        MAX_TEXT_LINE_BYTES
    };

    let mut emit = |rec: Record, outcome: &mut StreamOutcome| {
        outcome.records += 1;
        cb(rec)
    };
    let flush = |pending: &mut Option<PendingText>| {
        let p = pending.take()?;
        Some(build_text_record(
            stream_name,
            p.start_line,
            p.last_line,
            p.raw,
        ))
    };

    loop {
        buf.clear();
        let (n, overflow) = read_line_bounded(&mut br, &mut buf, max_line)?;
        if n == 0 && !overflow {
            break;
        }
        line_no += 1;

        if overflow {
            outcome.corrupt(|| format!("{stream_name}:{line_no} (line exceeds {max_line}B cap)"));
            continue;
        }
        let slice = trim_line(&buf, line_no);

        // Corrupt binary/NUL line in JSONL: resync at the next '\n', never abort
        if jsonl && memchr::memchr(0, slice).is_some() {
            let len = slice.len();
            outcome.corrupt(|| format!("{stream_name}:{line_no} (corrupt NUL bytes, {len}B)"));
            continue;
        }

        let first = slice.iter().find(|b| !b.is_ascii_whitespace());
        if first == Some(&b'{') || (jsonl && matches!(first, Some(b'[' | b'"'))) {
            match serde_json::from_slice::<Value>(slice) {
                Ok(val) => {
                    let rec = build_json_record(stream_name, line_no, ':', slice.len(), val);
                    for rec in flush(&mut pending).into_iter().chain([rec]) {
                        if emit(rec, outcome).is_break() {
                            return Ok(());
                        }
                    }
                    continue;
                }
                Err(e) if jsonl && first == Some(&b'{') => {
                    outcome.corrupt(|| format!("{stream_name}:{line_no} ({e})"));
                    continue;
                }
                Err(_) => {}
            }
        }

        // Handle standalone '\r' progress bars cleanly by splitting on '\r'
        for seg in slice.split(|&b| b == b'\r') {
            let lossy = String::from_utf8_lossy(seg);
            let clean = strip_ansi(&lossy);
            if clean.trim().is_empty() {
                continue;
            }
            let block = blocks.as_mut().and_then(|b| b.mask(&clean));
            let clean = match block.or_else(|| announced.mask(&clean)) {
                Some(masked) => masked.into(),
                None => clean,
            };

            if let Some(p) = pending.as_mut().filter(|p| {
                p.extra_lines < MAX_STACK_LINES
                    && p.raw.len() < MAX_STACK_BYTES
                    && should_attach_text_continuation(&clean, p)
            }) {
                p.raw.push('\n');
                p.raw.push_str(&clean);
                p.extra_lines += 1;
                p.last_line = line_no;
                p.in_py_traceback |= clean.contains(TRACEBACK);
                // End Python traceback once the unindented exception line is attached
                let (_, body) = split_service(&clean);
                if !body.starts_with([' ', '\t']) && !body.starts_with("Traceback") {
                    p.in_py_traceback = false;
                }
                continue;
            }

            if let Some(rec) = flush(&mut pending) {
                if emit(rec, outcome).is_break() {
                    return Ok(());
                }
            }
            let (_, body) = split_service(&clean);
            pending = Some(PendingText {
                start_line: line_no,
                last_line: line_no,
                in_py_traceback: clean.contains(TRACEBACK),
                in_rust_panic: clean.contains("panicked at") || clean.contains("stack backtrace:"),
                in_go_panic: body.starts_with("panic: ") || body.starts_with("fatal error: "),
                raw: clean.into_owned(),
                extra_lines: 0,
            });
        }
    }

    if let Some(rec) = flush(&mut pending) {
        let _ = emit(rec, outcome);
    }
    Ok(())
}

/// `svc | rest` with the indentation of `rest` kept.
fn split_service(line: &str) -> (Option<&str>, &str) {
    let (svc, rest) = extract_service_prefix(line);
    match (svc, line.find('|')) {
        (Some(_), Some(pipe)) => {
            let body = &line[pipe + 1..];
            (svc, body.strip_prefix(' ').unwrap_or(body))
        }
        _ => (None, if svc.is_some() { rest } else { line }),
    }
}

fn should_attach_text_continuation(raw_line: &str, prev: &PendingText) -> bool {
    let (svc, line) = split_service(raw_line);
    // Compose prefixes only the first line of a multi-line message in some setups
    if svc.is_some() && svc != split_service(&prev.raw).0 {
        return false;
    }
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

    // Go: `goroutine 1 [running]:`, `main.run(0x1, …)`, `\t/app/main.go:12 +0x1d`
    if prev.in_go_panic
        && (line.starts_with('\t')
            || ["goroutine ", "created by ", "[signal ", "exit status "]
                .iter()
                .any(|p| line.starts_with(p))
            || (line.ends_with(')') && !line[..line.find('(').unwrap_or(0)].contains(' ')))
    {
        return true;
    }

    let first = prev.raw.lines().next().unwrap_or("");
    if line.starts_with("      ") && is_dotnet_header(first) {
        return true;
    }
    // `logging.exception` and Spring print the exception below the ERROR line, unindented
    let starts_exception = line.starts_with(TRACEBACK) || java_exception_re().is_match(line);
    if starts_exception && prev.extra_lines == 0 && detect_text_level(first) >= Level::Warn {
        return true;
    }
    if prev.raw.contains(TRACEBACK) {
        let last = prev.raw.lines().next_back().unwrap_or("");
        let chained = |l: &str| {
            l.starts_with("During handling of the above exception")
                || l.starts_with("The above exception was the direct cause")
        };
        if chained(line) || (starts_exception && chained(last)) {
            return true;
        }
    }

    is_stacktrace_continuation(line, &prev.raw)
}

const TRACEBACK: &str = "Traceback (most recent call last):";

fn java_exception_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:[a-z][\w$]*\.)+[A-Z][\w$]*(?:Exception|Error|Throwable)\b").unwrap()
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives a few bytes at a time and counts them.
    struct Slow<'a> {
        data: &'a [u8],
        step: usize,
        taken: usize,
    }

    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(buf.len()).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            self.taken += n;
            Ok(n)
        }
    }

    /// Records, error and bytes taken of the array in `data`, read by `read_elements` first or by
    /// serde_json alone.
    fn array(data: &[u8], step: usize, fast: bool) -> (Vec<String>, Option<String>, usize) {
        let mut source = Slow {
            data,
            step,
            taken: 0,
        };
        let mut records = Vec::new();
        let mut cb = |rec: Record| {
            if let RecordBody::Json { value, .. } = rec.body {
                records.push(format!("{} {value}", rec.index));
            }
            ControlFlow::Continue(())
        };
        let mut outcome = StreamOutcome::default();
        if fast {
            stream_json_array("a", &mut source, false, &mut outcome, &mut cb).unwrap();
        } else {
            let seed = JsonArrayStreamSeed {
                stream_name: "a",
                max_scalar_bytes: usize::MAX,
                skip_first: false,
                outcome: &mut outcome,
                cb: &mut cb,
            };
            let reader = BufReader::with_capacity(64 * 1024, &mut source);
            if let Err(e) = seed.deserialize(&mut serde_json::Deserializer::from_reader(reader)) {
                let row = outcome.records + 1;
                outcome.corrupt(|| format!("a#{row}: {e}"));
            }
        }
        (records, outcome.first_corrupt, source.taken)
    }

    #[test]
    fn broken_arrays_read_as_serde_json_reads_them() {
        let good = concat!(
            "[ {\"m\":\"a}]\\\"\\u00e9\u{e9}\",\"n\":-1.5e3},\n\r\n[[1],{}] , null,{\"a\":{\"b\":[]}}\t,",
            "\"x\", 12 ,{\"k\":1},{}]"
        );
        let mut cases = vec![good.as_bytes().to_vec()];
        for at in 0..good.len() {
            cases.push(good.as_bytes()[..at].to_vec());
            cases.push([&good.as_bytes()[..at], b"\xff", &good.as_bytes()[at..]].concat());
            for put in [
                "", ",", "]", "}", "{", "[", "\"", "\\", "\n", "\x0c", "0", ":", "\\ud800",
                "\u{7f}",
            ] {
                let rest = &good.as_bytes()[at..];
                cases.push([&good.as_bytes()[..at], put.as_bytes(), rest].concat());
                cases.push([&good.as_bytes()[..at], put.as_bytes(), &rest[1..]].concat());
            }
        }
        for depth in 125..130 {
            let (open, close) = ("[".repeat(depth), "]".repeat(depth));
            cases.push(format!("[1,{open}{close}]").into_bytes());
            cases.push(format!("[{open}{close},{{}}]").into_bytes());
        }
        // Text after the array is not for the parser
        for case in cases.iter().filter(|c| c.starts_with(b"[")) {
            for step in [1, 7, 4096] {
                let (want, got) = (array(case, step, false), array(case, step, true));
                let case = String::from_utf8_lossy(case);
                if want.1.is_some() {
                    assert_eq!(got, want, "{case:?} in steps of {step}");
                } else {
                    assert_eq!(got.0[..want.0.len()], want.0, "{case:?} in steps of {step}");
                }
            }
        }
    }

    #[test]
    fn large_elements_are_read_like_small_ones() {
        let blob = "x".repeat(150_000);
        let small = "{\"m\":\"ok\"},".repeat(20_000);
        let good = format!("[{small}{{\"b\":\"{blob}\"}},{small}{{\"b\":[1,\n2}}]");
        let (want, got) = (
            array(good.as_bytes(), 64 * 1024, false),
            array(good.as_bytes(), 64 * 1024, true),
        );
        assert_eq!(want.0.len(), 40_001);
        assert!(want == got, "{:?} is not {:?}", got.1, want.1);
    }
}
