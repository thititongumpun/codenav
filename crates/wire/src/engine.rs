use crate::extract::{extract_file, BUILT_IN_ENV};
use crate::format::{is_secret, mask_secret_value};
use crate::indirection::IndirectionIndex;
use crate::model::{
    ContractKind, ContractSummary, ExtractedAnchor, FromResult, Hit, Lang, LsResult, Role, TraceResult,
    UnresolvedHit,
};
use crate::normalize::{
    anchors_match, extract_prefilter_needles, mentions_segment, normalize_query, normalize_route,
    normalize_table, partial_route_matches, relaxed_config_key, routes_match, segment_matches,
    split_http_verb, table_base_name, tables_match,
};
use crate::walker::{
    detect_lang, is_config_lang, read_text_file, walk_roots, NeedleMatcher, SourceFile,
};
use aho_corasick::AhoCorasick;
use regex::{Regex, RegexBuilder};
use std::cell::LazyCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Stage 1 + Stage 2: Trace a contract anchor across all roots.
pub fn run_trace(query: &str, roots: &[PathBuf]) -> TraceResult {
    run_trace_with_kind(query, None, roots)
}

/// Stage 1 + Stage 2: Trace a contract anchor with an optional explicit `--kind` filter.
pub fn run_trace_with_kind(
    query: &str,
    explicit_kind: Option<ContractKind>,
    roots: &[PathBuf],
) -> TraceResult {
    let (files, skipped) = walk_roots(roots);
    let indirection = IndirectionIndex::build(&files, explicit_kind);
    TraceResult {
        skipped,
        ..trace_with_index_kind(query, explicit_kind, &files, &indirection)
    }
}

pub fn trace_with_index(
    query: &str,
    files: &[SourceFile],
    indirection: &IndirectionIndex,
) -> TraceResult {
    trace_with_index_kind(query, None, files, indirection)
}

pub fn trace_with_index_kind(
    query: &str,
    explicit_kind: Option<ContractKind>,
    files: &[SourceFile],
    indirection: &IndirectionIndex,
) -> TraceResult {
    let verb = split_http_verb(query).0.map(str::to_ascii_uppercase);
    let verbs: Vec<String> = verb.into_iter().collect();
    trace_verbs(query, explicit_kind, &verbs, files, indirection)
}

/// Traces `query`; routes known to use none of `verbs` are left out and counted. No verbs: every route counts.
fn trace_verbs(
    query: &str,
    explicit_kind: Option<ContractKind>,
    verbs: &[String],
    files: &[SourceFile],
    indirection: &IndirectionIndex,
) -> TraceResult {
    let trimmed = query.trim();
    if let Some(kind) = explicit_kind {
        let normalized = match kind {
            ContractKind::Route => normalize_route(trimmed),
            ContractKind::Table => normalize_table(trimmed),
            ContractKind::Env => trimmed
                .strip_prefix("${")
                .and_then(|s| s.strip_suffix('}'))
                .map(|s| s.split(':').next().unwrap_or(s))
                .unwrap_or(trimmed)
                .to_string(),
            ContractKind::Topic | ContractKind::Di => trimmed.to_string(),
        };
        return trace_single_pass(query, &normalized, Some(kind), verbs, files, indirection);
    }

    let (normalized, inferred_kind) = normalize_query(query);
    let res = trace_single_pass(query, &normalized, inferred_kind, verbs, files, indirection);

    // If auto-inferred `Env` for an ALL_CAPS identifier yields 0 hits, retry with `kind = None`
    // so ALL_CAPS topics/tables like `ORDER_EVENTS` or `USER_ACCOUNTS` still match!
    if inferred_kind == Some(ContractKind::Env) && !trimmed.starts_with("${") && res.hits.is_empty()
    {
        let retry = trace_single_pass(query, trimmed, None, verbs, files, indirection);
        if !retry.hits.is_empty() || !retry.unresolved.is_empty() {
            return retry;
        }
    }

    res
}

/// What `scan` returns for each small group of files, in the order of `files`. Threads take the next group when they
/// are done with one: a few big files do not hold up the rest.
fn scan_groups<T: Send>(files: &[SourceFile], scan: impl Fn(&[SourceFile]) -> T + Sync) -> Vec<T> {
    const GROUP: usize = 4;
    if files.len() <= 32 {
        return vec![scan(files)];
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let n = next.fetch_add(1, Ordering::Relaxed);
            match files.chunks(GROUP).nth(n) {
                Some(group) => done.push((n, scan(group))),
                None => return done,
            }
        }
    };
    let mut done: Vec<(usize, T)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    done.sort_unstable_by_key(|(n, _)| *n);
    done.into_iter().map(|(_, found)| found).collect()
}

