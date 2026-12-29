mod scanner;
mod slots;
mod variants;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::scanner::scan_repo;
use crate::slots::{build_slots, Slot};
use crate::variants::{expand_feature, VariantPattern};

#[derive(Parser)]
#[command(
    name = "twgrep",
    version,
    about = "TwinGrep: ripgrep finds occurrences. TwinGrep finds differences between implementations."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Compare reference features against a target feature and emit a Parity Matrix
    Compare {
        /// Reference feature names (2 or more), e.g. CreateOrder CancelOrder RefundOrder
        #[arg(required = true, num_args = 2..)]
        refs: Vec<String>,
        /// Target feature name to audit for parity, e.g. ReturnOrder
        #[arg(long)]
        target: String,
        /// Repository root directory to scan
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Emit structured JSON instead of markdown
        #[arg(long)]
        json: bool,
    },
    /// Show detailed file:line evidence and snippets for a specific slot
    Show {
        /// Slot ID (or normalized path / unique suffix) from `twgrep compare`
        slot_id: String,
        /// Comma-separated reference feature names, e.g. CreateOrder,CancelOrder
        #[arg(long, value_delimiter = ',', required = true)]
        refs: Vec<String>,
        /// Target feature name
        #[arg(long)]
        target: String,
        /// Repository root directory to scan
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Emit structured JSON instead of markdown
        #[arg(long)]
        json: bool,
    },
}

#[derive(Serialize)]
struct CompareOutput {
    root: String,
    refs: Vec<String>,
    target: String,
    scan_ms: u64,
    files_scanned: usize,
    total_hits: usize,
    consensus_slots: Vec<Slot>,
    missing_slots: Vec<Slot>,
    other_slots: Vec<Slot>,
}

fn collect_patterns(refs: &[String], target: &str) -> Vec<VariantPattern> {
    let mut all = Vec::new();
    for r in refs {
        all.extend(expand_feature(r));
    }
    all.extend(expand_feature(target));
    // Dedup exact (pattern, feature) pairs, longest first
    all.sort_by(|a, b| {
        b.pattern
            .len()
            .cmp(&a.pattern.len())
            .then_with(|| a.pattern.cmp(&b.pattern))
            .then_with(|| a.feature.cmp(&b.feature))
    });
    all.dedup_by(|a, b| a.pattern == b.pattern && a.feature == b.feature);
    all
}

fn format_cell(slot: &Slot, feature: &str, is_target: bool) -> String {
    match slot.evidence.get(feature) {
        Some(hits) if !hits.is_empty() => {
            let first = &hits[0];
            if hits.len() == 1 {
                format!("✓ :{}", first.line)
            } else {
                format!("✓ :{} (+{})", first.line, hits.len() - 1)
            }
        }
        _ if is_target && slot.is_consensus => {
            if let Some(ex) = slot.reference_examples.first() {
                let short_file = ex.file.rsplit('/').next().unwrap_or(&ex.file);
                format!("? (ref: {short_file}:{})", ex.line)
            } else {
                "?".to_string()
            }
        }
        _ => "-".to_string(),
    }
}

