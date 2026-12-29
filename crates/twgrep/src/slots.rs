use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde::Serialize;

use crate::variants::{valid_boundaries, VariantPattern};

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub file: String,
    pub line: usize,
    pub feature: String,
    pub matched_text: String,
    pub pattern: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReferenceExample {
    pub feature: String,
    pub file: String,
    pub line: usize,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Slot {
    pub id: String,
    pub normalized_path: String,
    pub layer: String,
    pub ref_count: usize,
    pub is_consensus: bool,
    pub target_present: bool,
    pub status: String,
    pub evidence: BTreeMap<String, Vec<Hit>>,
    pub reference_examples: Vec<ReferenceExample>,
}

/// Normalize a relative path by replacing boundary-valid matched feature token variants with
/// `<FEATURE>`, and normalizing SQL migration prefixes like `V101__` to `V*__`.
#[cfg(test)]
pub fn normalize_path(rel_path: &str, patterns: &[VariantPattern]) -> String {
    let sorted = sort_patterns_longest_first(patterns);
    normalize_path_sorted(rel_path, &sorted)
}

fn sort_patterns_longest_first(patterns: &[VariantPattern]) -> Vec<&VariantPattern> {
    let mut sorted: Vec<&VariantPattern> = patterns
        .iter()
        .filter(|vp| vp.pattern.len() >= 4)
        .collect();
    sorted.sort_by(|a, b| {
        b.pattern
            .len()
            .cmp(&a.pattern.len())
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    sorted
}

fn normalize_path_sorted(rel_path: &str, sorted_patterns: &[&VariantPattern]) -> String {
    let normalized = rel_path.replace('\\', "/");
    let bytes = normalized.as_bytes();

    // Find non-overlapping boundary-valid spans on the original string (longest first)
    // so e.g. `orders.refunded` replaces before `refund` and `amarin` never corrupts `amarintv`.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut occupied = vec![false; bytes.len()];

    for vp in sorted_patterns {
        let pat_len = vp.pattern.len();
        if pat_len > bytes.len() {
            continue;
        }
        let mut search_from = 0usize;
        while let Some(rel_pos) = normalized[search_from..].find(vp.pattern.as_str()) {
            let start = search_from + rel_pos;
            let end = start + pat_len;
            search_from = start + 1;
            while search_from < bytes.len() && !normalized.is_char_boundary(search_from) {
                search_from += 1;
            }
            if occupied[start..end].iter().any(|&used| used) {
                continue;
            }
            if !valid_boundaries(bytes, start, end, vp.kind) {
                continue;
            }
            for flag in &mut occupied[start..end] {
                *flag = true;
            }
            spans.push((start, end));
        }
    }

    let mut out = if spans.is_empty() {
        normalized
    } else {
        spans.sort_by_key(|&(start, _)| start);
        let mut rebuilt = String::with_capacity(normalized.len());
        let mut cursor = 0usize;
        for (start, end) in spans {
            rebuilt.push_str(&normalized[cursor..start]);
            rebuilt.push_str("<FEATURE>");
            cursor = end;
        }
        rebuilt.push_str(&normalized[cursor..]);
        rebuilt
    };

    // Collapse duplicate placeholders like `<FEATURE><FEATURE>` if any
    while out.contains("<FEATURE><FEATURE>") {
        out = out.replace("<FEATURE><FEATURE>", "<FEATURE>");
    }

    // Normalize Flyway/Liquibase-style version prefixes in migration filenames
    let parts: Vec<&str> = out.split('/').collect();
    if let Some(last) = parts.last() {
        if last.contains("<FEATURE>") && last.ends_with(".sql") {
            let new_last = normalize_migration_prefix(last);
            if new_last != *last {
                let mut rebuilt = parts[..parts.len() - 1].to_vec();
                rebuilt.push(&new_last);
                return rebuilt.join("/");
            }
        }
    }

    out
}

fn normalize_migration_prefix(filename: &str) -> String {
    let bytes = filename.as_bytes();
    // V123__foo.sql
    if bytes.first() == Some(&b'V') {
        let mut i = 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.' || bytes[i] == b'_') {
            if i + 1 < bytes.len() && bytes[i] == b'_' && bytes[i + 1] == b'_' {
                return format!("V*__{}", &filename[i + 2..]);
            }
            i += 1;
        }
    }
    // 20240101_foo.sql
    let mut digits = 0;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits >= 4 && digits < bytes.len() && (bytes[digits] == b'_' || bytes[digits] == b'-') {
        return format!("*{}", &filename[digits..]);
    }
    filename.to_string()
}

/// Infer architectural layer / role from a file path.
pub fn infer_layer(rel_path: &str) -> &'static str {
    let lower = rel_path.to_ascii_lowercase();
    let filename = Path::new(&lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&lower);

    if filename.starts_with("test_")
        || filename.contains("_test.")
        || filename.contains(".test.")
        || filename.contains(".spec.")
        || filename.contains("test.")
        || lower.contains("/test/")
        || lower.contains("/tests/")
        || lower.contains("__tests__")
    {
        return "test";
    }
    if lower.ends_with(".sql") || lower.contains("migration") || lower.contains("/db/") {
        return "db";
    }
    if lower.ends_with(".yml")
        || lower.ends_with(".yaml")
        || lower.ends_with(".json")
        || lower.ends_with(".jsonc")
        || lower.ends_with(".toml")
        || lower.contains("/config/")
    {
        return "config";
    }
    if filename.contains("guard") || filename.contains("permission") || filename.contains("auth") || filename.contains("policy") {
        return "guard";
    }
    if filename.contains("producer") || filename.contains("publisher") || filename.contains("kafka") || filename.contains("event") || filename.contains("consumer") || filename.contains("listener") {
        return "messaging";
    }
    if filename.contains("controller") || filename.contains("route") || filename.contains("endpoint") || filename.contains("resolver") || filename.contains("handler") {
        return "api";
    }
    if filename.contains("repo") || filename.contains("dao") || filename.contains("store") || filename.contains("entity") || filename.contains("model") {
        return "data";
    }
    if filename.contains("service") || filename.contains("usecase") || filename.contains("manager") {
        return "service";
    }
    if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.contains("/web")
        || lower.contains("/ui")
        || lower.contains("/apps/")
    {
        return "web";
    }
    if lower.ends_with(".go") {
        return "go-svc";
    }
    if lower.ends_with(".py") {
        return "py-svc";
    }
    if lower.ends_with(".rs") {
        return "rust-svc";
    }
    "code"
}

/// Produce a stable, compact human-readable slot ID from `(normalized_path, layer)`.
pub fn make_slot_id(normalized_path: &str) -> String {
    let parts: Vec<&str> = normalized_path.split('/').collect();
    if parts.len() <= 2 {
        normalized_path.to_string()
    } else {
        // Keep top service/module folder (skipping leading `services`/`apps` if present) + filename
        let file = parts[parts.len() - 1];
        let scope = if (parts[0] == "services" || parts[0] == "apps" || parts[0] == "packages") && parts.len() >= 3 {
            parts[1]
        } else {
            parts[0]
        };
        format!("{scope}/{file}")
    }
}

/// Build the Parity Matrix slots from collected raw hits.
pub fn build_slots(
    hits: Vec<Hit>,
    refs: &[String],
    target: &str,
    patterns: &[VariantPattern],
) -> Vec<Slot> {
    let ref_set: BTreeSet<&str> = refs.iter().map(String::as_str).collect();
    let sorted_patterns = sort_patterns_longest_first(patterns);
    let mut norm_cache: HashMap<String, (String, String)> = HashMap::new();
    let mut grouped: BTreeMap<(String, String), BTreeMap<String, Vec<Hit>>> = BTreeMap::new();

    for hit in hits {
        let (norm_path, layer) = norm_cache
            .entry(hit.file.clone())
            .or_insert_with(|| {
                let np = normalize_path_sorted(&hit.file, &sorted_patterns);
                let l = infer_layer(&np).to_string();
                (np, l)
            })
            .clone();
        grouped
            .entry((norm_path, layer))
            .or_default()
            .entry(hit.feature.clone())
            .or_default()
            .push(hit);
    }

    // Disambiguate slot IDs if two different normalized paths share the same short ID
    let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (norm_path, _) in grouped.keys() {
        *id_counts.entry(make_slot_id(norm_path)).or_insert(0) += 1;
    }

    let mut slots: Vec<Slot> = grouped
        .into_iter()
        .map(|((norm_path, layer), mut evidence)| {
            // Sort hits inside each feature deterministically by file, line
            for vec in evidence.values_mut() {
                vec.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
            }

            let ref_count = refs
                .iter()
                .filter(|r| evidence.contains_key(r.as_str()))
                .count();
            let target_present = evidence.contains_key(target);
            let min_consensus = 2.min(refs.len().max(1));
            let is_consensus = ref_count >= min_consensus;

            let mut reference_examples = Vec::new();
            for r in refs {
                if let Some(first) = evidence.get(r).and_then(|v| v.first()) {
                    if ref_set.contains(r.as_str()) {
                        reference_examples.push(ReferenceExample {
                            feature: r.clone(),
                            file: first.file.clone(),
                            line: first.line,
                            snippet: first.snippet.clone(),
                        });
                    }
                }
            }

            let base_id = make_slot_id(&norm_path);
            let id = if id_counts.get(&base_id).copied().unwrap_or(0) > 1 {
                norm_path.clone()
            } else {
                base_id
            };

            let status = if target_present {
                "present".to_string()
            } else if is_consensus {
                "missing_evidence".to_string()
            } else {
                "not_applicable".to_string()
            };

            Slot {
                id,
                normalized_path: norm_path,
                layer,
                ref_count,
                is_consensus,
                target_present,
                status,
                evidence,
                reference_examples,
            }
        })
        .collect();

    // Sort: missing consensus evidence first, then present consensus, then others
    slots.sort_by(|a, b| {
        let rank = |s: &Slot| match (s.is_consensus, s.target_present) {
            (true, false) => 0,
            (true, true) => 1,
            (false, false) => 2,
            (false, true) => 3,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| b.ref_count.cmp(&a.ref_count))
            .then_with(|| a.layer.cmp(&b.layer))
            .then_with(|| a.normalized_path.cmp(&b.normalized_path))
    });

    slots
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variants::expand_feature;

    #[test]
    fn normalizes_feature_paths_and_migrations() {
        let mut pats = Vec::new();
        pats.extend(expand_feature("CreateOrder"));
        pats.extend(expand_feature("CancelOrder"));
        pats.sort_by(|a, b| b.pattern.len().cmp(&a.pattern.len()));

        assert_eq!(
            normalize_path("services/order/CreateOrderHandler.java", &pats),
            "services/order/<FEATURE>Handler.java"
        );
        assert_eq!(
            normalize_path("services/order/CancelOrderHandler.java", &pats),
            "services/order/<FEATURE>Handler.java"
        );
        assert_eq!(
            normalize_path("db/migrations/V101__create_order.sql", &pats),
            "db/migrations/V*__<FEATURE>.sql"
        );
        assert_eq!(
            normalize_path("db/migrations/V102__cancel_order.sql", &pats),
            "db/migrations/V*__<FEATURE>.sql"
        );
    }

    #[test]
    fn infers_architectural_layers() {
        assert_eq!(infer_layer("services/order-kotlin/src/OrderController.kt"), "api");
        assert_eq!(infer_layer("services/order-java/src/OrderService.java"), "service");
        assert_eq!(infer_layer("services/order-java/src/OrderPermissionGuard.java"), "guard");
        assert_eq!(infer_layer("services/order-java/src/OrderKafkaProducer.java"), "messaging");
        assert_eq!(infer_layer("services/analytics-py/tests/test_orders_e2e.py"), "test");
        assert_eq!(infer_layer("apps/web-ts/src/orders.ts"), "web");
        assert_eq!(infer_layer("services/fulfillment-go/orders.go"), "go-svc");
        assert_eq!(infer_layer("db/V10__create_order.sql"), "db");
        assert_eq!(infer_layer("config/topics.yml"), "config");
        assert_eq!(infer_layer("config/settings.toml"), "config");
        assert_eq!(infer_layer("src/app.js"), "web");
    }

    #[test]
    fn normalize_path_respects_token_boundaries() {
        let pats = expand_feature("amarin");
        assert_eq!(
            normalize_path("apps/web/amarintv.ts", &pats),
            "apps/web/amarintv.ts"
        );
        assert_eq!(
            normalize_path("apps/web/myamarin.ts", &pats),
            "apps/web/myamarin.ts"
        );
        assert_eq!(
            normalize_path("apps/web/amarin.ts", &pats),
            "apps/web/<FEATURE>.ts"
        );
        assert_eq!(
            normalize_path("apps/web/amarin-handler.ts", &pats),
            "apps/web/<FEATURE>-handler.ts"
        );
        assert_eq!(
            normalize_path("apps/web/amarinHandler.ts", &pats),
            "apps/web/<FEATURE>Handler.ts"
        );
    }
}
