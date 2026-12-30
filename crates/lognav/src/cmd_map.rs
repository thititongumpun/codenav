use crate::archive::STDIN_STREAM;
use crate::archive::{validate_input_paths, walk_streams};
use crate::budget::{fit_json_to_budget, format_bytes, truncate_utf8_with_footer};
use crate::cli::{GlobalOpts, MapArgs};
use crate::model::{shell_quote, DisplayRoot, Level, Record, RecordBody};
use crate::redact::{mask_record, redact_field, redact_str, RedactConfig};
use crate::signal::{
    extract_service_prefix, floor_boundary, http_access, strip_log_boilerplate, truncate_clean,
};
use crate::timestamp::{format_duration_ms, format_ts, TsKind};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::Path;

#[derive(Debug, Clone)]
struct SignalCluster {
    level: Level,
    kind: &'static str,
    signature: String,
    count: u64,
    first_handle: String,
    first_raw_handle: String,
    first_stream: String,
    last_handle: String,
    last_stream: String,
    last_sep: char,
    last_index: u64,
    /// See `Signal::group`
    group: Option<String>,
}

/// Above this many different error texts for one message, show the message once.
const MAX_VARIANTS_PER_GROUP: usize = 8;
const MAX_SHAPES: usize = 4_096;

/// Time range and record count of one kind of timestamp.
#[derive(Debug, Clone, Copy)]
struct Span {
    lo: i64,
    hi: i64,
    count: u64,
    kind: TsKind,
}

impl Span {
    fn describe(&self) -> &'static str {
        match self.kind {
            TsKind::Zoned => "with offset",
            TsKind::Naive => "without offset",
            TsKind::NoYear => "without year",
        }
    }
}

#[derive(Debug, Default)]
struct ShapeAgg {
    count: u64,
    bytes: u64,
    fat_fields: HashMap<String, (u64, u64)>, // field -> (total_bytes, occurrences)
}

#[derive(Debug, Clone, Serialize)]
struct GapInfo {
    gap_ms: i64,
    from_handle: String,
    to_handle: String,
    #[serde(skip)]
    to_raw_handle: String,
    from_ts: String,
    to_ts: String,
}

struct StreamTimeCursor {
    last_ts: i64,
    last_sep: char,
    last_index: u64,
}