fn print_compare_markdown(out: &CompareOutput) {
    println!(
        "# TwinGrep Parity: {} vs `{}`",
        out.refs.join(", "),
        out.target
    );
    println!(
        "Scanned {} files in {}ms | {} hits | {} consensus slots | {} missing evidence",
        out.files_scanned,
        out.scan_ms,
        out.total_hits,
        out.consensus_slots.len(),
        out.missing_slots.len()
    );
    println!();

    if out.consensus_slots.is_empty() {
        println!("No consensus slots found (appearing in >=2 reference features).");
        if !out.other_slots.is_empty() {
            println!("Non-consensus slots observed: {}", out.other_slots.len());
        }
        return;
    }

    // Markdown parity table
    let mut header = vec!["Slot".to_string(), "Layer".to_string()];
    header.extend(out.refs.iter().cloned());
    header.push(format!("{} (target)", out.target));
    println!("| {} |", header.join(" | "));
    println!(
        "|{}|",
        header.iter().map(|_| "---").collect::<Vec<_>>().join("|")
    );

    for slot in &out.consensus_slots {
        let mut row = vec![format!("`{}`", slot.id), slot.layer.clone()];
        for r in &out.refs {
            row.push(format_cell(slot, r, false));
        }
        row.push(format_cell(slot, &out.target, true));
        println!("| {} |", row.join(" | "));
    }

    println!();
    if out.missing_slots.is_empty() {
        println!("No missing-evidence slots for `{}` across consensus pattern.", out.target);
    } else {
        println!(
            "## Missing Evidence Summary (NOT confirmed bugs — verify each slot)"
        );
        for slot in &out.missing_slots {
            let refs_str = slot
                .reference_examples
                .iter()
                .map(|ex| format!("{} (`{}:{}`)", ex.feature, ex.file, ex.line))
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "- `?` **`{}`** [{}]: seen in {}/{} refs — inspect {}",
                slot.id,
                slot.layer,
                slot.ref_count,
                out.refs.len(),
                refs_str
            );
        }
    }

    if !out.other_slots.is_empty() {
        println!();
        println!(
            "_+{} non-consensus slot(s) omitted (pass `--json` to inspect)._",
            out.other_slots.len()
        );
    }
}

