#[cfg(test)]
mod e2e_tests;
mod scanner;
mod slots;
mod variants;

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::scanner::{scan, scan_repo, ScanResult};
use crate::slots::{build_slots, Slot};
use crate::variants::{expand_feature, VariantPattern};

const DEFAULT_BUDGET_BYTES: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
struct AppError {
    code: u8,
    message: String,
}

impl AppError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
        }
    }

    fn runtime(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }
}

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
        /// Max output bytes for markdown output (ignored with --json or --full)
        #[arg(long = "budget-bytes", default_value_t = DEFAULT_BUDGET_BYTES)]
        budget_bytes: usize,
        /// Disable byte-budget truncation
        #[arg(long)]
        full: bool,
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
        /// Max output bytes for markdown output (ignored with --json or --full)
        #[arg(long = "budget-bytes", default_value_t = DEFAULT_BUDGET_BYTES)]
        budget_bytes: usize,
        /// Disable byte-budget truncation
        #[arg(long)]
        full: bool,
    },
}

#[derive(Serialize)]
struct CompareOutput {
    root: String,
    refs: Vec<String>,
    target: String,
    scan_ms: u64,
    files_scanned: usize,
    skipped_files: usize,
    total_hits: usize,
    consensus_slots: Vec<Slot>,
    missing_slot_ids: Vec<String>,
    other_slots: Vec<Slot>,
    /// What the scan left out, so that `?` and "none" are not read as proof.
    notes: Vec<String>,
}

const NOTE_LIST_BYTES: usize = 300;

/// Join as many items as fit in `max_bytes` and count the rest.
fn join_bounded(items: &[&str], max_bytes: usize) -> String {
    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        if out.len() + item.len() + 2 > max_bytes {
            out.push_str(&format!("{}{} more", if i > 0 { ", +" } else { "" }, items.len() - i));
            break;
        }
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(item);
    }
    out
}

fn scan_notes(scan: &ScanResult, total_hits: usize, slots: &[Slot]) -> Vec<String> {
    let mut notes = Vec::new();
    if !scan.skipped_dirs.is_empty() {
        let dirs: Vec<&str> = scan.skipped_dirs.iter().map(String::as_str).collect();
        notes.push(format!(
            "Skipped folders (build output or dependencies by name): {}",
            join_bounded(&dirs, NOTE_LIST_BYTES)
        ));
    }
    if !scan.feature_dirs.is_empty() {
        let dirs: Vec<&str> = scan.feature_dirs.iter().map(String::as_str).collect();
        notes.push(format!(
            "Scanned {}: named like a feature, but the name is often build output or dependencies",
            join_bounded(&dirs, NOTE_LIST_BYTES)
        ));
    }
    let used: usize = slots.iter().flat_map(|s| s.evidence.values()).map(Vec::len).sum();
    if total_hits > used {
        notes.push(format!(
            "{} mention(s) of one feature inside another feature's own file not counted as evidence",
            total_hits - used
        ));
    }
    if !scan.unsearched.is_empty() {
        let mut types: Vec<_> = scan.unsearched.iter().collect();
        types.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let types: Vec<String> = types.iter().map(|(ext, n)| format!("{n} .{ext}")).collect();
        let types: Vec<&str> = types.iter().map(String::as_str).collect();
        notes.push(format!(
            "Not searched, but naming a feature: {} file(s)",
            join_bounded(&types, NOTE_LIST_BYTES)
        ));
    }
    if scan.keyword_uses > 0 {
        notes.push(format!(
            "{} use(s) of a feature name as a bare language keyword not counted as evidence",
            scan.keyword_uses
        ));
    }
    notes
}

fn format_notes(notes: &[String]) -> String {
    notes.iter().map(|n| format!("Note: {n}\n")).collect()
}

fn validate_root(root: &Path) -> Result<(), AppError> {
    if !root.exists() {
        return Err(AppError::usage(format!(
            "root path does not exist: {}",
            root.display()
        )));
    }
    if !root.is_dir() {
        return Err(AppError::usage(format!(
            "root path is not a directory: {}",
            root.display()
        )));
    }
    Ok(())
}