fn trace_single_pass(
    query: &str,
    normalized: &str,
    query_kind: Option<ContractKind>,
    verbs: &[String],
    files: &[SourceFile],
    indirection: &IndirectionIndex,
) -> TraceResult {
    // Stage 1: Build candidate prefilter needles (direct tokens + 1-hop reverse-resolved config keys & constants)
    let mut needles = extract_prefilter_needles(normalized, query_kind);
    let reverse_needles = indirection.reverse_lookup_needles(normalized);
    needles.extend(reverse_needles.iter().cloned());
    if normalized != query.trim() {
        needles.extend(indirection.reverse_lookup_needles(query.trim()));
    }
    if !matches!(
        query_kind,
        Some(ContractKind::Route | ContractKind::Env | ContractKind::Di)
    ) {
        // `events_2024` may be written as `events_{year}`
        let stem = table_base_name(normalized)
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or("");
        needles.extend((stem.len() >= 3).then(|| stem.to_ascii_lowercase()));
    }
    needles.sort();
    needles.dedup();

    let matcher = NeedleMatcher::new(&needles);

    // Dynamic topic sites (`topics = [variable]`) may not contain the literal topic name,
    // so also allow files containing dynamic topic markers when tracing non-route/non-env anchors.
    let check_dynamic_topics = !matches!(
        query_kind,
        Some(ContractKind::Route) | Some(ContractKind::Env)
    );

    // `@ConfigurationProperties("app.lamp")` reads `app.lamp.url` without naming it.
    let check_bound_prefixes = matches!(query_kind, Some(ContractKind::Env) | None);
    let relaxed_query = relaxed_config_key(normalized);

    let scan_chunk = |chunk: &[SourceFile]| -> (Vec<Hit>, Vec<UnresolvedHit>) {
        let mut hits = Vec::new();
        let mut unresolved = Vec::new();
        for sf in chunk {
            let Some(content) = read_text_file(&sf.abs_path) else {
                continue;
            };

            // Stage 1 prefilter (check both file content and path for file-based routers like Next.js)
            let passes_prefilter = is_config_lang(sf.lang)
                || matcher.is_match(&sf.display_path)
                || matcher.is_match(&content)
                || indirection.mounts.prefix_matches(sf, &matcher)
                || (check_dynamic_topics && has_dynamic_topic_marker(&content))
                || (check_bound_prefixes
                    && (content.contains("@ConfigurationProperties")
                        || content.contains("env_prefix")));
            if !passes_prefilter {
                continue;
            }

            // Stage 2 extraction on candidate file
            let extracted = extract_file(sf, &content, indirection);

            for hit in extracted.hits {
                if anchors_match(normalized, query_kind, &hit.anchor, hit.kind)
                    || check_bound_prefixes && binds_key(&hit, &relaxed_query)
                {
                    hits.push(hit);
                } else if query_kind == Some(ContractKind::Route) {
                    unresolved.extend(other_prefix(normalized, hit));
                }
            }

            for unres in extracted.unresolved {
                if unresolved_matches_query(normalized, query_kind, &unres) {
                    unresolved.push(unres);
                }
            }
        }
        (hits, unresolved)
    };

    let (mut matched_hits, mut matched_unresolved) = (Vec::new(), Vec::new());
    for (hits, unres) in scan_groups(files, scan_chunk) {
        matched_hits.extend(hits);
        matched_unresolved.extend(unres);
    }

    let mut other_verbs = 0;
    if !verbs.is_empty() {
        dedup_and_sort_hits(&mut matched_hits);
        let all = matched_hits.len();
        matched_hits.retain(|h| verbs_agree(verbs, &h.verbs));
        other_verbs = all - matched_hits.len();
    }
    let is_served = matched_hits.iter().any(|h| h.role == Role::Serve);
    let has_open_base = matched_hits.iter().any(|h| run_time_base(h).is_some());
    matched_unresolved.retain(|u| {
        !(is_served && u.reason.starts_with(MOUNT_REASON)
            || !(has_open_base && !is_served || matched_hits.is_empty()) && u.reason.starts_with(BASE_REASON))
    });
    if matched_hits.is_empty() {
        for u in matched_unresolved.iter_mut().filter(|u| u.reason.starts_with(BASE_REASON)) {
            u.reason = "the query is only the end of this path".to_string();
        }
    }

    // Surface `[CONFIG_DEF]` entries whose *value* defines the traced anchor (e.g. YAML `app.topics.payment-settled: payments.settled.v1`)
    for entries in indirection.config_by_key.values() {
        for entry in entries {
            let val_matches = if matches!(query_kind, Some(ContractKind::Route)) {
                if entry.value.starts_with('/')
                    || entry.value.starts_with("http://")
                    || entry.value.starts_with("https://")
                {
                    let norm_val = normalize_route(&entry.value);
                    anchors_match(normalized, query_kind, &norm_val, ContractKind::Route)
                } else {
                    false
                }
            } else {
                entry.value == normalized || entry.value.eq_ignore_ascii_case(normalized)
            };
            if val_matches {
                let display_val = indirection.shown_value(entry);
                matched_hits.push(Hit {
                    role: Role::ConfigDef,
                    kind: ContractKind::Env,
                    anchor: entry.key.clone(),
                    raw_anchor: display_val.to_string(),
                    lang: entry.lang,
                    file: entry.file.clone(),
                    line: entry.line,
                    symbol: None,
                    snippet: format!("{} = {}", entry.key, display_val),
                    via: Some(format!("defines {}", normalized)),
                    host: None,
                    verbs: Vec::new(),
                });
            }
        }
    }

    // Collect constant definition sites actually referenced by verified hits in this trace
    let referenced_via_tags: Vec<String> = matched_hits
        .iter()
        .filter_map(|h| h.via.as_deref())
        .map(|s| s.to_string())
        .collect();

    // Surface `[CONFIG_DEF]` entries for code constants whose exact normalized path matches the query
    // OR that are actually referenced as a prefix/base by a verified hit in this trace
    let mut seen_consts: HashSet<(String, usize, String)> = HashSet::new();
    for entries in indirection.const_by_name.values() {
        for entry in entries {
            let dedup_key = (entry.file.clone(), entry.line, entry.name.clone());
            if !seen_consts.insert(dedup_key) {
                continue;
            }
            let val_matches = if matches!(query_kind, Some(ContractKind::Route)) {
                if entry.value.starts_with('/')
                    || entry.value.starts_with("http://")
                    || entry.value.starts_with("https://")
                {
                    let norm_val = normalize_route(&entry.value);
                    let is_exact =
                        anchors_match(normalized, query_kind, &norm_val, ContractKind::Route);
                    let site_tag = format!("({}:{})", entry.file, entry.line);
                    let is_referenced = referenced_via_tags
                        .iter()
                        .any(|via| via.contains(&site_tag));
                    is_exact || is_referenced
                } else {
                    false
                }
            } else {
                entry.value == normalized || entry.value.eq_ignore_ascii_case(normalized)
            };
            if val_matches {
                let anchor = entry
                    .qualified
                    .clone()
                    .unwrap_or_else(|| entry.name.clone());
                let display_val = mask_secret_value(&anchor, &entry.value);
                matched_hits.push(Hit {
                    role: Role::ConfigDef,
                    kind: ContractKind::Env,
                    anchor: anchor.clone(),
                    raw_anchor: display_val.to_string(),
                    lang: entry.lang,
                    file: entry.file.clone(),
                    line: entry.line,
                    symbol: None,
                    snippet: format!("{} = \"{}\"", anchor, display_val),
                    via: Some(format!("defines {}", normalized)),
                    host: None,
                    verbs: Vec::new(),
                });
            }
        }
    }

    // Determine effective kind from hits if query_kind was ambiguous
    let effective_kind = query_kind.or_else(|| {
        matched_hits
            .iter()
            .find(|h| h.role != Role::ConfigDef)
            .or_else(|| matched_hits.first())
            .map(|h| h.kind)
    });

    // If query turned out to be a Table or DI (not a Topic), drop unrelated generic dynamic topic hints
    if matches!(
        effective_kind,
        Some(ContractKind::Table) | Some(ContractKind::Di) | Some(ContractKind::Env)
    ) {
        matched_unresolved.retain(|u| u.kind == effective_kind.unwrap());
    }

    dedup_and_sort_hits(&mut matched_hits);
    dedup_and_sort_unresolved(&mut matched_unresolved);
    if !verbs.is_empty() {
        let all = matched_unresolved.len();
        matched_unresolved.retain(|u| verbs_agree(verbs, &u.verbs));
        other_verbs += all - matched_unresolved.len();
    }

    TraceResult {
        query: query.to_string(),
        normalized: normalized.to_string(),
        kind: effective_kind,
        hits: matched_hits,
        unresolved: matched_unresolved,
        other_verbs,
        skipped: Vec::new(),
    }
}

/// True when `hit` binds a whole prefix of settings (`@ConfigurationProperties`) that contains `relaxed_key`.
fn binds_key(hit: &Hit, relaxed_key: &str) -> bool {
    hit.via.as_deref().is_some_and(|v| v.starts_with("binds "))
        && relaxed_key
            .strip_prefix(relaxed_config_key(&hit.anchor).as_str())
            .is_some_and(|rest| rest.starts_with('_'))
}

