use crate::model::ContractKind;
use regex::Regex;
use std::sync::OnceLock;

fn re_http_verb_prefix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?i)(GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS)\s+(.+)$").unwrap()
    })
}

fn re_scheme_host() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?i)https?://[^/\s]+|(?i)wss?://[^/\s]+").unwrap())
}

fn re_dollar_brace() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{[^}]+\}").unwrap())
}

fn re_curly_param() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{[^}]*\}").unwrap())
}

fn re_angle_param() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap())
}

fn re_bracket_param() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\.\.\.[^\]]+\]|\[[^\]]+\]").unwrap())
}

fn re_colon_param() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^:[A-Za-z_][A-Za-z0-9_]*(\([^)]*\))?$").unwrap())
}

fn re_kotlin_var() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\$[A-Za-z_][A-Za-z0-9_]*$").unwrap())
}

fn re_printf_spec() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"%[sdvfuxXo]").unwrap())
}

/// Strip optional HTTP method prefix from a route string, returning (optional_method, path).
pub fn split_http_verb(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some(caps) = re_http_verb_prefix().captures(trimmed) {
        let verb = caps.get(1).map(|m| m.as_str());
        let rest = caps.get(2).map(|m| m.as_str()).unwrap_or(trimmed);
        return (verb, rest.trim());
    }
    (None, trimmed)
}

/// Normalize an HTTP/RPC route path into a canonical wildcard form.
/// Examples:
/// - `/api/v1/orders/{id}` -> `/api/v1/orders/*`
/// - `/api/v1/orders/:id` -> `/api/v1/orders/*`
/// - `/api/v1/orders/${id}` -> `/api/v1/orders/*`
/// - `http://orders:8080/api/v1/orders/<int:id>?expand=true` -> `/api/v1/orders/*`
pub fn normalize_route(raw: &str) -> String {
    let (_, without_verb) = split_http_verb(raw);
    let mut s = without_verb
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .to_string();

    // Strip scheme + host if present
    if re_scheme_host().is_match(&s) {
        s = re_scheme_host().replace(&s, "").to_string();
        if s.is_empty() {
            s.push('/');
        }
    }

    // Strip query string and fragment
    if let Some(idx) = s.find(['?', '#']) {
        s.truncate(idx);
    }

    // Replace inline param syntaxes before segment cleanup
    s = re_dollar_brace().replace_all(&s, "*").to_string();
    s = re_curly_param().replace_all(&s, "*").to_string();
    s = re_angle_param().replace_all(&s, "*").to_string();
    s = re_bracket_param().replace_all(&s, "*").to_string();
    s = re_printf_spec().replace_all(&s, "*").to_string();

    // Process segments cleanly
    let mut segments: Vec<String> = Vec::new();
    for seg in s.split('/') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        if re_colon_param().is_match(seg) || re_kotlin_var().is_match(seg) {
            segments.push("*".to_string());
        } else if seg.contains('*') {
            // e.g. `order-*` or `*` -> collapse purely wildcarded segments
            if seg.chars().all(|c| c == '*') {
                segments.push("*".to_string());
            } else {
                segments.push(seg.to_string());
            }
        } else {
            segments.push(seg.to_string());
        }
    }

    if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Join a base route prefix and a relative method/child path cleanly.