pub fn run_map(args: &MapArgs, global: &GlobalOpts) -> Result<String, (i32, String)> {
    if let Err(e) = validate_input_paths(&args.paths) {
        return Err((2, e));
    }

    let min_level = match &args.min_level {
        Some(s) => match Level::parse_str(s) {
            Some(l) => l,
            None => {
                return Err((
                    2,
                    format!("invalid --min-level '{s}' (expected F, E, W, I, D, T)"),
                ))
            }
        },
        None => Level::Warn,
    };

    let filter_shapes_by_level = args.min_level.is_some();
    let display_root = DisplayRoot::from_paths(&args.paths);

    let by_fields: Option<Vec<String>> = args.by.as_ref().map(|s| {
        s.split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect()
    });

    let redact_cfg = RedactConfig::from_flags(global.no_redact, global.redact_pii)?;
    let gap_threshold_ms = (args.gap_sec as i64).saturating_mul(1_000);

    let mut total_records: u64 = 0;
    let mut spans: [Option<Span>; 3] = [None; 3];
    let mut detected_ts_field: Option<String> = None;

    let mut time_cursors: HashMap<String, [Option<StreamTimeCursor>; 3]> = HashMap::new();
    let mut reversals: u64 = 0;
    let mut max_reversal_ms: i64 = 0;
    let mut worst_reversal_handle: Option<String> = None;
    let mut total_gaps: u64 = 0;
    let mut top_gaps: Vec<GapInfo> = Vec::new();

    let mut signal_map: HashMap<String, SignalCluster> = HashMap::new();
    let mut http_4xx_count: u64 = 0;
    let mut shapes: HashMap<String, ShapeAgg> = HashMap::new();

    let walk = walk_streams(&args.paths, !args.no_dedupe, global.full, |mut rec| {
        total_records += 1;

        // Track timestamps & time health per stream
        // Only timestamps of the same kind are compared: a line without an offset next to a
        // line with one is not a reversal.
        if let Some((ts, kind)) = rec.ts {
            if detected_ts_field.is_none() {
                detected_ts_field.clone_from(&rec.ts_field);
            }
            let span = spans[kind as usize].get_or_insert(Span {
                lo: ts,
                hi: ts,
                count: 0,
                kind,
            });
            span.lo = span.lo.min(ts);
            span.hi = span.hi.max(ts);
            span.count += 1;

            let handle = |sep, index| display_root.format_handle(&rec.stream, sep, index);
            if !time_cursors.contains_key(&rec.stream) {
                time_cursors.insert(rec.stream.clone(), [None, None, None]);
            }
            let cursor = time_cursors.get_mut(&rec.stream).and_then(|c| {
                c[kind as usize].replace(StreamTimeCursor {
                    last_ts: ts,
                    last_sep: rec.sep,
                    last_index: rec.index,
                })
            });
            if let Some(cur) = cursor {
                let delta = ts - cur.last_ts;
                if delta < 0 {
                    reversals += 1;
                    if -delta > max_reversal_ms {
                        max_reversal_ms = -delta;
                        worst_reversal_handle = Some(handle(rec.sep, rec.index));
                    }
                } else if gap_threshold_ms > 0 && delta > gap_threshold_ms {
                    total_gaps += 1;
                    let info = GapInfo {
                        gap_ms: delta,
                        from_handle: handle(cur.last_sep, cur.last_index),
                        to_handle: handle(rec.sep, rec.index),
                        to_raw_handle: rec.handle(),
                        from_ts: format_ts((cur.last_ts, kind)),
                        to_ts: format_ts((ts, kind)),
                    };
                    push_top_gap(&mut top_gaps, info, 10);
                }
            }
        }

        // Collect signals (extracted BEFORE pruning!)
        if by_fields.is_some() || rec.signal.as_ref().is_some_and(|s| s.level >= min_level) {
            rec = mask_record(rec, redact_cfg);
        }
        if let Some(ref sig) = rec.signal {
            if sig.kind == "http_4xx" {
                http_4xx_count += 1;
            }
            if sig.level >= min_level {
                let red_sig = redact_str(&sig.signature, redact_cfg);
                let disp_stream = display_root.format_stream(&rec.stream);
                let disp_handle =
                    crate::model::ParsedHandle::format_handle(&disp_stream, rec.sep, rec.index);
                let raw_handle = rec.handle();
                signal_map
                    .entry(red_sig.clone())
                    .and_modify(|c| {
                        c.count += 1;
                        c.last_handle = disp_handle.clone();
                        c.last_stream = disp_stream.clone();
                        c.last_sep = rec.sep;
                        c.last_index = rec.index;
                        if sig.level > c.level {
                            c.level = sig.level;
                        }
                    })
                    .or_insert_with(|| SignalCluster {
                        level: sig.level,
                        kind: sig.kind,
                        signature: red_sig,
                        count: 1,
                        first_handle: disp_handle.clone(),
                        first_raw_handle: raw_handle,
                        first_stream: disp_stream.clone(),
                        last_handle: disp_handle,
                        last_stream: disp_stream,
                        last_sep: rec.sep,
                        last_index: rec.index,
                        group: sig.group.as_ref().map(|g| redact_str(g, redact_cfg)),
                    });
            }
        }

        // Aggregate volume shapes + fat fields (filtered by --min-level when explicitly passed)
        if !filter_shapes_by_level || rec.level >= min_level {
            let mut shape_key = compute_shape_key(&rec, by_fields.as_deref(), redact_cfg);
            if shapes.len() >= MAX_SHAPES && !shapes.contains_key(&shape_key) {
                shape_key = "(other)".to_string();
            }
            let agg = shapes.entry(shape_key).or_default();
            agg.count += 1;
            agg.bytes += rec.raw_bytes as u64;
            if let RecordBody::Json { ref fat_fields, .. } = rec.body {
                for (fname, fbytes) in fat_fields {
                    let e = agg.fat_fields.entry(fname.clone()).or_insert((0, 0));
                    e.0 += *fbytes as u64;
                    e.1 += 1;
                }
            }
        }

        ControlFlow::Continue(())
    })
    .map_err(|e| (1, format!("walk error: {e}")))?;

    let mut walk = walk;
    if let Some(c) = walk.first_corrupt.take() {
        walk.first_corrupt = Some(display_root.format_stream(&c));
    }

    // Sort signals: PRIORITY PACK — rare structured exceptions/fatals FIRST, then repeated structured,
    // then rare generic errors, then repeated generic, then warnings!
    let mut signals: Vec<SignalCluster> = merge_varying_errors(signal_map.into_values().collect());
    signals.sort_by(|a, b| {
        let tier_a = signal_tier(a);
        let tier_b = signal_tier(b);
        tier_a.cmp(&tier_b).then_with(|| match tier_a {
            // Tier 0: rare structured exceptions/fatals (highest severity, rarest first)
            0 => b
                .level
                .cmp(&a.level)
                .then_with(|| a.count.cmp(&b.count))
                .then_with(|| a.first_handle.cmp(&b.first_handle)),
            // Tier 1: repeated structured exceptions/fatals (highest severity, highest count first)
            1 => b
                .level
                .cmp(&a.level)
                .then_with(|| b.count.cmp(&a.count))
                .then_with(|| a.first_handle.cmp(&b.first_handle)),
            // Tier 2: rare generic error/logcat lines
            2 => a
                .count
                .cmp(&b.count)
                .then_with(|| b.level.cmp(&a.level))
                .then_with(|| a.first_handle.cmp(&b.first_handle)),
            // Tier 3 & 4: repeated generic errors & warnings
            _ => b
                .level
                .cmp(&a.level)
                .then_with(|| b.count.cmp(&a.count))
                .then_with(|| a.first_handle.cmp(&b.first_handle)),
        })
    });

    // The loudest problem is always near the top, however many one-off errors there are
    if let Some(pos) = (0..signals.len()).max_by_key(|&i| (signals[i].count, std::cmp::Reverse(i)))
    {
        if pos > 2 && signals[pos].count > 5 {
            let loudest = signals.remove(pos);
            signals.insert(2, loudest);
        }
    }

    let total_signal_clusters = signals.len();
    let total_signal_hits: u64 = signals.iter().map(|s| s.count).sum();
    let display_signals: Vec<&SignalCluster> = signals.iter().skip(args.skip).collect();

    // Sort shapes by bytes DESC
    let mut shape_list: Vec<(String, ShapeAgg)> = shapes.into_iter().collect();
    shape_list.sort_by(|a, b| {
        b.1.bytes
            .cmp(&a.1.bytes)
            .then_with(|| b.1.count.cmp(&a.1.count))
            .then_with(|| a.0.cmp(&b.0))
    });

    // Sort top gaps largest first
    top_gaps.sort_by_key(|g| std::cmp::Reverse(g.gap_ms));

    // The span is the one most records use; the rest are only mentioned
    let mut spans: Vec<Span> = spans.into_iter().flatten().collect();
    spans.sort_by_key(|s| std::cmp::Reverse(s.count));

    let next_hint = if let Some(top) = display_signals.first() {
        next_commands(&args.paths, &top.first_raw_handle, &top.first_handle, "5s")
    } else if let Some(gap) = top_gaps.first() {
        next_commands(&args.paths, &gap.to_raw_handle, &gap.to_handle, "10s")
    } else {
        format!("lognav q --limit 20 {}", quote_paths(&args.paths))
    };
    let level_counts = [Level::Fatal, Level::Error, Level::Warn]
        .iter()
        .map(|l| {
            (
                l.as_short(),
                signals.iter().filter(|s| s.level == *l).count(),
            )
        })
        .filter(|(_, n)| *n > 0)
        .map(|(l, n)| format!("{l}:{n}"))
        .collect::<Vec<_>>()
        .join(" ");

    if global.json {
        return Ok(render_map_json(
            &walk,
            total_records,
            &spans,
            detected_ts_field.as_deref(),
            reversals,
            max_reversal_ms,
            worst_reversal_handle.as_deref(),
            args.gap_sec,
            total_gaps,
            &top_gaps,
            total_signal_clusters,
            total_signal_hits,
            http_4xx_count,
            args.skip,
            &display_signals,
            &shape_list,
            &next_hint,
            display_root.base(),
            global.effective_budget(),
        ));
    }

    Ok(render_map_text(
        &walk,
        total_records,
        &spans,
        detected_ts_field.as_deref(),
        reversals,
        max_reversal_ms,
        worst_reversal_handle.as_deref(),
        args.gap_sec,
        total_gaps,
        &top_gaps,
        total_signal_clusters,
        total_signal_hits,
        http_4xx_count,
        args.skip,
        &display_signals,
        &shape_list,
        &next_hint,
        &level_counts,
        display_root.base(),
        global.effective_budget(),
    ))
}

