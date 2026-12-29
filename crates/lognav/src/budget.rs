use serde_json::Value;

/// Truncate a UTF-8 string so its byte length is `<= max_bytes`, never splitting a UTF-8 char.
pub fn truncate_utf8_with_footer(s: &str, max_bytes: usize, footer: &str) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    if footer.len() >= max_bytes {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let avail = max_bytes - footer.len();
    let mut end = avail.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    // Prefer cutting at a newline boundary if close
    if let Some(nl) = s[..end].rfind('\n') {
        if nl > end / 2 {
            end = nl + 1;
        }
    }
    let mut out = String::with_capacity(end + footer.len());
    out.push_str(&s[..end]);
    out.push_str(footer);
    out
}

/// Ensure serialized JSON fits within `budget_bytes` while remaining 100% VALID JSON.
/// Trims array keys listed in `trim_order` (lowest priority first) and sets `"truncated": true`.
pub fn fit_json_to_budget(
    mut obj: serde_json::Map<String, Value>,
    budget_bytes: Option<usize>,
    trim_order: &[&str],
) -> String {
    let serialized = serde_json::to_string(&Value::Object(obj.clone())).unwrap_or_default();
    // One byte for the newline that is printed after it
    let Some(budget) = budget_bytes.map(|b| b.saturating_sub(1)) else {
        return serialized;
    };
    if serialized.len() <= budget {
        return serialized;
    }

    let mut omitted: usize = 0;
    obj.insert("truncated".to_string(), Value::Bool(true));

    for &key in trim_order {
        loop {
            let cur = serde_json::to_string(&Value::Object(obj.clone())).unwrap_or_default();
            if cur.len() <= budget {
                return cur;
            }
            let can_pop = obj
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if !can_pop {
                break;
            }
            if let Some(Value::Array(arr)) = obj.get_mut(key) {
                // Trim faster when far over budget
                let drop_n = if cur.len() > budget * 2 && arr.len() > 4 {
                    arr.len() / 2
                } else {
                    1
                };
                let new_len = arr.len().saturating_sub(drop_n);
                omitted += arr.len() - new_len;
                arr.truncate(new_len);
            }
            obj.insert("omitted".to_string(), Value::from(omitted));
        }
    }

    // If still over budget (e.g. very tiny --budget-bytes or huge single field), truncate long string values
    let mut cur = serde_json::to_string(&Value::Object(obj.clone())).unwrap_or_default();
    if cur.len() > budget {
        for (_, v) in obj.iter_mut() {
            if let Value::String(s) = v {
                if s.len() > 64 {
                    *s = truncate_utf8_with_footer(s, 64, "...");
                }
            }
        }
        cur = serde_json::to_string(&Value::Object(obj.clone())).unwrap_or_default();
    }

    // Final safety valve: return minimal valid JSON object within budget
    if cur.len() > budget {
        let minimal = format!(r#"{{"truncated":true,"omitted":{omitted}}}"#);
        if minimal.len() <= budget {
            return minimal;
        }
        // No JSON is shorter than this, whatever the budget
        return "{}".to_string();
    }

    cur
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2}GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
