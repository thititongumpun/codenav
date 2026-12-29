use crate::expr::re;
use crate::model::ContractKind;
use regex::Regex;
use std::sync::OnceLock;

fn re_http_verb_prefix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?i)(GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS)\s+(.+)$").unwrap())
}

fn re_scheme_host() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?i)https?://[^/\s]+|(?i)wss?://[^/\s]+").unwrap())
}

fn is_verb_route_target(rest: &str) -> bool {
    let r = rest.trim();
    if r.starts_with('/')
        || r.starts_with("http://")
        || r.starts_with("https://")
        || r.starts_with("ws://")
        || r.starts_with("wss://")
    {
        return true;
    }
    // Go 1.22+ ServeMux host+path pattern: e.g. `example.com/path` or `localhost:8080/path`
    if let Some(slash_idx) = r.find('/') {
        let host = &r[..slash_idx];
        !host.is_empty()
            && !host.chars().any(|c| c.is_whitespace())
            && (host.contains('.') || host.contains(':') || host.eq_ignore_ascii_case("localhost"))
    } else {
        false
    }
}

/// Strip optional HTTP method prefix from a route string, returning (optional_method, path).
/// Only strips when the remainder is a route/URL target (`/...`, `http(s)://...`, or `host/...`).
pub fn split_http_verb(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some(caps) = re_http_verb_prefix().captures(trimmed) {
        let verb = caps.get(1).map(|m| m.as_str());
        let rest = caps.get(2).map(|m| m.as_str().trim()).unwrap_or(trimmed);
        if is_verb_route_target(rest) {
            return (verb, rest);
        }
    }
    (None, trimmed)
}

/// Strip a Go 1.22+ ServeMux `METHOD host/path` prefix to `/path` when `verb_present` is true.
fn strip_servemux_host(verb_present: bool, path: &str) -> &str {
    if verb_present && !path.starts_with('/') && !path.contains("://") {
        if let Some(slash_idx) = path.find('/') {
            return &path[slash_idx..];
        }
    }
    path
}

