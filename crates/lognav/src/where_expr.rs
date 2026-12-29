use crate::model::{lookup_dot_path, value_to_compact_str, Level, Record, RecordBody};
use regex::Regex;
use serde_json::Value;

#[derive(Debug, Clone)]
pub enum Op {
    Eq,
    Ne,
    Ge,
    Le,
    Gt,
    Lt,
    Regex(Regex),
    NotRegex(Regex),
}

#[derive(Debug, Clone)]
pub enum Rhs {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
}

#[derive(Debug, Clone)]
pub struct WhereExpr {
    pub field: String,
    pub op: Op,
    pub rhs: Rhs,
}

impl WhereExpr {
    pub fn parse(expr: &str) -> Result<Self, String> {
        let s = expr.trim();
        // Order matters: multi-char ops before single-char ops
        let ops: &[(&str, &str)] = &[
            ("!=", "!="),
            ("!~", "!~"),
            (">=", ">="),
            ("<=", "<="),
            ("==", "="),
            ("=", "="),
            ("~", "~"),
            (">", ">"),
            ("<", "<"),
        ];

        // The operator is the leftmost one (`msg~a=b` is a regex); longer wins at the same place
        let leftmost = ops
            .iter()
            .filter_map(|&(tok, canon)| Some((s.find(tok)?, tok, canon)))
            .min_by_key(|&(pos, tok, _)| (pos, std::cmp::Reverse(tok.len())));
        if let Some((pos, tok, canon)) = leftmost {
            let field = s[..pos].trim();
            let raw_rhs = s[pos + tok.len()..].trim();
            if field.is_empty() {
                return Err(format!(
                    "invalid --where expression '{expr}': missing field"
                ));
            }
            let unquoted = strip_quotes(raw_rhs);
            let op = match canon {
                "=" => Op::Eq,
                "!=" => Op::Ne,
                ">=" => Op::Ge,
                "<=" => Op::Le,
                ">" => Op::Gt,
                "<" => Op::Lt,
                "~" => {
                    let re = Regex::new(unquoted)
                        .map_err(|e| format!("invalid regex in --where '{expr}': {e}"))?;
                    Op::Regex(re)
                }
                "!~" => {
                    let re = Regex::new(unquoted)
                        .map_err(|e| format!("invalid regex in --where '{expr}': {e}"))?;
                    Op::NotRegex(re)
                }
                _ => unreachable!(),
            };
            let rhs = parse_rhs(raw_rhs);
            return Ok(WhereExpr {
                field: field.to_string(),
                op,
                rhs,
            });
        }
        Err(format!(
            "invalid --where expression '{expr}': expected operator (=, !=, >=, <=, >, <, ~, !~)"
        ))
    }

    pub fn matches(&self, rec: &Record) -> bool {
        let val_opt: Option<Value> = extract_field_value(rec, &self.field);
        match &self.op {
            Op::Eq if self.same_level(&val_opt) => true,
            Op::Ne if self.same_level(&val_opt) => false,
            Op::Eq => match (&val_opt, &self.rhs) {
                (None, Rhs::Null) | (Some(Value::Null), Rhs::Null) => true,
                (None, _) | (Some(Value::Null), _) => false,
                (Some(v), rhs) => eq_value(v, rhs),
            },
            Op::Ne => match (&val_opt, &self.rhs) {
                (None, Rhs::Null) | (Some(Value::Null), Rhs::Null) => false,
                (None, _) | (Some(Value::Null), _) => true,
                (Some(v), rhs) => !eq_value(v, rhs),
            },
            Op::Ge => cmp_numeric(&val_opt, &self.rhs).is_some_and(|o| o.is_ge()),
            Op::Le => cmp_numeric(&val_opt, &self.rhs).is_some_and(|o| o.is_le()),
            Op::Gt => cmp_numeric(&val_opt, &self.rhs).is_some_and(|o| o.is_gt()),
            Op::Lt => cmp_numeric(&val_opt, &self.rhs).is_some_and(|o| o.is_lt()),
            Op::Regex(re) => match val_opt {
                Some(Value::Null) | None => false,
                Some(v) => re.is_match(&value_to_compact_str(&v)),
            },
            Op::NotRegex(re) => match val_opt {
                Some(Value::Null) | None => true,
                Some(v) => !re.is_match(&value_to_compact_str(&v)),
            },
        }
    }
}

