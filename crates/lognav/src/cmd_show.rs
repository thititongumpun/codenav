use crate::archive::stream_single_spec;
use crate::budget::{fit_json_to_budget, truncate_utf8_with_footer};
use crate::cli::{GlobalOpts, ShowArgs};
use crate::debloat::{debloat_json, debloat_text};
use crate::model::{lookup_dot_path, Level, ParsedHandle, Record, RecordBody};
use crate::redact::{redact_json_value, redact_str, RedactConfig};
use crate::timestamp::format_ts_ms;
use serde_json::{json, Value};
use std::ops::ControlFlow;

pub fn run_show(args: &ShowArgs, global: &GlobalOpts) -> Result<String, (i32, String)> {
    let parsed = ParsedHandle::parse(&args.handle).ok_or_else(|| {
        (
            2,
            format!(
                "invalid handle '{}' (expected path#row, path:line, or zip!member:line)",
                args.handle
            ),
        )
    })?;

    let lo = parsed.index.saturating_sub(args.around as u64).max(1);
    let hi = parsed.index.saturating_add(args.around as u64);

    let mut collected: Vec<Record> = Vec::new();
    let mut target_found = false;

    stream_single_spec(&parsed.stream, global.full, |rec| {
        let idx = rec.index;
        if idx >= lo && idx <= hi {
            if idx == parsed.index {
                target_found = true;
            }
            collected.push(rec);
        }
        if idx >= hi {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .map_err(|e| (2, e))?;

    if !target_found {
        return Err((
            2,
            format!(
                "record {} not found in {}",
                args.handle, parsed.stream
            ),
        ));
    }

    let redact_cfg = RedactConfig::from_flags(global.no_redact, global.redact_pii);

    // Inspect a single field in full (useful for shrunk fat fields)
    if let Some(ref field_name) = args.field {
        let target = collected
            .iter()
            .find(|r| r.index == parsed.index)
            .expect("target exists");
        return render_single_field(target, field_name, redact_cfg, global);
    }

    if global.json {
        return Ok(render_show_json(
            &parsed,
            &collected,
            args.around,
            redact_cfg,
            global,
        ));
    }

    Ok(render_show_text(
        &parsed,
        &collected,
        args.around,
        redact_cfg,
        global,
    ))
}

fn render_single_field(
    rec: &Record,
    field: &str,
    redact_cfg: RedactConfig,
    global: &GlobalOpts,
) -> Result<String, (i32, String)> {
    let field_val: Option<Value> = match &rec.body {
        RecordBody::Json { value, .. } => lookup_dot_path(value, field).cloned(),
        RecordBody::Logcat {
            pid,
            tid,
            tag,
            msg,
            raw,
        } => match field {
            "pid" => Some(Value::String(pid.clone())),
            "tid" => Some(Value::String(tid.clone())),
            "tag" => Some(Value::String(tag.clone())),
            "msg" | "message" => Some(Value::String(msg.clone())),
            "raw" => Some(Value::String(raw.clone())),
            _ => None,
        },
        RecordBody::Text { msg, raw } => match field {
            "msg" | "message" => Some(Value::String(msg.clone())),
            "raw" | "line" => Some(Value::String(raw.clone())),
            _ => None,
        },
    };

    let mut val = field_val.ok_or_else(|| {
        (
            2,
            format!("field '{field}' not found on {}", rec.handle()),
        )
    })?;

    if crate::redact::is_secret_key(field) && redact_cfg.redact_secrets {
        val = Value::String("<redacted>".to_string());
    } else {
        redact_json_value(&mut val, redact_cfg);
    }

    if global.json {
        let mut root = serde_json::Map::new();
        root.insert("handle".to_string(), json!(rec.handle()));
        root.insert("field".to_string(), json!(field));
        root.insert("value".to_string(), val);
        return Ok(fit_json_to_budget(root, global.effective_budget(), &[]));
    }

    let rendered = match &val {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    let out = format!("{} .{field} ({}B)\n{rendered}\n", rec.handle(), rendered.len());
    if let Some(max_b) = global.effective_budget() {
        if out.len() > max_b {
            return Ok(truncate_utf8_with_footer(
                &out,
                max_b,
                "\n... (truncated; use --full)\n",
            ));
        }
    }
    Ok(out)
}

fn render_show_text(
    parsed: &ParsedHandle,
    records: &[Record],
    around: usize,
    redact_cfg: RedactConfig,
    global: &GlobalOpts,
) -> String {
    let mut out = String::new();
    let multi = around > 0 && records.len() > 1;

    for rec in records {
        let marker = if multi {
            if rec.index == parsed.index {
                "> "
            } else {
                "  "
            }
        } else {
            ""
        };
        let ts_tag = rec
            .ts_ms
            .map(|ms| format!(" {}", format_ts_ms(ms, rec.ts_has_year)))
            .unwrap_or_default();
        let lvl_tag = if rec.level != Level::Unknown {
            format!(" [{}]", rec.level.as_short())
        } else {
            String::new()
        };

        match &rec.body {
            RecordBody::Json { value, .. } => {
                let mut v = value.clone();
                redact_json_value(&mut v, redact_cfg);
                if !global.full {
                    v = debloat_json(&v);
                }
                if !multi {
                    let pretty = serde_json::to_string_pretty(&v).unwrap_or_default();
                    out.push_str(&format!("{}{ts_tag}{lvl_tag}\n{pretty}\n", rec.handle()));
                } else {
                    let compact = serde_json::to_string(&v).unwrap_or_default();
                    out.push_str(&format!(
                        "{marker}{}{ts_tag}{lvl_tag} {compact}\n",
                        rec.handle()
                    ));
                }
            }
            RecordBody::Logcat { raw, .. } | RecordBody::Text { raw, .. } => {
                let mut s = redact_str(raw, redact_cfg);
                if !global.full {
                    s = debloat_text(&s);
                }
                out.push_str(&format!("{marker}{}{ts_tag}{lvl_tag} {s}\n", rec.handle()));
            }
        }
    }

    if let Some(max_b) = global.effective_budget() {
        if out.len() > max_b {
            return truncate_utf8_with_footer(&out, max_b, "\n... (truncated; use --full)\n");
        }
    }
    out
}

fn render_show_json(
    parsed: &ParsedHandle,
    records: &[Record],
    around: usize,
    redact_cfg: RedactConfig,
    global: &GlobalOpts,
) -> String {
    let to_val = |rec: &Record| -> Value {
        let body = match &rec.body {
            RecordBody::Json { value, .. } => {
                let mut v = value.clone();
                redact_json_value(&mut v, redact_cfg);
                if !global.full {
                    v = debloat_json(&v);
                }
                v
            }
            RecordBody::Logcat { raw, .. } | RecordBody::Text { raw, .. } => {
                let mut s = redact_str(raw, redact_cfg);
                if !global.full {
                    s = debloat_text(&s);
                }
                Value::String(s)
            }
        };
        let mut obj = serde_json::Map::new();
        obj.insert("handle".to_string(), json!(rec.handle()));
        obj.insert("target".to_string(), json!(rec.index == parsed.index));
        if let Some(ms) = rec.ts_ms {
            obj.insert("ts".to_string(), json!(format_ts_ms(ms, rec.ts_has_year)));
        }
        if rec.level != Level::Unknown {
            obj.insert("level".to_string(), json!(rec.level.as_name()));
        }
        obj.insert("record".to_string(), body);
        Value::Object(obj)
    };

    let mut root = serde_json::Map::new();
    if around == 0 {
        if let Some(rec) = records.iter().find(|r| r.index == parsed.index) {
            if let Value::Object(map) = to_val(rec) {
                root = map;
            }
        }
        return fit_json_to_budget(root, global.effective_budget(), &[]);
    }

    root.insert(
        "target".to_string(),
        json!(ParsedHandle::format_handle(
            &parsed.stream,
            parsed.sep,
            parsed.index
        )),
    );
    let arr: Vec<Value> = records.iter().map(to_val).collect();
    root.insert("records".to_string(), Value::Array(arr));
    fit_json_to_budget(root, global.effective_budget(), &["records"])
}
