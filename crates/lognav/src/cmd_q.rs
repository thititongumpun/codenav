use crate::archive::{validate_input_paths, walk_streams};
use crate::budget::{fit_json_to_budget, truncate_utf8_with_footer};
use crate::cli::{GlobalOpts, QueryArgs};
use crate::debloat::{
    debloat_text, excerpt_around_match, project_json_fields, MATCH_EXCERPT_RADIUS_CHARS,
};
use crate::model::{
    lookup_dot_path, value_to_compact_str, DisplayRoot, Level, ParsedHandle, Record, RecordBody,
};
use crate::redact::{
    is_secret_key, mask_record, redact_field, redact_json_value, redact_str, RedactConfig,
};
use crate::signal::{non_empty_error_value, normalize_template, truncate_clean};
use crate::timestamp::{
    align_typed, cmp_typed, format_ts, parse_exact_timestamp, parse_window, ts_distance, Ts,
    TsKind, WindowSpec,
};
use crate::where_expr::{Op, WhereExpr};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;

const MAX_COLLECTED_MATCHES: usize = 50_000;
const MAX_ANCHOR_HITS: usize = 256;
const MAX_TRACKED_JSON_KEYS: usize = 512;
const MAX_TRACKED_WHERE_VALS: usize = 128;
const MAX_TRACKED_DIST_VALS: usize = 2_048;
const MAX_CORPUS_TEMPLATES: usize = 8_192;

const DIST_ERR_FIELDS: &[&str] = &[
    "err",
    "error",
    "exception",
    "exc",
    "fault",
    "error_msg",
    "errorMessage",
    "reason",
];
const DIST_GENERAL_FIELDS: &[&str] = &[
    "status",
    "statusCode",
    "status_code",
    "code",
    "event",
    "what",
    "type",
    "kind",
    "service",
    "component",
    "tag",
    "level",
    "lvl",
    "state",
];

#[derive(Debug, Clone)]
enum AroundAnchor {
    Handle {
        stream: String,
        sep: char,
        index: u64,
        ts: Option<Ts>,
    },
    Timestamp(Ts),
    PatternHits(Vec<(String, char, u64, Option<Ts>)>),
}

#[derive(Debug, Clone)]
struct MatchedRec {
    rec: Record,
    /// Own time, or the time of the record before it in the same stream (panics and tracebacks
    /// carry none).
    ts: Option<Ts>,
    out_of_order: bool,
    /// The `--changes` value before masking: only compared, never printed
    compared: Option<String>,
}

#[derive(Default)]
struct StreamClock {
    last: Option<Ts>,
    max: [Option<i64>; 3],
}

#[derive(Debug, Clone)]
struct DistEntry {
    count: u64,
    first_stream: String,
    first_sep: char,
    first_index: u64,
}

struct ValueDistTracker {
    excluded_fields: HashSet<String>,
    streams_seen: HashSet<String>,
    field_maps: HashMap<&'static str, HashMap<String, DistEntry>>,
    signal_map: HashMap<String, DistEntry>,
    logcat_tag_map: HashMap<String, DistEntry>,
}

impl ValueDistTracker {
    fn new(where_exprs: &[WhereExpr]) -> Self {
        let mut excluded_fields = HashSet::new();
        for w in where_exprs {
            if matches!(w.op, Op::Eq) {
                excluded_fields.insert(w.field.clone());
            }
        }
        Self {
            excluded_fields,
            streams_seen: HashSet::new(),
            field_maps: HashMap::new(),
            signal_map: HashMap::new(),
            logcat_tag_map: HashMap::new(),
        }
    }

    fn observe(&mut self, rec: &Record, display_root: &DisplayRoot, redact_cfg: RedactConfig) {
        if self.streams_seen.len() < 2 {
            self.streams_seen
                .insert(display_root.format_stream(&rec.stream));
        }

        let disp_stream = display_root.format_stream(&rec.stream);
        if let RecordBody::Text {
            attrs: Some(value), ..
        } = &rec.body
        {
            self.observe_fields(value, &disp_stream, rec, redact_cfg);
        }
        match &rec.body {
            RecordBody::Json { value, .. } => {
                self.observe_fields(value, &disp_stream, rec, redact_cfg);
            }
            RecordBody::Logcat { tag, .. } => {
                if !self.excluded_fields.contains("tag") && !tag.is_empty() {
                    let label = truncate_clean(&redact_str(tag, redact_cfg), 48);
                    record_dist_entry(
                        &mut self.logcat_tag_map,
                        label,
                        &disp_stream,
                        rec.sep,
                        rec.index,
                    );
                }
                if let Some(ref sig) = rec.signal {
                    let label = truncate_clean(&redact_str(&sig.signature, redact_cfg), 60);
                    record_dist_entry(
                        &mut self.signal_map,
                        label,
                        &disp_stream,
                        rec.sep,
                        rec.index,
                    );
                }
            }
            RecordBody::Text { .. } => {
                if let Some(ref sig) = rec.signal {
                    let label = truncate_clean(&redact_str(&sig.signature, redact_cfg), 60);
                    record_dist_entry(
                        &mut self.signal_map,
                        label,
                        &disp_stream,
                        rec.sep,
                        rec.index,
                    );
                }
            }
        }
    }

    fn observe_fields(
        &mut self,
        value: &Value,
        disp_stream: &str,
        rec: &Record,
        redact_cfg: RedactConfig,
    ) {
        let Some(obj) = value.as_object() else {
            return;
        };
        for &field in DIST_ERR_FIELDS.iter().chain(DIST_GENERAL_FIELDS.iter()) {
            if self.excluded_fields.contains(field) {
                continue;
            }
            let Some(v) = obj.get(field) else {
                continue;
            };
            // `err=0` is not an error
            if DIST_ERR_FIELDS.contains(&field) && non_empty_error_value(v).is_none() {
                continue;
            }
            if let Some(label) = compact_dist_value(field, v, redact_cfg) {
                let map = self.field_maps.entry(field).or_default();
                record_dist_entry(map, label, disp_stream, rec.sep, rec.index);
            }
        }
    }

    fn build_summary(&self) -> Option<ValueSummary> {
        let single_stream = self.streams_seen.len() <= 1;

        // 1. Prefer error fields with >= 2 distinct values, else any error field with >= 1 value
        let mut fallback_err: Option<(&'static str, &HashMap<String, DistEntry>)> = None;
        for &field in DIST_ERR_FIELDS {
            if let Some(map) = self.field_maps.get(field) {
                if map.len() >= 2 {
                    return Some(finalize_summary(field, map, single_stream));
                }
                if !map.is_empty() && fallback_err.is_none() {
                    fallback_err = Some((field, map));
                }
            }
        }
        if let Some((field, map)) = fallback_err {
            return Some(finalize_summary(field, map, single_stream));
        }

        // 2. General structured fields with >= 2 distinct values (avoid pure unique ID columns)
        for &field in DIST_GENERAL_FIELDS {
            if let Some(map) = self.field_maps.get(field) {
                if map.len() >= 2 && map.len() <= 500 {
                    return Some(finalize_summary(field, map, single_stream));
                }
            }
        }

        // 3. Non-JSON signals
        if !self.signal_map.is_empty() {
            return Some(finalize_summary("signal", &self.signal_map, single_stream));
        }

        // 4. Logcat tag
        if self.logcat_tag_map.len() >= 2 {
            return Some(finalize_summary("tag", &self.logcat_tag_map, single_stream));
        }

        None
    }
}

struct ValueSummary {
    field: &'static str,
    /// Sorted rare-first: `(value, count, compact_handle)`
    items: Vec<(String, u64, String)>,
}

impl ValueSummary {
    fn format_text_line(&self, max_bytes: usize) -> String {
        let prefix = format!("summary({}): ", self.field);
        if max_bytes <= prefix.len() + 8 || self.items.is_empty() {
            return String::new();
        }
        let mut out = prefix;
        let mut shown = 0usize;
        for (val, cnt, handle) in &self.items {
            let sep = if shown == 0 { "" } else { ", " };
            let piece = format!("{sep}{val}={cnt}({handle})");
            let remaining_after = self.items.len().saturating_sub(shown + 1);
            let reserve = if remaining_after > 0 { 16 } else { 1 };
            if out.len() + piece.len() + reserve > max_bytes && shown > 0 {
                break;
            }
            if out.len() + piece.len() + 1 > max_bytes {
                break;
            }
            out.push_str(&piece);
            shown += 1;
        }
        let rem = self.items.len().saturating_sub(shown);
        if rem > 0 {
            out.push_str(&format!(", +{rem} more"));
        }
        out.push('\n');
        out
    }

