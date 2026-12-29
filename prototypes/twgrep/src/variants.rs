use std::collections::BTreeSet;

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

fn pluralize_simple(word: &str) -> Option<String> {
    if word.ends_with('s') || word.len() < 3 {
        None
    } else if word.ends_with('y') && !matches!(word.chars().nth_back(1), Some('a' | 'e' | 'i' | 'o' | 'u')) {
        Some(format!("{}ies", &word[..word.len() - 1]))
    } else if word.ends_with('x') || word.ends_with("ch") || word.ends_with("sh") {
        Some(format!("{word}es"))
    } else {
        Some(format!("{word}s"))
    }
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

    if words.is_empty() {
        return Vec::new();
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

    if words.len() == 2 {
        let first_forms = word_forms(&words[0]);
        let second_forms = word_forms(&words[1]);

        for f1 in &first_forms {
            for f2 in &second_forms {
                // Original order: e.g. RefundOrder, refund_order, refunded_order
                let pair = [f1.clone(), f2.clone()];
                emit_casing_variants(&pair, feature, &mut set);

                // Flipped order: e.g. order.refund, orders.refunded, OrderRefunded
                let flipped = [f2.clone(), f1.clone()];
                emit_casing_variants(&flipped, feature, &mut set);

                if let Some(p2) = pluralize_simple(f2) {
                    let flipped_plural = [p2, f1.clone()];
                    emit_casing_variants(&flipped_plural, feature, &mut set);
                }
            }
        }
    } else {
        emit_casing_variants(&words, feature, &mut set);
        // Also vary the first word (usually the verb) and last word (usually the noun)
        let first_forms = word_forms(&words[0]);
        for ff in &first_forms {
            let mut w = words.clone();
            w[0] = ff.clone();
            emit_casing_variants(&w, feature, &mut set);
        }
        if words.len() >= 2 {
            let last_idx = words.len() - 1;
            let last_forms = word_forms(&words[last_idx]);
            for lf in &last_forms {
                let mut w = words.clone();
                w[last_idx] = lf.clone();
                emit_casing_variants(&w, feature, &mut set);
            }
        }
    }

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
            let left_ok = match left {
                None => true,
                Some(b) if !b.is_ascii_alphanumeric() => true,
                Some(b) if starts_upper && b.is_ascii_lowercase() => true,
                Some(_) => false,
            };
            let right_ok = match right {
                None => true,
                Some(b) if !b.is_ascii_alphanumeric() => true,
                Some(b) if b.is_ascii_uppercase() => true,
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
