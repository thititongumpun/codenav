use crate::model::{FromResult, Hit, LsResult, Role, TraceResult, UnresolvedHit};
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Returns true if a config/env key name looks like a secret whose value must be redacted.
pub fn is_secret_key(key: &str) -> bool {
    static RE_SECRET_KEY: OnceLock<Regex> = OnceLock::new();
    let re = RE_SECRET_KEY.get_or_init(|| {
        Regex::new(r"(?i)(secret|password|passwd|token|api[_-]?key|private[_-]?key)").unwrap()
    });
    re.is_match(key)
}

/// Mask a config value to `<redacted>` if its key matches a secret pattern.
pub fn mask_secret_value<'a>(key: &str, value: &'a str) -> &'a str {
    if is_secret_key(key) {
        "<redacted>"
    } else {
        value
    }
}

/// Format a `TraceResult` in compact agent-friendly text, strictly obeying `budget_bytes` unless `full == true`.
pub fn format_trace_text(res: &TraceResult, budget_bytes: usize, full: bool) -> String {
    let kind_str = res
        .kind
        .map(|k| k.as_str())
        .unwrap_or("any");
    let header = format!(
        "trace: {}  (kind: {}, hits: {}, unresolved: {})\n",
        res.normalized,
        kind_str,
        res.hits.len(),
        res.unresolved.len()
    );

    if res.hits.is_empty() && res.unresolved.is_empty() {
        return format!("{}\n(no matches)\n", header);
    }

    // Order hits to maximize role diversity within tight budgets (1st pass: one per role; 2nd pass: remainder)
    let ordered_hits = diversify_by_role(&res.hits);
    let hit_lines: Vec<String> = ordered_hits.iter().map(|h| format_hit_line(h)).collect();
    let unres_lines: Vec<String> = res
        .unresolved
        .iter()
        .map(|u| format_unresolved_line(u))
        .collect();

    if full {
        let mut out = header;
        if !hit_lines.is_empty() {
            out.push('\n');
            for l in &hit_lines {
                out.push_str(l);
                out.push('\n');
            }
        }
        if !unres_lines.is_empty() {
            out.push_str("\nunresolved:\n");
            for l in &unres_lines {
                out.push_str(l);
                out.push('\n');
            }
        }
        return out;
    }

    assemble_budgeted(&header, &hit_lines, &unres_lines, budget_bytes)
}

/// Format a `FromResult` in compact text, respecting `budget_bytes` unless `full == true`.
pub fn format_from_text(res: &FromResult, budget_bytes: usize, full: bool) -> String {
    let mut out = format!("from: {}:{}\n", res.source_file, res.source_line);
    if res.extracted.is_empty() {
        out.push_str("(no contract anchor found at line)\n");
        return out;
    }

    let anchor_list: Vec<String> = res
        .extracted
        .iter()
        .map(|a| format!("{} ({})", a.anchor, a.kind))
        .collect();
    out.push_str(&format!("anchors: {}\n", anchor_list.join(", ")));

    let remaining = if full {
        usize::MAX
    } else {
        budget_bytes.saturating_sub(out.len())
    };
    let per_trace_budget = if full || res.traces.is_empty() {
        remaining
    } else {
        (remaining / res.traces.len()).max(256)
    };

    for trace in &res.traces {
        out.push('\n');
        let section = format_trace_text(trace, per_trace_budget, full);
        if !full && out.len() + section.len() > budget_bytes {
            let avail = budget_bytes.saturating_sub(out.len());
            if avail > 64 {
                out.push_str(&format_trace_text(trace, avail, false));
            }
            break;
        }
        out.push_str(&section);
    }

    if !full && out.len() > budget_bytes {
        truncate_to_budget(&mut out, budget_bytes);
    }
    out
}

/// Format an `LsResult` in compact text, marking `[ORPHAN]` contracts and obeying `budget_bytes`.
pub fn format_ls_text(res: &LsResult, budget_bytes: usize, full: bool) -> String {
    let orphan_count = res.contracts.iter().filter(|c| c.orphan).count();
    let header = format!(
        "contracts: {}  (orphans: {}, unresolved: {})\n",
        res.contracts.len(),
        orphan_count,
        res.unresolved.len()
    );

    if res.contracts.is_empty() && res.unresolved.is_empty() {
        return format!("{}\n(no contracts found)\n", header);
    }

    let contract_lines: Vec<String> = res
        .contracts
        .iter()
        .map(|c| {
            let roles_str: Vec<String> = c
                .roles
                .iter()
                .map(|(r, n)| format!("{}({})", r, n))
                .collect();
            let orphan_tag = if c.orphan { "  [ORPHAN]" } else { "" };
            format!(
                "{:<6} {:<36} {}{}",
                c.kind.as_str(),
                c.anchor,
                roles_str.join(" "),
                orphan_tag
            )
        })
        .collect();

    let unres_lines: Vec<String> = res
        .unresolved
        .iter()
        .map(|u| format_unresolved_line(u))
        .collect();

    if full {
        let mut out = header;
        if !contract_lines.is_empty() {
            out.push('\n');
            for l in &contract_lines {
                out.push_str(l);
                out.push('\n');
            }
        }
        if !unres_lines.is_empty() {
            out.push_str("\nunresolved:\n");
            for l in &unres_lines {
                out.push_str(l);
                out.push('\n');
            }
        }
        return out;
    }

    assemble_budgeted(&header, &contract_lines, &unres_lines, budget_bytes)
}