    fn to_json(&self) -> Value {
        let vals: Vec<Value> = self
            .items
            .iter()
            .take(16)
            .map(|(v, c, h)| json!({"value": v, "count": c, "first": h}))
            .collect();
        json!({
            "field": self.field,
            "unique": self.items.len(),
            "values": vals,
        })
    }
}

fn finalize_summary(
    field: &'static str,
    map: &HashMap<String, DistEntry>,
    single_stream: bool,
) -> ValueSummary {
    let mut items: Vec<(String, u64, String)> = map
        .iter()
        .map(|(val, e)| {
            let handle = if single_stream {
                format!("{}{}", e.first_sep, e.first_index)
            } else {
                ParsedHandle::format_handle(&e.first_stream, e.first_sep, e.first_index)
            };
            (val.clone(), e.count, handle)
        })
        .collect();
    // Rare-first so singletons inside a 120-hit filter are ALWAYS surfaced first!
    items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    ValueSummary { field, items }
}

fn record_dist_entry(
    map: &mut HashMap<String, DistEntry>,
    label: String,
    disp_stream: &str,
    sep: char,
    index: u64,
) {
    if let Some(e) = map.get_mut(&label) {
        e.count += 1;
    } else if map.len() < MAX_TRACKED_DIST_VALS {
        map.insert(
            label,
            DistEntry {
                count: 1,
                first_stream: disp_stream.to_string(),
                first_sep: sep,
                first_index: index,
            },
        );
    }
}

fn compact_dist_value(field: &str, v: &Value, redact_cfg: RedactConfig) -> Option<String> {
    if redact_cfg.redact_secrets && is_secret_key(field) {
        return Some("<redacted>".to_string());
    }
    let raw = match v {
        Value::Null => return None,
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let first = s.lines().next().unwrap_or(s).trim();
            if first.is_empty() {
                return None;
            }
            first.to_string()
        }
        Value::Object(map) => {
            let m = map
                .get("type")
                .or_else(|| map.get("name"))
                .or_else(|| map.get("message"))
                .or_else(|| map.get("msg"))
                .and_then(Value::as_str)?;
            let first = m.lines().next().unwrap_or(m).trim();
            if first.is_empty() {
                return None;
            }
            first.to_string()
        }
        Value::Array(_) => return None,
    };
    let redacted = redact_str(&raw, redact_cfg);
    Some(truncate_clean(&redacted, 60))
}

struct ZeroMatchProof {
    scanned_records: u64,
    /// `(min, max, records)` per `TsKind`
    spans: [Option<(i64, i64, u64)>; 3],
    json_key_counts: HashMap<String, u64>,
    where_fields: Vec<String>,
    /// By the start of the value: how often it came, and how it is shown
    where_field_values: Vec<HashMap<String, (u64, String)>>,
    dot_parents: HashSet<String>,
}

impl ZeroMatchProof {
    fn new(where_exprs: &[WhereExpr]) -> Self {
        let mut where_fields = Vec::with_capacity(where_exprs.len());
        let mut where_field_values = Vec::with_capacity(where_exprs.len());
        let mut dot_parents = HashSet::new();
        for w in where_exprs {
            where_fields.push(w.field.clone());
            where_field_values.push(HashMap::new());
            if let Some((parent, _)) = w.field.split_once('.') {
                dot_parents.insert(parent.to_string());
            }
        }
        Self {
            scanned_records: 0,
            spans: [None; 3],
            json_key_counts: HashMap::new(),
            where_fields,
            where_field_values,
            dot_parents,
        }
    }

    fn observe(&mut self, rec: &Record, redact_cfg: RedactConfig) {
        self.scanned_records += 1;
        if let Some((ts, kind)) = rec.ts {
            let (lo, hi, n) = self.spans[kind as usize].get_or_insert((ts, ts, 0));
            *lo = ts.min(*lo);
            *hi = ts.max(*hi);
            *n += 1;
        }

        if let Some(obj) = rec.fields().and_then(Value::as_object) {
            for k in obj.keys() {
                if let Some(c) = self.json_key_counts.get_mut(k) {
                    *c += 1;
                } else if self.json_key_counts.len() < MAX_TRACKED_JSON_KEYS {
                    self.json_key_counts.insert(k.clone(), 1);
                }
            }
            for parent in &self.dot_parents {
                if let Some(child_obj) = obj.get(parent).and_then(Value::as_object) {
                    for ck in child_obj.keys() {
                        let full_k = format!("{parent}.{ck}");
                        if let Some(c) = self.json_key_counts.get_mut(&full_k) {
                            *c += 1;
                        } else if self.json_key_counts.len() < MAX_TRACKED_JSON_KEYS {
                            self.json_key_counts.insert(full_k, 1);
                        }
                    }
                }
            }
        }

        for (i, field) in self.where_fields.iter().enumerate() {
            let start_of_value = |rec: &Record| {
                let value = match &rec.body {
                    RecordBody::Json { value, .. } => lookup_dot_path(value, field)
                        .filter(|v| !v.is_null())
                        .map(value_to_compact_str),
                    _ => rec.get_field_str(field),
                }?;
                let first = value.lines().next().unwrap_or(&value).trim();
                (!first.is_empty()).then(|| truncate_clean(first, 48))
            };
            if let Some(key) = start_of_value(rec) {
                let map = &mut self.where_field_values[i];
                if let Some((count, _)) = map.get_mut(&key) {
                    *count += 1;
                } else if map.len() < MAX_TRACKED_WHERE_VALS {
                    // The whole record says whether this is a secret, not the start of one value
                    let shown = start_of_value(&mask_record(rec.clone(), redact_cfg));
                    map.insert(key, (1, shown.unwrap_or_default()));
                }
            }
        }
    }

    fn span(&self) -> Option<(String, String)> {
        [TsKind::Zoned, TsKind::Naive, TsKind::NoYear]
            .into_iter()
            .filter_map(|kind| self.spans[kind as usize].map(|span| (span, kind)))
            .max_by_key(|((_, _, n), kind)| (*n, std::cmp::Reverse(*kind as usize)))
            .map(|((lo, hi, _), kind)| (format_ts((lo, kind)), format_ts((hi, kind))))
    }