fn quote_paths(paths: &[String]) -> String {
    let mut quoted: Vec<String> = paths.iter().map(|p| shell_quote(p)).collect();
    // `q` would read a bare folder name in front of other paths as the pattern
    if paths.len() > 1 && !paths[0].ends_with('/') && Path::new(&paths[0]).is_dir() {
        quoted[0] = shell_quote(&format!("{}/", paths[0]));
    }
    quoted.join(" ")
}

/// Commands that work when pasted as they are.
fn next_commands(paths: &[String], raw_handle: &str, handle: &str, window: &str) -> String {
    let mut inputs = quote_paths(paths);
    if inputs.len() > 160 {
        // A long file list: the record's own file is enough
        let file = raw_handle.trim_end_matches(|c: char| c.is_ascii_digit());
        inputs = shell_quote(file[..file.len() - 1].split('!').next().unwrap_or(file));
    }
    let pipe = if raw_handle.starts_with(STDIN_STREAM) && paths.iter().any(|p| p == "-") {
        "<same input> | "
    } else {
        ""
    };
    format!(
        "{pipe}lognav show {} ; {pipe}lognav q --around {} --window {window} {inputs}",
        shell_quote(raw_handle),
        shell_quote(handle),
    )
}

/// One message logged with many different error texts is one problem, not many clusters.
/// The rarest texts stay visible.
fn merge_varying_errors(clusters: Vec<SignalCluster>) -> Vec<SignalCluster> {
    let mut groups: HashMap<String, Vec<SignalCluster>> = HashMap::new();
    let mut out = Vec::new();
    for c in clusters {
        match &c.group {
            Some(g) => groups.entry(g.clone()).or_default().push(c),
            None => out.push(c),
        }
    }
    for (key, mut members) in groups {
        if members.len() <= MAX_VARIANTS_PER_GROUP {
            out.append(&mut members);
            continue;
        }
        let variants = members.len();
        members.sort_by(|a, b| {
            a.count
                .cmp(&b.count)
                .then_with(|| a.signature.cmp(&b.signature))
        });
        let message = key.split_once(' ').map_or("", |(_, m)| m);
        let errors: Vec<&str> = members
            .iter()
            .take(4)
            .map(|c| {
                c.signature
                    .strip_prefix(message)
                    .unwrap_or(&c.signature)
                    .trim()
            })
            .collect();
        let signature = truncate_clean(
            &format!(
                "{message} [{variants} different errors, rarest: {}]",
                errors.join(" | ")
            ),
            280,
        );
        let count = members.iter().map(|c| c.count).sum();
        let first = members
            .iter()
            .min_by_key(|c| (c.first_stream.clone(), handle_index(&c.first_handle)))
            .cloned();
        let last = members
            .into_iter()
            .max_by_key(|c| (c.last_stream.clone(), c.last_index));
        if let (Some(first), Some(last)) = (first, last) {
            out.push(SignalCluster {
                signature,
                count,
                last_handle: last.last_handle,
                last_stream: last.last_stream,
                last_sep: last.last_sep,
                last_index: last.last_index,
                ..first
            });
        }
    }
    out
}

