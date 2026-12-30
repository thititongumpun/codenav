use crate::engine::{is_public_host, is_test_path};
use crate::model::{ContractSummary, FromResult, Hit, LsResult, Role, TraceResult, UnresolvedHit};
use redact::{Style, MASK};
use std::collections::HashSet;

/// Is this setting a secret, so that its value must be neither shown nor used as a contract name?
pub fn is_secret(key: &str, value: &str) -> bool {
    value == MASK || mask_secret_value(key, value) == MASK
}

/// The value of a setting as it may be shown.
pub fn mask_secret_value(key: &str, value: &str) -> String {
    redact::value(key, value, Style::Config).into_owned()
}

/// Format a `TraceResult` in compact agent-friendly text, strictly obeying `budget_bytes` unless `full == true`.
pub fn format_trace_text(res: &TraceResult, budget_bytes: usize, full: bool) -> String {
    let kind_str = res.kind.map(|k| k.as_str()).unwrap_or("any");
    let header = format!(
        "trace: {}  (kind: {}, hits: {}, unresolved: {})\n",
        res.normalized,
        kind_str,
        res.hits.len(),
        res.unresolved.len()
    );

    let other_verbs = match res.other_verbs {
        0 => String::new(),
        n => format!("left out: {} with another verb (trace the path alone to see all)\n", n),
    };
    let header = header + &other_verbs + &skipped_line(&res.skipped);

    if res.hits.is_empty() && res.unresolved.is_empty() {
        return format!("{}\n(no matches)\n", header);
    }

    // Order hits to maximize role diversity within tight budgets (1st pass: one per role; 2nd pass: remainder)
    let ordered_hits = diversify_by_role(&res.hits);
    let hit_lines: Vec<String> = ordered_hits.iter().map(|h| format_hit_line(h)).collect();
    assemble(&header, &hit_lines, &res.unresolved, budget_bytes, full)
}