fn validate_and_collect_patterns(
    refs: &[String],
    target: &str,
    min_refs: usize,
) -> Result<Vec<VariantPattern>, AppError> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut all = Vec::new();

    for r in refs {
        if r.trim().is_empty() {
            return Err(AppError::usage("reference feature name cannot be empty"));
        }
        if !seen.insert(r.as_str()) {
            return Err(AppError::usage(format!(
                "duplicate reference feature `{r}` (references must be distinct)"
            )));
        }
        let vars = expand_feature(r);
        if vars.is_empty() {
            return Err(AppError::usage(format!(
                "reference feature `{r}` produced 0 searchable variants (needs >=2 ASCII alphanumeric characters)"
            )));
        }
        all.extend(vars);
    }

    if seen.len() < min_refs {
        return Err(AppError::usage(format!(
            "at least {min_refs} distinct reference features are required"
        )));
    }

    if target.trim().is_empty() {
        return Err(AppError::usage("target feature name cannot be empty"));
    }
    if seen.contains(target) {
        return Err(AppError::usage(format!(
            "target feature `{target}` cannot match a reference feature"
        )));
    }

    let target_vars = expand_feature(target);
    if target_vars.is_empty() {
        return Err(AppError::usage(format!(
            "target feature `{target}` produced 0 searchable variants (needs >=2 ASCII alphanumeric characters)"
        )));
    }
    all.extend(target_vars);

    // Dedup exact (pattern, feature) pairs, longest first
    all.sort_by(|a, b| {
        b.pattern
            .len()
            .cmp(&a.pattern.len())
            .then_with(|| a.pattern.cmp(&b.pattern))
            .then_with(|| a.feature.cmp(&b.feature))
    });
    all.dedup_by(|a, b| a.pattern == b.pattern && a.feature == b.feature);
    Ok(all)
}