impl WhereExpr {
    /// `level=error` also matches `ERROR`, `err` and pino's `50`.
    fn same_level(&self, val: &Option<Value>) -> bool {
        let (true, Rhs::Str(want)) = (is_level_field(&self.field), &self.rhs) else {
            return false;
        };
        let want = Level::parse_str(want);
        want.is_some() && val.as_ref().and_then(crate::signal::level_of_value) == want
    }
}

fn is_level_field(field: &str) -> bool {
    matches!(field, "level" | "lvl" | "severity")
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_rhs(raw: &str) -> Rhs {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        return Rhs::Str(raw[1..raw.len() - 1].to_string());
    }
    match raw {
        "null" | "NULL" | "nil" => Rhs::Null,
        "true" | "TRUE" => Rhs::Bool(true),
        "false" | "FALSE" => Rhs::Bool(false),
        other => {
            if let Ok(n) = other.parse::<f64>() {
                if n.is_finite() {
                    return Rhs::Num(n);
                }
            }
            Rhs::Str(other.to_string())
        }
    }
}

fn extract_field_value(rec: &Record, field: &str) -> Option<Value> {
    match &rec.body {
        RecordBody::Json { value, .. } => {
            if let Some(v) = lookup_dot_path(value, field) {
                return Some(v.clone());
            }
        }
        RecordBody::Logcat {
            pid,
            tid,
            tag,
            msg,
            raw,
        } => match field {
            "pid" => return Some(Value::String(pid.clone())),
            "tid" => return Some(Value::String(tid.clone())),
            "tag" => return Some(Value::String(tag.clone())),
            "msg" | "message" => return Some(Value::String(msg.clone())),
            "raw" => return Some(Value::String(raw.clone())),
            _ => {}
        },
        RecordBody::Text { msg, raw, attrs } => {
            if let Some(v) = attrs.as_ref().and_then(|a| lookup_dot_path(a, field)) {
                return Some(v.clone());
            }
            match field {
                "msg" | "message" => return Some(Value::String(msg.clone())),
                "raw" | "line" => return Some(Value::String(raw.clone())),
                _ => {}
            }
        }
    }
    // Pseudo-fields fallback
    match field {
        f if is_level_field(f) && rec.level != Level::Unknown => {
            Some(Value::String(rec.level.as_name().to_string()))
        }
        "stream" | "path" => Some(Value::String(rec.stream.clone())),
        _ => None,
    }
}

fn eq_value(v: &Value, rhs: &Rhs) -> bool {
    match (v, rhs) {
        (Value::Bool(b), Rhs::Bool(rb)) => b == rb,
        (Value::Number(n), Rhs::Num(rn)) => n.as_f64().is_some_and(|x| (x - rn).abs() < 1e-9),
        (Value::String(s), Rhs::Str(rs)) => s == rs,
        (Value::String(s), Rhs::Num(rn)) => {
            s.parse::<f64>().ok().is_some_and(|x| (x - rn).abs() < 1e-9)
        }
        (Value::String(s), Rhs::Bool(rb)) => {
            s.eq_ignore_ascii_case(if *rb { "true" } else { "false" })
        }
        (Value::Number(n), Rhs::Str(rs)) => n.to_string() == *rs,
        (Value::Bool(b), Rhs::Str(rs)) => b.to_string().eq_ignore_ascii_case(rs),
        _ => false,
    }
}

fn cmp_numeric(val: &Option<Value>, rhs: &Rhs) -> Option<std::cmp::Ordering> {
    let v = val.as_ref()?;
    match (v, rhs) {
        (Value::Number(n), Rhs::Num(rn)) => n.as_f64()?.partial_cmp(rn),
        (Value::String(s), Rhs::Num(rn)) => s.parse::<f64>().ok()?.partial_cmp(rn),
        (Value::String(s), Rhs::Str(rs)) => Some(s.cmp(rs)),
        _ => None,
    }
}