fn find_slot<'a>(slots: &'a [Slot], query: &str) -> Result<&'a Slot, String> {
    if let Some(s) = slots.iter().find(|s| s.id == query || s.normalized_path == query) {
        return Ok(s);
    }
    let matches: Vec<&Slot> = slots
        .iter()
        .filter(|s| s.id.ends_with(query) || s.normalized_path.ends_with(query) || s.normalized_path.contains(query))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(format!("slot `{query}` not found")),
        _ => Err(format!(
            "slot `{query}` is ambiguous; matches: {}",
            matches.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

fn print_slot_markdown(slot: &Slot, refs: &[String], target: &str, scan_ms: u64) {
    println!("# Slot `{}` [{}]", slot.id, slot.layer);
    println!(
        "Path: `{}` | Status: `{}` | Consensus: {} ({}/{}) | {}ms",
        slot.normalized_path,
        slot.status,
        slot.is_consensus,
        slot.ref_count,
        refs.len(),
        scan_ms
    );
    println!();

    for feat in refs.iter().chain(std::iter::once(&target.to_string())) {
        let label = if feat == target {
            format!("{feat} (target)")
        } else {
            feat.clone()
        };
        match slot.evidence.get(feat) {
            Some(hits) if !hits.is_empty() => {
                println!("## {label} — ✓ ({} hit(s))", hits.len());
                for hit in hits.iter().take(10) {
                    println!(
                        "- `{}:{}` (`{}`): `{}`",
                        hit.file, hit.line, hit.matched_text, hit.snippet
                    );
                }
                if hits.len() > 10 {
                    println!("- _... and {} more hit(s)_", hits.len() - 10);
                }
            }
            _ => {
                println!("## {label} — ? (no matching evidence)");
            }
        }
        println!();
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    match cli.command {
        Command::Compare {
            refs,
            target,
            root,
            json,
        } => {
            let patterns = collect_patterns(&refs, &target);
            let scan = scan_repo(&root, &patterns)?;
            let total_hits = scan.hits.len();
            let all_slots = build_slots(scan.hits, &refs, &target, &patterns);

            let consensus_slots: Vec<Slot> = all_slots
                .iter()
                .filter(|s| s.is_consensus)
                .cloned()
                .collect();
            let missing_slots: Vec<Slot> = consensus_slots
                .iter()
                .filter(|s| !s.target_present)
                .cloned()
                .collect();
            let other_slots: Vec<Slot> = all_slots
                .into_iter()
                .filter(|s| !s.is_consensus)
                .collect();

            let out = CompareOutput {
                root: root.to_string_lossy().to_string(),
                refs,
                target,
                scan_ms: scan.scan_ms,
                files_scanned: scan.files_scanned,
                total_hits,
                consensus_slots,
                missing_slots,
                other_slots,
            };

            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                print_compare_markdown(&out);
            }
            Ok(())
        }
        Command::Show {
            slot_id,
            refs,
            target,
            root,
            json,
        } => {
            let patterns = collect_patterns(&refs, &target);
            let scan = scan_repo(&root, &patterns)?;
            let all_slots = build_slots(scan.hits, &refs, &target, &patterns);
            let slot = find_slot(&all_slots, &slot_id)?;

            if json {
                #[derive(Serialize)]
                struct ShowOut<'a> {
                    scan_ms: u64,
                    slot: &'a Slot,
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&ShowOut {
                        scan_ms: scan.scan_ms,
                        slot
                    })
                    .map_err(|e| e.to_string())?
                );
            } else {
                print_slot_markdown(slot, &refs, &target, scan.scan_ms);
            }
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("twgrep: error: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_repo(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("twgrep-test-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_fixture_file(root: &PathBuf, rel: &str, content: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn detects_parity_and_missing_evidence_across_languages() {
        let root = make_temp_repo("parity");

        write_fixture_file(
            &root,
            "services/order-kotlin/src/OrderController.kt",
            "fun createOrder() {}\nfun cancelOrder() {}\nfun refundOrder() {}\nfun returnOrder() {}\n",
        );
        write_fixture_file(
            &root,
            "services/order-java/src/OrderPermissionGuard.java",
            "void checkCreateOrder() {}\nvoid checkCancelOrder() {}\nvoid checkRefundOrder() {}\n",
        );
        write_fixture_file(
            &root,
            "services/order-java/src/OrderKafkaProducer.java",
            "String t1 = \"orders.created.v1\";\nString t2 = \"orders.cancelled.v1\";\nString t3 = \"orders.refunded.v1\";\n",
        );
        write_fixture_file(
            &root,
            "services/fulfillment-go/orders.go",
            "func HandleCreateOrder() {}\nfunc HandleCancelOrder() {}\nfunc HandleRefundOrder() {}\nfunc HandleReturnOrder() {}\n",
        );
        write_fixture_file(
            &root,
            "apps/web-ts/src/orders.ts",
            "export const create_order = 1;\nexport const refund_order = 2;\nexport const return_order = 3;\n",
        );
        write_fixture_file(
            &root,
            "services/analytics-py/tests/test_orders_e2e.py",
            "def test_create_order(): pass\ndef test_cancel_order(): pass\ndef test_refund_order(): pass\n",
        );
        // Should be skipped
        write_fixture_file(
            &root,
            "target/generated/OrderPermissionGuard.java",
            "void checkReturnOrder() {}\n",
        );

        let refs = vec![
            "CreateOrder".to_string(),
            "CancelOrder".to_string(),
            "RefundOrder".to_string(),
        ];
        let target = "ReturnOrder".to_string();
        let patterns = collect_patterns(&refs, &target);
        let scan = scan_repo(&root, &patterns).unwrap();
        let slots = build_slots(scan.hits, &refs, &target, &patterns);

        let missing: Vec<&str> = slots
            .iter()
            .filter(|s| s.is_consensus && !s.target_present)
            .map(|s| s.id.as_str())
            .collect();
        let present: Vec<&str> = slots
            .iter()
            .filter(|s| s.is_consensus && s.target_present)
            .map(|s| s.id.as_str())
            .collect();

        assert!(missing.contains(&"order-java/OrderPermissionGuard.java"));
        assert!(missing.contains(&"order-java/OrderKafkaProducer.java"));
        assert!(missing.contains(&"analytics-py/test_orders_e2e.py"));
        assert!(present.contains(&"order-kotlin/OrderController.kt"));
        assert!(present.contains(&"fulfillment-go/orders.go"));
        assert!(present.contains(&"web-ts/orders.ts"));
        assert!(!slots.iter().any(|s| s.normalized_path.starts_with("target/")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn normalizes_feature_specific_files_into_same_slot() {
        let root = make_temp_repo("normfiles");
        write_fixture_file(
            &root,
            "services/order-java/src/CreateOrderHandler.java",
            "class CreateOrderHandler {}\n",
        );
        write_fixture_file(
            &root,
            "services/order-java/src/RefundOrderHandler.java",
            "class RefundOrderHandler {}\n",
        );
        let refs = vec!["CreateOrder".to_string(), "RefundOrder".to_string()];
        let target = "ReturnOrder".to_string();
        let patterns = collect_patterns(&refs, &target);
        let scan = scan_repo(&root, &patterns).unwrap();
        let slots = build_slots(scan.hits, &refs, &target, &patterns);

        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].normalized_path, "services/order-java/src/<FEATURE>Handler.java");
        assert!(slots[0].is_consensus);
        assert!(!slots[0].target_present);
        assert_eq!(slots[0].ref_count, 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn aligns_kafka_topics_across_refunded_and_returned() {
        let root = make_temp_repo("kafka");
        write_fixture_file(
            &root,
            "config/kafka-topics.yml",
            "topics:\n  - orders.refunded.v1\n  - orders.returned.v1\n  - orders.cancelled.v1\n",
        );
        let refs = vec!["RefundOrder".to_string(), "CancelOrder".to_string()];
        let target = "ReturnOrder".to_string();
        let patterns = collect_patterns(&refs, &target);
        let scan = scan_repo(&root, &patterns).unwrap();
        let slots = build_slots(scan.hits, &refs, &target, &patterns);

        assert_eq!(slots.len(), 1);
        assert!(slots[0].target_present);
        assert_eq!(slots[0].layer, "config");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ignores_target_feature_mentioned_only_in_comments() {
        let root = make_temp_repo("comments");

        write_fixture_file(
            &root,
            "services/order-java/src/OrderPermissionGuard.java",
            "void checkCreateOrder() {}\nvoid checkCancelOrder() {}\n// TODO: implement checkReturnOrder\n/* returnOrder pending */\n",
        );
        write_fixture_file(
            &root,
            "services/analytics-py/tests/test_orders_e2e.py",
            "def test_create_order():\n    \"\"\"Missing return_order coverage\"\"\"\n    pass\n\ndef test_cancel_order():\n    # Intentionally missing return_order test\n    pass\n",
        );
        write_fixture_file(
            &root,
            "db/migrations/orders.sql",
            "SELECT 'create_order', 'cancel_order';\n-- TODO: add return_order column\n/* orders.returned */\n",
        );
        // Real code occurrence must still match and preserve original line number.
        write_fixture_file(
            &root,
            "services/order-kotlin/src/OrderController.kt",
            "// comment createOrder\nfun createOrder() {}\nfun cancelOrder() {}\n/* comment line 1\n   comment line 2 */\nfun returnOrder() {} // trailing note\n",
        );

        let refs = vec!["CreateOrder".to_string(), "CancelOrder".to_string()];
        let target = "ReturnOrder".to_string();
        let patterns = collect_patterns(&refs, &target);
        let scan = scan_repo(&root, &patterns).unwrap();
        let slots = build_slots(scan.hits, &refs, &target, &patterns);

        let by_id = |id: &str| slots.iter().find(|s| s.id == id).unwrap();

        let guard = by_id("order-java/OrderPermissionGuard.java");
        assert!(guard.is_consensus);
        assert!(!guard.target_present);
        assert_eq!(format_cell(guard, &target, true).chars().next(), Some('?'));

        let py_test = by_id("analytics-py/test_orders_e2e.py");
        assert!(py_test.is_consensus);
        assert!(!py_test.target_present);
        assert_eq!(format_cell(py_test, &target, true).chars().next(), Some('?'));

        let sql_slot = by_id("db/orders.sql");
        assert!(sql_slot.is_consensus);
        assert!(!sql_slot.target_present);
        assert_eq!(format_cell(sql_slot, &target, true).chars().next(), Some('?'));

        let kt = by_id("order-kotlin/OrderController.kt");
        assert!(kt.is_consensus);
        assert!(kt.target_present);
        assert_eq!(kt.evidence["CreateOrder"][0].line, 2);
        assert_eq!(kt.evidence["ReturnOrder"][0].line, 6);
        assert_eq!(kt.evidence["ReturnOrder"][0].snippet, "fun returnOrder() {} // trailing note");
        assert!(format_cell(kt, &target, true).starts_with('✓'));

        let _ = fs::remove_dir_all(&root);
    }
}