fn handle_index(handle: &str) -> u64 {
    let digits = handle.rfind([':', '#']).map_or("", |p| &handle[p + 1..]);
    digits.parse().unwrap_or(0)
}

fn is_high_priority_signal(c: &SignalCluster) -> bool {
    if c.level == Level::Fatal {
        return true;
    }
    if matches!(c.kind, "panic" | "exc" | "err" | "ok=false" | "http_5xx") {
        return true;
    }
    c.signature.contains("Exception")
        || c.signature.contains("Error")
        || c.signature.contains("FATAL")
        || c.signature.contains("panic")
        || c.signature.contains("OOMKilled")
        || c.signature.contains("ok=false")
        || c.signature.contains("ok:false")
}

fn signal_tier(c: &SignalCluster) -> u8 {
    if c.level >= Level::Error {
        let high = is_high_priority_signal(c);
        match (high, c.count <= 5) {
            (true, true) => 0,   // Rare structured exceptions / fatal errors FIRST
            (true, false) => 1,  // Repeated structured exceptions / fatal errors SECOND
            (false, true) => 2,  // Rare generic error / logcat lines THIRD
            (false, false) => 3, // Repeated generic error / logcat lines FOURTH
        }
    } else {
        4 // Warnings / lower
    }
}

fn push_top_gap(top: &mut Vec<GapInfo>, info: GapInfo, cap: usize) {
    if top.len() < cap {
        top.push(info);
        return;
    }
    if let Some((min_idx, min_gap)) = top.iter().enumerate().min_by_key(|(_, g)| g.gap_ms) {
        if info.gap_ms > min_gap.gap_ms {
            top[min_idx] = info;
        }
    }
}