fn format_hit_line(h: &Hit) -> String {
    let loc = format!("{}:{}", h.file, h.line);
    let sym = h
        .symbol
        .as_deref()
        .map(|s| format!("  -> {}", s))
        .unwrap_or_default();
    let via = h
        .via
        .as_deref()
        .map(|v| format!("  [via {}]", v))
        .unwrap_or_default();
    let snippet_owned;
    let snippet: &str = if h.role == Role::ConfigDef && is_secret_key(&h.anchor) {
        if let Some((lhs, _)) = h.snippet.split_once('=') {
            snippet_owned = format!("{} = <redacted>", lhs.trim_end());
            &snippet_owned
        } else {
            &h.snippet
        }
    } else {
        &h.snippet
    };
    format!(
        "{:<13} {:<6} {:<36} {}{}{}",
        h.role.bracketed(),
        h.lang.short(),
        loc,
        snippet,
        sym,
        via
    )
}

fn format_unresolved_line(u: &UnresolvedHit) -> String {
    let loc = format!("{}:{}", u.file, u.line);
    let partial = u
        .partial_anchor
        .as_deref()
        .map(|p| format!(" (partial: {})", p))
        .unwrap_or_default();
    format!(
        "  [{}?]  {:<6} {:<32} {}{}: {}",
        u.role_hint.as_tag(),
        u.lang.short(),
        loc,
        u.reason,
        partial,
        u.snippet
    )
}

fn diversify_by_role(hits: &[Hit]) -> Vec<&Hit> {
    let mut seen_roles: HashSet<Role> = HashSet::new();
    let mut first_pass = Vec::new();
    let mut rest = Vec::new();
    for h in hits {
        if seen_roles.insert(h.role) {
            first_pass.push(h);
        } else {
            rest.push(h);
        }
    }
    first_pass.extend(rest);
    first_pass
}

fn assemble_budgeted(
    header: &str,
    primary_lines: &[String],
    unres_lines: &[String],
    budget_bytes: usize,
) -> String {
    // Check if everything fits without truncation
    let mut full_out = String::from(header);
    if !primary_lines.is_empty() {
        full_out.push('\n');
        for l in primary_lines {
            full_out.push_str(l);
            full_out.push('\n');
        }
    }
    if !unres_lines.is_empty() {
        full_out.push_str("\nunresolved:\n");
        for l in unres_lines {
            full_out.push_str(l);
            full_out.push('\n');
        }
    }
    if full_out.len() <= budget_bytes {
        return full_out;
    }

    // Budgeted assembly: reserve space for footer and at least some unresolved lines
    let footer_reserve = 110usize;
    let unres_reserve = if unres_lines.is_empty() {
        0
    } else {
        (budget_bytes / 4).min(600)
    };
    let primary_limit = budget_bytes
        .saturating_sub(footer_reserve)
        .saturating_sub(unres_reserve);

    let mut out = String::from(header);
    let mut shown_primary = 0usize;
    if !primary_lines.is_empty() && out.len() + 1 < primary_limit {
        out.push('\n');
        for l in primary_lines {
            if out.len() + l.len() + 1 > primary_limit {
                break;
            }
            out.push_str(l);
            out.push('\n');
            shown_primary += 1;
        }
    }

    let mut shown_unres = 0usize;
    let unres_limit = budget_bytes.saturating_sub(footer_reserve);
    if !unres_lines.is_empty() && out.len() + 14 < unres_limit {
        out.push_str("\nunresolved:\n");
        for l in unres_lines {
            if out.len() + l.len() + 1 > unres_limit {
                break;
            }
            out.push_str(l);
            out.push('\n');
            shown_unres += 1;
        }
    }

    let footer = format!(
        "\n... truncated ({}/{} items, {}/{} unresolved; {}B budget, pass --full)\n",
        shown_primary,
        primary_lines.len(),
        shown_unres,
        unres_lines.len(),
        budget_bytes
    );
    if out.len() + footer.len() <= budget_bytes {
        out.push_str(&footer);
    } else {
        truncate_to_budget(&mut out, budget_bytes);
    }
    out
}

fn truncate_to_budget(out: &mut String, budget_bytes: usize) {
    if out.len() <= budget_bytes {
        return;
    }
    let suffix = "\n... (truncated)\n";
    let target = budget_bytes.saturating_sub(suffix.len());
    let mut end = target.min(out.len());
    while end > 0 && !out.is_char_boundary(end) {
        end -= 1;
    }
    out.truncate(end);
    if out.len() + suffix.len() <= budget_bytes {
        out.push_str(suffix);
    }
}