pub fn join_route_paths(prefix: &str, suffix: &str) -> String {
    let p = prefix.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let s = suffix.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`');

    if p.is_empty() {
        if s.is_empty() {
            return "/".to_string();
        }
        if s.starts_with('/') || s.starts_with("http://") || s.starts_with("https://") {
            return s.to_string();
        }
        return format!("/{}", s);
    }
    if s.is_empty() || s == "/" {
        if p.starts_with('/') || p.starts_with("http://") || p.starts_with("https://") {
            return p.to_string();
        }
        return format!("/{}", p);
    }

    let p_trimmed = p.trim_end_matches('/');
    let s_trimmed = s.trim_start_matches('/');
    let joined = format!("{}/{}", p_trimmed, s_trimmed);
    if joined.starts_with('/') || joined.starts_with("http://") || joined.starts_with("https://") {
        joined
    } else {
        format!("/{}", joined)
    }
}

/// Check if a template/interpolated URL starts with a dynamic expression before the first `/`,
/// such as `${baseUrl}/orders/${id}`, `{base_url}/orders/{id}`, `%s/orders/%s`, `$baseUrl/orders/$id`.
/// Returns `Some((leading_var_opt, normalized_static_suffix))`.
pub fn detect_dynamic_prefix_route(raw: &str) -> Option<(Option<String>, String)> {
    let s = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');

    // If it starts with http:// or https://, scheme+host is handled as normal host unless the whole URL is dynamic
    if s.starts_with("http://") || s.starts_with("https://") {
        return None;
    }

    static RE_LEAD_JS: OnceLock<Regex> = OnceLock::new();
    let re_js = RE_LEAD_JS.get_or_init(|| Regex::new(r"^\$\{([^}]+)\}(/.*)$").unwrap());
    if let Some(caps) = re_js.captures(s) {
        let var = caps.get(1).unwrap().as_str().trim().to_string();
        let rest = caps.get(2).unwrap().as_str();
        return Some((Some(var), normalize_route(rest)));
    }

    static RE_LEAD_PY: OnceLock<Regex> = OnceLock::new();
    let re_py = RE_LEAD_PY.get_or_init(|| Regex::new(r"^\{([^}]*)\}(/.*)$").unwrap());
    if let Some(caps) = re_py.captures(s) {
        let var_s = caps.get(1).unwrap().as_str().trim();
        let var = if var_s.is_empty() {
            None
        } else {
            Some(var_s.to_string())
        };
        let rest = caps.get(2).unwrap().as_str();
        return Some((var, normalize_route(rest)));
    }

    static RE_LEAD_PCT: OnceLock<Regex> = OnceLock::new();
    let re_pct = RE_LEAD_PCT.get_or_init(|| Regex::new(r"^%[sv](/.*)$").unwrap());
    if let Some(caps) = re_pct.captures(s) {
        let rest = caps.get(1).unwrap().as_str();
        return Some((None, normalize_route(rest)));
    }

    static RE_LEAD_KT: OnceLock<Regex> = OnceLock::new();
    let re_kt = RE_LEAD_KT.get_or_init(|| Regex::new(r"^\$([A-Za-z_][A-Za-z0-9_]*)(/.*)$").unwrap());
    if let Some(caps) = re_kt.captures(s) {
        let var = caps.get(1).unwrap().as_str().to_string();
        let rest = caps.get(2).unwrap().as_str();
        return Some((Some(var), normalize_route(rest)));
    }

    None
}

/// Normalize a SQL table identifier (strip quotes/brackets, lowercase).
pub fn normalize_table(raw: &str) -> String {
    raw.trim()
        .trim_end_matches([';', ',', ')'])
        .split('.')
        .map(|part| {
            part.trim()
                .trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == '[' || c == ']')
                .to_ascii_lowercase()
        })
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

/// Extract the unqualified table name from `schema.table` or `db.schema.table`.
pub fn table_base_name(normalized_table: &str) -> &str {
    normalized_table
        .rsplit('.')
        .next()
        .unwrap_or(normalized_table)
}

/// Convert a Spring relaxed-binding property name or env var to canonical uppercase snake form.
/// e.g. `app.topics.payment-settled` -> `APP_TOPICS_PAYMENT_SETTLED`
pub fn relaxed_config_key(key: &str) -> String {
    key.trim()
        .chars()
        .map(|c| {
            if c == '.' || c == '-' {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect()
}

/// Infer likely ContractKind from a user query anchor.
pub fn infer_kind(anchor: &str) -> Option<ContractKind> {
    let trimmed = anchor.trim();
    let (_, path_part) = split_http_verb(trimmed);
    if path_part.starts_with('/')
        || path_part.starts_with("http://")
        || path_part.starts_with("https://")
    {
        return Some(ContractKind::Route);
    }
    if trimmed.starts_with("${") && trimmed.ends_with('}') {
        return Some(ContractKind::Env);
    }
    // ALL_CAPS_WITH_UNDERSCORES is strongly an env var
    if trimmed.len() >= 2
        && trimmed.contains('_')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Some(ContractKind::Env);
    }
    // Dots or hyphens without slashes could be a topic, config key, or schema.table.
    // Leave ambiguous identifiers as None so `trace` matches across all relevant kinds!
    None
}

/// Normalize a user query anchor according to inferred kind.
pub fn normalize_query(raw: &str) -> (String, Option<ContractKind>) {
    let trimmed = raw.trim();
    let kind = infer_kind(trimmed);
    match kind {
        Some(ContractKind::Route) => (normalize_route(trimmed), Some(ContractKind::Route)),
        Some(ContractKind::Env) => {
            let clean = trimmed
                .strip_prefix("${")
                .and_then(|s| s.strip_suffix('}'))
                .map(|s| s.split(':').next().unwrap_or(s))
                .unwrap_or(trimmed);
            (clean.to_string(), Some(ContractKind::Env))
        }
        _ => (trimmed.to_string(), kind),
    }
}

/// Check if two normalized routes match (supports `*` segment wildcards on either side).
pub fn routes_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let segs_a: Vec<&str> = a.split('/').filter(|s| !s.is_empty()).collect();
    let segs_b: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    if segs_a.len() != segs_b.len() {
        return false;
    }
    segs_a
        .iter()
        .zip(segs_b.iter())
        .all(|(sa, sb)| sa == sb || *sa == "*" || *sb == "*")
}

/// Check if a route segment is a generic API/version prefix or wildcard that should not count as a domain match.
pub fn is_generic_route_segment(seg: &str) -> bool {
    let lower = seg.to_ascii_lowercase();
    lower.is_empty()
        || lower == "*"
        || matches!(lower.as_str(), "api" | "v1" | "v2" | "v3" | "v4")
}

/// Extract non-generic domain segments from a normalized route path.
pub fn route_domain_segments(route: &str) -> Vec<String> {
    route
        .split('/')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !is_generic_route_segment(s))
        .collect()
}

/// Check if a partial unresolved route (like `/orders/*`) matches or overlaps the domain segments
/// of a full route (like `/api/v1/orders/*` or `/api/v1/orders/*/cancel`).
pub fn partial_route_matches(full_route: &str, partial_route: &str) -> bool {
    if routes_match(full_route, partial_route) {
        return true;
    }
    let full_segs: Vec<&str> = full_route.split('/').filter(|s| !s.is_empty()).collect();
    let part_segs: Vec<&str> = partial_route.split('/').filter(|s| !s.is_empty()).collect();
    if part_segs.is_empty() {
        return false;
    }
    // Check if `part_segs` matches a suffix of `full_segs` with at least one literal non-generic match
    if part_segs.len() <= full_segs.len() {
        let offset = full_segs.len() - part_segs.len();
        let all_compat = full_segs[offset..]
            .iter()
            .zip(part_segs.iter())
            .all(|(fs, ps)| fs.eq_ignore_ascii_case(ps) || *fs == "*" || *ps == "*");
        let has_domain_match = full_segs[offset..]
            .iter()
            .zip(part_segs.iter())
            .any(|(fs, ps)| fs.eq_ignore_ascii_case(ps) && !is_generic_route_segment(ps));
        if all_compat && has_domain_match {
            return true;
        }
    }
    // Otherwise check non-generic domain segment overlap (e.g. `/orders/*` overlaps `/api/v1/orders/*/cancel`)
    let full_domain = route_domain_segments(full_route);
    let part_domain = route_domain_segments(partial_route);
    if full_domain.is_empty() || part_domain.is_empty() {
        return false;
    }
    part_domain.iter().any(|pd| full_domain.contains(pd))
}

/// Check whether two normalized table names match (`public.orders` matches `orders` and `public.orders`).
pub fn tables_match(a: &str, b: &str) -> bool {
    let na = normalize_table(a);
    let nb = normalize_table(b);
    if na == nb {
        return true;
    }
    let a_has_schema = na.contains('.');
    let b_has_schema = nb.contains('.');
    if a_has_schema != b_has_schema {
        return table_base_name(&na) == table_base_name(&nb);
    }
    false
}

/// Match a candidate hit against a normalized query (and optional query kind).
pub fn anchors_match(
    query_norm: &str,
    query_kind: Option<ContractKind>,
    candidate_norm: &str,
    candidate_kind: ContractKind,
) -> bool {
    match candidate_kind {
        ContractKind::Route => {
            if matches!(query_kind, Some(ContractKind::Route) | None) {
                let q_route = if query_norm.starts_with('/') {
                    query_norm.to_string()
                } else {
                    normalize_route(query_norm)
                };
                routes_match(&q_route, candidate_norm)
            } else {
                false
            }
        }
        ContractKind::Table => {
            if matches!(query_kind, Some(ContractKind::Table) | None) {
                tables_match(query_norm, candidate_norm)
            } else {
                false
            }
        }
        ContractKind::Topic => {
            if matches!(query_kind, Some(ContractKind::Topic) | None) {
                query_norm == candidate_norm
                    || query_norm.eq_ignore_ascii_case(candidate_norm)
            } else {
                false
            }
        }
        ContractKind::Env => {
            if matches!(query_kind, Some(ContractKind::Env) | None) {
                query_norm == candidate_norm
                    || relaxed_config_key(query_norm) == relaxed_config_key(candidate_norm)
            } else {
                false
            }
        }
        ContractKind::Di => {
            if matches!(query_kind, Some(ContractKind::Di) | None) {
                query_norm == candidate_norm
            } else {
                false
            }
        }
    }
}

/// Extract literal search tokens from an anchor for Stage 1 fast prefiltering.
pub fn extract_prefilter_needles(query_norm: &str, query_kind: Option<ContractKind>) -> Vec<String> {
    let mut needles = Vec::new();
    match query_kind {
        Some(ContractKind::Route) => {
            let segs: Vec<&str> = query_norm
                .split('/')
                .filter(|s| !s.is_empty() && *s != "*")
                .collect();
            for seg in &segs {
                if !is_generic_route_segment(seg) && seg.len() >= 2 {
                    let s = (*seg).to_string();
                    if !needles.contains(&s) {
                        needles.push(s);
                    }
                }
            }
            if needles.is_empty() {
                if let Some(last_lit) = segs.last() {
                    needles.push((*last_lit).to_string());
                } else {
                    needles.push("/".to_string());
                }
            }
        }
        Some(ContractKind::Env) => {
            needles.push(query_norm.to_string());
            let relaxed = relaxed_config_key(query_norm);
            if relaxed != query_norm {
                needles.push(relaxed);
            }
            // Also lowercase dot form for Spring properties
            let dot_lower = query_norm.to_ascii_lowercase().replace('_', ".");
            if dot_lower != query_norm {
                needles.push(dot_lower);
            }
            // And the last segment after `.` or `_` for nested YAML keys!
            if let Some(leaf) = query_norm.rsplit(['.', '_']).next() {
                if leaf.len() >= 3 {
                    needles.push(leaf.to_ascii_lowercase());
                }
            }
        }
        _ => {
            needles.push(query_norm.to_string());
            let lower = query_norm.to_ascii_lowercase();
            if lower != query_norm {
                needles.push(lower.clone());
            }
            // For schema.table, also include the unqualified table name
            if let Some((_, base)) = query_norm.rsplit_once('.') {
                if base.len() >= 2 {
                    needles.push(base.to_string());
                    needles.push(base.to_ascii_lowercase());
                }
            }
        }
    }
    needles
}