#[cfg(test)]
fn collect_patterns(refs: &[String], target: &str) -> Vec<VariantPattern> {
    let mut all = Vec::new();
    for r in refs {
        all.extend(expand_feature(r));
    }
    all.extend(expand_feature(target));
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

/// The short ID reads as `service/file`. Elsewhere it would look like a file that does not exist
/// (`src/a.ts` for `src/ui/a.ts`), so show the whole path; `show` takes both.
fn shown_id(slot: &Slot) -> &str {
    let in_service = ["services/", "apps/", "packages/"].iter().any(|d| slot.normalized_path.starts_with(d));
    if in_service { &slot.id } else { &slot.normalized_path }
}

fn format_cell(slot: &Slot, feature: &str, is_target: bool) -> String {
    match slot.evidence.get(feature) {
        Some(hits) if !hits.is_empty() => {
            let place = if hits[0].path_match {
                "path".to_string()
            } else {
                format!(":{}", hits[0].line)
            };
            if hits.len() == 1 {
                format!("✓ {place}")
            } else {
                format!("✓ {place} (+{})", hits.len() - 1)
            }
        }
        _ if is_target && slot.is_consensus => {
            if let Some(ex) = slot.reference_examples.first() {
                let short_file = ex.file.rsplit('/').next().unwrap_or(&ex.file);
                format!("? (ref: {})", ex.location(short_file))
            } else {
                "?".to_string()
            }
        }
        _ => "-".to_string(),
    }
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

fn assemble_budgeted(
    header: &str,
    lines: &[String],
    tail: Option<&str>,
    budget_bytes: usize,
    full: bool,
    item_label: &str,
) -> String {
    let mut rendered = String::from(header);
    for line in lines {
        rendered.push_str(line);
        rendered.push('\n');
    }
    if let Some(t) = tail {
        rendered.push_str(t);
    }
    if full || rendered.len() <= budget_bytes {
        return rendered;
    }

    let footer_reserve = 96usize;
    let limit = budget_bytes.saturating_sub(footer_reserve);
    let mut out = String::from(header);
    let mut shown = 0usize;
    for line in lines {
        if out.len() + line.len() + 1 > limit {
            break;
        }
        out.push_str(line);
        out.push('\n');
        shown += 1;
    }

    let footer = format!(
        "\n... truncated ({}/{} {}; {}B budget, pass --full)\n",
        shown,
        lines.len(),
        item_label,
        budget_bytes
    );
    if out.len() + footer.len() <= budget_bytes {
        out.push_str(&footer);
    } else {
        truncate_to_budget(&mut out, budget_bytes);
    }
    out
}

fn format_compare_markdown(out: &CompareOutput, budget_bytes: usize, full: bool) -> String {
    let skipped_note = if out.skipped_files > 0 {
        format!(" ({} skipped)", out.skipped_files)
    } else {
        String::new()
    };
    let header = format!(
        "# TwinGrep Parity: {} vs `{}`\nScanned {} files in {}ms{} | {} hits | {} consensus slots | {} missing evidence\n{}\n",
        out.refs.join(", "),
        out.target,
        out.files_scanned,
        out.scan_ms,
        skipped_note,
        out.total_hits,
        out.consensus_slots.len(),
        out.missing_slot_ids.len(),
        format_notes(&out.notes)
    );

    if out.consensus_slots.is_empty() {
        let mut msg = header;
        msg.push_str("No consensus slots found (appearing in >=2 reference features).\n");
        if !out.other_slots.is_empty() {
            msg.push_str(&format!(
                "Non-consensus slots observed: {}\n",
                out.other_slots.len()
            ));
        }
        if !full && msg.len() > budget_bytes {
            truncate_to_budget(&mut msg, budget_bytes);
        }
        return msg;
    }

    // Markdown parity table
    let mut table_header = vec!["Slot".to_string(), "Layer".to_string()];
    table_header.extend(out.refs.iter().cloned());
    table_header.push(format!("{} (target)", out.target));
    let header_block = format!(
        "{header}| {} |\n|{}|\n",
        table_header.join(" | "),
        table_header
            .iter()
            .map(|_| "---")
            .collect::<Vec<_>>()
            .join("|")
    );

    let mut body_lines: Vec<String> = Vec::new();
    for slot in &out.consensus_slots {
        let mut row = vec![format!("`{}`", shown_id(slot)), slot.layer.clone()];
        for r in &out.refs {
            row.push(format_cell(slot, r, false));
        }
        row.push(format_cell(slot, &out.target, true));
        body_lines.push(format!("| {} |", row.join(" | ")));
    }

    let missing_id_set: BTreeSet<&str> =
        out.missing_slot_ids.iter().map(String::as_str).collect();
    let missing_slots: Vec<&Slot> = out
        .consensus_slots
        .iter()
        .filter(|s| missing_id_set.contains(s.id.as_str()))
        .collect();

    body_lines.push(String::new());
    if missing_slots.is_empty() {
        body_lines.push(format!(
            "No missing-evidence slots for `{}` across consensus pattern.",
            out.target
        ));
    } else {
        body_lines.push("## Missing Evidence Summary (NOT confirmed bugs — verify each slot)".to_string());
        for slot in missing_slots {
            let refs_str = slot
                .reference_examples
                .iter()
                .map(|ex| format!("{} (`{}`)", ex.feature, ex.location(&ex.file)))
                .collect::<Vec<_>>()
                .join(", ");
            let mentioned = slot.mentioned_in.as_ref().map(|place| {
                format!("; `{}` is mentioned in `{place}`", out.target)
            });
            body_lines.push(format!(
                "- `?` **`{}`** [{}]: seen in {}/{} refs — inspect {}{}",
                shown_id(slot),
                slot.layer,
                slot.ref_count,
                out.refs.len(),
                refs_str,
                mentioned.unwrap_or_default()
            ));
        }
    }

    let tail = if !out.other_slots.is_empty() {
        Some(format!(
            "\n_+{} non-consensus slot(s) omitted (pass `--json` to inspect)._\n",
            out.other_slots.len()
        ))
    } else {
        None
    };

    assemble_budgeted(
        &header_block,
        &body_lines,
        tail.as_deref(),
        budget_bytes,
        full,
        "lines",
    )
}

fn find_slot<'a>(slots: &'a [Slot], query: &str) -> Result<&'a Slot, AppError> {
    if let Some(s) = slots.iter().find(|s| s.id == query || s.normalized_path == query) {
        return Ok(s);
    }
    let matches: Vec<&Slot> = slots
        .iter()
        .filter(|s| s.id.ends_with(query) || s.normalized_path.ends_with(query) || s.normalized_path.contains(query))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(AppError::runtime(format!("slot `{query}` not found"))),
        _ => Err(AppError::runtime(format!(
            "slot `{query}` is ambiguous; {} matches: {}",
            matches.len(),
            join_bounded(&matches.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), 1024)
        ))),
    }
}

