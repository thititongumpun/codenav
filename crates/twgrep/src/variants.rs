use std::collections::{BTreeMap, BTreeSet};

use aho_corasick::AhoCorasick;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VariantPattern {
    pub feature: String,
    pub pattern: String,
    pub kind: PatternKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PatternKind {
    PascalOrCamel,
    Delimited,
}

/// Names with fewer letters are common inside other text, so they match by stricter rules.
pub const SHORT_NAME: usize = 4;

/// Split a feature name from PascalCase, camelCase, snake_case, kebab-case,
/// SCREAMING_SNAKE, or dot-case into lowercase words.
pub fn split_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();

    for i in 0..chars.len() {
        let ch = chars[i];
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            continue;
        }
        if ch.is_ascii_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_is_lower = chars
                .get(i + 1)
                .map(|c| c.is_ascii_lowercase())
                .unwrap_or(false);
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_is_lower) {
                words.push(cur.to_ascii_lowercase());
                cur.clear();
            }
        }
        cur.push(ch);
    }

    if !cur.is_empty() {
        words.push(cur.to_ascii_lowercase());
    }
    words
}

/// Generate smart stem/inflection variants for a single lowercase word.
fn word_forms(word: &str) -> Vec<String> {
    let mut forms = BTreeSet::new();
    forms.insert(word.to_string());
    forms.extend(pluralize_simple(word));
    forms.extend(singularize_simple(word));

    let table: &[&[&str]] = &[
        &["create", "created"],
        &["cancel", "cancelled", "canceled"],
        &["refund", "refunded"],
        &["return", "returned"],
        &["update", "updated"],
        &["delete", "deleted"],
        &["submit", "submitted"],
        &["approve", "approved"],
        &["reject", "rejected"],
        &["ship", "shipped"],
        &["fulfill", "fulfilled"],
        &["process", "processed"],
        &["pay", "paid"],
        &["reserve", "reserved"],
        &["release", "released"],
        &["expire", "expired"],
        &["void", "voided"],
        &["capture", "captured"],
        &["settle", "settled"],
        &["order", "orders"],
        &["item", "items"],
        &["invoice", "invoices"],
        &["payment", "payments"],
        &["shipment", "shipments"],
        &["user", "users"],
        &["account", "accounts"],
        &["subscription", "subscriptions"],
    ];

    for group in table {
        if group.contains(&word) {
            for item in *group {
                forms.insert((*item).to_string());
            }
            return forms.into_iter().collect();
        }
    }

    // Simple fallback morphology for unlisted verbs/nouns
    if word.len() >= 4 {
        if let Some(stem) = word.strip_suffix("ed") {
            forms.insert(stem.to_string());
            if stem.len() >= 3 && !stem.ends_with('e') {
                forms.insert(format!("{stem}e"));
            }
        } else if word.ends_with('e') {
            forms.insert(format!("{word}d"));
        } else {
            forms.insert(format!("{word}ed"));
        }
    }

    forms.into_iter().collect()
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// Words whose `s` form is a different word, not a plural.
const NOT_PLURAL_PAIRS: &[(&str, &str)] = &[
    ("http", "https"),
    ("new", "news"),
    ("custom", "customs"),
    ("good", "goods"),
    ("saving", "savings"),
    ("mean", "means"),
];

const IRREGULAR_PLURALS: &[(&str, &str)] = &[("person", "people"), ("child", "children"), ("id", "ids")];

fn pluralize_simple(word: &str) -> Option<String> {
    if NOT_PLURAL_PAIRS.iter().any(|(base, _)| *base == word) {
        return None;
    }
    if let Some((_, plural)) = IRREGULAR_PLURALS.iter().find(|(one, _)| *one == word) {
        return Some(plural.to_string());
    }
    if ["ss", "us", "as"].iter().any(|e| word.ends_with(e)) {
        Some(format!("{word}es"))
    } else if word.ends_with('s') || word.len() < 3 {
        None
    } else if word.ends_with('y') && !matches!(word.chars().nth_back(1), Some('a' | 'e' | 'i' | 'o' | 'u')) {
        Some(format!("{}ies", &word[..word.len() - 1]))
    } else if word.ends_with('x') || word.ends_with("ch") || word.ends_with("sh") {
        Some(format!("{word}es"))
    } else {
        Some(format!("{word}s"))
    }
}

fn singularize_simple(word: &str) -> Vec<String> {
    if NOT_PLURAL_PAIRS.iter().any(|(_, with_s)| *with_s == word)
        || ["ss", "us", "is"].iter().any(|e| word.ends_with(e)) {
        return Vec::new();
    }
    if let Some((one, _)) = IRREGULAR_PLURALS.iter().find(|(_, plural)| *plural == word) {
        return vec![one.to_string()];
    }
    let mut forms = Vec::new();
    if let Some(stem) = word.strip_suffix("ies") {
        forms.push(format!("{stem}y"));
    }
    // `caches` -> `cache` but `addresses` -> `address`: keep both candidates.
    if ["ses", "xes", "ches", "shes"].iter().any(|e| word.ends_with(e)) {
        forms.push(word[..word.len() - 2].to_string());
    }
    if let Some(stem) = word.strip_suffix('s') {
        forms.push(stem.to_string());
    }
    forms.retain(|f| f.len() >= 3);
    forms
}

fn emit_casing_variants(words: &[String], feature: &str, out: &mut BTreeSet<(String, PatternKind)>) {
    if words.is_empty() {
        return;
    }

    // PascalCase
    let pascal: String = words.iter().map(|w| capitalize(w)).collect();
    if pascal.len() >= 4 {
        out.insert((pascal, PatternKind::PascalOrCamel));
    }

    // camelCase
    let mut camel = words[0].clone();
    for w in &words[1..] {
        camel.push_str(&capitalize(w));
    }
    if camel.len() >= 4 {
        out.insert((camel, PatternKind::PascalOrCamel));
    }

    // snake_case
    let snake = words.join("_");
    if snake.len() >= 4 {
        out.insert((snake, PatternKind::Delimited));
    }

    // kebab-case
    let kebab = words.join("-");
    if kebab.len() >= 4 {
        out.insert((kebab, PatternKind::Delimited));
    }

    // SCREAMING_SNAKE
    let screaming = words
        .iter()
        .map(|w| w.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join("_");
    if screaming.len() >= 4 {
        out.insert((screaming, PatternKind::Delimited));
    }

    // dot.case
    let dot = words.join(".");
    if dot.len() >= 4 {
        out.insert((dot, PatternKind::Delimited));
    }

    let _ = feature;
}

/// Expand a feature name (e.g. `RefundOrder`) into lexical naming variants
/// across casing conventions plus verb/noun stem alignments (e.g. `orders.refunded`).
pub fn expand_feature(feature: &str) -> Vec<VariantPattern> {
    let words = split_words(feature);
    let mut set = BTreeSet::new();

    let letters: usize = words.iter().map(String::len).sum();
    if letters < 2 {
        return Vec::new();
    }
    // Stems of a name this short are other words (`Pay` as `paid`): the name and its plural only.
    if letters < SHORT_NAME {
        let (word, plural) = match &words[..] {
            [word] => (word.clone(), pluralize_simple(word)),
            _ => (feature.to_ascii_lowercase(), None),
        };
        for pattern in [Some(feature.to_string()), Some(word), plural].into_iter().flatten() {
            set.insert((pattern, PatternKind::PascalOrCamel));
        }
        return to_patterns(set, feature);
    }

    // Original exact token
    if feature.len() >= 4 {
        let kind = if feature.contains('_') || feature.contains('-') || feature.contains('.') {
            PatternKind::Delimited
        } else {
            PatternKind::PascalOrCamel
        };
        set.insert((feature.to_string(), kind));
    }

    expand_words(&words, feature, &mut set);
    // `OAuth2Login` splits as o + auth2 + login but is also written `oauth2_login`.
    if let Some(i) = words[..words.len() - 1].iter().position(|w| w.len() == 1) {
        let mut merged = words.clone();
        let letter = merged.remove(i);
        merged[i].insert_str(0, &letter);
        expand_words(&merged, feature, &mut set);
    }

    to_patterns(set, feature)
}

fn to_patterns(set: BTreeSet<(String, PatternKind)>, feature: &str) -> Vec<VariantPattern> {
    let mut out: Vec<VariantPattern> = set
        .into_iter()
        .map(|(pattern, kind)| VariantPattern {
            feature: feature.to_string(),
            pattern,
            kind,
        })
        .collect();
    // Longest patterns first for deterministic preference
    out.sort_by(|a, b| b.pattern.len().cmp(&a.pattern.len()).then_with(|| a.pattern.cmp(&b.pattern)));
    out
}

fn expand_words(words: &[String], feature: &str, set: &mut BTreeSet<(String, PatternKind)>) {
    if words.len() == 2 {
        let first_forms = word_forms(&words[0]);
        let second_forms = word_forms(&words[1]);

        for f1 in &first_forms {
            for f2 in &second_forms {
                // Original order: e.g. RefundOrder, refund_order, refunded_order
                let pair = [f1.clone(), f2.clone()];
                emit_casing_variants(&pair, feature, set);

                // Flipped order: e.g. order.refund, orders.refunded, OrderRefunded
                let flipped = [f2.clone(), f1.clone()];
                emit_casing_variants(&flipped, feature, set);

                if let Some(p2) = pluralize_simple(f2) {
                    let flipped_plural = [p2, f1.clone()];
                    emit_casing_variants(&flipped_plural, feature, set);
                }
            }
        }
    } else {
        emit_casing_variants(words, feature, set);
        // Also vary the first word (usually the verb) and last word (usually the noun)
        let first_forms = word_forms(&words[0]);
        for ff in &first_forms {
            let mut w = words.to_vec();
            w[0] = ff.clone();
            emit_casing_variants(&w, feature, set);
        }
        if words.len() >= 2 {
            let last_idx = words.len() - 1;
            let last_forms = word_forms(&words[last_idx]);
            for lf in &last_forms {
                let mut w = words.to_vec();
                w[last_idx] = lf.clone();
                emit_casing_variants(&w, feature, set);
            }
        }
    }
}

/// One boundary-valid occurrence of a feature in a line or a path.
#[derive(Debug, Clone, Copy)]
pub struct Match<'a> {
    pub start: usize,
    pub end: usize,
    pub variant: &'a VariantPattern,
}

/// Finds feature names in file content and in file paths by the same rules.
pub struct Matcher {
    automaton: AhoCorasick,
    /// Every feature that owns a pattern text, so shared variants keep all owners.
    groups: Vec<Vec<VariantPattern>>,
}

impl Matcher {
    pub fn new(patterns: &[VariantPattern]) -> Result<Self, String> {
        let mut by_text: BTreeMap<&str, Vec<VariantPattern>> = BTreeMap::new();
        for vp in patterns {
            by_text.entry(&vp.pattern).or_default().push(vp.clone());
        }
        // The default MatchKind::Standard is required for find_overlapping_iter.
        let automaton = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(by_text.keys())
            .map_err(|e| format!("failed to build aho-corasick automaton: {e}"))?;
        Ok(Self {
            automaton,
            groups: by_text.into_values().collect(),
        })
    }

    pub fn is_candidate(&self, text: &[u8]) -> bool {
        self.automaton.is_match(text)
    }

    /// All valid matches, except those lying inside a longer match of another feature
    /// (`CreateOrder` in `BulkCreateOrder` when both are queried).
    pub fn matches(&self, text: &[u8]) -> Vec<Match<'_>> {
        let mut found = Vec::new();
        for m in self.automaton.find_overlapping_iter(text) {
            for variant in &self.groups[m.pattern().as_usize()] {
                if case_fits(&variant.pattern, &text[m.start()..m.end()])
                    && valid_boundaries(text, m.start(), m.end(), variant.kind)
                    && !(m.end() - m.start() < SHORT_NAME && in_hex_number(text, m.start(), m.end()))
                {
                    found.push(Match { start: m.start(), end: m.end(), variant });
                }
            }
        }
        // `user.role` is a use of User even when UserRole is queried too, so dotted names hide nothing.
        // With containers sorted first, an earlier span reaching `end` contains this one.
        found.sort_by_key(|m| (m.start, std::cmp::Reverse(m.end)));
        let mut reach: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        found.retain(|m| {
            let feature = m.variant.feature.as_str();
            let contained = reach.iter().any(|(f, &(start, end))| {
                *f != feature && (end > m.end || (end == m.end && start < m.start))
            });
            if text[m.start..m.end].contains(&b'.') {
                return !contained;
            }
            let furthest = reach.entry(feature).or_insert((m.start, m.end));
            if m.end > furthest.1 {
                *furthest = (m.start, m.end);
            }
            !contained
        });
        found
    }
}