fn compute_shape_key(
    rec: &Record,
    by_fields: Option<&[String]>,
    redact_cfg: RedactConfig,
) -> String {
    if let Some(fields) = by_fields {
        let mut parts = Vec::with_capacity(fields.len());
        for f in fields {
            let v = rec
                .get_field_str(f)
                .map_or_else(|| "-".to_string(), |v| redact_field(f, &v, redact_cfg));
            parts.push(truncate_token(&v, 32));
        }
        return parts.join("/");
    }

    // First words of the message without IDs and numbers. No regexes: this runs on every record.
    let leveled = |text: &str| {
        let line = text.trim_start().lines().next().unwrap_or("");
        let (svc, rest) = extract_service_prefix(&line[..floor_boundary(line, 400)]);
        let rest = redact_str(strip_log_boilerplate(rest), redact_cfg);
        let words = svc
            .into_iter()
            .chain(rest.split_whitespace())
            .take(5)
            .map(mask_word)
            .collect::<Vec<_>>()
            .join(" ");
        let level = match rec.level {
            Level::Unknown => "text",
            l => l.as_name(),
        };
        format!("{level}: {}", truncate_token(&words, 40))
    };
    let body = match &rec.body {
        RecordBody::Text {
            raw,
            attrs: Some(v),
            ..
        } if v.get("msg").or(v.get("message")).is_some() || raw.trim_end().ends_with('}') => {
            Some(v)
        }
        RecordBody::Json { value, .. } => Some(value),
        _ => None,
    };
    if let Some(value) = body {
        if let Some(obj) = value.as_object() {
            let primary_keys = [
                "event",
                "service",
                "component",
                "logger",
                "module",
                "type",
                "kind",
                "tag",
            ];
            let secondary_keys = ["what", "action", "op", "method", "status", "level", "lvl"];

            let mut p_key: Option<&str> = None;
            let mut p_val: Option<String> = None;
            for &k in &primary_keys {
                if let Some(v) = obj.get(k) {
                    if !v.is_null() {
                        p_key = Some(k);
                        p_val = Some(compact_scalar(v));
                        break;
                    }
                }
            }
            if let Some(pv) = p_val {
                for &sk in &secondary_keys {
                    if Some(sk) == p_key {
                        continue;
                    }
                    if let Some(v) = obj.get(sk) {
                        if !v.is_null() {
                            return format!(
                                "{}/{}",
                                truncate_token(&redact_str(&pv, redact_cfg), 28),
                                truncate_token(&redact_str(&compact_scalar(v), redact_cfg), 28)
                            );
                        }
                    }
                }
                return truncate_token(&redact_str(&pv, redact_cfg), 40);
            }
            // A level alone says nothing about 2,000 lines; the message does
            let msg = ["msg", "message", "MESSAGE", "@mt", "@m", "log"]
                .iter()
                .find_map(|k| obj.get(*k)?.as_str());
            if let Some(m) = msg.filter(|m| !m.trim().is_empty()) {
                return leveled(m);
            }
            if rec.level != Level::Unknown {
                return rec.level.as_name().to_string();
            }
            // Fallback: sorted first 3 keys
            let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
            keys.sort_unstable();
            keys.truncate(3);
            return format!("{{{}}}", keys.join(","));
        }
        return "json_scalar".to_string();
    }
    match &rec.body {
        RecordBody::Logcat { tag, .. } => {
            format!("{}/{}", rec.level.as_short(), truncate_token(tag, 32))
        }
        RecordBody::Text { msg, .. } => {
            let line = &msg[..msg.find('\n').unwrap_or(msg.len())];
            match http_access(line).filter(|_| line.contains("HTTP/")) {
                Some((method, _, code, true)) => format!("HTTP {method} {}xx", code / 100),
                _ => leveled(line),
            }
        }
        RecordBody::Json { .. } => unreachable!("handled above"),
    }
}

/// `pkg-1234` -> `pkg-<n>`, `user=ann` -> `user=<v>`, `a81bc81b-dead-4e5d` -> `<id>`.
fn mask_word(word: &str) -> String {
    let digits = word.bytes().filter(u8::is_ascii_digit).count();
    if digits >= 3 && word.len() >= 16 && !word.contains('/') {
        return "<id>".to_string();
    }
    // `==` and `=` between spaces are decoration, not a pair. Padding of any width is one shape
    if word.bytes().all(|b| b == b'=') {
        return word[..word.len().min(3)].to_string();
    }
    if let Some((key, _)) = word.split_once('=') {
        return format!("{key}=<v>");
    }
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        if !c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with("<n>") {
            out.push_str("<n>");
        }
    }
    out
}

fn compact_scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => v.to_string(),
    }
}

fn truncate_token(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}..", &s[..end])
}