fn format_slot_markdown(
    slot: &Slot,
    refs: &[String],
    target: &str,
    scan_ms: u64,
    notes: &[String],
    budget_bytes: usize,
    full: bool,
) -> String {
    let header = format!(
        "# Slot `{}` [{}]\nPath: `{}` | Status: `{}` | Consensus: {} ({}/{}) | {}ms\n{}\n",
        slot.id,
        slot.layer,
        slot.normalized_path,
        slot.status,
        slot.is_consensus,
        slot.ref_count,
        refs.len(),
        scan_ms,
        format_notes(notes)
    );

    let mut lines: Vec<String> = Vec::new();
    for feat in refs.iter().chain(std::iter::once(&target.to_string())) {
        let label = if feat == target {
            format!("{feat} (target)")
        } else {
            feat.clone()
        };
        match slot.evidence.get(feat) {
            Some(hits) if !hits.is_empty() => {
                lines.push(format!("## {label} — ✓ ({} hit(s))", hits.len()));
                for hit in hits.iter().take(10) {
                    lines.push(if hit.path_match {
                        format!("- `{}` (`{}`): file path", hit.file, hit.matched_text)
                    } else {
                        format!(
                            "- `{}:{}` (`{}`): `{}`",
                            hit.file, hit.line, hit.matched_text, hit.snippet
                        )
                    });
                }
                if hits.len() > 10 {
                    lines.push(format!("- _... and {} more hit(s)_", hits.len() - 10));
                }
            }
            _ => {
                lines.push(format!("## {label} — ? (no matching evidence)"));
                if let Some(place) = slot.mentioned_in.as_ref().filter(|_| feat == target) {
                    lines.push(format!("- mentioned in another feature's file: `{place}`"));
                }
            }
        }
        lines.push(String::new());
    }

    assemble_budgeted(&header, &lines, None, budget_bytes, full, "lines")
}

fn write_stdout(text: &str) -> Result<(), AppError> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(AppError::runtime(format!("failed to write stdout: {e}"))),
    }
}