/// Normalize an HTTP/RPC route path into a canonical wildcard form.
/// Examples:
/// - `/api/v1/orders/{id}` -> `/api/v1/orders/*`
/// - `/api/v1/orders/:id` -> `/api/v1/orders/*`
/// - `/api/v1/orders/${id}` -> `/api/v1/orders/*`
/// - `POST /ingest` -> `/ingest`
/// - `GET example.com/items/{id}` -> `/items/*`
/// - `http://orders:8080/api/v1/orders/<int:id>?expand=true` -> `/api/v1/orders/*`
pub fn normalize_route(raw: &str) -> String {
    let unquoted = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let (verb, without_verb) = split_http_verb(unquoted);
    let mut s = without_verb
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .to_string();

    // Strip scheme + host if present, or bare Go 1.22+ ServeMux host when verb prefix was present
    if re_scheme_host().is_match(&s) {
        s = re_scheme_host().replace(&s, "").to_string();
        if s.is_empty() {
            s.push('/');
        }
    } else {
        let stripped = strip_servemux_host(verb.is_some(), &s);
        if stripped.len() != s.len() {
            s = stripped.to_string();
        }
    }

    let mut segments: Vec<String> = Vec::new();
    for seg in wildcard_params(&s).split('/') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let is_kotlin_var = seg.strip_prefix('$').is_some_and(|n| {
            n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
        if seg.contains(CATCH_ALL) {
            segments.push("**".to_string());
        } else if is_kotlin_var || seg.bytes().all(|b| b == b'*') {
            segments.push("*".to_string());
        } else {
            segments.push(seg.to_string());
        }
    }
    format!("/{}", segments.join("/"))
}

/// Marks a parameter that matches any number of segments until it is written as `**`.
const CATCH_ALL: char = '\u{2}';

/// Replace every path parameter with `*` or `CATCH_ALL`, and drop the query string and fragment.
fn wildcard_params(path: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    let star = |out: &mut String| {
        if !out.ends_with(['*', CATCH_ALL]) {
            out.push('*');
        }
    };
    while i < path.len() {
        let rest = &path[i..];
        let c = rest.chars().next().unwrap();
        let at_segment_start = out.is_empty() || out.ends_with('/');
        let open = if rest.starts_with("${") { 1 } else { 0 };
        match rest.as_bytes()[open] {
            b'?' | b'#' => break,
            bracket @ (b'{' | b'[' | b'<') => {
                if let Some(len) = bracketed_len(&rest[open..], bracket) {
                    let inner = &rest[open + 1..open + len - 1];
                    if inner == "$" {
                        // Go 1.22 `/{$}`: end marker, not a parameter
                    } else if bracket == b'[' && inner.starts_with("...") {
                        out.push_str("*/");
                        out.push(CATCH_ALL);
                    } else if open == 0 && is_catch_all(inner) {
                        out.push(CATCH_ALL);
                    } else {
                        star(&mut out);
                    }
                    i += open + len;
                    continue;
                }
            }
            b':' if at_segment_start
                && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') =>
            {
                i += 1 + rest[1..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                // `:id{[0-9]+}` (Hono), `:id(\d+)` (Express)
                if let Some(b @ (b'{' | b'(')) = path.as_bytes().get(i).copied() {
                    i += bracketed_len(&path[i..], b).unwrap_or(0);
                }
                if path[i..].starts_with(['*', '+']) {
                    i += 1;
                    out.push(CATCH_ALL);
                    continue;
                }
                star(&mut out);
                // `/:id?/orders`: an optional parameter, not a query string
                if path[i..].starts_with("?/") || &path[i..] == "?" {
                    i += 1;
                }
                // `/:from-:to`: one segment, several parameters
                while let Some(c) = re!(r"^[-.]:[A-Za-z_]\w*").find(&path[i..]) {
                    out.push_str(&path[i..i + 1]);
                    out.push('*');
                    i += c.end();
                }
                continue;
            }
            b'*' if at_segment_start => {
                let seg = rest.split('/').next().unwrap_or("");
                let name = seg.trim_start_matches('*');
                // `**`, or a named wildcard such as gin's `*filepath`
                if seg.starts_with("**")
                    || !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    out.push(CATCH_ALL);
                    i += seg.len();
                    continue;
                }
            }
            b'%' if rest[1..].starts_with(['s', 'd', 'v', 'f', 'u', 'x', 'X', 'o']) => {
                star(&mut out);
                i += 2;
                continue;
            }
            _ => {}
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Byte length of the bracketed text at the start of `s`, nested brackets included.
fn bracketed_len(s: &str, open: u8) -> Option<usize> {
    let close = match open {
        b'{' => b'}',
        b'[' => b']',
        b'(' => b')',
        _ => b'>',
    };
    let mut depth = 0;
    for (i, b) in s.bytes().enumerate() {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// `[...slug]` inside `[[...slug]]`, `path...` (Go), `p:path` / `path:p` (Python), `*rest` (axum), `p:.*`, `p..` (Rocket)
fn is_catch_all(inner: &str) -> bool {
    inner.starts_with("[...")
        || inner.starts_with('*')
        || inner.starts_with("path:")
        || inner.ends_with("..")
        || inner.ends_with(":path")
        || inner.ends_with(":.*")
        || inner.ends_with(":.+")
}

/// Join a base route prefix and a relative method/child path cleanly.
pub fn join_route_paths(prefix: &str, suffix: &str) -> String {
    let p = prefix
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let s_raw = suffix
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let (verb, s_no_verb) = split_http_verb(s_raw);
    let s = strip_servemux_host(verb.is_some(), s_no_verb);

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
    let re_kt =
        RE_LEAD_KT.get_or_init(|| Regex::new(r"^\$([A-Za-z_][A-Za-z0-9_]*)(/.*)$").unwrap());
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
    let (verb, path_part) = split_http_verb(trimmed);
    if path_part.starts_with('/')
        || path_part.starts_with("http://")
        || path_part.starts_with("https://")
        || (verb.is_some() && path_part.contains('/'))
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

/// Returns true if a normalized route contains at least one non-wildcard literal segment.
pub fn route_has_literal_segment(route: &str) -> bool {
    route
        .split('/')
        .any(|s| !s.is_empty() && s != "*" && s.chars().any(|c| c != '*'))
}

/// Check if two normalized routes match (`*` stands for one segment, `**` for any number, on either side).
/// All-wildcard routes (e.g. `/*`, `/*/*`, `/*/*/*`) NEVER match concrete routes with literal
/// segments, and matching requires at least one shared literal segment (and at least one shared
/// non-generic literal segment whenever either route contains non-generic segments).
pub fn routes_match(a: &str, b: &str) -> bool {
    let segs_a: Vec<&str> = a.split('/').filter(|s| !s.is_empty()).collect();
    let segs_b: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    if segs_a.is_empty() && segs_b.is_empty() {
        return true;
    }
    if !route_has_literal_segment(a) || !route_has_literal_segment(b) {
        return false;
    }
    let needs_domain = segs_a
        .iter()
        .chain(&segs_b)
        .any(|s| !is_generic_route_segment(s));
    segments_match(&segs_a, &segs_b, false, needs_domain)
}

/// `shared`: a literal that counts as evidence was already matched.
fn segments_match(a: &[&str], b: &[&str], shared: bool, needs_domain: bool) -> bool {
    match (a.first(), b.first()) {
        (None, None) => shared,
        (Some(&"**"), _) => {
            (0..=b.len()).any(|n| segments_match(&a[1..], &b[n..], shared, needs_domain))
        }
        (_, Some(&"**")) => {
            (0..=a.len()).any(|n| segments_match(&a[n..], &b[1..], shared, needs_domain))
        }
        (Some(&x), Some(&y)) => {
            // `report-*.json` against `report-7.json` is evidence too.
            let literal = |s: &str| s.bytes().filter(u8::is_ascii_alphanumeric).count();
            let counts = x != "*"
                && y != "*"
                && (x == y || literal(x).min(literal(y)) >= 3)
                && (!needs_domain || !is_generic_route_segment(x) && !is_generic_route_segment(y));
            segment_matches(x, y)
                && segments_match(&a[1..], &b[1..], shared || counts, needs_domain)
        }
        _ => false,
    }
}

/// `*` stands for any text inside a segment, on either side: `v*` matches `v1`.
pub fn segment_matches(a: &str, b: &str) -> bool {
    if a == b || a == "*" || b == "*" {
        return true;
    }
    match (a.contains('*'), b.contains('*')) {
        (true, false) => glob_matches(a, b),
        (false, true) => glob_matches(b, a),
        (true, true) => {
            // Two patterns overlap when neither end contradicts the other.
            let (ha, hb) = (a.split('*').next(), b.split('*').next());
            let (ta, tb) = (a.rsplit('*').next(), b.rsplit('*').next());
            let (ha, hb) = (ha.unwrap_or(""), hb.unwrap_or(""));
            let (ta, tb) = (ta.unwrap_or(""), tb.unwrap_or(""));
            (ha.starts_with(hb) || hb.starts_with(ha)) && (ta.ends_with(tb) || tb.ends_with(ta))
        }
        _ => false,
    }
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(mut rest) = text.strip_prefix(parts.next().unwrap_or("")) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let last = parts.pop().unwrap_or("");
    for p in parts {
        match rest.find(p) {
            Some(at) => rest = &rest[at + p.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Check if a route segment is a generic API/version prefix or wildcard that should not count as a domain match.
pub fn is_generic_route_segment(seg: &str) -> bool {
    let lower = seg.to_ascii_lowercase();
    lower.is_empty()
        || lower == "*"
        || lower == "**"
        || matches!(lower.as_str(), "api" | "v*" | "v1" | "v2" | "v3" | "v4")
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
            .all(|(fs, ps)| {
                fs.eq_ignore_ascii_case(ps) || fs.starts_with('*') || ps.starts_with('*')
            });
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

/// Check whether two normalized table names match: the shorter one is a dotted suffix of the longer
/// (`public.orders` matches `orders`, `public.orders` and `shop.public.orders`).
pub fn tables_match(a: &str, b: &str) -> bool {
    let (na, nb) = (normalize_table(a), normalize_table(b));
    let (long, short) = if na.len() >= nb.len() {
        (&na, &nb)
    } else {
        (&nb, &na)
    };
    !short.is_empty()
        && long
            .strip_suffix(short.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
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
                q_route == candidate_norm || routes_match(&q_route, candidate_norm)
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
                query_norm == candidate_norm || query_norm.eq_ignore_ascii_case(candidate_norm)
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
pub fn extract_prefilter_needles(
    query_norm: &str,
    query_kind: Option<ContractKind>,
) -> Vec<String> {
    let mut needles = Vec::new();
    match query_kind {
        Some(ContractKind::Route) => {
            let segs: Vec<&str> = query_norm
                .split('/')
                .filter(|s| !s.trim_matches('*').is_empty())
                .collect();
            for seg in &segs {
                if !is_generic_route_segment(seg) && seg.len() >= 2 {
                    let s = (*seg).to_string();
                    if !needles.contains(&s) {
                        needles.push(s);
                    }
                    // `/lamp-7` may be written `/lamp-${id}`
                    if seg.contains(['-', '.', '_', '*']) {
                        let pieces = seg.split(|c: char| !c.is_ascii_alphanumeric());
                        needles.extend(pieces.filter(|p| p.len() >= 3).map(str::to_string));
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