#[allow(clippy::too_many_arguments)]
fn render_map_text(
    walk: &crate::archive::WalkSummary,
    total_records: u64,
    spans: &[Span],
    ts_field: Option<&str>,
    reversals: u64,
    max_reversal_ms: i64,
    worst_reversal_handle: Option<&str>,
    gap_sec: u64,
    total_gaps: u64,
    top_gaps: &[GapInfo],
    total_signal_clusters: usize,
    total_signal_hits: u64,
    http_4xx_count: u64,
    skip: usize,
    display_signals: &[&SignalCluster],
    shape_list: &[(String, ShapeAgg)],
    next_hint: &str,
    level_counts: &str,
    base: Option<&Path>,
    budget: Option<usize>,
) -> String {
    // 1. Header
    let mut header = String::new();
    let span_str = match spans.first() {
        Some(s) => format!(
            " | span: {} .. {} ({}{})",
            format_ts((s.lo, s.kind)),
            format_ts((s.hi, s.kind)),
            format_duration_ms(s.hi - s.lo),
            if s.count < total_records {
                format!(", from {} of {total_records} records", s.count)
            } else {
                String::new()
            }
        ),
        None => String::new(),
    };
    let ts_str = ts_field.map(|f| format!(" | ts={f}")).unwrap_or_default();
    header.push_str(&format!(
        "MAP streams={} records={} bytes={}{}{}\n",
        walk.streams,
        total_records,
        format_bytes(walk.total_bytes),
        ts_str,
        span_str
    ));

    let mut skipped_parts = Vec::new();
    if walk.skipped.dup > 0 {
        skipped_parts.push(format!("{} dup", walk.skipped.dup));
    }
    if walk.skipped.binary > 0 {
        skipped_parts.push(format!("{} binary", walk.skipped.binary));
    }
    if walk.skipped.secret > 0 {
        skipped_parts.push(format!("{} credential file(s)", walk.skipped.secret));
    }
    if walk.skipped.corrupt > 0 {
        skipped_parts.push(format!("{} corrupt", walk.skipped.corrupt));
    }
    if walk.skipped.partial > 0 {
        skipped_parts.push(format!("{} partial", walk.skipped.partial));
    }
    if walk.skipped.source > 0 {
        skipped_parts.push(format!("{} source/doc files", walk.skipped.source));
    }
    if walk.skipped.folders > 0 {
        skipped_parts.push(format!(
            "{} dependency/VCS/cache folders",
            walk.skipped.folders
        ));
    }
    if !skipped_parts.is_empty() {
        header.push_str(&format!("skipped: {}\n", skipped_parts.join(", ")));
    }
    if let Some(ref c) = walk.first_corrupt {
        header.push_str(&format!("corrupt_first: {c}\n"));
    }

    if let Some(base) = base {
        header.push_str(&format!(
            "handles are relative: lognav show <handle> {}\n",
            shell_quote(&base.to_string_lossy())
        ));
    }

    // 2. Time health
    let mut time_sec = String::new();
    if let Some(main) = spans.first() {
        let rev_detail = if reversals > 0 {
            let h = worst_reversal_handle
                .map(|h| format!(" @{h}"))
                .unwrap_or_default();
            format!(
                "{reversals} (max {}{h})",
                format_duration_ms(max_reversal_ms)
            )
        } else {
            "0".to_string()
        };
        time_sec.push_str(&format!(
            "TIME reversals={rev_detail} gaps>{gap_sec}s={total_gaps}\n"
        ));
        for s in &spans[1..] {
            time_sec.push_str(&format!(
                "  {} more records have a time {} ({} .. {}), not compared with the {} {}\n",
                s.count,
                s.describe(),
                format_ts((s.lo, s.kind)),
                format_ts((s.hi, s.kind)),
                main.count,
                main.describe(),
            ));
        }
        for g in top_gaps.iter().take(3) {
            time_sec.push_str(&format!(
                "  gap {} ({} -> {})\n",
                format_duration_ms(g.gap_ms),
                g.from_handle,
                g.to_handle
            ));
        }
    }

    // 3. Footer (next-step hint)
    let footer = format!("NEXT: {next_hint}\n");

    // 4. SIGNALS lines (priority-packed: rare first!)
    let sig_header = {
        let extra_4xx = if http_4xx_count > 0 {
            format!(" | 4xx={http_4xx_count}")
        } else {
            String::new()
        };
        let by_level = if level_counts.is_empty() {
            String::new()
        } else {
            format!(" ({level_counts})")
        };
        let skip_note = if skip > 0 {
            format!(" (skip={skip})")
        } else {
            String::new()
        };
        format!(
            "SIGNALS clusters={total_signal_clusters} hits={total_signal_hits}{by_level}{extra_4xx}{skip_note} [errors rare-first, then warnings by count]\n"
        )
    };
    let mut sig_lines: Vec<String> = Vec::new();
    if display_signals.is_empty() {
        sig_lines.push("  (none)\n".to_string());
    } else {
        for c in display_signals {
            let handles = if c.count == 1 || c.first_handle == c.last_handle {
                format!("@{}", c.first_handle)
            } else if c.first_stream == c.last_stream {
                format!("@{}..{}{}", c.first_handle, c.last_sep, c.last_index)
            } else {
                format!("@{}..{}", c.first_handle, c.last_handle)
            };
            sig_lines.push(format!(
                "{}x [{}] {} {}\n",
                c.count,
                c.level.as_short(),
                c.signature,
                handles
            ));
        }
    }

    // 5. SHAPES lines (sorted by bytes DESC)
    let shape_header = format!("SHAPES unique={} [by bytes]\n", shape_list.len());
    let mut shape_lines: Vec<String> = Vec::new();
    for (name, agg) in shape_list {
        let avg = agg.bytes.checked_div(agg.count).unwrap_or(0);
        let mut fats: Vec<(&String, u64)> = agg
            .fat_fields
            .iter()
            .map(|(k, (tot, cnt))| (k, *tot / (*cnt).max(1)))
            .collect();
        fats.sort_by_key(|b| (std::cmp::Reverse(b.1), b.0));
        fats.truncate(3);
        let fat_str = if fats.is_empty() {
            String::new()
        } else {
            let items: Vec<String> = fats
                .into_iter()
                .map(|(k, avg_b)| format!("{k}~{}", format_bytes(avg_b)))
                .collect();
            format!(" [{}]", items.join(" "))
        };
        shape_lines.push(format!(
            "  {:>7} {:>6}x avg={:<6} {}{}\n",
            format_bytes(agg.bytes),
            agg.count,
            format_bytes(avg),
            name,
            fat_str
        ));
    }

    // Assemble with priority-packing when budgeted
    let Some(max_bytes) = budget else {
        let mut out = String::new();
        out.push_str(&header);
        out.push_str(&time_sec);
        out.push_str(&sig_header);
        for l in &sig_lines {
            out.push_str(l);
        }
        out.push_str(&shape_header);
        for l in &shape_lines {
            out.push_str(l);
        }
        out.push_str(&footer);
        return out;
    };

    let fixed_overhead =
        header.len() + time_sec.len() + sig_header.len() + shape_header.len() + footer.len() + 96;
    if fixed_overhead >= max_bytes {
        let mut full = format!("{header}{time_sec}{sig_header}");
        if let Some(first_sig) = sig_lines.first() {
            full.push_str(first_sig);
        }
        full.push_str(&footer);
        return truncate_utf8_with_footer(&full, max_bytes, "\n... (budget capped)\n");
    }

    let body_budget = max_bytes - fixed_overhead;
    let shapes_total: usize = shape_lines.iter().map(String::len).sum();
    let shapes_reserve = shapes_total.min((body_budget * 30) / 100);
    let sig_target = body_budget
        .saturating_sub(shapes_reserve)
        .max((body_budget * 65) / 100);
    let mut sig_block = String::new();
    let mut sig_shown = 0usize;
    for l in &sig_lines {
        if sig_block.len() + l.len() > sig_target && sig_shown > 0 {
            break;
        }
        if sig_block.len() + l.len() > body_budget {
            break;
        }
        sig_block.push_str(l);
        sig_shown += 1;
    }
    let sig_omitted = if display_signals.is_empty() {
        0
    } else {
        display_signals.len().saturating_sub(sig_shown)
    };
    if sig_omitted > 0 {
        sig_block.push_str(&format!(
            "  ... (+{sig_omitted} more signals; use --skip {} or --full)\n",
            skip + sig_shown
        ));
    }

    let rem_for_shapes = body_budget.saturating_sub(sig_block.len());
    let mut shape_block = String::new();
    let mut shape_shown = 0usize;
    for l in &shape_lines {
        if shape_block.len() + l.len() > rem_for_shapes && shape_shown > 0 {
            break;
        }
        if shape_block.len() + l.len() > rem_for_shapes {
            break;
        }
        shape_block.push_str(l);
        shape_shown += 1;
    }
    let shape_omitted = shape_list.len().saturating_sub(shape_shown);
    if shape_omitted > 0 {
        shape_block.push_str(&format!("  ... (+{shape_omitted} more shapes)\n"));
    }

    let mut out = String::with_capacity(max_bytes);
    out.push_str(&header);
    out.push_str(&time_sec);
    out.push_str(&sig_header);
    out.push_str(&sig_block);
    out.push_str(&shape_header);
    out.push_str(&shape_block);
    out.push_str(&footer);

    if out.len() > max_bytes {
        truncate_utf8_with_footer(&out, max_bytes, "\n... (budget)\n")
    } else {
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn render_map_json(
    walk: &crate::archive::WalkSummary,
    total_records: u64,
    spans: &[Span],
    ts_field: Option<&str>,
    reversals: u64,
    max_reversal_ms: i64,
    worst_reversal_handle: Option<&str>,
    gap_sec: u64,
    total_gaps: u64,
    top_gaps: &[GapInfo],
    total_signal_clusters: usize,
    total_signal_hits: u64,
    http_4xx_count: u64,
    skip: usize,
    display_signals: &[&SignalCluster],
    shape_list: &[(String, ShapeAgg)],
    next_hint: &str,
    base: Option<&Path>,
    budget: Option<usize>,
) -> String {
    let mut root = serde_json::Map::new();
    root.insert("streams".to_string(), json!(walk.streams));
    root.insert("records".to_string(), json!(total_records));
    root.insert("bytes".to_string(), json!(walk.total_bytes));
    if let Some(f) = ts_field {
        root.insert("ts_field".to_string(), json!(f));
    }
    let span_json = |s: &Span| {
        json!({
            "start": format_ts((s.lo, s.kind)),
            "end": format_ts((s.hi, s.kind)),
            "duration_ms": s.hi - s.lo,
            "records": s.count,
            "kind": s.describe(),
        })
    };
    if let Some((main, others)) = spans.split_first() {
        root.insert("time_span".to_string(), span_json(main));
        if !others.is_empty() {
            let others: Vec<Value> = others.iter().map(span_json).collect();
            root.insert("other_time_spans".to_string(), Value::Array(others));
        }
    }
    if let Some(base) = base {
        root.insert("handle_root".to_string(), json!(base.to_string_lossy()));
    }
    root.insert("skipped".to_string(), json!(walk.skipped));
    if let Some(ref c) = walk.first_corrupt {
        root.insert("first_corrupt".to_string(), json!(c));
    }

    root.insert(
        "time_health".to_string(),
        json!({
            "reversals": reversals,
            "max_reversal_ms": max_reversal_ms,
            "worst_reversal_handle": worst_reversal_handle,
            "gap_threshold_sec": gap_sec,
            "gaps_count": total_gaps,
        }),
    );

    let gaps_json: Vec<Value> = top_gaps
        .iter()
        .map(|g| {
            json!({
                "gap_ms": g.gap_ms,
                "from": g.from_handle,
                "to": g.to_handle,
                "from_ts": g.from_ts,
                "to_ts": g.to_ts,
            })
        })
        .collect();
    root.insert("gaps".to_string(), Value::Array(gaps_json));

    root.insert(
        "signal_clusters_total".to_string(),
        json!(total_signal_clusters),
    );
    root.insert("signal_hits_total".to_string(), json!(total_signal_hits));
    root.insert("http_4xx_count".to_string(), json!(http_4xx_count));
    if skip > 0 {
        root.insert("skip".to_string(), json!(skip));
    }

    let sigs_json: Vec<Value> = display_signals
        .iter()
        .map(|c| {
            json!({
                "count": c.count,
                "level": c.level.as_name(),
                "kind": c.kind,
                "signature": c.signature,
                "first": c.first_handle,
                "last": c.last_handle,
            })
        })
        .collect();
    root.insert("signals".to_string(), Value::Array(sigs_json));

    let shapes_json: Vec<Value> = shape_list
        .iter()
        .map(|(name, agg)| {
            let avg = agg.bytes.checked_div(agg.count).unwrap_or(0);
            let mut fats: Vec<(&String, u64)> = agg
                .fat_fields
                .iter()
                .map(|(k, (tot, cnt))| (k, *tot / (*cnt).max(1)))
                .collect();
            fats.sort_by_key(|b| (std::cmp::Reverse(b.1), b.0));
            fats.truncate(3);
            let fat_map: serde_json::Map<String, Value> = fats
                .into_iter()
                .map(|(k, avg_b)| (k.clone(), json!(avg_b)))
                .collect();
            json!({
                "shape": name,
                "bytes": agg.bytes,
                "count": agg.count,
                "avg_bytes": avg,
                "fat_fields": fat_map,
            })
        })
        .collect();
    root.insert("shapes".to_string(), Value::Array(shapes_json));
    root.insert("next".to_string(), json!(next_hint));

    fit_json_to_budget(root, budget, &["shapes", "gaps", "signals"])
}