/// Could a site with the verbs `site` belong to a query for `wanted`? None listed: not known, or any.
fn verbs_agree(wanted: &[String], site: &[String]) -> bool {
    let is_wanted = |v: &String| wanted.contains(v) || v == "GET" && wanted.iter().any(|w| w == "HEAD");
    wanted.is_empty() || site.is_empty() || site.iter().any(is_wanted)
}

/// Start of [`Hit::via`] of a Next.js file route below a `basePath`
pub const NEXT_BASE: &str = "Next.js file route, basePath ";
const MOUNT_REASON: &str = "no known mount prefix";
const BASE_REASON: &str = "the caller's run-time base may hold";

/// What is known of the base URL of a call below one that only exists at run time: "base `API_URL`".
fn run_time_base(hit: &Hit) -> Option<&str> {
    let via = hit.via.as_deref().filter(|_| hit.role == Role::Call)?;
    let via = via.strip_prefix("format ").unwrap_or(via);
    via.starts_with("base ").then_some(via)
}

/// A site that is not the queried route, but may be: one of the two may have a prefix that is not known.
fn other_prefix(query: &str, hit: Hit) -> Option<UnresolvedHit> {
    if let Some(site) = below_next_base(query, &hit) {
        let reason = format!("served below basePath {}", site);
        return Some(unresolved_from(hit, reason));
    }
    let reason = match (hit.role, run_time_base(&hit)) {
        (Role::Call, Some(base)) if partial_route_matches(query, &hit.anchor) => {
            format!("{}, which may hold the prefix", base)
        }
        // The other way round, for a query that is the path below such a base
        (Role::Serve, _) if partial_route_matches(&hit.anchor, query) => {
            format!("{} the prefix of this route", BASE_REASON)
        }
        (Role::Serve, _) => return served_without_prefix(query, hit),
        _ => return None,
    };
    Some(unresolved_from(hit, reason))
}

/// The `basePath` and its site, when `query` is the path of this Next.js file route without it.
fn below_next_base<'a>(query: &str, hit: &'a Hit) -> Option<&'a str> {
    let site = hit.via.as_deref()?.strip_prefix(NEXT_BASE)?;
    let path = hit.anchor.strip_prefix(site.split(' ').next()?)?;
    routes_match(query, path).then_some(site)
}

fn unresolved_from(hit: Hit, reason: String) -> UnresolvedHit {
    UnresolvedHit {
        role_hint: hit.role,
        kind: hit.kind,
        partial_anchor: Some(hit.anchor),
        lang: hit.lang,
        file: hit.file,
        line: hit.line,
        reason,
        snippet: hit.snippet,
        verbs: hit.verbs,
    }
}

/// A handler whose path is the tail of the query: its router is probably mounted in another file.
/// Known mounts are already part of the path; this is the hint for the ones that could not be followed.
fn served_without_prefix(query: &str, hit: Hit) -> Option<UnresolvedHit> {
    let segs: Vec<&str> = query.split('/').filter(|s| !s.is_empty()).collect();
    let n = hit.anchor.split('/').filter(|s| !s.is_empty()).count();
    if n == 0 || n >= segs.len() || hit.anchor.contains("**") {
        return None;
    }
    let (prefix, tail) = segs.split_at(segs.len() - n);
    let reason = format!("{} `/{}` for this handler", MOUNT_REASON, prefix.join("/"));
    routes_match(&format!("/{}", tail.join("/")), &hit.anchor).then(|| unresolved_from(hit, reason))
}

fn has_dynamic_topic_marker(content: &str) -> bool {
    static AC: OnceLock<AhoCorasick> = OnceLock::new();
    let ac = AC.get_or_init(|| {
        AhoCorasick::new([
            "topics",
            "subscribe",
            "SubscribeTopics",
            "KafkaListener",
            "RabbitListener",
            "KafkaConsumer",
            "AIOKafkaConsumer",
            "ReaderConfig",
            "producer.send",
            "kafkaTemplate.send",
        ])
        .unwrap()
    });
    ac.is_match(content)
}

fn compile_bounded_regex(pattern: &str) -> Option<Regex> {
    if pattern.is_empty() || pattern.len() > 512 {
        return None;
    }
    RegexBuilder::new(pattern)
        .size_limit(256 * 1024)
        .dfa_size_limit(256 * 1024)
        .build()
        .ok()
}

fn topic_domain_segments(s: &str) -> Vec<String> {
    s.split(['.', '-', '_', '*', '/'])
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| {
            p.len() >= 3 && !matches!(p.as_str(), "v1" | "v2" | "v3" | "v4" | "topic" | "topics")
        })
        .collect()
}

fn unresolved_matches_query(
    query_norm: &str,
    query_kind: Option<ContractKind>,
    unres: &UnresolvedHit,
) -> bool {
    match unres.kind {
        ContractKind::Route => {
            if !matches!(query_kind, Some(ContractKind::Route) | None) {
                return false;
            }
            let q_route = if query_norm.starts_with('/') {
                query_norm.to_string()
            } else {
                normalize_route(query_norm)
            };
            match &unres.partial_anchor {
                Some(part) => partial_route_matches(&q_route, part),
                None => mentions_segment(&unres.snippet, &q_route),
            }
        }
        ContractKind::Topic => {
            if matches!(
                query_kind,
                Some(ContractKind::Route) | Some(ContractKind::Env)
            ) {
                return false;
            }
            if let Some(ref pattern) = unres.partial_anchor {
                if unres.reason.starts_with("regex topic subscription") {
                    if let Some(re) = compile_bounded_regex(pattern) {
                        return re.is_match(query_norm);
                    }
                    return pattern.contains(query_norm);
                }
                if pattern.eq_ignore_ascii_case(query_norm) {
                    return true;
                }
                if pattern.contains('*') {
                    return topic_pattern_matches(pattern, query_norm);
                }
                let pat_segs = topic_domain_segments(pattern);
                let q_segs = topic_domain_segments(query_norm);
                if !pat_segs.is_empty() && !q_segs.is_empty() {
                    return pat_segs.iter().any(|ps| q_segs.contains(ps));
                }
                if let Some(re) = compile_bounded_regex(pattern) {
                    return re.is_match(query_norm);
                }
                return pattern.contains(query_norm);
            }
            // Dynamic variable topic (e.g. `topics = [variable]`): honestly report it!
            true
        }
        ContractKind::Table => {
            matches!(query_kind, Some(ContractKind::Table) | None)
                && unres
                    .partial_anchor
                    .as_deref()
                    .is_some_and(|p| table_pattern_matches(p, query_norm))
        }
        _ => false,
    }
}

/// Can `*_lamp_ready` be `east_lamp_ready`? The unknown part at either end may be left out of the query.
fn topic_pattern_matches(pattern: &str, query: &str) -> bool {
    let outer = ['*', '.', '-', '_', '/', ':'];
    let start = pattern.starts_with('*').then(|| pattern.trim_start_matches(outer));
    let end = |p: &str| p.ends_with('*').then(|| p.trim_end_matches(outer).to_string());
    let shorter = [start.map(str::to_string), end(pattern), start.and_then(end)];
    let is_match = |p: &str| {
        let parts: Vec<String> = p.split('*').map(regex::escape).collect();
        !p.is_empty()
            && compile_bounded_regex(&format!("(?i)^{}$", parts.join(".*")))
                .is_some_and(|re| re.is_match(query))
    };
    is_match(pattern) || shorter.iter().flatten().any(|p| is_match(p))
}