fn run_cli(cli: Cli) -> Result<String, AppError> {
    match cli.command {
        Command::Compare {
            refs,
            target,
            root,
            json,
            budget_bytes,
            full,
        } => {
            validate_root(&root)?;
            let patterns = validate_and_collect_patterns(&refs, &target, 2)?;
            // Markdown prints no snippets
            let mut scan = scan(&root, &patterns, json).map_err(AppError::runtime)?;
            let total_hits = scan.hits.len();
            let all_slots = build_slots(std::mem::take(&mut scan.hits), &refs, &target, &patterns);
            let notes = scan_notes(&scan, total_hits, &all_slots);

            let consensus_slots: Vec<Slot> = all_slots
                .iter()
                .filter(|s| s.is_consensus)
                .cloned()
                .collect();
            let missing_slot_ids: Vec<String> = consensus_slots
                .iter()
                .filter(|s| !s.target_present)
                .map(|s| s.id.clone())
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
                skipped_files: scan.skipped_files,
                total_hits,
                consensus_slots,
                missing_slot_ids,
                other_slots,
                notes,
            };

            if json {
                let mut rendered =
                    serde_json::to_string_pretty(&out).map_err(|e| AppError::runtime(e.to_string()))?;
                rendered.push('\n');
                Ok(rendered)
            } else {
                Ok(format_compare_markdown(&out, budget_bytes, full))
            }
        }
        Command::Show {
            slot_id,
            refs,
            target,
            root,
            json,
            budget_bytes,
            full,
        } => {
            validate_root(&root)?;
            let patterns = validate_and_collect_patterns(&refs, &target, 1)?;
            let mut scan = scan_repo(&root, &patterns).map_err(AppError::runtime)?;
            let total_hits = scan.hits.len();
            let all_slots = build_slots(std::mem::take(&mut scan.hits), &refs, &target, &patterns);
            let notes = scan_notes(&scan, total_hits, &all_slots);
            let slot = find_slot(&all_slots, &slot_id)?;

            if json {
                #[derive(Serialize)]
                struct ShowOut<'a> {
                    scan_ms: u64,
                    skipped_files: usize,
                    notes: Vec<String>,
                    slot: &'a Slot,
                }
                let mut rendered = serde_json::to_string_pretty(&ShowOut {
                    scan_ms: scan.scan_ms,
                    skipped_files: scan.skipped_files,
                    notes,
                    slot,
                })
                .map_err(|e| AppError::runtime(e.to_string()))?;
                rendered.push('\n');
                Ok(rendered)
            } else {
                Ok(format_slot_markdown(
                    slot,
                    &refs,
                    &target,
                    scan.scan_ms,
                    &notes,
                    budget_bytes,
                    full,
                ))
            }
        }
    }
}

fn run() -> Result<(), AppError> {
    let cli = Cli::parse();
    let rendered = run_cli(cli)?;
    write_stdout(&rendered)
}