    fn top_keys(&self, limit: usize) -> Vec<String> {
        let mut keys: Vec<(&String, &u64)> = self.json_key_counts.iter().collect();
        keys.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        keys.into_iter()
            .take(limit)
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn closest_keys(&self, target: &str, limit: usize) -> Vec<String> {
        let t_lower = target.to_ascii_lowercase();
        let mut scored: Vec<(usize, u64, &String)> = Vec::new();
        for (k, &cnt) in &self.json_key_counts {
            let k_lower = k.to_ascii_lowercase();
            let dist = levenshtein(&t_lower, &k_lower);
            let sub_bonus = k_lower.contains(&t_lower) || t_lower.contains(&k_lower);
            if sub_bonus || dist <= 3 {
                let score = if sub_bonus { dist.min(1) } else { dist + 1 };
                scored.push((score, cnt, k));
            }
        }
        scored.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(b.2))
        });
        scored
            .into_iter()
            .take(limit)
            .map(|(_, _, k)| k.clone())
            .collect()
    }

    fn render_text(
        &self,
        streams: usize,
        redact_cfg: RedactConfig,
        budget: Option<usize>,
    ) -> String {
        let span_part = match self.span() {
            Some((t1, t2)) => format!(", span={t1}..{t2}"),
            None => String::new(),
        };
        let mut out = format!(
            "matches=0 scanned={} records ({streams} streams{span_part})\n",
            self.scanned_records
        );

        let top_k = self.top_keys(12);
        if !top_k.is_empty() {
            out.push_str(&format!("top_keys: {}\n", top_k.join(", ")));
        }

        let mut seen_fields: HashSet<&str> = HashSet::new();
        for (i, field) in self.where_fields.iter().enumerate() {
            if !seen_fields.insert(field.as_str()) {
                continue;
            }
            let vals = &self.where_field_values[i];
            if !vals.is_empty() {
                if redact_cfg.redact_secrets && is_secret_key(field) {
                    out.push_str(&format!("nearby_values({field}): <redacted>\n"));
                    continue;
                }
                let mut ranked: Vec<&(u64, String)> = vals.values().collect();
                ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let formatted: Vec<String> = ranked
                    .into_iter()
                    .take(8)
                    .map(|(c, v)| format!("{v}({c})"))
                    .collect();
                out.push_str(&format!(
                    "nearby_values({field}): {}\n",
                    formatted.join(", ")
                ));
            } else {
                let close = self.closest_keys(field, 5);
                if !close.is_empty() {
                    out.push_str(&format!(
                        "nearby_values({field}): <key not found; closest keys: {}>\n",
                        close.join(", ")
                    ));
                } else {
                    out.push_str(&format!("nearby_values({field}): <key not found>\n"));
                }
            }
        }

        if let Some(max_b) = budget {
            if out.len() > max_b {
                return truncate_utf8_with_footer(&out, max_b, "...\n");
            }
        }
        out
    }

    fn render_json(
        &self,
        streams: usize,
        redact_cfg: RedactConfig,
        budget: Option<usize>,
    ) -> String {
        let mut root = serde_json::Map::new();
        root.insert("matches".to_string(), json!(0));
        root.insert("scanned_records".to_string(), json!(self.scanned_records));
        root.insert("streams".to_string(), json!(streams));
        if let Some((t1, t2)) = self.span() {
            root.insert("span".to_string(), json!({"start": t1, "end": t2}));
        }
        let top_k = self.top_keys(12);
        if !top_k.is_empty() {
            root.insert("top_keys".to_string(), json!(top_k));
        }
        if !self.where_fields.is_empty() {
            let mut nearby = serde_json::Map::new();
            for (i, field) in self.where_fields.iter().enumerate() {
                if nearby.contains_key(field) {
                    continue;
                }
                let vals = &self.where_field_values[i];
                if !vals.is_empty() {
                    if redact_cfg.redact_secrets && is_secret_key(field) {
                        nearby.insert(field.clone(), json!(["<redacted>"]));
                    } else {
                        let mut ranked: Vec<&(u64, String)> = vals.values().collect();
                        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                        let arr: Vec<Value> = ranked
                            .into_iter()
                            .take(8)
                            .map(|(c, v)| json!({"value": v, "count": c}))
                            .collect();
                        nearby.insert(field.clone(), Value::Array(arr));
                    }
                } else {
                    nearby.insert(
                        field.clone(),
                        json!({
                            "key_not_found": true,
                            "closest_keys": self.closest_keys(field, 5),
                        }),
                    );
                }
            }
            root.insert("nearby_values".to_string(), Value::Object(nearby));
        }
        root.insert("records".to_string(), Value::Array(Vec::new()));
        fit_json_to_budget(root, budget, &["top_keys"])
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

pub fn run_q(args: &QueryArgs, global: &GlobalOpts) -> Result<String, (i32, String)> {
    let (pattern_str, paths, first_word) = disambiguate_pattern_and_paths(args);
    if paths.is_empty() {
        return Err((2, "no input paths provided".to_string()));
    }
    if let Err(e) = validate_input_paths(&paths) {
        return Err((2, e));
    }

    let display_root = DisplayRoot::from_paths(&paths);

    let pattern_re = match pattern_str {
        Some(p) => Some(Regex::new(&p).map_err(|e| (2, format!("invalid regex '{p}': {e}")))?),
        None => None,
    };

    let mut where_exprs = Vec::with_capacity(args.where_exprs.len());
    for expr in &args.where_exprs {
        where_exprs.push(WhereExpr::parse(expr).map_err(|e| (2, e))?);
    }

    let match_re: Option<&Regex> = pattern_re.as_ref().or_else(|| {
        where_exprs.iter().find_map(|w| match &w.op {
            Op::Regex(re) => Some(re),
            _ => None,
        })
    });

    let min_level = match &args.min_level {
        Some(s) => Some(Level::parse_str(s).ok_or_else(|| {
            (
                2,
                format!("invalid --min-level '{s}' (expected F, E, W, I, D, T)"),
            )
        })?),
        None => None,
    };

    let time_bound = |flag: &str, value: &Option<String>| -> Result<Option<Ts>, (i32, String)> {
        value
            .as_ref()
            .map(|s| {
                parse_exact_timestamp(s)
                    .ok_or_else(|| (2, format!("invalid {flag} timestamp '{s}'")))
            })
            .transpose()
    };
    let since = time_bound("--since", &args.since)?;
    let until = time_bound("--until", &args.until)?;

    let explicit_window = match &args.window {
        Some(w) => Some(parse_window(w).map_err(|e| (2, e))?),
        None => None,
    };

    let fields_proj: Option<Vec<String>> = args.fields.as_ref().map(|s| {
        s.split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect()
    });

    // Resolve --around anchor (2-pass so out-of-order timestamps in [ts-W, ts+W] are NEVER missed,
    // and when --no-noise is set, compute corpus-wide template frequencies in pass 1!)
    let mut global_noisy_templates: HashSet<String> = HashSet::new();
    let around_resolved: Option<(AroundAnchor, WindowSpec)> =
        if let Some(ref anchor_raw) = args.around {
            let (anchor, window, noisy) = resolve_around_anchor(
                anchor_raw,
                explicit_window,
                &paths,
                !args.no_dedupe,
                global.full,
                args.no_noise,
            )?;
            global_noisy_templates = noisy;
            Some((anchor, window))
        } else {
            None
        };

    let redact_cfg = RedactConfig::from_flags(global.no_redact, global.redact_pii)?;
    let mut total_matches: u64 = 0;
    let mut matched_records: Vec<MatchedRec> = Vec::new();
    let mut dist_tracker = ValueDistTracker::new(&where_exprs);
    let mut zero_proof = ZeroMatchProof::new(&where_exprs);
    let mut clocks: HashMap<String, StreamClock> = HashMap::new();
    let mut untimed_dropped: u64 = 0;
    let mut naive_compared = false;
    // Records come file by file: these belong to the file being read
    let mut last_change: Option<String> = None;
    let mut last_matched = String::new();
    let mut matching_streams: usize = 0;

    let max_store = if args.no_noise || args.changes.is_some() || around_resolved.is_some() {
        MAX_COLLECTED_MATCHES
    } else if let Some(lim) = args.limit {
        lim
    } else if global.full {
        MAX_COLLECTED_MATCHES
    } else {
        512
    };

    let walk = walk_streams(&paths, !args.no_dedupe, global.full, |rec| {
        zero_proof.observe(&rec, redact_cfg);

        // Track out-of-order timestamps per stream across the full scan
        let mut out_of_order = false;
        if !clocks.contains_key(&rec.stream) {
            clocks.insert(rec.stream.clone(), StreamClock::default());
        }
        let mut ts = rec.ts;
        if let Some(clock) = clocks.get_mut(&rec.stream) {
            if let Some((ms, kind)) = rec.ts {
                let max = clock.max[kind as usize].get_or_insert(ms);
                out_of_order = ms < *max;
                *max = ms.max(*max);
                clock.last = rec.ts;
            } else {
                ts = clock.last;
            }
        }

        // Check around window first
        if let Some((ref anchor, window)) = around_resolved {
            if !record_in_around_window(&rec, ts, anchor, window) {
                return ControlFlow::Continue(());
            }
            if !out_of_order {
                out_of_order = is_displaced_relative_to_anchor(&rec, anchor);
            }
        }

        // Time bounds
        if since.is_some() || until.is_some() {
            let Some(t) = ts else {
                untimed_dropped += 1;
                return ControlFlow::Continue(());
            };
            naive_compared |= [since, until]
                .iter()
                .flatten()
                .any(|b| b.1 == TsKind::Zoned && t.1 != TsKind::Zoned);
            if since.is_some_and(|s| cmp_typed(t, s).is_lt())
                || until.is_some_and(|u| cmp_typed(t, u).is_gt())
            {
                return ControlFlow::Continue(());
            }
        }

        // Level filter
        if let Some(ml) = min_level {
            if rec.level < ml {
                return ControlFlow::Continue(());
            }
        }

        // Structured --where filters (evaluated BEFORE pruning!)
        for w in &where_exprs {
            if !w.matches(&rec) {
                return ControlFlow::Continue(());
            }
        }

        // Optional regex PATTERN (evaluated BEFORE pruning!)
        if let Some(ref re) = pattern_re {
            if !re.is_match(&rec.text_for_search()) {
                return ControlFlow::Continue(());
            }
        }

        total_matches += 1;
        if matching_streams == 0 || last_matched != rec.stream {
            last_matched.clone_from(&rec.stream);
            matching_streams += 1;
            last_change = None;
        }
        if !args.count {
            // Only the records where the value changes are needed, however long the log is
            let same_value = match args.changes.as_deref().filter(|_| !args.no_noise) {
                Some(field) => match rec.get_field_str(field) {
                    None => true,
                    cur => std::mem::replace(&mut last_change, cur.clone()) == cur,
                },
                None => false,
            };
            let stored = !same_value && matched_records.len() < max_store;
            // Of a plain line that is not printed, nothing but its tag is counted
            let counted = rec.signal.is_some() || rec.fields().is_some();
            let compared = args.changes.as_deref().filter(|_| stored);
            let compared = compared.and_then(|field| rec.get_field_str(field));
            let rec = if stored || counted {
                mask_record(rec, redact_cfg)
            } else {
                rec
            };
            dist_tracker.observe(&rec, &display_root, redact_cfg);
            if stored {
                matched_records.push(MatchedRec {
                    rec,
                    ts,
                    out_of_order,
                    compared,
                });
            }
        }

        ControlFlow::Continue(())
    })
    .map_err(|e| (1, format!("query error: {e}")))?;

    // What this answer could not see, so a small count is not read as "nothing happened"
    let mut notes: Vec<String> = Vec::new();
    notes.extend(first_word.map(|n| redact_str(&n, redact_cfg)));
    if untimed_dropped > 0 {
        notes.push(format!(
            "{untimed_dropped} records have no readable time and are not covered by --since/--until"
        ));
    }
    if naive_compared {
        notes.push("log times have no UTC offset; compared as written".to_string());
    }
    let skipped = [
        (walk.skipped.corrupt, "corrupt lines"),
        (walk.skipped.binary, "binary files"),
        (walk.skipped.partial, "partly read files"),
        (walk.skipped.secret, "credential files (never printed)"),
        (walk.skipped.source, "source/doc files"),
        (walk.skipped.folders, "dependency/VCS/cache folders"),
    ];
    for (n, what) in skipped {
        if n > 0 && (args.count || total_matches == 0 || what == "partly read files") {
            notes.push(format!("not searched: {n} {what}"));
        }
    }
    if matched_records.len() == MAX_COLLECTED_MATCHES {
        notes.push(format!(
            "only the first {MAX_COLLECTED_MATCHES} matching records were kept; narrow the query"
        ));
    }
    // The records are cut to what the notes leave free
    let notes_len: usize = notes.iter().map(|n| n.len() + "note: \n".len()).sum();
    let budget = global.effective_budget();
    let mut inner = global.clone();
    if let Some(b) = budget.filter(|b| !notes.is_empty() && *b > notes_len + 256) {
        inner.budget_bytes = b - notes_len - 16;
    }
    let global = &inner;
    let with_notes = |mut out: String| {
        for n in &notes {
            let line = format!("note: {n}\n");
            if budget.map_or(true, |b| out.len() + line.len() <= b) {
                out.push_str(&line);
            }
        }
        out
    };
    let with_json_notes = |out: String| {
        let grown = match serde_json::from_str(&out) {
            Ok(Value::Object(mut root)) if !notes.is_empty() => {
                root.insert("notes".to_string(), json!(notes));
                Value::Object(root).to_string()
            }
            _ => return out,
        };
        let fits = budget.map_or(true, |b| grown.len() < b);
        if fits {
            grown
        } else {
            out
        }
    };

    // --count mode
    if args.count {
        if global.json {
            let mut root = serde_json::Map::new();
            root.insert("matches".to_string(), json!(total_matches));
            root.insert("streams".to_string(), json!(walk.streams));
            root.insert("matching_streams".to_string(), json!(matching_streams));
            root.insert("skipped".to_string(), json!(walk.skipped));
            return Ok(with_json_notes(fit_json_to_budget(
                root,
                global.effective_budget(),
                &[],
            )));
        }
        return Ok(with_notes(format!(
            "matches={total_matches} in {matching_streams} of {} streams\n",
            walk.streams
        )));
    }

    // Zero-Match Proof when matches == 0 (evidence, not silence!)
    if total_matches == 0 && args.changes.is_none() {
        if global.json {
            return Ok(with_json_notes(zero_proof.render_json(
                walk.streams,
                redact_cfg,
                global.effective_budget(),
            )));
        }
        return Ok(with_notes(zero_proof.render_text(
            walk.streams,
            redact_cfg,
            global.effective_budget(),
        )));
    }

    // --no-noise filtering (mute high-frequency repetitive benign templates while NEVER muting
    // WARN/ERROR/FATAL/anomalies or the anchor itself!)
    let mut muted_count: usize = 0;
    let mut muted_templates: usize = 0;
    let anchor_ref = around_resolved.as_ref().map(|(a, _)| a);
    if args.no_noise && (!global_noisy_templates.is_empty() || matched_records.len() >= 6) {
        let (filtered, m_cnt, m_tpl) =
            apply_no_noise(matched_records, anchor_ref, &global_noisy_templates);
        matched_records = filtered;
        muted_count = m_cnt;
        muted_templates = m_tpl;
    }

    // --changes <field> state-transition mode
    if let Some(ref field) = args.changes {
        let finish = |out| {
            if global.json {
                with_json_notes(out)
            } else {
                with_notes(out)
            }
        };
        return Ok(finish(render_changes_mode(
            field,
            &matched_records,
            total_matches,
            fields_proj.as_deref(),
            args.limit,
            &display_root,
            redact_cfg,
            match_re,
            global,
        )));
    }

    let summary = dist_tracker.build_summary();

    // Anchor-centered budget packing for --around slices
    if let Some(anchor) = anchor_ref {
        if global.json {
            return Ok(with_json_notes(render_around_json(
                anchor,
                total_matches,
                muted_count,
                muted_templates,
                &matched_records,
                args.limit,
                fields_proj.as_deref(),
                &display_root,
                redact_cfg,
                match_re,
                global,
            )));
        }
        return Ok(with_notes(render_around_text(
            anchor,
            total_matches,
            muted_count,
            muted_templates,
            &matched_records,
            args.limit,
            fields_proj.as_deref(),
            &display_root,
            redact_cfg,
            match_re,
            global,
        )));
    }

    // Apply --limit after --no-noise for non-around queries
    if let Some(lim) = args.limit {
        matched_records.truncate(lim);
    }

    if global.json {
        return Ok(with_json_notes(render_q_json(
            total_matches,
            muted_count,
            muted_templates,
            &matched_records,
            summary.as_ref(),
            fields_proj.as_deref(),
            &display_root,
            redact_cfg,
            match_re,
            global,
        )));
    }

    Ok(with_notes(render_q_text(
        total_matches,
        muted_count,
        muted_templates,
        &matched_records,
        summary.as_ref(),
        fields_proj.as_deref(),
        &display_root,
        redact_cfg,
        match_re,
        global,
    )))
}

/// `(pattern, paths, note)`; the note says how a first word that is also a folder was read.
fn disambiguate_pattern_and_paths(
    args: &QueryArgs,
) -> (Option<String>, Vec<String>, Option<String>) {
    if let Some(ref pat) = args.pattern {
        return (Some(pat.clone()), args.args.clone(), None);
    }
    if args.args.len() <= 1 {
        return (None, args.args.clone(), None);
    }
    let first = &args.args[0];
    // `q . a.log`, `q error a.log` next to a folder `error`. With a slash it is written as a path.
    let any = matches!(first.as_str(), "." | "/");
    let bare = !first.contains('/') && first != "..";
    if any || (bare && Path::new(first).is_dir()) {
        // With another filter and only folders after it: `q --changes state run1 run2`
        let filtered = !args.where_exprs.is_empty()
            || [
                &args.min_level,
                &args.since,
                &args.until,
                &args.around,
                &args.changes,
            ]
            .iter()
            .any(|f| f.is_some());
        let only_folders = args.args[1..].iter().all(|p| Path::new(p).is_dir());
        if any || !filtered || !only_folders {
            let note = format!("'{first}' read as the pattern; for the folder write '{first}/'");
            return (Some(first.clone()), args.args[1..].to_vec(), Some(note));
        }
        let note = format!("'{first}' read as a folder; for a pattern use -e");
        return (None, args.args.clone(), Some(note));
    }
    if first == "-" || Path::new(first).exists() {
        return (None, args.args.clone(), None);
    }
    if args.args[1..]
        .iter()
        .any(|p| p == "-" || Path::new(p).exists())
    {
        return (Some(first.clone()), args.args[1..].to_vec(), None);
    }
    if looks_like_file_path(first) {
        (None, args.args.clone(), None)
    } else {
        (Some(first.clone()), args.args[1..].to_vec(), None)
    }
}

fn looks_like_file_path(s: &str) -> bool {
    if s.contains('/') || s.contains('\\') {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    for ext in [
        ".json", ".jsonl", ".ndjson", ".log", ".txt", ".zip", ".gz", ".md",
    ] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

fn resolve_around_anchor(
    anchor_raw: &str,
    explicit_window: Option<WindowSpec>,
    paths: &[String],
    dedupe: bool,
    full_mode: bool,
    collect_noise_freq: bool,
) -> Result<(AroundAnchor, WindowSpec, HashSet<String>), (i32, String)> {
    let mut corpus_total: usize = 0;
    let mut corpus_tpl_freq: HashMap<String, usize> = HashMap::new();

    let observe_noise = |rec: &Record, total: &mut usize, freq: &mut HashMap<String, usize>| {
        *total += 1;
        if is_protected_from_noise(rec, false) {
            return;
        }
        let tpl = record_template(rec);
        if let Some(c) = freq.get_mut(&tpl) {
            *c += 1;
        } else if freq.len() < MAX_CORPUS_TEMPLATES {
            freq.insert(tpl, 1);
        }
    };

    // A time without an offset (`2026-12-29T17:00:20`) also looks like a `path:line` handle
    let typed_ts = parse_exact_timestamp(anchor_raw);

    // 1. Handle anchor (e.g. `rows.json#9660` or `app.log:42` or `seg.zip!a.jsonl:5`)
    if let Some(parsed) = ParsedHandle::parse(anchor_raw).filter(|_| typed_ts.is_none()) {
        let mut found_ts: Option<Ts> = None;
        let mut found: Option<(String, char)> = None;
        // `rows.json:5` typed for `rows.json#5`; a file can also hold both kinds
        let mut other_sep: Option<(String, char, Option<Ts>)> = None;
        walk_streams(paths, dedupe, full_mode, |rec| {
            if collect_noise_freq {
                observe_noise(&rec, &mut corpus_total, &mut corpus_tpl_freq);
            }
            if found.is_none() && rec.ts.is_some() && stream_matches(&rec.stream, &parsed.stream) {
                // Kept for a target that has no time of its own
                found_ts = rec.ts;
            }
            if found.is_none()
                && rec.index == parsed.index
                && stream_matches(&rec.stream, &parsed.stream)
            {
                if rec.sep == parsed.sep {
                    found = Some((rec.stream, rec.sep));
                    if !collect_noise_freq {
                        return ControlFlow::Break(());
                    }
                } else if other_sep.is_none() {
                    other_sep = Some((rec.stream, rec.sep, found_ts));
                }
            }
            ControlFlow::Continue(())
        })
        .map_err(|e| (1, format!("around pass 1 failed: {e}")))?;

        if let (None, Some((stream, sep, ts))) = (&found, other_sep) {
            (found, found_ts) = (Some((stream, sep)), ts);
        }
        let (stream, sep) = found.ok_or_else(|| {
            (
                2,
                format!("--around handle not found in input paths: {anchor_raw}"),
            )
        })?;
        let window = explicit_window.unwrap_or(if found_ts.is_some() {
            WindowSpec::TimeMs(5_000)
        } else {
            WindowSpec::Rows(10)
        });
        let noisy = extract_global_noisy_templates(corpus_total, corpus_tpl_freq);
        return Ok((
            AroundAnchor::Handle {
                stream,
                sep,
                index: parsed.index,
                ts: found_ts,
            },
            window,
            noisy,
        ));
    }

    // 2. Timestamp anchor
    if let Some(at) = typed_ts {
        let window = explicit_window.unwrap_or(WindowSpec::TimeMs(5_000));
        let by_rows = matches!(window, WindowSpec::Rows(_));
        let mut nearest: Option<(u64, String, char, u64, Ts)> = None;
        if collect_noise_freq || by_rows {
            walk_streams(paths, dedupe, full_mode, |rec| {
                if collect_noise_freq {
                    observe_noise(&rec, &mut corpus_total, &mut corpus_tpl_freq);
                }
                if let Some(ts) = rec.ts.filter(|_| by_rows) {
                    let (a, b) = align_typed(ts, at);
                    let d = a.abs_diff(b);
                    if nearest.as_ref().map_or(true, |n| d < n.0) {
                        nearest = Some((d, rec.stream, rec.sep, rec.index, ts));
                    }
                }
                ControlFlow::Continue(())
            })
            .map_err(|e| (1, format!("around pass 1 failed: {e}")))?;
        }
        let noisy = extract_global_noisy_templates(corpus_total, corpus_tpl_freq);
        // A row window is counted from the record closest to that time
        let anchor = match nearest {
            Some((_, stream, sep, index, ts)) => AroundAnchor::Handle {
                stream,
                sep,
                index,
                ts: Some(ts),
            },
            None => AroundAnchor::Timestamp(at),
        };
        return Ok((anchor, window, noisy));
    }

    // 3. Pattern anchor (Pass 1 finds anchor hits)
    let re = Regex::new(anchor_raw)
        .map_err(|e| (2, format!("invalid --around anchor '{anchor_raw}': {e}")))?;
    let mut hits: Vec<(String, char, u64, Option<Ts>)> = Vec::new();
    walk_streams(paths, dedupe, full_mode, |rec| {
        if collect_noise_freq {
            observe_noise(&rec, &mut corpus_total, &mut corpus_tpl_freq);
        }
        if hits.len() < MAX_ANCHOR_HITS && re.is_match(&rec.text_for_search()) {
            hits.push((rec.stream, rec.sep, rec.index, rec.ts));
            if hits.len() >= MAX_ANCHOR_HITS && !collect_noise_freq {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    })
    .map_err(|e| (1, format!("around pass 1 failed: {e}")))?;

    let has_ts = hits.iter().any(|(.., ts)| ts.is_some());
    let window = explicit_window.unwrap_or(if has_ts {
        WindowSpec::TimeMs(5_000)
    } else {
        WindowSpec::Rows(10)
    });
    let noisy = extract_global_noisy_templates(corpus_total, corpus_tpl_freq);
    Ok((AroundAnchor::PatternHits(hits), window, noisy))
}

fn extract_global_noisy_templates(
    corpus_total: usize,
    freq: HashMap<String, usize>,
) -> HashSet<String> {
    if corpus_total == 0 {
        return HashSet::new();
    }
    freq.into_iter()
        .filter(|(_, cnt)| *cnt >= 20 && cnt.saturating_mul(100) > corpus_total.saturating_mul(3))
        .map(|(tpl, _)| tpl)
        .collect()
}

fn stream_matches(actual: &str, target: &str) -> bool {
    if actual == target {
        return true;
    }
    if actual.ends_with(target) {
        let prefix_len = actual.len() - target.len();
        if prefix_len == 0 || matches!(actual.as_bytes()[prefix_len - 1], b'/' | b'\\' | b'!') {
            return true;
        }
    }
    if target.ends_with(actual) {
        let prefix_len = target.len() - actual.len();
        if prefix_len == 0 || matches!(target.as_bytes()[prefix_len - 1], b'/' | b'\\' | b'!') {
            return true;
        }
    }
    false
}

fn record_in_around_window(
    rec: &Record,
    rec_ts: Option<Ts>,
    anchor: &AroundAnchor,
    window: WindowSpec,
) -> bool {
    let near = |stream: &str, sep: char, index: u64, at: Option<Ts>| match window {
        // Without comparable times (none, or only one side has an offset) use neighbouring rows
        WindowSpec::TimeMs(w) => match at.zip(rec_ts).and_then(|(a, b)| ts_distance(a, b)) {
            Some(d) => d <= w.unsigned_abs(),
            None => rec.stream == stream && rec.sep == sep && rec.index.abs_diff(index) <= 10,
        },
        WindowSpec::Rows(r) => {
            rec.stream == stream && rec.sep == sep && rec.index.abs_diff(index) <= r
        }
    };
    match anchor {
        AroundAnchor::Handle {
            stream,
            sep,
            index,
            ts,
        } => near(stream, *sep, *index, *ts),
        AroundAnchor::Timestamp(at) => match window {
            WindowSpec::TimeMs(w) => rec_ts.is_some_and(|t| {
                let (a, b) = align_typed(t, *at);
                a.abs_diff(b) <= w.unsigned_abs()
            }),
            WindowSpec::Rows(_) => false,
        },
        AroundAnchor::PatternHits(hits) => hits
            .iter()
            .any(|(s, sep, idx, ts)| near(s, *sep, *idx, *ts)),
    }
}

fn is_anchor_record(rec: &Record, anchor: &AroundAnchor) -> bool {
    match anchor {
        AroundAnchor::Handle {
            stream, sep, index, ..
        } => rec.stream == *stream && rec.sep == *sep && rec.index == *index,
        AroundAnchor::Timestamp(at) => rec.ts.is_some_and(|t| cmp_typed(t, *at).is_eq()),
        AroundAnchor::PatternHits(hits) => hits
            .iter()
            .any(|(s, sep, idx, _)| rec.stream == *s && rec.sep == *sep && rec.index == *idx),
    }
}

fn is_displaced_relative_to_anchor(rec: &Record, anchor: &AroundAnchor) -> bool {
    let AroundAnchor::Handle {
        stream,
        sep,
        index,
        ts: Some(t0),
    } = anchor
    else {
        return false;
    };
    rec.stream == *stream
        && rec.sep == *sep
        && rec.ts.filter(|t| t.1 == t0.1).is_some_and(|t| {
            (rec.index > *index && t.0 < t0.0) || (rec.index < *index && t.0 > t0.0)
        })
}

fn anchor_distance(mr: &MatchedRec, anchor: &AroundAnchor) -> u64 {
    let distance = |stream: &str, index: u64, at: Option<Ts>| match at
        .zip(mr.ts)
        .and_then(|(a, b)| ts_distance(a, b))
    {
        Some(d) => d,
        None if mr.rec.stream == stream => mr.rec.index.abs_diff(index),
        None => u64::MAX,
    };
    match anchor {
        AroundAnchor::Handle {
            stream, index, ts, ..
        } => distance(stream, *index, *ts),
        AroundAnchor::Timestamp(at) => mr.ts.map_or(u64::MAX, |t| {
            let (a, b) = align_typed(t, *at);
            a.abs_diff(b)
        }),
        AroundAnchor::PatternHits(hits) => hits
            .iter()
            .map(|(s, _, idx, ts)| distance(s, *idx, *ts))
            .min()
            .unwrap_or(u64::MAX),
    }
}

/// Time order when every record has the same kind of time, file order otherwise.
fn sort_chronologically(indices: &mut [usize], records: &[MatchedRec]) {
    let kind = |i: usize| records[i].ts.map(|t| t.1);
    let first = indices.first().and_then(|&i| kind(i));
    if first.is_some() && indices.iter().all(|&i| kind(i) == first) {
        indices.sort_by_key(|&i| (records[i].ts.map(|t| t.0), i));
    } else {
        indices.sort_unstable();
    }
}

fn around_priority_tier(mr: &MatchedRec, anchor: &AroundAnchor) -> u8 {
    if is_anchor_record(&mr.rec, anchor) {
        0 // (1) Anchor itself
    } else if mr.rec.level >= Level::Warn || mr.rec.signal.is_some() {
        1 // (2) WARN / ERROR / FATAL / anomalies
    } else if mr.out_of_order {
        2 // (3) Out-of-order / displaced records
    } else {
        3 // (4) Closest normal records by |ts - anchor_ts|
    }
}

fn is_protected_from_noise(rec: &Record, is_anchor: bool) -> bool {
    is_anchor || rec.level >= Level::Warn || rec.signal.is_some()
}

fn record_template(rec: &Record) -> String {
    let fields = match &rec.body {
        RecordBody::Text { attrs: Some(v), .. } if v.get("msg").or(v.get("message")).is_some() => {
            Some(v)
        }
        RecordBody::Json { value, .. } => Some(value),
        _ => None,
    };
    if let Some(value) = fields {
        if let Some(obj) = value.as_object() {
            let mut parts = Vec::new();
            for k in ["event", "what", "service", "component", "level", "type"] {
                if let Some(v) = obj.get(k).and_then(Value::as_str) {
                    parts.push(format!("{k}={v}"));
                }
            }
            if let Some(msg) = obj
                .get("msg")
                .or_else(|| obj.get("message"))
                .and_then(Value::as_str)
            {
                parts.push(normalize_template(msg));
            }
            if !parts.is_empty() {
                return parts.join(" ");
            }
        }
        return normalize_template(&value.to_string());
    }
    match &rec.body {
        RecordBody::Json { value, .. } => normalize_template(&value.to_string()),
        RecordBody::Logcat { tag, msg, .. } => {
            format!("{}: {}", tag, normalize_template(msg))
        }
        RecordBody::Text { msg, .. } => normalize_template(msg),
    }
}

fn apply_no_noise(
    records: Vec<MatchedRec>,
    anchor: Option<&AroundAnchor>,
    global_noisy: &HashSet<String>,
) -> (Vec<MatchedRec>, usize, usize) {
    let total = records.len();
    let mut freq: HashMap<String, usize> = HashMap::new();
    let templates: Vec<String> = records.iter().map(|mr| record_template(&mr.rec)).collect();
    for (mr, tpl) in records.iter().zip(templates.iter()) {
        let is_anchor = anchor.is_some_and(|a| is_anchor_record(&mr.rec, a));
        if is_protected_from_noise(&mr.rec, is_anchor) {
            continue;
        }
        *freq.entry(tpl.clone()).or_insert(0) += 1;
    }

    let mut muted_set: HashSet<String> = HashSet::new();
    for (tpl, cnt) in freq {
        let global_hit = global_noisy.contains(&tpl);
        let large_hit = cnt >= 20 && cnt.saturating_mul(100) > total.saturating_mul(3);
        let small_slice_hit =
            total >= 6 && (cnt >= 10 || (cnt >= 4 && cnt.saturating_mul(4) >= total));
        if global_hit || large_hit || small_slice_hit {
            muted_set.insert(tpl);
        }
    }

    if muted_set.is_empty() {
        return (records, 0, 0);
    }

    let mut kept = Vec::with_capacity(records.len());
    let mut muted_count = 0usize;
    let mut actually_muted_tpls: HashSet<String> = HashSet::new();
    for (mr, tpl) in records.into_iter().zip(templates) {
        let is_anchor = anchor.is_some_and(|a| is_anchor_record(&mr.rec, a));
        if !is_protected_from_noise(&mr.rec, is_anchor) && muted_set.contains(&tpl) {
            muted_count += 1;
            actually_muted_tpls.insert(tpl);
        } else {
            kept.push(mr);
        }
    }

    (kept, muted_count, actually_muted_tpls.len())
}

pub fn format_record_body(
    rec: &Record,
    fields_proj: Option<&[String]>,
    full: bool,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
) -> (Value, String) {
    match &rec.body {
        RecordBody::Json { value, .. } => {
            let mut v = match fields_proj {
                Some(fields) => project_json_fields(value, fields),
                None => value.clone(),
            };
            redact_json_value(&mut v, redact_cfg);
            if !full {
                v = crate::debloat::debloat_json_with_match(&v, match_re);
            }
            let text = serde_json::to_string(&v).unwrap_or_default();
            (v, text)
        }
        RecordBody::Logcat { raw, .. } | RecordBody::Text { raw, .. } => {
            let mut s = redact_str(raw, redact_cfg);
            if !full {
                if let Some(re) = match_re {
                    if let Some(excerpt) = excerpt_around_match(&s, re, MATCH_EXCERPT_RADIUS_CHARS)
                    {
                        s = excerpt;
                    } else {
                        s = debloat_text(&s);
                    }
                } else {
                    s = debloat_text(&s);
                }
            }
            (Value::String(s.clone()), s)
        }
    }
}

fn format_q_line(
    rec: &Record,
    fields_proj: Option<&[String]>,
    full: bool,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
) -> String {
    let (_, body) = format_record_body(rec, fields_proj, full, redact_cfg, match_re);
    let ts_tag = match rec.ts {
        // The excerpt was cut out of the middle of the line, without its time
        Some(ts) if body.starts_with("...") => format!(" {}", format_ts(ts)),
        _ => rec.ts_tag(fields_proj),
    };
    let handle = display_root.format_handle(&rec.stream, rec.sep, rec.index);
    format!("{handle}{ts_tag} {body}\n")
}

#[allow(clippy::too_many_arguments)]
fn render_around_text(
    anchor: &AroundAnchor,
    total_matches: u64,
    muted_count: usize,
    muted_templates: usize,
    records: &[MatchedRec],
    limit: Option<usize>,
    fields_proj: Option<&[String]>,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
    global: &GlobalOpts,
) -> String {
    let mut header = format!("matches={total_matches}");
    if muted_count > 0 {
        header.push_str(&format!(
            " muted={muted_count} ({muted_templates} noisy templates)"
        ));
    }
    header.push('\n');

    let lines: Vec<String> = records
        .iter()
        .map(|mr| {
            format_q_line(
                &mr.rec,
                fields_proj,
                global.full,
                display_root,
                redact_cfg,
                match_re,
            )
        })
        .collect();

    let total_lines_bytes: usize = lines.iter().map(String::len).sum();
    let budget = global.effective_budget();

    // Check if everything fits as-is (no budget cap or total <= budget, and within --limit)
    let over_limit = limit.is_some_and(|l| records.len() > l);
    let over_budget = budget.is_some_and(|b| header.len() + total_lines_bytes > b);

    let mut selected_indices: Vec<usize> = if !over_budget && !over_limit {
        (0..records.len()).collect()
    } else {
        // Rank by priority: (1) anchor, (2) WARN/ERROR/FATAL/anomaly, (3) out-of-order, (4) closest |ts - anchor_ts|
        let mut order: Vec<usize> = (0..records.len()).collect();
        order.sort_by(|&a, &b| {
            let ta = around_priority_tier(&records[a], anchor);
            let tb = around_priority_tier(&records[b], anchor);
            ta.cmp(&tb)
                .then_with(|| {
                    if ta <= 2 {
                        records[b].rec.level.cmp(&records[a].rec.level)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    anchor_distance(&records[a], anchor).cmp(&anchor_distance(&records[b], anchor))
                })
                .then_with(|| a.cmp(&b))
        });

        let avail = match budget {
            Some(max_b) => max_b.saturating_sub(header.len() + 72),
            None => usize::MAX,
        };
        let max_count = limit.unwrap_or(usize::MAX);
        let mut picked = Vec::new();
        let mut picked_set = HashSet::new();
        let mut seen_sigs: HashSet<String> = HashSet::new();
        let mut used = 0usize;

        // Pass 1: pick anchor + at most 1 representative per distinct WARN/ERROR/FATAL signal
        // so crash storms of identical errors never crowd out distinct precursor warnings!
        for &idx in &order {
            if picked.len() >= max_count {
                break;
            }
            let tier = around_priority_tier(&records[idx], anchor);
            if tier > 2 {
                continue;
            }
            let sig_key = records[idx]
                .rec
                .signal
                .as_ref()
                .map(|s| s.signature.clone())
                .unwrap_or_else(|| format!("lvl:{:?}:{}", records[idx].rec.level, idx));
            if seen_sigs.insert(sig_key) {
                let len = lines[idx].len();
                if used + len <= avail || picked.is_empty() {
                    picked.push(idx);
                    picked_set.insert(idx);
                    used += len;
                }
            }
        }

        // Pass 2: fill remaining budget with remaining records in priority order
        for idx in order {
            if picked.len() >= max_count {
                break;
            }
            if picked_set.contains(&idx) {
                continue;
            }
            let len = lines[idx].len();
            if used + len <= avail || picked.is_empty() {
                picked.push(idx);
                picked_set.insert(idx);
                used += len;
            }
        }
        picked
    };

    // Emit selected subset in chronological order!
    sort_chronologically(&mut selected_indices, records);

    let mut out = header;
    let mut shown = 0usize;
    for idx in selected_indices {
        let l = &lines[idx];
        if let Some(max_b) = budget {
            if out.len() + l.len() > max_b {
                if shown == 0 {
                    let rem = max_b.saturating_sub(out.len());
                    if rem > 16 {
                        out.push_str(&truncate_utf8_with_footer(l, rem, "...\n"));
                        shown = 1;
                    }
                }
                break;
            }
        }
        out.push_str(l);
        shown += 1;
    }

    let total_visible = total_matches.saturating_sub(muted_count as u64);
    let omitted = total_visible.saturating_sub(shown as u64);
    if omitted > 0 {
        let foot = format!("... (+{omitted} more in window; anchor-centered, use --full)\n");
        if let Some(max_b) = budget {
            if out.len() + foot.len() <= max_b {
                out.push_str(&foot);
            } else {
                out = truncate_utf8_with_footer(&out, max_b, &foot);
            }
        } else {
            out.push_str(&foot);
        }
    }

    if let Some(max_b) = budget {
        if out.len() > max_b {
            return truncate_utf8_with_footer(&out, max_b, "...\n");
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_around_json(
    anchor: &AroundAnchor,
    total_matches: u64,
    muted_count: usize,
    muted_templates: usize,
    records: &[MatchedRec],
    limit: Option<usize>,
    fields_proj: Option<&[String]>,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
    global: &GlobalOpts,
) -> String {
    let items: Vec<(Value, usize)> = records
        .iter()
        .map(|mr| {
            let v = build_q_json_item(
                &mr.rec,
                fields_proj,
                global.full,
                display_root,
                redact_cfg,
                match_re,
            );
            let sz = serde_json::to_string(&v).map_or(0, |s| s.len() + 1);
            (v, sz)
        })
        .collect();

    let budget = global.effective_budget();
    let total_items_bytes: usize = items.iter().map(|(_, sz)| *sz).sum();
    let overhead = 140usize;
    let over_limit = limit.is_some_and(|l| records.len() > l);
    let over_budget = budget.is_some_and(|b| overhead + total_items_bytes > b);

    let mut selected_indices: Vec<usize> = if !over_budget && !over_limit {
        (0..records.len()).collect()
    } else {
        let mut order: Vec<usize> = (0..records.len()).collect();
        order.sort_by(|&a, &b| {
            let ta = around_priority_tier(&records[a], anchor);
            let tb = around_priority_tier(&records[b], anchor);
            ta.cmp(&tb)
                .then_with(|| {
                    if ta <= 2 {
                        records[b].rec.level.cmp(&records[a].rec.level)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    anchor_distance(&records[a], anchor).cmp(&anchor_distance(&records[b], anchor))
                })
                .then_with(|| a.cmp(&b))
        });

        let avail = match budget {
            Some(max_b) => max_b.saturating_sub(overhead),
            None => usize::MAX,
        };
        let max_count = limit.unwrap_or(usize::MAX);
        let mut picked = Vec::new();
        let mut picked_set = HashSet::new();
        let mut seen_sigs: HashSet<String> = HashSet::new();
        let mut used = 0usize;
        for &idx in &order {
            if picked.len() >= max_count {
                break;
            }
            let tier = around_priority_tier(&records[idx], anchor);
            if tier > 2 {
                continue;
            }
            let sig_key = records[idx]
                .rec
                .signal
                .as_ref()
                .map(|s| s.signature.clone())
                .unwrap_or_else(|| format!("lvl:{:?}:{}", records[idx].rec.level, idx));
            if seen_sigs.insert(sig_key) {
                let sz = items[idx].1;
                if used + sz <= avail || picked.is_empty() {
                    picked.push(idx);
                    picked_set.insert(idx);
                    used += sz;
                }
            }
        }
        for idx in order {
            if picked.len() >= max_count {
                break;
            }
            if picked_set.contains(&idx) {
                continue;
            }
            let sz = items[idx].1;
            if used + sz <= avail || picked.is_empty() {
                picked.push(idx);
                picked_set.insert(idx);
                used += sz;
            }
        }
        picked
    };

    sort_chronologically(&mut selected_indices, records);

    let total_visible = total_matches.saturating_sub(muted_count as u64);
    let omitted = total_visible.saturating_sub(selected_indices.len() as u64);

    let mut root = serde_json::Map::new();
    root.insert("matches".to_string(), json!(total_matches));
    if muted_count > 0 {
        root.insert("muted".to_string(), json!(muted_count));
        root.insert("muted_templates".to_string(), json!(muted_templates));
    }
    if omitted > 0 {
        root.insert("truncated".to_string(), json!(true));
        root.insert("omitted".to_string(), json!(omitted));
    }
    let arr: Vec<Value> = selected_indices
        .into_iter()
        .map(|i| items[i].0.clone())
        .collect();
    root.insert("records".to_string(), Value::Array(arr));

    fit_json_to_budget(root, budget, &["records"])
}

fn build_q_json_item(
    rec: &Record,
    fields_proj: Option<&[String]>,
    full: bool,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
) -> Value {
    let (body_val, _) = format_record_body(rec, fields_proj, full, redact_cfg, match_re);
    let mut item = serde_json::Map::new();
    item.insert(
        "handle".to_string(),
        json!(display_root.format_handle(&rec.stream, rec.sep, rec.index)),
    );
    if let Some(ts) = rec.ts {
        item.insert("ts".to_string(), json!(format_ts(ts)));
    }
    if rec.level != Level::Unknown {
        item.insert("level".to_string(), json!(rec.level.as_name()));
    }
    item.insert("record".to_string(), body_val);
    Value::Object(item)
}

#[allow(clippy::too_many_arguments)]
fn render_q_text(
    total_matches: u64,
    muted_count: usize,
    muted_templates: usize,
    records: &[MatchedRec],
    summary: Option<&ValueSummary>,
    fields_proj: Option<&[String]>,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
    global: &GlobalOpts,
) -> String {
    let budget = global.effective_budget();
    let mut header = format!("matches={total_matches}");
    if muted_count > 0 {
        header.push_str(&format!(
            " muted={muted_count} ({muted_templates} noisy templates)"
        ));
    }
    header.push('\n');

    let mut lines: Vec<String> = Vec::with_capacity(records.len());
    for mr in records {
        lines.push(format_q_line(
            &mr.rec,
            fields_proj,
            global.full,
            display_root,
            redact_cfg,
            match_re,
        ));
    }

    let Some(max_bytes) = budget else {
        let mut out = header;
        for l in &lines {
            out.push_str(l);
        }
        let omitted = total_matches.saturating_sub((muted_count + lines.len()) as u64);
        if omitted > 0 {
            out.push_str(&format!("... (+{omitted} more matches)\n"));
        }
        return out;
    };

    let total_visible = total_matches.saturating_sub(muted_count as u64);
    let lines_total_bytes: usize = lines.iter().map(String::len).sum();
    let will_overflow =
        header.len() + lines_total_bytes > max_bytes || total_visible > lines.len() as u64;

    let mut out = header;
    // Value-Distribution Breakdown Header on large match sets exceeding budget!
    if will_overflow && max_bytes >= 512 && total_visible >= 3 {
        if let Some(sum) = summary {
            let sum_budget = (max_bytes / 6).clamp(160, 380);
            let sum_line = sum.format_text_line(sum_budget);
            if !sum_line.is_empty() && out.len() + sum_line.len() + 128 < max_bytes {
                out.push_str(&sum_line);
            }
        }
    }

    let mut shown = 0usize;
    let reserve_footer = 64usize;
    for l in &lines {
        if out.len() + l.len() + reserve_footer > max_bytes && shown > 0 {
            break;
        }
        if out.len() + l.len() > max_bytes {
            let remaining = max_bytes.saturating_sub(out.len());
            if shown == 0 && remaining > 16 {
                out.push_str(&truncate_utf8_with_footer(l, remaining, "...\n"));
                shown = 1;
            }
            break;
        }
        out.push_str(l);
        shown += 1;
    }

    let omitted = total_visible.saturating_sub(shown as u64);
    if omitted > 0 {
        let foot = format!("... (+{omitted} more matches; use --limit or --full)\n");
        if out.len() + foot.len() <= max_bytes {
            out.push_str(&foot);
        } else {
            out = truncate_utf8_with_footer(&out, max_bytes, &foot);
        }
    }

    if out.len() > max_bytes {
        truncate_utf8_with_footer(&out, max_bytes, "...\n")
    } else {
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn render_q_json(
    total_matches: u64,
    muted_count: usize,
    muted_templates: usize,
    records: &[MatchedRec],
    summary: Option<&ValueSummary>,
    fields_proj: Option<&[String]>,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
    global: &GlobalOpts,
) -> String {
    let mut root = serde_json::Map::new();
    root.insert("matches".to_string(), json!(total_matches));
    if muted_count > 0 {
        root.insert("muted".to_string(), json!(muted_count));
        root.insert("muted_templates".to_string(), json!(muted_templates));
    }

    let arr: Vec<Value> = records
        .iter()
        .map(|mr| {
            build_q_json_item(
                &mr.rec,
                fields_proj,
                global.full,
                display_root,
                redact_cfg,
                match_re,
            )
        })
        .collect();

    let total_visible = total_matches.saturating_sub(muted_count as u64);
    if let Some(max_b) = global.effective_budget() {
        let approx_len = serde_json::to_string(&arr).map_or(0, |s| s.len()) + 64;
        if (approx_len > max_b || total_visible > arr.len() as u64)
            && max_b >= 512
            && total_visible >= 3
        {
            if let Some(sum) = summary {
                root.insert("summary".to_string(), sum.to_json());
            }
        }
    }

    root.insert("records".to_string(), Value::Array(arr));

    fit_json_to_budget(root, global.effective_budget(), &["records"])
}

#[allow(clippy::too_many_arguments)]
fn render_changes_mode(
    field: &str,
    records: &[MatchedRec],
    total_matches: u64,
    fields_proj: Option<&[String]>,
    limit: Option<usize>,
    display_root: &DisplayRoot,
    redact_cfg: RedactConfig,
    match_re: Option<&Regex>,
    global: &GlobalOpts,
) -> String {
    let mut transitions: Vec<(&Record, Option<String>, String)> = Vec::new();
    let mut prev: Option<String> = None;
    let mut prev_compared: Option<&String> = None;
    let mut pair_counts: HashMap<String, usize> = HashMap::new();
    let mut unique_vals: HashSet<String> = HashSet::new();
    let mut stream: Option<&str> = None;
    let mut changed: HashSet<&str> = HashSet::new();

    for mr in records {
        let rec = &mr.rec;
        // The last value of one file says nothing about the first one of the next
        if stream.replace(&rec.stream) != Some(&rec.stream) {
            (prev, prev_compared) = (None, None);
        }
        let (Some(masked), Some(compared)) = (rec.get_field_str(field), &mr.compared) else {
            continue;
        };
        let cur = redact_field(field, &masked, redact_cfg);
        unique_vals.insert(compared.clone());
        if prev_compared.replace(compared) != Some(compared) {
            if let Some(ref p) = prev {
                *pair_counts.entry(format!("{p} -> {cur}")).or_insert(0) += 1;
                changed.insert(&rec.stream);
            }
            transitions.push((rec, prev.clone(), cur.clone()));
            prev = Some(cur);
        }
    }

    let total_transitions = transitions.iter().filter(|t| t.1.is_some()).count();
    // Files where nothing changed must not push the changes out of the answer
    transitions.sort_by_key(|t| !changed.contains(t.0.stream.as_str()));
    let mut top_flaps: Vec<(String, usize)> = pair_counts.into_iter().collect();
    top_flaps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let shown_slice: &[(&Record, Option<String>, String)] = match limit {
        Some(lim) => &transitions[..transitions.len().min(lim)],
        None => &transitions,
    };

    if global.json {
        let mut root = serde_json::Map::new();
        root.insert("field".to_string(), json!(field));
        root.insert("scanned_matches".to_string(), json!(total_matches));
        root.insert("transitions".to_string(), json!(total_transitions));
        root.insert("unique_values".to_string(), json!(unique_vals.len()));
        let flaps_json: Vec<Value> = top_flaps
            .iter()
            .take(10)
            .map(|(k, c)| json!({ "transition": k, "count": c }))
            .collect();
        root.insert("flaps".to_string(), Value::Array(flaps_json));
        let rows: Vec<Value> = shown_slice
            .iter()
            .map(|(rec, from, to)| {
                let (body_val, _) =
                    format_record_body(rec, fields_proj, global.full, redact_cfg, match_re);
                json!({
                    "handle": display_root.format_handle(&rec.stream, rec.sep, rec.index),
                    "ts": rec.ts.map(format_ts),
                    "from": from,
                    "to": to,
                    "record": body_val,
                })
            })
            .collect();
        root.insert("changes".to_string(), Value::Array(rows));
        return fit_json_to_budget(root, global.effective_budget(), &["changes", "flaps"]);
    }

    let mut out = format!(
        "CHANGES field={field} transitions={total_transitions} unique={} (scanned={total_matches})\n",
        unique_vals.len()
    );
    if !top_flaps.is_empty() {
        let summary: Vec<String> = top_flaps
            .iter()
            .take(5)
            .map(|(t, c)| format!("{t} ({c}x)"))
            .collect();
        out.push_str(&format!("flaps: {}\n", summary.join(", ")));
    }

    let budget = global.effective_budget();
    for (shown, (rec, from, to)) in shown_slice.iter().enumerate() {
        let ts_tag = rec
            .ts
            .map(|ts| format!(" {}", format_ts(ts)))
            .unwrap_or_default();
        let arrow = match from {
            None => format!("<init> -> {to}"),
            Some(f) => format!("{f} -> {to}"),
        };
        let handle = display_root.format_handle(&rec.stream, rec.sep, rec.index);
        let line = format!("{handle}{ts_tag} [{arrow}]\n");
        if let Some(max_b) = budget {
            if out.len() + line.len() + 48 > max_b && shown > 0 {
                let omitted = shown_slice.len().saturating_sub(shown);
                out.push_str(&format!("... (+{omitted} more changes)\n"));
                break;
            }
        }
        out.push_str(&line);
    }

    if let Some(max_b) = budget {
        if out.len() > max_b {
            return truncate_utf8_with_footer(&out, max_b, "...\n");
        }
    }
    out
}