/// `public.log_*` against `log_2024` or `public.log_2024`; the shorter name decides how many parts count.
fn table_pattern_matches(pattern: &str, query: &str) -> bool {
    let query = normalize_table(query);
    let (pat, name): (Vec<&str>, Vec<&str>) =
        (pattern.split('.').collect(), query.split('.').collect());
    let n = pat.len().min(name.len());
    let glob = |p: &str, s: &str| {
        let parts: Vec<String> = p.split('*').map(regex::escape).collect();
        !p.trim_matches('*').is_empty()
            && compile_bounded_regex(&format!("^{}$", parts.join(".*")))
                .is_some_and(|re| re.is_match(s))
    };
    pat[pat.len() - n..]
        .iter()
        .zip(&name[name.len() - n..])
        .all(|(p, s)| glob(p, s))
}

/// Extract contract anchor(s) at `file:line` and trace both sides across `roots`.
pub fn run_from(file_and_line: &str, roots: &[PathBuf]) -> Result<FromResult, String> {
    let (file_part, line_part) = file_and_line
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid target `{}`; expected <file:line>", file_and_line))?;
    let target_line: usize = line_part
        .parse()
        .map_err(|_| format!("invalid line number `{}` in `{}`", line_part, file_and_line))?;

    let target_path = resolve_target_path(file_part, roots)?;
    let lang = detect_lang(&target_path)
        .ok_or_else(|| format!("unsupported file type: {}", target_path.display()))?;
    let content = read_text_file(&target_path)
        .ok_or_else(|| format!("not a text file: {}", target_path.display()))?;

    let (files, _) = walk_roots(roots);
    let indirection = IndirectionIndex::build(&files, None);

    let display_path = files
        .iter()
        .find(|f| f.abs_path == target_path)
        .map(|f| f.display_path.clone())
        .unwrap_or_else(|| file_part.to_string());

    let sf = SourceFile {
        abs_path: target_path,
        display_path: display_path.clone(),
        lang,
    };

    let file_ext = extract_file(&sf, &content, &indirection);

    // Match exact line first; if none, check ±2 lines (e.g. method signature right under `@GetMapping` or `@KafkaListener`)
    let mut picked: Vec<&Hit> = file_ext
        .hits
        .iter()
        .filter(|h| h.line == target_line)
        .collect();
    let mut unresolved = file_ext.unresolved;
    unresolved.retain(|u| u.line == target_line);
    dedup_and_sort_unresolved(&mut unresolved);
    // A site that could not be resolved is not answered with its neighbour's contract.
    if picked.is_empty() && unresolved.is_empty() {
        picked = file_ext
            .hits
            .iter()
            .filter(|h| h.line.abs_diff(target_line) <= 2)
            .collect();
    }

    let mut extracted = Vec::new();
    let mut seen_anchors: HashSet<(ContractKind, String)> = HashSet::new();
    let mut traces = Vec::new();

    for hit in &picked {
        // If pointing at a `[CONFIG_DEF]` whose value is a topic/route (e.g. `app.topics.payment-settled = payments.settled.v1`),
        // trace both the config key AND its value if the value looks like a contract identifier!
        let key = (hit.kind, hit.anchor.clone());
        if seen_anchors.insert(key) {
            extracted.push(ExtractedAnchor {
                kind: hit.kind,
                anchor: hit.anchor.clone(),
                raw_anchor: hit.raw_anchor.clone(),
                role: hit.role,
                via: hit.via.clone(),
                line: (hit.line != target_line).then_some(hit.line),
            });
            let same = picked.iter().filter(|h| h.kind == hit.kind && h.anchor == hit.anchor);
            let verbs: Vec<&[String]> = same.map(|h| h.verbs.as_slice()).collect();
            let verbs = if verbs.contains(&&[][..]) { Vec::new() } else { verbs.concat() };
            traces.push(trace_verbs(&hit.anchor, None, &verbs, &files, &indirection));
        }

        if hit.role == Role::ConfigDef {
            if let Some(entries) = indirection.config_by_key.get(&hit.anchor) {
                for e in entries {
                    if e.line == hit.line
                        && !e.value.is_empty()
                        && !e.value.contains("${")
                        && !is_secret(&e.key, &e.value)
                    {
                        let (val_norm, val_kind) = normalize_query(&e.value);
                        let inferred_k = val_kind.unwrap_or(ContractKind::Topic);
                        if seen_anchors.insert((inferred_k, val_norm.clone())) {
                            let val_trace = trace_with_index(&e.value, &files, &indirection);
                            if val_trace.hits.len() > 1 {
                                extracted.push(ExtractedAnchor {
                                    kind: val_trace.kind.unwrap_or(inferred_k),
                                    anchor: val_trace.normalized.clone(),
                                    raw_anchor: indirection.shown_value(e),
                                    role: Role::ConfigDef,
                                    via: Some(format!("value of {}", hit.anchor)),
                                    line: (hit.line != target_line).then_some(hit.line),
                                });
                                traces.push(val_trace);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(FromResult {
        source_file: display_path,
        source_line: target_line,
        extracted,
        unresolved,
        traces,
    })
}

fn resolve_target_path(file_part: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let direct = Path::new(file_part);
    if direct.exists() {
        return Ok(fs::canonicalize(direct).unwrap_or_else(|_| direct.to_path_buf()));
    }
    for root in roots {
        let joined = root.join(file_part);
        if joined.exists() {
            return Ok(fs::canonicalize(&joined).unwrap_or(joined));
        }
    }
    Err(format!("file not found: {}", file_part))
}

/// Discover all contracts across `roots`, optionally filtered by kind, and mark `[ORPHAN]` contracts.
pub fn run_ls(kind_filter: Option<ContractKind>, roots: &[PathBuf]) -> LsResult {
    let (files, skipped) = walk_roots(roots);
    let indirection = IndirectionIndex::build(&files, kind_filter);
    let wants_env = kind_filter.is_none_or(|k| k == ContractKind::Env);
    let dotted_keys: HashSet<String> = indirection
        .config_by_key
        .keys()
        .filter(|k| wants_env && k.contains('.'))
        .map(|k| flat_key(k))
        .collect();

    let scan_chunk = |chunk: &[SourceFile]| {
        let mut hits = Vec::new();
        let mut unresolved = Vec::new();
        let mut named = HashSet::new();
        for sf in chunk {
            let Some(content) = read_text_file(&sf.abs_path) else {
                continue;
            };
            if !dotted_keys.is_empty() && !is_config_lang(sf.lang) {
                named.extend(dotted_names(&content).filter(|k| dotted_keys.contains(k)));
            }
            let ext = extract_file(sf, &content, &indirection);
            hits.extend(ext.hits);
            unresolved.extend(ext.unresolved);
        }
        (hits, unresolved, named)
    };

    let (mut all_hits, mut all_unresolved, mut named) = (Vec::new(), Vec::new(), HashSet::new());
    for (hits, unres, names) in scan_groups(&files, scan_chunk) {
        all_hits.extend(hits);
        all_unresolved.extend(unres);
        named.extend(names);
    }

    dedup_and_sort_hits(&mut all_hits);
    dedup_and_sort_unresolved(&mut all_unresolved);

    // `static final String TOPIC`: a trace shows where a value is defined, but the constant is no setting
    all_hits.retain(|h| h.role != Role::ConfigDef || !matches!(h.lang, Lang::Java | Lang::Kotlin));
    if let Some(kf) = kind_filter {
        all_hits.retain(|h| h.kind == kf);
        all_unresolved.retain(|u| u.kind == kf);
    }

    // Group hits by (kind, canonical_key)
    let tables = qualified_tables(&all_hits);
    let mut groups: BTreeMap<(ContractKind, String), Vec<Hit>> = BTreeMap::new();
    for hit in all_hits {
        let group_key = match hit.kind {
            ContractKind::Env => relaxed_config_key(&hit.anchor),
            ContractKind::Table => tables.get(&hit.anchor).unwrap_or(&hit.anchor).clone(),
            _ => hit.anchor.clone(),
        };
        groups.entry((hit.kind, group_key)).or_default().push(hit);
    }
    let paired_routes = pair_routes(&groups);
    let pairs = Pairs::new(&groups, &indirection);

    let mut contracts = Vec::new();
    let mut unread = Vec::new();
    for ((kind, group_key), mut hits) in groups.iter().map(|(k, v)| (k, v.clone())) {
        // Choose best display anchor (prefer schema-qualified table or original casing)
        let display_anchor = choose_display_anchor(*kind, &hits);

        let mut roles: BTreeMap<String, usize> = BTreeMap::new();
        for h in &hits {
            *roles.entry(h.role.as_tag().to_string()).or_insert(0) += 1;
        }
        let paired = match kind {
            ContractKind::Route => paired_routes.contains(group_key),
            _ => pairs.is_paired(*kind, group_key, &hits),
        };
        let external = !paired && is_external(*kind, &hits, &indirection);
        dedup_and_sort_hits(&mut hits);

        let is_unread = *kind == ContractKind::Env
            && !named.contains(&flat_key(group_key))
            && pairs.is_unread_path(group_key, &hits);
        let list = if is_unread { &mut unread } else { &mut contracts };
        list.push(ContractSummary {
            kind: *kind,
            anchor: display_anchor,
            roles,
            orphan: !paired && !external,
            external,
            hint: None,
            hits,
        });
    }
    add_hints(&mut contracts, &all_unresolved);

    for list in [&mut contracts, &mut unread] {
        list.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.anchor.cmp(&b.anchor)));
    }

    LsResult {
        contracts,
        unread,
        unresolved: all_unresolved,
        skipped,
    }
}

/// `app.dimAfter` and `app.dim-after` are one setting to Spring.
fn flat_key(key: &str) -> String {
    let kept = key.chars().filter(|c| !matches!(c, '.' | '-' | '_'));
    kept.map(|c| c.to_ascii_uppercase()).collect()
}

/// Keys, as [`flat_key`] writes them, that code names in full: `"app.lamp.url"`, `${app.lamp.url:none}`.
fn dotted_names(content: &str) -> impl Iterator<Item = String> + '_ {
    static NAME: OnceLock<Regex> = OnceLock::new();
    NAME.get_or_init(|| redact::re(r#"["'`{][A-Za-z_][A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+)+["'`:}]"#))
        .find_iter(content)
        .map(|m| flat_key(&m.as_str()[1..m.len() - 1]))
}

/// Names the possible other side of each orphan route that ends like a call below an unknown base URL.
fn add_hints(contracts: &mut [ContractSummary], unresolved: &[UnresolvedHit]) {
    let last = |route: &str| route.rsplit('/').next().unwrap_or("").to_string();
    // (path, last segment, site, in a test, index of the contract)
    let mut calls: Vec<(String, String, String, bool, Option<usize>)> = Vec::new();
    for (i, c) in contracts.iter().enumerate().filter(|(_, c)| c.kind == ContractKind::Route) {
        let open: Vec<&Hit> = c.hits.iter().filter(|h| run_time_base(h).is_some()).collect();
        if let Some(h) = open.iter().find(|h| !is_test_path(&h.file)).or(open.first()) {
            let site = format!("{}:{}", h.file, h.line);
            calls.push((c.anchor.clone(), last(&c.anchor), site, is_test_path(&h.file), Some(i)));
        }
    }
    for u in unresolved.iter().filter(|u| u.kind == ContractKind::Route && u.role_hint == Role::Call) {
        if let Some(path) = &u.partial_anchor {
            let site = format!("{}:{}", u.file, u.line);
            calls.push((path.clone(), last(path), site, is_test_path(&u.file), None));
        }
    }
    // Only an orphan server asks for it
    let near = LazyCell::new(|| CallIndex::new(calls.iter().map(|c| c.0.as_str())));
    for i in (0..contracts.len()).filter(|_| !calls.is_empty()) {
        let c = &contracts[i];
        let mut serves = c.hits.iter().filter(|h| h.role == Role::Serve).peekable();
        if c.kind != ContractKind::Route || !c.orphan || serves.peek().is_none() {
            continue;
        }
        let in_tests = serves.all(|h| is_test_path(&h.file));
        let end = last(&c.anchor);
        // `/orders/{id}` is hardly the call of `/metrics/orders/summary`
        let is_param = |s: &str| s.starts_with('*');
        let is_same = |call: &&(String, String, String, bool, Option<usize>)| {
            (in_tests || !call.3)
                && (end == "**" || is_param(&end) == is_param(&call.1))
                && segment_matches(&end, &call.1)
                && partial_route_matches(&c.anchor, &call.0)
        };
        let found: Vec<_> = near.candidates(&c.anchor).into_iter().map(|i| &calls[i]).filter(is_same).collect();
        let Some(first) = found.first() else { continue };
        let more = match found.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        let served = format!("maybe served as {}", c.anchor);
        let hint = format!("maybe called at {}{}, below a run-time base", first.2, more);
        for call in found.iter().filter_map(|call| call.4) {
            if contracts[call].orphan && contracts[call].hint.is_none() {
                contracts[call].hint = Some(served.clone());
            }
        }
        contracts[i].hint = Some(hint);
    }
}

/// Paths by their segments from the end, for [`partial_route_matches`].
struct CallIndex(RouteIndex, usize);

impl CallIndex {
    fn segments(route: &str) -> Vec<String> {
        let route = route.to_ascii_lowercase();
        route.rsplit('/').filter(|s| !s.is_empty()).map(str::to_string).collect()
    }

    fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let paths: Vec<Vec<String>> = paths.map(Self::segments).collect();
        let index = RouteIndex::new(&paths.iter().map(|p| p.as_slice()).collect::<Vec<_>>());
        CallIndex(index, paths.len())
    }

    /// The paths, in order, that may match some end of `route`: all that do, and some that do not.
    fn candidates(&self, route: &str) -> Vec<usize> {
        let own = Self::segments(route);
        if own.iter().any(|s| s == "**") {
            // shortcut: a catch-all server is compared with every call; index the first segments too when a repo has thousands
            return (0..self.1).collect();
        }
        let mut out: Vec<usize> = (0..=own.len()).flat_map(|n| self.0.candidates(&own[..n])).collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

type Groups = BTreeMap<(ContractKind, String), Vec<Hit>>;

/// `shop.sales.events` -> `sales.events`, `events`
fn table_suffixes(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('.').map(|(i, _)| &name[i + 1..])
}

/// `events` belongs to `sales.events` when that is the only table of that name.
fn qualified_tables(hits: &[Hit]) -> HashMap<String, String> {
    let is_table = |h: &&Hit| h.kind == ContractKind::Table;
    let names: HashSet<&str> = hits.iter().filter(is_table).map(|h| h.anchor.as_str()).collect();
    let mut longer: HashMap<&str, Vec<&str>> = HashMap::new();
    for name in &names {
        for suffix in table_suffixes(name).filter(|s| names.contains(s)) {
            longer.entry(suffix).or_default().push(name);
        }
    }
    let mut out = HashMap::new();
    for (name, longer) in longer {
        let longest = longer.iter().max_by_key(|t| t.len()).copied().unwrap_or(name);
        if longer.iter().all(|t| tables_match(t, longest)) {
            out.insert(name.to_string(), longest.to_string());
        }
    }
    out
}

/// Hits that may stand for the other side: test code pairs only with test code.
fn counts_for<'a>(own: &'a [Hit], other: &'a Hit) -> bool {
    !is_test_path(&other.file) || own.iter().all(|h| is_test_path(&h.file))
}

/// Anchors of routes that have both a server and a caller.
fn pair_routes(groups: &Groups) -> HashSet<String> {
    let segments = |r: &str| {
        r.split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let side = |role: Role| {
        groups
            .iter()
            .filter(|((k, _), hits)| {
                *k == ContractKind::Route && hits.iter().any(|h| h.role == role)
            })
            .map(|((_, a), hits)| {
                (
                    a,
                    segments(a),
                    hits.iter()
                        .filter(|h| h.role == role)
                        .filter(|h| !h.host.as_deref().is_some_and(is_third_party_host))
                        .cloned()
                        .collect::<Vec<Hit>>(),
                )
            })
            .filter(|(_, _, hits)| !hits.is_empty())
            .collect::<Vec<_>>()
    };
    let serves = side(Role::Serve);
    let index = RouteIndex::new(&serves.iter().map(|s| s.1.as_slice()).collect::<Vec<_>>());

    let mut paired = HashSet::new();
    for (call, call_segs, call_hits) in side(Role::Call) {
        let candidates: Vec<usize> = match call_segs.iter().any(|s| s == "**") {
            true => (0..serves.len()).collect(),
            false => index.candidates(&call_segs),
        };
        let candidates: Vec<usize> = candidates
            .into_iter()
            .filter(|&i| serves[i].0 == call || routes_match(serves[i].0, call))
            .filter(|&i| serves[i].2.iter().any(|s| counts_for(&call_hits, s)))
            .collect();
        // The server a request would reach: every fixed segment of its pattern is in the URL.
        // Without one, a caller's wildcard may still stand for a fixed segment.
        let covers = |i: &usize| {
            serves[*i]
                .1
                .iter()
                .zip(&call_segs)
                .all(|(s, c)| s == c || s.contains('*') && segment_matches(s, c))
        };
        let fixed = |i: &usize| serves[*i].1.iter().filter(|s| !s.contains('*')).count();
        let covering: Vec<usize> = candidates.iter().copied().filter(covers).collect();
        let best = covering.iter().map(fixed).max();
        let reached = if covering.is_empty() {
            candidates
        } else {
            covering
                .into_iter()
                .filter(|i| Some(fixed(i)) == best)
                .collect()
        };
        if !reached.is_empty() {
            paired.insert(call.clone());
        }
        for i in reached {
            if call_hits.iter().any(|c| counts_for(&serves[i].2, c)) {
                paired.insert(serves[i].0.clone());
            } else if serves[i].0 == call {
                paired.remove(call); // called by tests only
            }
        }
    }
    paired
}

/// Server routes by one fixed segment, so that a caller is only compared with routes it may reach.
struct RouteIndex {
    /// `(length, position, segment)`; length `CATCH_ALL` for patterns with `**`, segment `*` for any wildcard.
    at: HashMap<(usize, usize, String), Vec<usize>>,
    all: HashMap<usize, Vec<usize>>,
}

impl RouteIndex {
    const CATCH_ALL: usize = usize::MAX;
    const POSITIONS: usize = 8;

    fn new(routes: &[&[String]]) -> Self {
        let mut index = RouteIndex {
            at: HashMap::new(),
            all: HashMap::new(),
        };
        for (i, segs) in routes.iter().enumerate() {
            let open = segs.iter().position(|s| s == "**");
            let len = open.map_or(segs.len(), |_| Self::CATCH_ALL);
            index.all.entry(len).or_default().push(i);
            for p in 0..Self::POSITIONS {
                let seg = match segs.get(p) {
                    Some(s) if open.is_none_or(|o| p < o) && !s.contains('*') => s.as_str(),
                    None if open.is_none() => break,
                    _ => "*",
                };
                index
                    .at
                    .entry((len, p, seg.to_string()))
                    .or_default()
                    .push(i);
            }
        }
        index
    }

    fn candidates(&self, call: &[String]) -> Vec<usize> {
        let mut out = Vec::new();
        for len in [call.len(), Self::CATCH_ALL] {
            let get = |p: usize, seg: &str| self.at.get(&(len, p, seg.to_string()));
            let best = call
                .iter()
                .take(Self::POSITIONS)
                .enumerate()
                .filter(|(_, s)| !s.contains('*'))
                .map(|(p, s)| [get(p, s), get(p, "*")])
                .min_by_key(|lists| lists.iter().flatten().map(|l| l.len()).sum::<usize>());
            let lists = best.unwrap_or([self.all.get(&len), None]);
            out.extend(lists.into_iter().flatten().flatten().copied());
        }
        out
    }
}

/// Cross-group lookups for every kind except routes.
struct Pairs<'a> {
    /// Table name -> is it defined, is it used
    tables: HashMap<&'a str, (bool, bool)>,
    /// The same for all tables whose name ends with this one
    longer_tables: HashMap<&'a str, (bool, bool)>,
    /// `@ConfigurationProperties` reads
    bindings: Vec<&'a Hit>,
    /// Relaxed keys with a definition
    defined: Vec<&'a str>,
    indirection: &'a IndirectionIndex,
}

impl<'a> Pairs<'a> {
    fn new(groups: &'a Groups, indirection: &'a IndirectionIndex) -> Self {
        let mut p = Pairs {
            tables: HashMap::new(),
            longer_tables: HashMap::new(),
            bindings: Vec::new(),
            defined: Vec::new(),
            indirection,
        };
        for ((kind, key), hits) in groups {
            match kind {
                ContractKind::Table => {
                    for h in hits {
                        let add = |to: &mut (bool, bool)| match h.role {
                            Role::TableDef => to.0 = true,
                            _ => to.1 = true,
                        };
                        add(p.tables.entry(&h.anchor).or_default());
                        for s in table_suffixes(&h.anchor) {
                            add(p.longer_tables.entry(s).or_default());
                        }
                    }
                }
                ContractKind::Env => {
                    p.bindings.extend(
                        hits.iter()
                            .filter(|h| h.via.as_deref().is_some_and(|v| v.starts_with("binds "))),
                    );
                    if hits.iter().any(|h| h.role == Role::ConfigDef) {
                        p.defined.push(key);
                    }
                }
                _ => {}
            }
        }
        p
    }

    fn sets_env(&self, h: &Hit) -> bool {
        let entries = self.indirection.config_by_key.get(&h.anchor);
        entries
            .into_iter()
            .flatten()
            .any(|e| e.sets_env && e.file == h.file && e.line == h.line)
    }

    fn is_bound(&self, key: &str) -> bool {
        self.bindings.iter().any(|b| binds_key(b, key))
    }

    /// `jobs.build.runs-on`: the path of a setting, not a variable, and no hit reads it.
    fn is_unread_path(&self, key: &str, hits: &[Hit]) -> bool {
        let is_path = |h: &Hit| h.role == Role::ConfigDef && h.anchor.contains('.') && !self.sets_env(h);
        hits.iter().all(is_path) && !self.is_bound(key)
    }

    /// True when this repo owns both sides, or when a missing side is nothing to worry about.
    fn is_paired(&self, kind: ContractKind, key: &str, hits: &[Hit]) -> bool {
        match kind {
            ContractKind::Route => false,
            ContractKind::Topic => {
                let has = |roles: &[Role]| {
                    hits.iter()
                        .any(|h| roles.contains(&h.role) && counts_for(hits, h))
                };
                has(&[Role::Produce, Role::Cdc]) && has(&[Role::Consume])
            }
            ContractKind::Table => {
                // Tables that `tables_match` one of these hits
                let mut found = (false, false);
                for h in hits {
                    let same = table_suffixes(&h.anchor).chain([h.anchor.as_str()]);
                    let longer = self.longer_tables.get(h.anchor.as_str());
                    for (def, usage) in same.filter_map(|t| self.tables.get(t)).chain(longer) {
                        found = (found.0 || *def, found.1 || *usage);
                    }
                }
                found == (true, true)
            }
            ContractKind::Env => {
                let (defs, reads): (Vec<&Hit>, Vec<&Hit>) =
                    hits.iter().partition(|h| h.role == Role::ConfigDef);
                if reads.is_empty() {
                    // Unread settings are ordinary; an unread environment variable is suspicious.
                    return !defs.iter().any(|h| self.sets_env(h)) || self.is_bound(key);
                }
                // `LAMP_URL: ${LAMP_URL}` on one line defines nothing new
                let pairs = defs
                    .iter()
                    .any(|d| reads.iter().any(|r| (&d.file, d.line) != (&r.file, r.line)));
                pairs
                    || self
                        .defined
                        .iter()
                        .any(|k| reads.iter().any(|r| binds_key(r, k)))
            }
            ContractKind::Di => hits
                .iter()
                .any(|h| self.indirection.declared_types.contains(&h.anchor)),
        }
    }
}

/// The other side exists, but outside this repo: a public API, the operating system, a database catalog, a library.
fn is_external(kind: ContractKind, hits: &[Hit], indirection: &IndirectionIndex) -> bool {
    match kind {
        ContractKind::Route => hits
            .iter()
            .all(|h| h.role == Role::Call && h.host.as_deref().is_some_and(is_public_host)),
        ContractKind::Topic => false,
        ContractKind::Table => hits
            .iter()
            .all(|h| h.role != Role::TableDef && is_system_table(&h.anchor)),
        ContractKind::Env => {
            let mut reads = hits
                .iter()
                .filter(|h| h.role == Role::ConfigRead)
                .peekable();
            is_well_known_env(&hits[0].anchor)
                || reads.peek().is_some()
                    && reads.all(|h| {
                        h.raw_anchor.starts_with("${{") || h.raw_anchor.starts_with(BUILT_IN_ENV)
                    })
        }
        ContractKind::Di => hits
            .iter()
            .all(|h| !indirection.declared_types.contains(&h.anchor)),
    }
}

fn is_system_table(name: &str) -> bool {
    let first = name.split('.').next().unwrap_or(name);
    matches!(
        first,
        "information_schema"
            | "pg_catalog"
            | "performance_schema"
            | "sqlite_master"
            | "sqlite_schema"
            | "sqlite_sequence"
    ) || first.starts_with("pg_")
}

/// Variables set by the OS, the shell, CI, a language runtime, or the platform.
fn is_well_known_env(key: &str) -> bool {
    const NAMES: &[&str] = &[
        "HOME",
        "PATH",
        "USER",
        "USERNAME",
        "USERPROFILE",
        "LOGNAME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "PWD",
        "OLDPWD",
        "SHELL",
        "LANG",
        "TZ",
        "TERM",
        "COLUMNS",
        "LINES",
        "HOSTNAME",
        "RANDOM",
        "SECONDS",
        "LINENO",
        "OSTYPE",
        "BASH_SOURCE",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "DISPLAY",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMFILES",
        "SYSTEMROOT",
        "NO_COLOR",
        "FORCE_COLOR",
        "CI",
        "NODE_ENV",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PYTHONPATH",
        "PYTHONUNBUFFERED",
        "PYTHONDONTWRITEBYTECODE",
        "VIRTUAL_ENV",
        "JAVA_HOME",
        "JAVA_OPTS",
        "JAVA_TOOL_OPTIONS",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
        "GOPATH",
        "GOROOT",
        "GOOS",
        "GOARCH",
        "CGO_ENABLED",
        "RUST_LOG",
        "RUST_BACKTRACE",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
        "SSH_AUTH_SOCK",
        "DEBIAN_FRONTEND",
    ];
    const PREFIXES: &[&str] = &[
        "GITHUB_",
        "RUNNER_",
        "KUBERNETES_",
        "XDG_",
        "LC_",
        "CARGO_",
        "npm_",
    ];
    // Proxy variables are also read in lower case.
    let upper = key.to_ascii_uppercase();
    NAMES.contains(&key)
        || upper.ends_with("_PROXY") && NAMES.contains(&upper.as_str())
        || PREFIXES.iter().any(|p| key.starts_with(p))
}

/// Well-known APIs that no repository serves itself: a call to them says nothing about an own route of the same path.
fn is_third_party_host(host: &str) -> bool {
    const DOMAINS: &[&str] = &[
        "github.com",
        "githubusercontent.com",
        "gitlab.com",
        "bitbucket.org",
        "atlassian.com",
        "googleapis.com",
        "google.com",
        "youtube.com",
        "facebook.com",
        "instagram.com",
        "whatsapp.com",
        "twitter.com",
        "x.com",
        "linkedin.com",
        "reddit.com",
        "slack.com",
        "discord.com",
        "telegram.org",
        "line.me",
        "stripe.com",
        "paypal.com",
        "openai.com",
        "anthropic.com",
        "twilio.com",
        "sendgrid.com",
        "mailgun.net",
        "microsoft.com",
        "microsoftonline.com",
        "cloudflare.com",
        "apple.com",
        "spotify.com",
        "notion.com",
        "shopify.com",
        "npmjs.org",
        "pypi.org",
        "docker.com",
        "docker.io",
        "sentry.io",
        "openstreetmap.org",
        "openweathermap.org",
        "wikipedia.org",
    ];
    let name = host.split(':').next().unwrap_or(host);
    DOMAINS.iter().any(|d| {
        name.strip_suffix(d)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// Top-level domains besides the two-letter ones. `users.default` and `users.lighting` are Kubernetes names.
const PUBLIC_TLDS: &[&str] = &[
    "com", "net", "org", "edu", "gov", "mil", "int", "info", "biz", "name", "pro", "app", "dev",
    "cloud", "tech", "online", "site", "store", "shop", "xyz", "blog", "live", "news", "media",
    "software", "systems", "services", "network", "digital", "agency", "global", "world", "today",
    "space", "website", "page", "link", "run", "tools", "health", "finance", "money", "bank",
    "games", "group", "team", "life", "studio", "design", "zone", "one", "top", "club", "email",
    "chat", "social", "video", "aero", "asia", "mobi", "travel", "jobs", "africa",
];

/// A host on the public internet: dotted, not private, and not a name reserved for internal use or examples.
pub(crate) fn is_public_host(host: &str) -> bool {
    let name = host
        .rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host, |(h, _)| h);
    if let Ok(ip) = name.parse::<std::net::Ipv4Addr>() {
        return !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified());
    }
    let labels: Vec<&str> = name.split('.').collect();
    let n = labels.len();
    // `*.googleapis.com` is public; `api.*` is not known
    if n < 2
        || labels[n - 2..]
            .iter()
            .any(|l| l.is_empty() || l.contains(|c: char| !(c.is_ascii_alphanumeric() || c == '-')))
    {
        return false;
    }
    let tld = labels[n - 1];
    let is_tld = tld.len() == 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
        || PUBLIC_TLDS.contains(&tld);
    let is_example = labels[n - 2] == "example" && matches!(tld, "com" | "org" | "net");
    is_tld && !is_example && !labels.contains(&"svc")
}

/// `tests/`, `__tests__/`, `src/test/`, `*_test.go`, `test_*.py`, `*.spec.ts`, `conftest.py`
pub fn is_test_path(path: &str) -> bool {
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    dirs.split('/')
        .any(|d| matches!(d, "tests" | "test" | "__tests__"))
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem.ends_with("_test") && matches!(ext, "go" | "py" | "rs")
        || ext == "py" && (stem.starts_with("test_") || stem == "conftest")
}

fn choose_display_anchor(kind: ContractKind, hits: &[Hit]) -> String {
    if kind == ContractKind::Table {
        // Prefer schema.table over bare table if present
        if let Some(h) = hits.iter().find(|h| h.anchor.contains('.')) {
            return h.anchor.clone();
        }
    }
    if kind == ContractKind::Env {
        // Prefer CONFIG_DEF original key casing if present
        if let Some(h) = hits.iter().find(|h| h.role == Role::ConfigDef) {
            return h.anchor.clone();
        }
    }
    hits.first().map(|h| h.anchor.clone()).unwrap_or_default()
}

fn dedup_and_sort_hits(hits: &mut Vec<Hit>) {
    hits.sort_by(|a, b| {
        a.role
            .cmp(&b.role)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.anchor.cmp(&b.anchor))
    });
    hits.dedup_by(|a, b| {
        let same = a.role == b.role
            && a.kind == b.kind
            && a.anchor == b.anchor
            && a.file == b.file
            && a.line == b.line;
        if same {
            merge_verbs(&mut b.verbs, &a.verbs);
        }
        same
    });
}

fn dedup_and_sort_unresolved(unresolved: &mut Vec<UnresolvedHit>) {
    unresolved.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.reason.cmp(&b.reason))
    });
    unresolved.dedup_by(|a, b| {
        let same = a.file == b.file
            && a.line == b.line
            && a.role_hint == b.role_hint
            && a.partial_anchor == b.partial_anchor;
        if same {
            merge_verbs(&mut b.verbs, &a.verbs);
        }
        same
    });
}

/// Two sites become one row: it answers the verbs of both, or any when one of them may.
fn merge_verbs(kept: &mut Vec<String>, other: &[String]) {
    if other.is_empty() {
        kept.clear();
    } else if !kept.is_empty() {
        kept.extend(other.iter().filter(|v| !kept.contains(v)).cloned().collect::<Vec<_>>());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_come_back_in_file_order() {
        for n in [0, 1, 32, 33, 131] {
            let file = |i: usize| SourceFile {
                abs_path: PathBuf::new(),
                display_path: i.to_string(),
                lang: Lang::Go,
            };
            let files: Vec<SourceFile> = (0..n).map(file).collect();
            let names = |group: &[SourceFile]| group.iter().map(|f| f.display_path.clone()).collect::<Vec<_>>();
            assert_eq!(scan_groups(&files, names).concat(), names(&files));
        }
    }

    #[test]
    fn a_call_index_leaves_out_no_match() {
        // every path of up to three of these, as a server and as a call
        let words = ["*", "**", "v*", "v1", "Lamps", "lamps", "list"];
        let mut routes = vec![String::new()];
        for _ in 0..3 {
            let longer = |r: &String| words.iter().map(|w| format!("{r}/{w}")).collect::<Vec<_>>();
            routes.extend(routes.clone().iter().flat_map(longer));
        }
        routes.sort();
        routes.dedup();
        let index = CallIndex::new(routes.iter().map(|r| r.as_str()));
        let mut skipped = 0;
        for route in routes.iter().chain(&["/a//b/lamps/*/list/".to_string(), "x/lamps".to_string()]) {
            let near = index.candidates(route);
            assert!(near.is_sorted_by(|a, b| a < b));
            skipped += routes.len() - near.len();
            let found = |all: &mut dyn Iterator<Item = usize>| {
                all.filter(|&i| partial_route_matches(route, &routes[i])).collect::<Vec<_>>()
            };
            assert_eq!(found(&mut near.into_iter()), found(&mut (0..routes.len())), "{route}");
        }
        assert!(skipped > routes.len());
    }
}
