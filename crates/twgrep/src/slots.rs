use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;

use crate::variants::{expand_feature, split_words, Match, Matcher, VariantPattern, SHORT_NAME};

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub file: String,
    pub line: usize,
    pub feature: String,
    pub matched_text: String,
    pub pattern: String,
    pub snippet: String,
    /// The file path names the feature and its content does not; `line` is then 1.
    pub path_match: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReferenceExample {
    pub feature: String,
    pub file: String,
    pub line: usize,
    pub snippet: String,
    pub path_match: bool,
}

impl ReferenceExample {
    /// `file:line`, or just the file when only its path matched.
    pub fn location(&self, file: &str) -> String {
        if self.path_match {
            file.to_string()
        } else {
            format!("{file}:{}", self.line)
        }
    }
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
    /// Where the target is mentioned in another feature's file of this slot (`file:line`). That is
    /// no evidence of a file of its own, but worth a look before calling the slot missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentioned_in: Option<String>,
    pub evidence: BTreeMap<String, Vec<Hit>>,
    pub reference_examples: Vec<ReferenceExample>,
}

#[cfg(test)]
pub fn normalize_path(rel_path: &str, patterns: &[VariantPattern]) -> String {
    feature_path(rel_path, &Matcher::new(patterns).unwrap()).0
}