fn main() -> ExitCode {
    redact::quiet_panics();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "twgrep: error: {}", err.message);
            ExitCode::from(err.code)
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

    fn write_fixture_file(root: &Path, rel: &str, content: &str) {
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

    #[test]
    fn missing_root_returns_exit_code_2() {
        let missing = std::env::temp_dir().join("twgrep-does-not-exist-999999999");
        let err = validate_root(&missing).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(err.message.contains("does not exist"));

        let scan_err = scan_repo(&missing, &[]).unwrap_err();
        assert!(scan_err.contains("does not exist"));
    }

    #[test]
    fn rejects_duplicate_refs_matching_target_and_zero_variant_features() {
        let dup = vec!["ReturnOrder".to_string(), "ReturnOrder".to_string()];
        let err = validate_and_collect_patterns(&dup, "CreateOrder", 2).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(err.message.contains("duplicate"));

        let refs = vec!["CreateOrder".to_string(), "CancelOrder".to_string()];
        let err_target = validate_and_collect_patterns(&refs, "CancelOrder", 2).unwrap_err();
        assert_eq!(err_target.code, 2);
        assert!(err_target.message.contains("target feature"));

        let unicode_refs = vec!["ทดสอบ".to_string(), "CancelOrder".to_string()];
        let err_unicode =
            validate_and_collect_patterns(&unicode_refs, "ReturnOrder", 2).unwrap_err();
        assert_eq!(err_unicode.code, 2);
        assert!(err_unicode.message.contains("0 searchable variants"));

        let err_empty_target = validate_and_collect_patterns(&refs, "   ", 2).unwrap_err();
        assert_eq!(err_empty_target.code, 2);
    }

    #[test]
    fn scans_and_masks_js_toml_and_sh_end_to_end() {
        let root = make_temp_repo("extra-exts");
        write_fixture_file(
            &root,
            "apps/web/orders.js",
            "export function createOrder() {}\nexport function cancelOrder() {}\n// returnOrder\n",
        );
        write_fixture_file(
            &root,
            "config/orders.toml",
            "a = \"create_order\"\nb = \"cancel_order\"\n# return_order\n",
        );
        write_fixture_file(
            &root,
            "scripts/orders.sh",
            "echo create_order cancel_order # return_order\n",
        );

        let refs = vec!["CreateOrder".to_string(), "CancelOrder".to_string()];
        let target = "ReturnOrder".to_string();
        let patterns = validate_and_collect_patterns(&refs, &target, 2).unwrap();
        let scan = scan_repo(&root, &patterns).unwrap();
        assert_eq!(scan.files_scanned, 3);
        let slots = build_slots(scan.hits, &refs, &target, &patterns);

        let by_id = |id: &str| slots.iter().find(|s| s.id == id).unwrap();
        let js = by_id("web/orders.js");
        assert!(js.is_consensus && !js.target_present);
        assert_eq!(js.layer, "web");

        let toml = by_id("config/orders.toml");
        assert!(toml.is_consensus && !toml.target_present);
        assert_eq!(toml.layer, "config");

        let sh = by_id("scripts/orders.sh");
        assert!(sh.is_consensus && !sh.target_present);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn budget_bytes_truncates_cleanly_and_full_disables_cap() {
        let mut consensus_slots = Vec::new();
        let mut missing_slot_ids = Vec::new();
        for i in 0..40 {
            let id = format!("svc-{i}/VeryLongOrderHandlerName_{i}.java");
            missing_slot_ids.push(id.clone());
            consensus_slots.push(Slot {
                id: id.clone(),
                normalized_path: format!("services/{id}"),
                layer: "api".to_string(),
                ref_count: 2,
                is_consensus: true,
                target_present: false,
                status: "missing_evidence".to_string(),
                mentioned_in: None,
                evidence: std::collections::BTreeMap::new(),
                reference_examples: Vec::new(),
            });
        }
        let out = CompareOutput {
            root: ".".to_string(),
            refs: vec!["CreateOrder".to_string(), "CancelOrder".to_string()],
            target: "ReturnOrder".to_string(),
            scan_ms: 12,
            files_scanned: 40,
            skipped_files: 2,
            total_hits: 80,
            consensus_slots,
            missing_slot_ids,
            other_slots: Vec::new(),
            notes: Vec::new(),
        };

        let full_md = format_compare_markdown(&out, 400, true);
        assert!(full_md.len() > 400);
        assert!(full_md.contains("(2 skipped)"));
        assert!(!full_md.contains("pass --full"));

        let capped_md = format_compare_markdown(&out, 400, false);
        assert!(capped_md.len() <= 400, "len={} > 400", capped_md.len());
        assert!(capped_md.contains("truncated"));
        assert!(capped_md.contains("pass --full"));

        // Verify tiny budgets also never exceed limit or split UTF-8
        let tiny_md = format_compare_markdown(&out, 50, false);
        assert!(tiny_md.len() <= 50, "len={} > 50", tiny_md.len());
    }

    #[test]
    fn json_output_omits_duplicate_missing_slot_objects() {
        let out = CompareOutput {
            root: ".".to_string(),
            refs: vec!["CreateOrder".to_string(), "CancelOrder".to_string()],
            target: "ReturnOrder".to_string(),
            scan_ms: 5,
            files_scanned: 1,
            skipped_files: 0,
            total_hits: 2,
            consensus_slots: vec![Slot {
                id: "svc/Order.java".to_string(),
                normalized_path: "svc/Order.java".to_string(),
                layer: "code".to_string(),
                ref_count: 2,
                is_consensus: true,
                target_present: false,
                status: "missing_evidence".to_string(),
                mentioned_in: None,
                evidence: std::collections::BTreeMap::new(),
                reference_examples: Vec::new(),
            }],
            missing_slot_ids: vec!["svc/Order.java".to_string()],
            other_slots: Vec::new(),
            notes: Vec::new(),
        };

        let val: serde_json::Value = serde_json::to_value(&out).unwrap();
        assert!(val.get("missing_slots").is_none());
        assert_eq!(val["missing_slot_ids"], serde_json::json!(["svc/Order.java"]));
        assert_eq!(val["skipped_files"], serde_json::json!(0));
    }
}