/// Matching ignores case so `HttpServer` finds `HTTPServer`; this keeps the word breaks.
/// Every capital in the pattern must be a capital in the text, and a capital the pattern does
/// not have may only continue a run of capitals (`HTTP`, `OAuth`, but not `asSet` for `Asset`).
fn case_fits(pattern: &str, text: &[u8]) -> bool {
    pattern.bytes().enumerate().all(|(i, p)| {
        if p.is_ascii_uppercase() {
            text[i].is_ascii_uppercase()
        } else {
            !text[i].is_ascii_uppercase() || i == 0 || !text[i - 1].is_ascii_lowercase()
        }
    })
}

/// `0xAD`, `9AD` and the escape `\u00AD` are numbers and no use of a feature called AD.
fn in_hex_number(text: &[u8], start: usize, end: usize) -> bool {
    // 64 digits on one side are enough to tell, and keep a long hex blob from being read once per match.
    let (from, to) = (start.saturating_sub(64), text.len().min(end + 64));
    let left = text[from..start].iter().rposition(|b| !b.is_ascii_alphanumeric()).map_or(from, |i| from + i + 1);
    let right = text[end..to].iter().position(|b| !b.is_ascii_alphanumeric()).map_or(to, |i| end + i);
    let token = &text[left..right];
    let escape = text[..left].ends_with(b"\\") && matches!(token[0], b'x' | b'u');
    let digits = if escape { &token[1..] } else { token.strip_prefix(b"0x").unwrap_or(token) };
    token.len() > end - start
        && digits.iter().all(u8::is_ascii_hexdigit)
        && (escape || token.iter().any(u8::is_ascii_digit))
}

