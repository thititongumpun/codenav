use crate::extract::extract_file;
use crate::format::mask_secret_value;
use crate::indirection::IndirectionIndex;
use crate::model::{
    ContractKind, ContractSummary, ExtractedAnchor, FromResult, Hit, LsResult, Role, TraceResult,
    UnresolvedHit,
};
use crate::normalize::{
    anchors_match, extract_prefilter_needles, normalize_query, normalize_route, normalize_table,
    partial_route_matches, relaxed_config_key,
};
use crate::walker::{
    detect_lang, is_config_lang, read_text_file, walk_roots, NeedleMatcher, SourceFile,
};
use aho_corasick::AhoCorasick;
use regex::{Regex, RegexBuilder};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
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
    let files = walk_roots(roots);
    let indirection = IndirectionIndex::build(&files);
    trace_with_index_kind(query, explicit_kind, &files, &indirection)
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
        return trace_single_pass(query, &normalized, Some(kind), files, indirection);
    }

    let (normalized, inferred_kind) = normalize_query(query);
    let res = trace_single_pass(query, &normalized, inferred_kind, files, indirection);

    // If auto-inferred `Env` for an ALL_CAPS identifier yields 0 hits, retry with `kind = None`
    // so ALL_CAPS topics/tables like `ORDER_EVENTS` or `USER_ACCOUNTS` still match!
    if inferred_kind == Some(ContractKind::Env)
        && !trimmed.starts_with("${")
        && res.hits.is_empty()
    {
        let retry = trace_single_pass(query, trimmed, None, files, indirection);
        if !retry.hits.is_empty() || !retry.unresolved.is_empty() {
            return retry;
        }
    }

    res
}