/// Replace feature names in a relative path with `<FEATURE>` and version prefixes with `*`
/// (`V101__` to `V*__`). Also returns the features the file belongs to: those named by the
/// innermost placeholder, so `order/user.ts` belongs to User and not to Order.
pub fn feature_path<'m>(rel_path: &str, matcher: &'m Matcher) -> (String, Vec<Match<'m>>) {
    let normalized = rel_path.replace('\\', "/");
    let bytes = normalized.as_bytes();

    // Longest names first, so `orders.refunded` is replaced before `refund`.
    let mut matches = matcher.matches(bytes);
    // `.ts` is the type of the file, not a feature called TS.
    let ext = normalized.rfind('.').unwrap_or(bytes.len());
    matches.retain(|m| m.start < ext || m.end - m.start >= SHORT_NAME);
    matches.sort_by_key(|m| (std::cmp::Reverse(m.end - m.start), m.start));
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for m in &matches {
        if spans.iter().all(|&(start, end)| m.end <= start || end <= m.start) {
            spans.push((m.start, m.end));
        }
    }
    let innermost = spans.iter().max().copied();
    matches.retain(|m| Some((m.start, m.end)) == innermost);
    matches.dedup_by(|a, b| a.variant.feature == b.variant.feature);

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

    // Numbered migrations: `001_create_order.sql`, `20240101_create_order/migration.sql`
    let out = out
        .split('/')
        .map(|part| {
            if part.contains("<FEATURE>") {
                normalize_migration_prefix(part)
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/");

    (out, matches)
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
    // 20240101_foo.sql, 001_foo.sql, 1700000000000-Foo.ts, 2024-01-02-120000_foo
    let mut number_end = 0;
    let mut i = 0;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if matches!(bytes.get(i), Some(b'_' | b'-')) {
            number_end = i;
            i += 1;
        }
    }
    if number_end > 0 {
        return format!("*{}", &filename[number_end..]);
    }
    filename.to_string()
}

/// Infer architectural layer / role from a file path. Roles come from whole words, so
/// `report` is not a `repo` and `author` is not `auth`.
pub fn infer_layer(rel_path: &str) -> &'static str {
    let lower = rel_path.to_ascii_lowercase();
    let filename = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let words = split_words(stem);
    let in_dir = |names: &[&str]| lower.split('/').rev().skip(1).any(|dir| names.contains(&dir));
    // Words may be compounds without a word break, like Go's `orderhandler.go`.
    let has = |roles: &[&str]| {
        words.iter().any(|word| {
            let lookalike = ["identity", "prevent", "restore"].contains(&word.as_str())
                || ["report", "reposit", "storefront", "eventual", "guardian"]
                    .iter()
                    .any(|w| word.starts_with(w) && !word.starts_with("repositor"))
                || (word.starts_with("author") && !word.starts_with("authori"));
            let singular = word.strip_suffix('s').unwrap_or(word);
            !lookalike && roles.iter().any(|r| word.starts_with(r) || singular.ends_with(r))
        })
    };
    let is_test = |word: Option<&String>| {
        word.is_some_and(|w| ["test", "tests", "conftest", "unittest", "unittests"].contains(&w.as_str()))
    };

    if is_test(words.first())
        || is_test(words.last())
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || in_dir(&["test", "tests", "__tests__"])
    {
        return "test";
    }
    if lower.ends_with(".sql")
        || in_dir(&["db"])
        || split_words(rel_path).iter().any(|w| w == "migration" || w == "migrations")
    {
        return "db";
    }
    if lower.ends_with(".yml")
        || lower.ends_with(".yaml")
        || lower.ends_with(".json")
        || lower.ends_with(".jsonc")
        || lower.ends_with(".toml")
        || in_dir(&["config"])
    {
        return "config";
    }
    if has(&["guard", "permission", "auth", "oauth", "policy", "policie"]) {
        return "guard";
    }
    if has(&["producer", "publisher", "kafka", "event", "consumer", "listener"]) {
        return "messaging";
    }
    if has(&["controller", "route", "router", "endpoint", "resolver", "handler"]) {
        return "api";
    }
    if has(&["repo", "repository", "repositorie", "dao", "store", "entity", "entitie", "model"]) {
        return "data";
    }
    if has(&["service", "usecase", "manager"]) || words.windows(2).any(|w| w == ["use", "case"]) {
        return "service";
    }
    if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.contains("/apps/")
        || lower.split('/').rev().skip(1).any(|dir| {
            dir == "webapp" || split_words(dir).iter().any(|w| w == "web" || w == "ui")
        })
    {
        return "web";
    }
    // Only the file's own folder: `services/tiles/main.go` is a service root, not a layer.
    match lower.rsplit('/').nth(1).unwrap_or("") {
        "model" | "models" | "entity" | "entities" | "repository" | "repositories" | "repo" | "repos" | "dao" => return "data",
        "service" | "services" | "usecase" | "usecases" => return "service",
        "controller" | "controllers" | "route" | "routes" | "router" | "routers" | "handler" | "handlers"
        | "endpoint" | "endpoints" | "resolver" | "resolvers" => return "api",
        _ => {}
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
    if parts.len() <= 2 || parts[1..parts.len() - 1].iter().any(|dir| dir.contains("<FEATURE>")) {
        // Dropping the feature folder would leave an id that looks like a real file.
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

/// Matcher for the names without the words that all of them start with: `FetchTile` and
/// `FetchBrush` often live in `tile.py` and `brush.py`.
fn noun_matcher(refs: &[String], target: &str) -> Option<Matcher> {
    let names: Vec<&str> = refs.iter().map(String::as_str).chain([target]).collect();
    let words: Vec<Vec<String>> = names.iter().map(|n| split_words(n)).collect();
    let shortest = words.iter().map(Vec::len).min()?;
    let shared = (0..shortest).take_while(|&i| words.iter().all(|w| w[i] == words[0][i])).count();
    if shared == 0 || shared == shortest {
        return None;
    }
    let mut patterns = Vec::new();
    for (name, words) in names.iter().zip(&words) {
        for noun in expand_feature(&words[shared..].join("_")) {
            patterns.push(VariantPattern { feature: name.to_string(), ..noun });
        }
    }
    Matcher::new(&patterns).ok()
}

/// Build the Parity Matrix slots from collected raw hits. Where each feature has its own file,
/// a mention of another feature inside that file is left out: it does not show that the other
/// feature has a file of its own.
pub fn build_slots(
    hits: Vec<Hit>,
    refs: &[String],
    target: &str,
    patterns: &[VariantPattern],
) -> Vec<Slot> {
    let ref_set: BTreeSet<&str> = refs.iter().map(String::as_str).collect();
    let matcher = Matcher::new(patterns).expect("the scan built the same automaton");
    let mut paths: HashMap<String, (String, Vec<Match>)> = HashMap::new();
    let mut slot_owners: HashMap<String, BTreeSet<&str>> = HashMap::new();
    let mut mixed_files: BTreeSet<String> = BTreeSet::new();
    let nouns = noun_matcher(refs, target);
    let mut features_in: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    if nouns.is_some() {
        for hit in &hits {
            features_in.entry(&hit.file).or_default().insert(&hit.feature);
        }
    }
    let mut noun_files: BTreeSet<&str> = BTreeSet::new();
    for hit in &hits {
        let (slot, owners) = paths.entry(hit.file.clone()).or_insert_with(|| {
            let by_name = feature_path(&hit.file, &matcher);
            // A noun in the path counts only where the file uses that one feature by its full name.
            let Some(nouns) = nouns.as_ref().filter(|_| by_name.1.is_empty() && features_in[hit.file.as_str()].len() == 1) else {
                return by_name;
            };
            let by_noun = feature_path(&hit.file, nouns);
            if !owned_by(&by_noun.1, &hit.feature) {
                return by_name;
            }
            noun_files.insert(&hit.file);
            by_noun
        });
        let slot_owners = slot_owners.entry(slot.clone()).or_default();
        slot_owners.extend(owners.iter().map(|m| m.variant.feature.as_str()));
        if !owners.is_empty() && !owned_by(owners, &hit.feature) {
            mixed_files.insert(hit.file.clone());
        }
    }

    // Without a sibling the noun says nothing, so the file keeps its real path.
    for file in noun_files {
        if slot_owners[&paths[file].0].len() == 1 {
            paths.insert(file.to_string(), (file.to_string(), Vec::new()));
        }
    }

    let mut grouped: BTreeMap<String, BTreeMap<String, Vec<Hit>>> = BTreeMap::new();
    let mut mentioned: BTreeMap<String, String> = BTreeMap::new();
    for hit in hits {
        let (slot, owners) = &paths[&hit.file];
        let norm_path = if !mixed_files.contains(&hit.file) {
            slot
        } else if slot_owners[slot].len() == 1 && !named_after_one_feature(&hit.file, &matcher) {
            // `order/permissions.ts` with no sibling is a shared file that happens to sit in
            // one feature's folder, so compare its content under its real path. A file that is
            // itself named after the feature (`order/OrderDialog.ts`) is not shared.
            &hit.file
        } else if owned_by(owners, &hit.feature) {
            slot
        } else {
            if hit.feature == target {
                let place = || format!("{}:{}", hit.file, hit.line);
                mentioned.entry(slot.clone()).or_insert_with(place);
            }
            continue;
        };
        if !grouped.contains_key(norm_path) {
            grouped.insert(norm_path.clone(), BTreeMap::new());
        }
        let by_feature = grouped.get_mut(norm_path).expect("inserted above");
        match by_feature.get_mut(&hit.feature) {
            Some(list) => list.push(hit),
            None => {
                by_feature.insert(hit.feature.clone(), vec![hit]);
            }
        }
    }

    // Disambiguate slot IDs if two different normalized paths share the same short ID
    let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
    for norm_path in grouped.keys() {
        *id_counts.entry(make_slot_id(norm_path)).or_insert(0) += 1;
    }

    let mut slots: Vec<Slot> = grouped
        .into_iter()
        .map(|(norm_path, mut evidence)| {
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
                            path_match: first.path_match,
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
                layer: infer_layer(&norm_path).to_string(),
                mentioned_in: mentioned.remove(&norm_path).filter(|_| !target_present),
                normalized_path: norm_path,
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
            // A file each feature has its own copy of is stronger evidence than a shared file.
            .then_with(|| b.normalized_path.contains("<FEATURE>").cmp(&a.normalized_path.contains("<FEATURE>")))
            .then_with(|| b.ref_count.cmp(&a.ref_count))
            .then_with(|| a.layer.cmp(&b.layer))
            .then_with(|| a.normalized_path.cmp(&b.normalized_path))
    });

    slots
}

/// `CartOrderJoin.ts` is shared by both. The extension does not count: `formats.json` is no file
/// of a feature called Json.
fn named_after_one_feature(file: &str, matcher: &Matcher) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let features: BTreeSet<&str> = matcher.matches(stem.as_bytes()).iter().map(|m| m.variant.feature.as_str()).collect();
    features.len() == 1
}

fn owned_by(owners: &[Match], feature: &str) -> bool {
    owners.iter().any(|m| m.variant.feature == feature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_feature_paths_and_migrations() {
        let mut pats = Vec::new();
        pats.extend(expand_feature("CreateOrder"));
        pats.extend(expand_feature("CancelOrder"));
        pats.sort_by_key(|b| std::cmp::Reverse(b.pattern.len()));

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
    fn layers_come_from_whole_words_not_substrings() {
        for (path, layer) in [
            ("src/report.service.ts", "service"),
            ("src/author.ts", "web"),
            ("src/latest.ts", "web"),
            ("src/identity.go", "go-svc"),
            ("src/prevent.ts", "web"),
            ("services/webhooks/main.go", "go-svc"),
            ("tests/orders.py", "test"),
            ("db/seed.py", "db"),
            // Names that already worked, including lowercase compounds.
            ("src/routes.ts", "api"),
            ("src/UserRepository.java", "data"),
            ("src/userRepositories.kt", "data"),
            ("src/OrderDAOImpl.java", "data"),
            ("src/OrderEntity.java", "data"),
            ("src/CreateOrderUseCase.kt", "service"),
            ("src/orderhandler.go", "api"),
            ("src/orderrepo.go", "data"),
            ("src/eventbus.go", "messaging"),
            ("src/authmiddleware.go", "guard"),
            ("src/oauth2.py", "guard"),
            ("src/authorization.py", "guard"),
            ("src/policies.py", "guard"),
            ("src/OrderTest.java", "test"),
            ("src/order.test.ts", "test"),
            ("src/order.spec.ts", "test"),
            ("src/conftest.py", "test"),
            ("src/test/java/Order.java", "test"),
            ("apps/web-ts/src/main.go", "web"),
            // The folder of the file decides when its name says nothing.
            ("app/models/tile.py", "data"),
            ("app/services/tile.py", "service"),
            ("internal/repository/tile.go", "data"),
            ("app/routers/tile.py", "api"),
            ("internal/handler/tile.go", "api"),
            ("internal/usecase/tile.go", "service"),
            ("app/routes/tile.py", "api"),
            ("internal/repo/tile.go", "data"),
            ("src/controllers/tile.ts", "web"),
            ("app/services/tile_test.py", "test"),
            ("app/services/tile_model.py", "data"),
            ("app/helpers/tile.py", "py-svc"),
            ("services/tiles/main.py", "py-svc"),
            ("order-service/main.go", "go-svc"),
            ("app/remodels/tile.py", "py-svc"),
        ] {
            assert_eq!(infer_layer(path), layer, "{path}");
        }
    }

    #[test]
    fn normalize_path_respects_token_boundaries() {
        let pats = expand_feature("ledger");
        assert_eq!(
            normalize_path("apps/web/ledgertv.ts", &pats),
            "apps/web/ledgertv.ts"
        );
        assert_eq!(
            normalize_path("apps/web/myledger.ts", &pats),
            "apps/web/myledger.ts"
        );
        assert_eq!(
            normalize_path("apps/web/ledger.ts", &pats),
            "apps/web/<FEATURE>.ts"
        );
        assert_eq!(
            normalize_path("apps/web/ledger-handler.ts", &pats),
            "apps/web/<FEATURE>-handler.ts"
        );
        assert_eq!(
            normalize_path("apps/web/ledgerHandler.ts", &pats),
            "apps/web/<FEATURE>Handler.ts"
        );
    }
}