/// Check word boundaries so substrings like `CreateOrder` don't misfire on `CreateOrders`
/// while still matching `CreateOrderHandler`, `handleCreateOrder`, `test_create_order_e2e`,
/// and `orders.refunded.v1`.
pub fn valid_boundaries(line: &[u8], start: usize, end: usize, kind: PatternKind) -> bool {
    let left = if start > 0 { Some(line[start - 1]) } else { None };
    let right = line.get(end).copied();
    let pat_first = line.get(start).copied();

    match kind {
        PatternKind::Delimited => {
            let left_ok = match left {
                None => true,
                Some(b) => !b.is_ascii_alphanumeric(),
            };
            let right_ok = match right {
                None => true,
                Some(b) => !b.is_ascii_alphanumeric(),
            };
            left_ok && right_ok
        }
        PatternKind::PascalOrCamel => {
            let starts_upper = pat_first.map(|b| b.is_ascii_uppercase()).unwrap_or(false);
            let is_lower = |i: usize| line.get(i).is_some_and(u8::is_ascii_lowercase);
            let left_ok = match left {
                None => true,
                Some(b) if !b.is_ascii_alphanumeric() => true,
                Some(b) if starts_upper && !b.is_ascii_uppercase() => true,
                // `IReturnOrder` and `APIOrder`, but not the `Auth` in `OAuth`.
                Some(b) if starts_upper && is_lower(start + 1) => {
                    b == b'I' || (start > 1 && line[start - 2].is_ascii_uppercase())
                }
                Some(_) => false,
            };
            let right_ok = match right {
                None => true,
                Some(b) if !b.is_ascii_alphanumeric() => true,
                // After capitals only, `APIKey` starts a new word and `USERNAME` does not. In a
                // mixed name such as `ExportPDFDTO` the acronym has ended.
                Some(b) if b.is_ascii_uppercase() => {
                    line[start..end].iter().any(u8::is_ascii_lowercase) || is_lower(end + 1)
                }
                Some(_) => false,
            };
            left_ok && right_ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_all_naming_styles() {
        assert_eq!(split_words("CreateOrder"), vec!["create", "order"]);
        assert_eq!(split_words("cancelOrder"), vec!["cancel", "order"]);
        assert_eq!(split_words("refund_order"), vec!["refund", "order"]);
        assert_eq!(split_words("return-order"), vec!["return", "order"]);
        assert_eq!(split_words("REFUND_ORDER"), vec!["refund", "order"]);
        assert_eq!(split_words("orders.refunded"), vec!["orders", "refunded"]);
        assert_eq!(split_words("HTTPOrderAPI"), vec!["http", "order", "api"]);
    }

    #[test]
    fn expands_verb_noun_and_past_tense_stems() {
        let vars: BTreeSet<String> = expand_feature("RefundOrder")
            .into_iter()
            .map(|v| v.pattern)
            .collect();
        assert!(vars.contains("RefundOrder"));
        assert!(vars.contains("refundOrder"));
        assert!(vars.contains("refund_order"));
        assert!(vars.contains("refund-order"));
        assert!(vars.contains("REFUND_ORDER"));
        assert!(vars.contains("orders.refunded"));
        assert!(vars.contains("order.refund"));
        assert!(vars.contains("OrderRefunded"));

        let cancel_vars: BTreeSet<String> = expand_feature("CancelOrder")
            .into_iter()
            .map(|v| v.pattern)
            .collect();
        assert!(cancel_vars.contains("orders.cancelled"));
        assert!(cancel_vars.contains("orders.canceled"));
    }

    #[test]
    fn long_names_get_no_short_stems() {
        for name in ["Speed", "Jobs", "Used"] {
            assert!(expand_feature(name).iter().all(|v| v.pattern.len() >= 4), "{name}");
        }
        let short: Vec<String> = expand_feature("Tax").into_iter().map(|v| v.pattern).collect();
        assert_eq!(short, ["taxes", "Tax", "tax"]);
    }

    #[test]
    fn short_names_in_one_long_hex_token_stay_fast() {
        let matcher = Matcher::new(&expand_feature("AD")).unwrap();
        let text = "aADBb1".repeat(100_000);
        let start = std::time::Instant::now();
        assert!(matcher.matches(text.as_bytes()).is_empty());
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn checks_smart_boundaries() {
        let s = b"public void handleCreateOrderHandler() {}";
        let start = b"public void handle".len();
        let end = start + b"CreateOrder".len();
        assert!(valid_boundaries(s, start, end, PatternKind::PascalOrCamel));

        let s2 = b"const topic = \"orders.refunded.v1\";";
        let start2 = b"const topic = \"".len();
        let end2 = start2 + b"orders.refunded".len();
        assert!(valid_boundaries(s2, start2, end2, PatternKind::Delimited));

        let s3 = b"CreateOrders";
        assert!(!valid_boundaries(s3, 0, b"CreateOrder".len(), PatternKind::PascalOrCamel));

        let s4 = b"recreate_order";
        assert!(!valid_boundaries(s4, 2, s4.len(), PatternKind::Delimited));
    }
}