fn trace_single_pass(
    query: &str,
    normalized: &str,
    query_kind: Option<ContractKind>,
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
    needles.sort();
    needles.dedup();

    let matcher = NeedleMatcher::new(&needles);

    // Dynamic topic sites (`topics = [variable]`) may not contain the literal topic name,
    // so also allow files containing dynamic topic markers when tracing non-route/non-env anchors.
    let check_dynamic_topics =
        !matches!(query_kind, Some(ContractKind::Route) | Some(ContractKind::Env));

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
                || (check_dynamic_topics && has_dynamic_topic_marker(&content));
            if !passes_prefilter {
                continue;
            }

            // Stage 2 extraction on candidate file
            let extracted = extract_file(sf, &content, indirection);

            for hit in extracted.hits {
                if anchors_match(normalized, query_kind, &hit.anchor, hit.kind) {
                    hits.push(hit);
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

    let (mut matched_hits, mut matched_unresolved) = if files.len() <= 32 {
        scan_chunk(files)
    } else {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(4);
        let chunk_size = files.len().div_ceil(threads);
        std::thread::scope(|s| {
            let handles: Vec<_> = files
                .chunks(chunk_size)
                .map(|chunk| s.spawn(move || scan_chunk(chunk)))
                .collect();
            let mut all_hits = Vec::new();
            let mut all_unres = Vec::new();
            for h in handles {
                if let Ok((hits, unres)) = h.join() {
                    all_hits.extend(hits);
                    all_unres.extend(unres);
                }
            }
            (all_hits, all_unres)
        })
    };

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
                entry.value == normalized
                    || entry.value.eq_ignore_ascii_case(normalized)
            };
            if val_matches {
                let display_val = mask_secret_value(&entry.key, &entry.value);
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
                    let is_exact = anchors_match(normalized, query_kind, &norm_val, ContractKind::Route);
                    let site_tag = format!("({}:{})", entry.file, entry.line);
                    let is_referenced = referenced_via_tags
                        .iter()
                        .any(|via| via.contains(&site_tag));
                    is_exact || is_referenced
                } else {
                    false
                }
            } else {
                entry.value == normalized
                    || entry.value.eq_ignore_ascii_case(normalized)
            };
            if val_matches {
                let anchor = entry.qualified.clone().unwrap_or_else(|| entry.name.clone());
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

    TraceResult {
        query: query.to_string(),
        normalized: normalized.to_string(),
        kind: effective_kind,
        hits: matched_hits,
        unresolved: matched_unresolved,
    }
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
                None => {
                    // Check if snippet mentions a meaningful segment of the route
                    let segs = crate::normalize::route_domain_segments(&q_route);
                    let snip_lower = unres.snippet.to_ascii_lowercase();
                    segs.iter().any(|seg| snip_lower.contains(seg.as_str()))
                }
            }
        }
        ContractKind::Topic => {
            if matches!(query_kind, Some(ContractKind::Route) | Some(ContractKind::Env)) {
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
        _ => false,
    }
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
        .ok_or_else(|| format!("failed to read UTF-8 file: {}", target_path.display()))?;

    let files = walk_roots(roots);
    let indirection = IndirectionIndex::build(&files);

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
    if picked.is_empty() {
        picked = file_ext
            .hits
            .iter()
            .filter(|h| h.line.abs_diff(target_line) <= 2)
            .collect();
    }

    let mut extracted = Vec::new();
    let mut seen_anchors: HashSet<(ContractKind, String)> = HashSet::new();
    let mut traces = Vec::new();

    for hit in picked {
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
            });
            traces.push(trace_with_index(&hit.anchor, &files, &indirection));
        }

        if hit.role == Role::ConfigDef {
            if let Some(entries) = indirection.config_by_key.get(&hit.anchor) {
                for e in entries {
                    if e.line == hit.line && !e.value.is_empty() && !e.value.contains("${") {
                        let (val_norm, val_kind) = normalize_query(&e.value);
                        let inferred_k = val_kind.unwrap_or(ContractKind::Topic);
                        if seen_anchors.insert((inferred_k, val_norm.clone())) {
                            let val_trace = trace_with_index(&e.value, &files, &indirection);
                            if val_trace.hits.len() > 1 {
                                extracted.push(ExtractedAnchor {
                                    kind: val_trace.kind.unwrap_or(inferred_k),
                                    anchor: val_trace.normalized.clone(),
                                    raw_anchor: e.value.clone(),
                                    role: Role::ConfigDef,
                                    via: Some(format!("value of {}", hit.anchor)),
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
    let files = walk_roots(roots);
    let indirection = IndirectionIndex::build(&files);

    let scan_chunk = |chunk: &[SourceFile]| -> (Vec<Hit>, Vec<UnresolvedHit>) {
        let mut hits = Vec::new();
        let mut unresolved = Vec::new();
        for sf in chunk {
            let Some(content) = read_text_file(&sf.abs_path) else {
                continue;
            };
            let ext = extract_file(sf, &content, &indirection);
            hits.extend(ext.hits);
            unresolved.extend(ext.unresolved);
        }
        (hits, unresolved)
    };

    let (mut all_hits, mut all_unresolved) = if files.len() <= 32 {
        scan_chunk(&files)
    } else {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(4);
        let chunk_size = files.len().div_ceil(threads);
        std::thread::scope(|s| {
            let handles: Vec<_> = files
                .chunks(chunk_size)
                .map(|chunk| s.spawn(move || scan_chunk(chunk)))
                .collect();
            let mut hits = Vec::new();
            let mut unres = Vec::new();
            for h in handles {
                if let Ok((ch_hits, ch_unres)) = h.join() {
                    hits.extend(ch_hits);
                    unres.extend(ch_unres);
                }
            }
            (hits, unres)
        })
    };

    dedup_and_sort_hits(&mut all_hits);
    dedup_and_sort_unresolved(&mut all_unresolved);

    if let Some(kf) = kind_filter {
        all_hits.retain(|h| h.kind == kf);
        all_unresolved.retain(|u| u.kind == kf);
    }

    // Group hits by (kind, canonical_key)
    let mut groups: BTreeMap<(ContractKind, String), Vec<Hit>> = BTreeMap::new();
    for hit in all_hits {
        let group_key = match hit.kind {
            ContractKind::Env => relaxed_config_key(&hit.anchor),
            ContractKind::Table => hit.anchor.rsplit('.').next().unwrap_or(&hit.anchor).to_string(),
            _ => hit.anchor.clone(),
        };
        groups.entry((hit.kind, group_key)).or_default().push(hit);
    }

    let mut contracts = Vec::new();
    for ((kind, _group_key), mut hits) in groups {
        // Choose best display anchor (prefer schema-qualified table or original casing)
        let display_anchor = choose_display_anchor(kind, &hits);

        let mut roles: BTreeMap<String, usize> = BTreeMap::new();
        for h in &hits {
            *roles.entry(h.role.as_tag().to_string()).or_insert(0) += 1;
        }
        let orphan = is_orphan(kind, &hits);
        dedup_and_sort_hits(&mut hits);

        contracts.push(ContractSummary {
            kind,
            anchor: display_anchor,
            roles,
            orphan,
            hits,
        });
    }

    contracts.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.anchor.cmp(&b.anchor)));

    LsResult {
        contracts,
        unresolved: all_unresolved,
    }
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
    hits.first()
        .map(|h| h.anchor.clone())
        .unwrap_or_default()
}

fn is_orphan(kind: ContractKind, hits: &[Hit]) -> bool {
    let has = |r: Role| hits.iter().any(|h| h.role == r);
    match kind {
        ContractKind::Route => !(has(Role::Serve) && has(Role::Call)),
        ContractKind::Topic => !((has(Role::Produce) || has(Role::Cdc)) && has(Role::Consume)),
        ContractKind::Table => !(has(Role::TableDef) && (has(Role::Query) || has(Role::Cdc))),
        ContractKind::Env => !(has(Role::ConfigDef) && has(Role::ConfigRead)),
        ContractKind::Di => hits.len() < 2,
    }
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
        a.role == b.role && a.kind == b.kind && a.anchor == b.anchor && a.file == b.file && a.line == b.line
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
        a.file == b.file && a.line == b.line && a.role_hint == b.role_hint && a.partial_anchor == b.partial_anchor
    });
}