/// Format a `FromResult` in compact text, respecting `budget_bytes` unless `full == true`.
pub fn format_from_text(res: &FromResult, budget_bytes: usize, full: bool) -> String {
    let mut out = format!("from: {}:{}\n", res.source_file, res.source_line);
    if !res.unresolved.is_empty() {
        out.push_str("unresolved at this line:\n");
        for u in &res.unresolved {
            out.push_str(&format_unresolved_line(u));
            out.push('\n');
        }
    }
    if res.extracted.is_empty() {
        if res.unresolved.is_empty() {
            out.push_str("(no contract anchor found at line)\n");
        }
        if !full {
            truncate_to_budget(&mut out, budget_bytes);
        }
        return out;
    }

    let anchor_list: Vec<String> = res
        .extracted
        .iter()
        .map(|a| match a.line {
            Some(line) => format!("{} ({}, line {})", a.anchor, a.kind, line),
            None => format!("{} ({})", a.anchor, a.kind),
        })
        .collect();
    if res.extracted.iter().all(|a| a.line.is_some()) {
        out.push_str("(no contract anchor at this line; the nearest ones are shown)\n");
    }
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

/// Format an `LsResult` in compact text, marking `[ORPHAN]` and `[EXTERNAL]` contracts and obeying `budget_bytes`.
pub fn format_ls_text(res: &LsResult, budget_bytes: usize, full: bool) -> String {
    let header = format!(
        "contracts: {}  (orphans: {}, external: {}, unresolved: {})\n",
        res.contracts.len(),
        res.contracts.iter().filter(|c| c.orphan).count(),
        res.contracts.iter().filter(|c| c.external).count(),
        res.unresolved.len()
    );

    let unread_line = match (res.unread.len(), full) {
        (0, _) => String::new(),
        (n, true) => format!("listed last: {} that nothing reads\n", dotted_keys(n)),
        (n, false) => format!("left out: {} that nothing reads (--full lists them)\n", dotted_keys(n)),
    };
    let header = header + &unread_line + &skipped_line(&res.skipped);
    let unread = if full { res.unread.as_slice() } else { &[] };

    if res.contracts.is_empty() && res.unresolved.is_empty() && unread.is_empty() {
        return format!("{}\n(no contracts found)\n", header);
    }

    // Orphans first: they are what a reader acts on, and a tight budget cuts the end.
    let (orphans, others): (Vec<_>, Vec<_>) = res.contracts.iter().partition(|c| c.orphan);
    let contract_lines: Vec<String> = orphans
        .into_iter()
        .chain(others)
        .chain(unread)
        .map(format_contract_line)
        .collect();
    assemble(
        &header,
        &contract_lines,
        &res.unresolved,
        budget_bytes,
        full,
    )
}

fn dotted_keys(n: usize) -> String {
    format!("{} dotted config key{}", n, if n == 1 { "" } else { "s" })
}

/// Files that were not read: a missing contract may be in there.
fn skipped_line(skipped: &[String]) -> String {
    match skipped {
        [] => String::new(),
        [first, rest @ ..] => {
            let more = match rest.len() {
                0 => String::new(),
                n => format!(" and {} more", n),
            };
            format!("not read (over 2 MB): {}{}\n", first, more)
        }
    }
}

fn format_contract_line(c: &ContractSummary) -> String {
    let roles: Vec<String> = c
        .roles
        .iter()
        .map(|(role, n)| {
            let in_tests = c
                .hits
                .iter()
                .filter(|h| h.role.as_tag() == role && is_test_path(&h.file))
                .count();
            match in_tests {
                0 => format!("{}({})", role, n),
                t => format!("{}({}, {} in tests)", role, n, t),
            }
        })
        .collect();
    let tag = match (c.orphan, c.external) {
        (true, _) => "  [ORPHAN]",
        (_, true) => "  [EXTERNAL]",
        _ => "",
    };
    // Next.js `[...path]`: one segment or more, `*/**` inside
    let anchor = match c.anchor.strip_suffix("/*/**") {
        Some(a) if c.hits.iter().any(|h| h.raw_anchor.ends_with("]") && h.raw_anchor.contains("/[...")) => format!("{}/**", a),
        _ => c.anchor.clone(),
    };
    let hint = c.hint.as_deref().map_or(String::new(), |h| format!("  ({})", h));
    format!(
        "{:<6} {:<36} {}{}{}",
        c.kind.as_str(),
        anchor,
        roles.join(" "),
        tag,
        hint
    )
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
    // The path alone does not tell a call to somebody else's API apart.
    let host = h
        .host
        .as_deref()
        .filter(|h| is_public_host(h))
        .map(|h| format!("  [host {}]", h))
        .unwrap_or_default();
    format!(
        "{:<13} {:<6} {:<36} {}{}{}{}",
        h.role.bracketed(),
        h.lang.short(),
        loc,
        h.snippet,
        sym,
        via,
        host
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

/// Header, primary lines, and unresolved lines, within `budget_bytes` unless `full`.
/// Unresolved entries from test files collapse into one line; `full` lists them.
fn assemble(
    header: &str,
    primary_lines: &[String],
    unresolved: &[UnresolvedHit],
    budget_bytes: usize,
    full: bool,
) -> String {
    let unres_lines: Vec<String> = unresolved
        .iter()
        .filter(|u| full || !is_test_path(&u.file))
        .map(format_unresolved_line)
        .collect();
    let in_tests = unresolved.len() - unres_lines.len();
    let tests_line = match in_tests {
        0 => String::new(),
        n => format!("  (+{} unresolved in test files; pass --full)\n", n),
    };

    // Check if everything fits without truncation
    let mut full_out = String::from(header);
    if !primary_lines.is_empty() {
        full_out.push('\n');
        for l in primary_lines {
            full_out.push_str(l);
            full_out.push('\n');
        }
    }
    if !unresolved.is_empty() {
        full_out.push_str("\nunresolved:\n");
        for l in &unres_lines {
            full_out.push_str(l);
            full_out.push('\n');
        }
        full_out.push_str(&tests_line);
    }
    if full || full_out.len() <= budget_bytes {
        return full_out;
    }

    // Budgeted assembly: reserve space for footer and at least some unresolved lines
    let footer_reserve = 110usize;
    let unres_reserve = if unres_lines.is_empty() {
        tests_line.len()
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
    let unres_limit = budget_bytes.saturating_sub(footer_reserve + tests_line.len());
    if !unresolved.is_empty() && out.len() + 14 < unres_limit {
        out.push_str("\nunresolved:\n");
        for l in &unres_lines {
            if out.len() + l.len() + 1 > unres_limit {
                break;
            }
            out.push_str(l);
            out.push('\n');
            shown_unres += 1;
        }
        out.push_str(&tests_line);
    }

    let footer = format!(
        "\n... truncated ({}/{} items, {}/{} unresolved; {}B budget, pass --full)\n",
        shown_primary,
        primary_lines.len(),
        shown_unres,
        unresolved.len(),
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
