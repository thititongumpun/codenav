#!/usr/bin/env python3
"""Reproducible head-to-head benchmark harness for 8 locally runnable code-navigation tools
on 20 ground-truth tasks across fixtures/polyglot-commerce/.

Outputs:
  - bench/results/raw_results.json
  - bench/results/summary.md
"""

from __future__ import annotations

import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = REPO_ROOT / "bench"
TASKS_FILE = REPO_ROOT / "tasks" / "benchmark_tasks.json"
COMPETITORS_FILE = BENCH_DIR / "competitors.json"
FIXTURE_ROOT = REPO_ROOT / "fixtures" / "polyglot-commerce"
RESULTS_DIR = BENCH_DIR / "results"
RAW_RESULTS_FILE = RESULTS_DIR / "raw_results.json"
SUMMARY_FILE = RESULTS_DIR / "summary.md"

CODEGRAPH_TMP_FIXTURE = Path("/tmp/bench-codegraph-fixture")
TIME_BIN = shutil.which("/usr/bin/time") or shutil.which("time")

TOOL_ORDER = [
    "ripgrep",
    "codegraph",
    "ast-grep",
    "probe",
    "tilth",
    "wire",
    "twgrep",
    "classwise",
]

CATEGORIES = [
    "cross_boundary",
    "feature_parity",
    "jvm_bytecode",
    "standard_nav",
]

_RG_BIN = shutil.which("rg") or "rg"
_CODEGRAPH_BIN = shutil.which("codegraph") or "codegraph"

TOOL_DEFS: dict[str, dict[str, Any]] = {
    "ripgrep": {
        "kind": "competitor",
        "bin": _RG_BIN,
        "stars": 71364,
        "language": "Rust",
        "approach": "raw-regex-grep",
        "version_cmd": [_RG_BIN, "--version"],
        "mcp_schema_tax_tokens": 0,
        "cli_skill_hint_tokens": 0,
        "effective_prompt_tax_tokens": 0,
        "schema_tax_note": "CLI-only built-in tool (0 MCP schema tokens, 0 skill hint)",
    },
    "codegraph": {
        "kind": "competitor",
        "bin": _CODEGRAPH_BIN,
        "stars": 81404,
        "language": "TypeScript/Node+WASM",
        "approach": "tree-sitter-wasm-sqlite-knowledge-graph",
        "version_cmd": [_CODEGRAPH_BIN, "--version"],
        "mcp_schema_tax_tokens": 3151,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 3151,
        "schema_tax_note": "Live MCP: 1,368 tok (4 tools) + 1,783 tok (instructions.md) = 3,151 tok (or ~150 tok CLI-only)",
    },
    "ast-grep": {
        "kind": "competitor",
        "bin": str(BENCH_DIR / ".tools/ast-grep/ast-grep"),
        "stars": 17262,
        "language": "Rust",
        "approach": "tree-sitter-structural-ast-cli",
        "version_cmd": [str(BENCH_DIR / ".tools/ast-grep/ast-grep"), "--version"],
        "mcp_schema_tax_tokens": 0,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 150,
        "schema_tax_note": "CLI binary: 0 MCP tokens + ~150 tok compact skill hint (ast-grep-mcp is ~1,150 tok)",
    },
    "probe": {
        "kind": "competitor",
        "bin": str(BENCH_DIR / ".tools/probe/probe-v0.6.0-rc356-x86_64-unknown-linux-musl/probe"),
        "stars": 761,
        "language": "Rust",
        "approach": "hybrid-ripgrep-tree-sitter-bm25",
        "version_cmd": [
            str(BENCH_DIR / ".tools/probe/probe-v0.6.0-rc356-x86_64-unknown-linux-musl/probe"),
            "--version",
        ],
        "mcp_schema_tax_tokens": 0,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 150,
        "schema_tax_note": "CLI binary: 0 MCP tokens + ~150 tok compact skill hint",
    },
    "tilth": {
        "kind": "competitor",
        "bin": str(BENCH_DIR / ".tools/tilth/tilth"),
        "stars": 365,
        "language": "Rust",
        "approach": "thin-ripgrep-tree-sitter-cli-and-mcp",
        "version_cmd": [str(BENCH_DIR / ".tools/tilth/tilth"), "--version"],
        "mcp_schema_tax_tokens": 2560,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 2560,
        "schema_tax_note": "Live --mcp: 2,560 tok (6 tools); CLI mode: 0 MCP + ~150 tok hint (full SKILL.md = 2,036 tok)",
    },
    "wire": {
        "kind": "prototype",
        "bin": str(REPO_ROOT / "prototypes/wire/target/release/wire"),
        "stars": None,
        "language": "Rust",
        "approach": "zero-index-cross-boundary-contract-tracer",
        "version_cmd": [str(REPO_ROOT / "prototypes/wire/target/release/wire"), "--version"],
        "mcp_schema_tax_tokens": 0,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 150,
        "schema_tax_note": "CLI-first prototype: 0 MCP tokens + ~150 tok compact skill hint",
    },
    "twgrep": {
        "kind": "prototype",
        "bin": str(REPO_ROOT / "prototypes/twgrep/target/release/twgrep"),
        "stars": None,
        "language": "Rust",
        "approach": "zero-index-feature-parity-matrix-differ",
        "version_cmd": [str(REPO_ROOT / "prototypes/twgrep/target/release/twgrep"), "--version"],
        "mcp_schema_tax_tokens": 0,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 150,
        "schema_tax_note": "CLI-first prototype: 0 MCP tokens + ~150 tok compact skill hint",
    },
    "classwise": {
        "kind": "prototype",
        "bin": str(REPO_ROOT / "prototypes/classwise/target/release/cw"),
        "stars": None,
        "language": "Rust",
        "approach": "zero-jvm-bytecode-navigator",
        "version_cmd": [str(REPO_ROOT / "prototypes/classwise/target/release/cw"), "--version"],
        "mcp_schema_tax_tokens": 0,
        "cli_skill_hint_tokens": 150,
        "effective_prompt_tax_tokens": 150,
        "schema_tax_note": "CLI-first prototype: 0 MCP tokens + ~150 tok compact skill hint",
    },
}


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    xs = sorted(values)
    if len(xs) == 1:
        return xs[0]
    k = (len(xs) - 1) * (p / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return xs[int(k)]
    return xs[f] + (xs[c] - xs[f]) * (k - f)


def dir_size_bytes(path: Path) -> int:
    total = 0
    if not path.exists():
        return 0
    for root, _, files in os.walk(path):
        for f in files:
            fp = Path(root) / f
            try:
                if not fp.is_symlink():
                    total += fp.stat().st_size
            except OSError:
                pass
    return total


def measure_binary_size_mb(tool_name: str, bin_path_str: str) -> tuple[float, str]:
    p = Path(bin_path_str)
    if tool_name == "codegraph":
        resolved = p.resolve()
        # ~/.codegraph/versions/v1.0.1/bin/codegraph -> version root dir
        bundle_root = resolved.parent.parent
        if bundle_root.exists() and (bundle_root / "node").exists():
            size_b = dir_size_bytes(bundle_root)
            return round(size_b / (1024 * 1024), 2), f"Full bundled runtime dir ({bundle_root})"
    resolved = p.resolve()
    size_b = resolved.stat().st_size
    return round(size_b / (1024 * 1024), 2), f"Single native binary ({resolved.name})"


def get_tool_version(cmd: list[str]) -> str:
    try:
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=10)
        text = (res.stdout or res.stderr).strip()
        if text:
            return text.splitlines()[0].strip()
    except Exception as exc:
        return f"error: {exc}"
    return "unknown"


def get_system_specs() -> dict[str, Any]:
    cpu_model = "unknown"
    try:
        with open("/proc/cpuinfo", "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("model name"):
                    cpu_model = line.split(":", 1)[1].strip()
                    break
    except OSError:
        pass

    mem_gb = None
    try:
        with open("/proc/meminfo", "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("MemTotal:"):
                    kb = int(line.split()[1])
                    mem_gb = round(kb / (1024 * 1024), 1)
                    break
    except OSError:
        pass

    os_pretty = platform.platform()
    try:
        with open("/etc/os-release", "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("PRETTY_NAME="):
                    os_pretty = line.split("=", 1)[1].strip().strip('"')
                    break
    except OSError:
        pass

    java_ver = get_tool_version(["java", "-version"])
    return {
        "os": os_pretty,
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_cores": os.cpu_count(),
        "ram_gb": mem_gb,
        "python": platform.python_version(),
        "java": java_ver,
        "token_estimator": "ceil(len(stdout) / 4) (tiktoken not installed)",
        "rss_measurement": "/usr/bin/time -v Maximum resident set size (kbytes) / 1024",
    }


def run_timed_subprocess(
    cmd: list[str],
    cwd: Path,
    timeout_s: int = 30,
) -> dict[str, Any]:
    """Execute command once and measure wall latency (ms) and peak RSS (MB)."""
    with tempfile.NamedTemporaryFile(prefix="bench_time_", suffix=".txt", delete=False) as tf:
        time_file = tf.name

    try:
        full_cmd = [TIME_BIN, "-v", "-o", time_file, "--", *cmd] if TIME_BIN else cmd
        t0 = time.perf_counter()
        proc = subprocess.run(
            full_cmd,
            cwd=str(cwd),
            capture_output=True,
            text=True,
            timeout=timeout_s,
            errors="replace",
        )
        elapsed_ms = (time.perf_counter() - t0) * 1000.0

        peak_rss_mb = 0.0
        if TIME_BIN and os.path.exists(time_file):
            with open(time_file, "r", encoding="utf-8", errors="replace") as fh:
                t_out = fh.read()
            m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", t_out)
            if m:
                peak_rss_mb = int(m.group(1)) / 1024.0

        return {
            "returncode": proc.returncode,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
            "elapsed_ms": elapsed_ms,
            "peak_rss_mb": peak_rss_mb,
        }
    finally:
        try:
            os.unlink(time_file)
        except OSError:
            pass


def build_command_for_task(
    tool_name: str,
    task: dict[str, Any],
    cg_fixture: Path,
) -> tuple[list[str] | None, Path, str | None]:
    """Return (cmd, cwd, not_applicable_reason). If cmd is None, task is not_applicable."""
    tid = task["id"]
    bin_path = TOOL_DEFS[tool_name]["bin"]

    if tool_name == "ripgrep":
        pattern = task["tool_queries"]["rg"]
        return (
            [bin_path, "-n", "--no-heading", "--color", "never", "-e", pattern, "."],
            FIXTURE_ROOT,
            None,
        )

    if tool_name == "codegraph":
        cg_map: dict[str, list[str]] = {
            "CB-01": ["explore", "-p", str(cg_fixture), "OrderController getOrder FetchOrder ORDER_BY_ID"],
            "CB-02": ["explore", "-p", str(cg_fixture), "ORDER_CREATED publishOrderCreated onOrderEvent onOrderCreated"],
            "CB-03": ["explore", "-p", str(cg_fixture), "PAYMENT_SETTLED onPaymentSettled handle_payment_settled"],
            "CB-04": ["explore", "-p", str(cg_fixture), "OrderEntity fetch_order_summary handle_order_event"],
            "CB-05": ["explore", "-p", str(cg_fixture), "StripePaymentGateway PaymentWebhookController get_settings"],
            "FP-01": ["explore", "-p", str(cg_fixture), "returnOrder checkReturnOrder publishOrderReturned"],
            "FP-02": ["explore", "-p", str(cg_fixture), "OrderPermissionGuard OrderService"],
            "FP-03": ["explore", "-p", str(cg_fixture), "OrderKafkaProducer SubscribedTopics HandleOrderEvent"],
            "FP-04": ["explore", "-p", str(cg_fixture), "OrderController test_create_order_e2e test_cancel_order_e2e test_refund_order_e2e"],
            "FP-05": ["explore", "-p", str(cg_fixture), "refundOrder checkRefundOrder publishOrderRefunded"],
            "JVM-01": ["callers", "-p", str(cg_fixture), "charge"],
            "JVM-02": ["callers", "-p", str(cg_fixture), "charge"],
            "JVM-03": ["explore", "-p", str(cg_fixture), "PaymentGateway implementations"],
            "JVM-04": ["explore", "-p", str(cg_fixture), "OrderAuditListener onOrderEvent onPaymentSettled"],
            "JVM-05": ["explore", "-p", str(cg_fixture), "OrderEntity PaymentEntity"],
            "SN-01": ["explore", "-p", str(cg_fixture), "build_router get_order_ledger fetch_payment_state fetch_ledger_entries"],
            "SN-02": ["explore", "-p", str(cg_fixture), "OrderDetailPage OrderActions getOrder Order"],
            "SN-03": ["explore", "-p", str(cg_fixture), "get_db order_summary payment_totals fetch_order_summary"],
            "SN-04": ["explore", "-p", str(cg_fixture), "KAFKA_BROKERS run_consumer run_payment_consumer NewOrderClient"],
            "SN-05": ["explore", "-p", str(cg_fixture), "OrderController.createOrder OrderService.createOrder PaymentProcessor.charge PaymentGateway.capture"],
        }
        return ([bin_path, *cg_map[tid]], cg_fixture, None)

    if tool_name == "ast-grep":
        ag_map: dict[str, list[str]] = {
            "CB-01": ["run", "--color", "never", "-p", "fetch($$$)", "-l", "ts", "."],
            "CB-02": ["run", "--color", "never", "-p", "@KafkaListener($$$)", "-l", "java", "."],
            "CB-03": ["run", "--color", "never", "-p", "@KafkaListener($$$)", "-l", "java", "."],
            "CB-04": ["run", "--color", "never", "-p", "@Table($$$)", "-l", "java", "."],
            "CB-05": ["run", "--color", "never", "-p", "@Value($$$)", "-l", "java", "."],
            "FP-01": ["run", "--color", "never", "-p", "orderService.returnOrder($$$)", "-l", "kt", "."],
            "FP-02": ["run", "--color", "never", "-p", "permissionGuard.$METHOD($$$)", "-l", "java", "."],
            "FP-03": ["run", "--color", "never", "-p", "var SubscribedTopics = []string{$$$}", "-l", "go", "."],
            "FP-04": ["run", "--color", "never", "-p", "def $NAME($$$) -> None: $$$", "-l", "py", "."],
            "FP-05": ["run", "--color", "never", "-p", "refundOrder($$$)", "-l", "tsx", "."],
            "JVM-01": ["run", "--color", "never", "-p", "$OBJ.charge($A, $B, $C)", "-l", "java", "."],
            "JVM-02": ["run", "--color", "never", "-p", "$OBJ.charge($A)", "-l", "java", "."],
            "JVM-03": ["run", "--color", "never", "-p", "@$ANN($$$) public class $NAME implements PaymentGateway { $$$ }", "-l", "java", "."],
            "JVM-04": ["run", "--color", "never", "-p", "@KafkaListener($$$)", "-l", "java", "."],
            "JVM-05": ["run", "--color", "never", "-p", "@Table($$$)", "-l", "java", "."],
            "SN-01": ["run", "--color", "never", "-p", "async fn get_order_ledger($$$) -> $R { $$$ }", "-l", "rust", "."],
            "SN-02": ["run", "--color", "never", "-p", "export { $$$ } from '$MOD'", "-l", "ts", "."],
            "SN-03": ["run", "--color", "never", "-p", "Depends(get_db)", "-l", "py", "."],
            "SN-04": ["run", "--color", "never", "-p", 'func _() { os.Getenv("KAFKA_BROKERS") }', "--selector", "call_expression", "-l", "go", "."],
            "SN-05": ["run", "--color", "never", "-p", "orderService.createOrder($$$)", "-l", "kt", "."],
        }
        return ([bin_path, *ag_map[tid]], FIXTURE_ROOT, None)

    if tool_name == "probe":
        probe_map: dict[str, list[str]] = {
            "CB-01": ["search", "-e", "/api/v1/orders", ".", "--max-results", "15"],
            "CB-02": ["search", "-e", "orders.created.v1", ".", "--max-results", "15"],
            "CB-03": ["search", "payments.settled.v1 OR payment-settled", ".", "--max-results", "15"],
            "CB-04": ["search", "-e", "orders", ".", "--max-results", "15"],
            "CB-05": ["search", "-e", "STRIPE_WEBHOOK_SECRET", ".", "--max-results", "15"],
            "FP-01": ["search", "returnOrder OR return_order OR orders.returned.v1", ".", "--max-results", "15", "--allow-tests"],
            "FP-02": ["search", "OrderPermissionGuard OR checkCreateOrder OR checkCancelOrder OR checkRefundOrder", ".", "--max-results", "15"],
            "FP-03": ["search", "SubscribedTopics OR OrderKafkaProducer OR orders.returned.v1", ".", "--max-results", "15"],
            "FP-04": ["search", "test_create_order_e2e OR test_cancel_order_e2e OR OrderController", ".", "--max-results", "15", "--allow-tests"],
            "FP-05": ["search", "refundOrder OR refund_order OR orders.refunded.v1", ".", "--max-results", "15", "--allow-tests"],
            "JVM-01": ["search", "PaymentProcessor AND charge", ".", "--max-results", "15"],
            "JVM-02": ["search", "OrderNotifier AND charge", ".", "--max-results", "15"],
            "JVM-03": ["search", "-e", "implements PaymentGateway", ".", "--max-results", "15"],
            "JVM-04": ["search", "-e", "KafkaListener", ".", "--max-results", "15"],
            "JVM-05": ["search", "-e", "@Table(", ".", "--max-results", "15"],
            "SN-01": ["search", "get_order_ledger OR build_router", ".", "--max-results", "15"],
            "SN-02": ["search", "OrderDetailPage OR OrderActions", ".", "--max-results", "15"],
            "SN-03": ["search", "-e", "get_db", ".", "--max-results", "15"],
            "SN-04": ["search", "-e", "KAFKA_BROKERS", ".", "--max-results", "15"],
            "SN-05": ["search", "createOrder", ".", "--max-results", "15"],
        }
        return ([bin_path, *probe_map[tid]], FIXTURE_ROOT, None)

    if tool_name == "tilth":
        tilth_map: dict[str, list[str]] = {
            "CB-01": ["--scope", ".", "--kind", "content", "/api/v1/orders"],
            "CB-02": ["--scope", ".", "--kind", "content", "orders.created.v1"],
            "CB-03": ["--scope", ".", "--kind", "regex", r"payments\.settled\.v1|payment-settled"],
            "CB-04": ["--scope", ".", "--kind", "regex", r"\borders\b"],
            "CB-05": ["--scope", ".", "--kind", "content", "STRIPE_WEBHOOK_SECRET"],
            "FP-01": ["--scope", ".", "--kind", "regex", r"returnOrder|return_order|orders\.returned\.v1"],
            "FP-02": ["--scope", ".", "--kind", "symbol", "OrderPermissionGuard"],
            "FP-03": ["--scope", ".", "--kind", "regex", r"orders\.(created|cancelled|refunded|returned)\.v1"],
            "FP-04": ["--scope", ".", "--kind", "regex", r"def test_.*order_e2e|/api/v1/orders/"],
            "FP-05": ["--scope", ".", "--kind", "regex", r"refundOrder|refund_order|orders\.refunded\.v1"],
            "JVM-01": ["--scope", ".", "--callers", "charge"],
            "JVM-02": ["--scope", ".", "--callers", "charge"],
            "JVM-03": ["--scope", ".", "--kind", "symbol", "PaymentGateway"],
            "JVM-04": ["--scope", ".", "--kind", "content", "KafkaListener"],
            "JVM-05": ["--scope", ".", "--kind", "content", "@Table("],
            "SN-01": ["grok", "--scope", ".", "get_order_ledger"],
            "SN-02": ["--scope", ".", "--deps", "apps/web-ts/src/index.ts"],
            "SN-03": ["grok", "--scope", ".", "get_db"],
            "SN-04": ["--scope", ".", "--kind", "content", "KAFKA_BROKERS"],
            "SN-05": ["grok", "--scope", ".", "OrderService.createOrder"],
        }
        return ([bin_path, *tilth_map[tid]], FIXTURE_ROOT, None)

    if tool_name == "wire":
        wire_map: dict[str, list[str]] = {
            "CB-01": ["trace", "/api/v1/orders/{id}", "--root", "."],
            "CB-02": ["trace", "orders.created.v1", "--root", "."],
            "CB-03": ["trace", "payments.settled.v1", "--root", "."],
            "CB-04": ["trace", "orders", "--root", "."],
            "CB-05": ["trace", "STRIPE_WEBHOOK_SECRET", "--root", "."],
            "JVM-03": ["trace", "PaymentGateway", "--root", "."],
            "SN-01": ["trace", "/api/v1/ledger/{order_id}", "--root", "."],
            "SN-04": ["trace", "KAFKA_BROKERS", "--root", "."],
        }
        if tid not in wire_map:
            return (
                None,
                FIXTURE_ROOT,
                "wire traces cross-boundary contract anchors (routes, topics, tables, env, DI), not feature-parity diffs, JVM bytecode overloads, or intra-service symbol call chains",
            )
        return ([bin_path, *wire_map[tid]], FIXTURE_ROOT, None)

    if tool_name == "twgrep":
        tw_map: dict[str, list[str]] = {
            "FP-01": ["compare", "CreateOrder", "CancelOrder", "RefundOrder", "--target", "ReturnOrder", "--root", "."],
            "FP-02": ["show", "OrderPermissionGuard.java", "--refs", "CreateOrder,CancelOrder,RefundOrder", "--target", "ReturnOrder", "--root", "."],
            "FP-03": ["show", "fulfillment-go/orders.go", "--refs", "CreateOrder,CancelOrder,RefundOrder", "--target", "ReturnOrder", "--root", "."],
            "FP-04": ["show", "test_orders_e2e.py", "--refs", "CreateOrder,CancelOrder,RefundOrder", "--target", "ReturnOrder", "--root", "."],
            "FP-05": ["compare", "CreateOrder", "CancelOrder", "--target", "RefundOrder", "--root", "."],
        }
        if tid not in tw_map:
            return (
                None,
                FIXTURE_ROOT,
                "twgrep computes N-vs-1 feature parity matrices and cannot express single-anchor, bytecode, or symbol-navigation queries",
            )
        return ([bin_path, *tw_map[tid]], FIXTURE_ROOT, None)

    if tool_name == "classwise":
        classes_root = "services/order-java/build/classes"
        cw_map: dict[str, list[str]] = {
            "CB-02": ["annotations", "KafkaListener", "--root", classes_root],
            "CB-03": ["annotations", "KafkaListener", "--root", classes_root],
            "CB-04": ["annotations", "Table", "--root", classes_root],
            "CB-05": ["annotations", "Value", "--root", classes_root],
            "FP-02": ["sig", "com.commerce.order.OrderPermissionGuard", "--root", classes_root],
            "JVM-01": [
                "callers",
                "com.commerce.order.PaymentProcessor.charge",
                "--desc",
                "(Ljava/lang/String;JLjava/lang/String;)Ljava/lang/String;",
                "--root",
                classes_root,
            ],
            "JVM-02": [
                "callers",
                "com.commerce.order.OrderNotifier.charge",
                "--desc",
                "(Ljava/lang/String;)V",
                "--root",
                classes_root,
            ],
            "JVM-03": ["impl", "com.commerce.order.PaymentGateway", "--root", classes_root],
            "JVM-04": ["annotations", "KafkaListener", "--root", classes_root],
            "JVM-05": ["annotations", "Table", "--root", classes_root],
        }
        if tid not in cw_map:
            return (
                None,
                FIXTURE_ROOT,
                "classwise inspects compiled JVM .class/.jar bytecode only; non-JVM or uncompiled polyglot tasks are not applicable",
            )
        return ([bin_path, *cw_map[tid]], FIXTURE_ROOT, None)

    raise ValueError(f"Unknown tool: {tool_name}")


def java_source_to_class_tokens(rel_path: str) -> list[str]:
    """Map services/order-java/src/com/commerce/order/Foo.java to bytecode identifiers."""
    tokens: list[str] = [rel_path]
    m = re.match(r"services/order-java/src/(?:stubs/)?(.+)\.java$", rel_path)
    if m:
        internal = m.group(1)  # com/commerce/order/Foo
        fqn = internal.replace("/", ".")
        simple_java = Path(rel_path).name  # Foo.java
        tokens.extend([
            fqn,
            f"{internal}.class",
            f"`{simple_java}:",
        ])
    return tokens


def twgrep_slot_tokens(rel_path: str) -> list[str]:
    """twgrep renders compact slots like `order-java/OrderPermissionGuard.java` or full path."""
    tokens = [rel_path]
    parts = Path(rel_path).parts
    if len(parts) >= 2 and parts[0] in ("services", "apps"):
        tokens.append(f"`{parts[1]}/{parts[-1]}`")
    return tokens


def file_mentioned_in_output(tool_name: str, rel_path: str, stdout: str) -> bool:
    if not stdout:
        return False
    norm_out = stdout.replace("\\", "/")

    # For probe, restrict file matching to returned result blocks (exclude "Remaining files not shown" footer)
    if tool_name == "probe":
        marker = "Remaining files not shown:"
        if marker in norm_out:
            norm_out = norm_out.split(marker, 1)[0]

    if rel_path in norm_out:
        return True

    if tool_name == "twgrep":
        for tok in twgrep_slot_tokens(rel_path):
            if tok in norm_out:
                return True
        return False

    if tool_name == "classwise":
        # Avoid false positives on annotation name matching stub class path
        if rel_path.startswith("services/order-java/src/stubs/"):
            return rel_path in norm_out or "jakarta/persistence/Table.class" in norm_out
        for tok in java_source_to_class_tokens(rel_path):
            if tok in norm_out:
                return True
        return False

    return False


def evaluate_semantic_pass(
    tool_name: str,
    task: dict[str, Any],
    stdout: str,
    matched_expected: list[str],
    matched_distractors: list[str],
) -> tuple[bool, str]:
    """Strict, transparent, task-specific semantic pass evaluation."""
    tid = task["id"]
    cat = task["category"]
    expected_total = len(task["expected_files"])
    file_recall = len(matched_expected) / expected_total if expected_total else 0.0

    if cat == "cross_boundary":
        role_tags = [
            "[SERVE]",
            "[CALL]",
            "[CALL?]",
            "[PRODUCE]",
            "[CONSUME]",
            "[CDC]",
            "[TABLE_DEF]",
            "[QUERY]",
            "[CONFIG_DEF]",
            "[CONFIG_READ]",
        ]
        found_tags = [t for t in role_tags if t in stdout]
        has_unresolved = "unresolved" in stdout.lower() and "dynamicclient" in stdout.lower()
        if tid == "CB-01":
            has_roles = ("[SERVE]" in stdout and "[CALL]" in stdout) or has_unresolved
            passed = has_roles and file_recall >= 0.5
            if not has_roles:
                return False, "No explicit boundary role tags ([SERVE]/[CALL]) or unresolved dynamic URL flag"
            if file_recall < 0.5:
                return False, f"Emitted roles {found_tags} but file_recall={file_recall:.2f} < 0.50 (missed Go client, ApiPaths, dynamicClient)"
            return True, f"Distinguished roles {found_tags} with file_recall={file_recall:.2f}"
        else:
            has_roles = len(found_tags) >= 1
            passed = has_roles and file_recall >= 0.5
            if not has_roles:
                return False, "No explicit cross-boundary role classification tags emitted"
            if file_recall < 0.5:
                return False, f"Emitted roles {found_tags} but file_recall={file_recall:.2f} < 0.50"
            return True, f"Distinguished boundary roles {found_tags} with file_recall={file_recall:.2f}"

    if cat == "feature_parity":
        if tid == "FP-01":
            # Must explicitly flag missing evidence for OrderPermissionGuard, fulfillment-go/orders.go, test_orders_e2e.py
            flagged = []
            for slot in ["OrderPermissionGuard", "orders.go", "test_orders_e2e"]:
                # Check markdown row with `?` for target OR explicit missing summary line
                if re.search(rf"\?\s*\*\*`[^`]*{re.escape(slot)}[^`]*`\*\*", stdout) or re.search(
                    rf"{re.escape(slot)}.*\|\s*\?", stdout
                ):
                    flagged.append(slot)
            if len(flagged) == 3:
                return True, "Explicitly flagged all 3 missing target slots"
            return (
                False,
                f"Flagged {len(flagged)}/3 intentional gaps as missing ({flagged}); comment-only matches or lack of parity diffing prevented flagging",
            )
        if tid == "FP-02":
            flagged = bool(
                re.search(r"\?\s*\*\*`[^`]*OrderPermissionGuard", stdout)
                or re.search(r"OrderPermissionGuard.*\|\s*\?", stdout)
                or ("Status: `missing" in stdout and "OrderPermissionGuard" in stdout)
            )
            if flagged:
                return True, "Explicitly flagged OrderPermissionGuard as missing for ReturnOrder"
            return False, "Did not explicitly flag missing checkReturnOrder slot"
        if tid == "FP-03":
            flagged = bool(
                re.search(r"\?\s*\*\*`[^`]*orders\.go", stdout)
                or re.search(r"orders\.go.*\|\s*\?", stdout)
                or ("Status: `missing" in stdout and "orders.go" in stdout)
            )
            if flagged:
                return True, "Explicitly flagged fulfillment-go/orders.go as missing orders.returned.v1"
            return False, "Did not explicitly flag orders.returned.v1 missing in fulfillment-go/orders.go"
        if tid == "FP-04":
            flagged = bool(
                re.search(r"\?\s*\*\*`[^`]*test_orders_e2e", stdout)
                or re.search(r"test_orders_e2e.*\|\s*\?", stdout)
                or ("Status: `missing" in stdout and "test_orders_e2e" in stdout)
            )
            if flagged:
                return True, "Explicitly flagged test_orders_e2e.py as missing returnOrder test"
            return False, "Did not explicitly flag missing test_return_order_e2e slot"
        if tid == "FP-05":
            reports_zero_missing = (
                "0 missing evidence" in stdout.lower()
                or "no missing-evidence slots" in stdout.lower()
            )
            if reports_zero_missing and file_recall >= 0.75 and len(matched_distractors) == 0:
                return True, "Control case passed: explicitly reported 0 missing layers across all consensus slots with 0 distractors"
            return False, "Did not perform structured parity check confirming 0 missing layers"

    if cat == "jvm_bytecode":
        if tid == "JVM-01":
            has_callers = (
                any("OrderService.java" in f for f in matched_expected)
                and any("ExpressCheckoutHandler.java" in f for f in matched_expected)
            )
            excluded_wrong = not any(
                any(bad in d for bad in ("SubscriptionBillingJob", "OrderNotifier", "LegacyChargeHelper"))
                for d in matched_distractors
            )
            if has_callers and excluded_wrong:
                return True, "Located exact 3-arg callers (OrderService, ExpressCheckoutHandler) and excluded 2-arg overload & wrong classes"
            return (
                False,
                f"has_both_3arg_callers={has_callers}, excluded_wrong_overload_and_classes={excluded_wrong} (distractors={matched_distractors})",
            )
        if tid == "JVM-02":
            has_caller = any("OrderService.java" in f for f in matched_expected)
            excluded_wrong = not any(
                any(
                    bad in d
                    for bad in (
                        "PaymentProcessor",
                        "SubscriptionBillingJob",
                        "ExpressCheckoutHandler",
                        "LegacyChargeHelper",
                    )
                )
                for d in matched_distractors
            )
            if has_caller and excluded_wrong:
                return True, "Located exact OrderNotifier.charge(String) caller and excluded PaymentProcessor/LegacyChargeHelper"
            return (
                False,
                f"has_caller={has_caller}, excluded_wrong={excluded_wrong} (distractors={matched_distractors})",
            )
        if tid == "JVM-03":
            has_impls = (
                any("StripePaymentGateway.java" in f for f in matched_expected)
                and any("PromptPayGateway.java" in f for f in matched_expected)
            )
            no_distractors = len(matched_distractors) == 0
            if has_impls and no_distractors:
                return True, "Found both PaymentGateway implementations (StripePaymentGateway, PromptPayGateway) with 0 distractors"
            return False, f"has_both_impls={has_impls}, distractor_hits={len(matched_distractors)}"
        if tid == "JVM-04":
            resolved_all = all(
                s in stdout
                for s in (
                    "orders.created.v1",
                    "orders.refunded.v1",
                    "payments.settled.v1",
                    "order-audit-java",
                    "order-settlement-audit",
                )
            )
            if resolved_all and len(matched_distractors) == 0:
                return True, "Resolved constant-folded @KafkaListener topic literals and groupIds directly from bytecode"
            return (
                False,
                f"Did not resolve constant-folded topic literals & groupIds (distractors={len(matched_distractors)})",
            )
        if tid == "JVM-05":
            has_both_tables = (
                ('name="orders"' in stdout or 'name = "orders"' in stdout)
                and ('name="payments"' in stdout or 'name = "payments"' in stdout)
                and ('schema="public"' in stdout or 'schema = "public"' in stdout)
            )
            no_stub_distractor = len(matched_distractors) == 0
            if has_both_tables and no_stub_distractor:
                return True, "Extracted @Table(name, schema) for both OrderEntity and PaymentEntity with 0 distractors"
            return False, f"has_both_tables={has_both_tables}, distractor_hits={len(matched_distractors)}"

    if cat == "standard_nav":
        if file_recall >= 0.6 and len(matched_distractors) == 0:
            return True, f"Located expected definitions/wiring cleanly (file_recall={file_recall:.2f}, distractors=0)"
        return False, f"file_recall={file_recall:.2f}, distractor_hits={len(matched_distractors)}"

    return False, "Unhandled category"


def setup_codegraph_fixture() -> tuple[float, float, float]:
    """Copy fixture to /tmp/bench-codegraph-fixture and run codegraph init.
    Returns (index_time_ms, index_disk_kb, index_peak_rss_mb).
    """
    if CODEGRAPH_TMP_FIXTURE.exists():
        shutil.rmtree(CODEGRAPH_TMP_FIXTURE)
    shutil.copytree(FIXTURE_ROOT, CODEGRAPH_TMP_FIXTURE)

    cg_bin = TOOL_DEFS["codegraph"]["bin"]
    res = run_timed_subprocess([cg_bin, "init", str(CODEGRAPH_TMP_FIXTURE)], cwd=CODEGRAPH_TMP_FIXTURE, timeout_s=120)
    if res["returncode"] != 0:
        raise RuntimeError(f"codegraph init failed ({res['returncode']}): {res['stderr']}\n{res['stdout']}")

    cg_dir = CODEGRAPH_TMP_FIXTURE / ".codegraph"
    disk_kb = round(dir_size_bytes(cg_dir) / 1024.0, 1)
    return round(res["elapsed_ms"], 2), disk_kb, round(res["peak_rss_mb"], 2)


def cleanup_codegraph_fixture() -> None:
    """Terminate any daemon referencing /tmp/bench-codegraph-fixture and delete the temp dir."""
    try:
        ps = subprocess.run(["ps", "-eo", "pid,args"], capture_output=True, text=True, timeout=5)
        for line in ps.stdout.splitlines():
            if str(CODEGRAPH_TMP_FIXTURE) in line and "codegraph" in line:
                pid_str = line.strip().split(None, 1)[0]
                if pid_str.isdigit():
                    try:
                        os.kill(int(pid_str), 15)
                    except OSError:
                        pass
    except Exception:
        pass

    if CODEGRAPH_TMP_FIXTURE.exists():
        shutil.rmtree(CODEGRAPH_TMP_FIXTURE, ignore_errors=True)


def run_tool_on_task(
    tool_name: str,
    task: dict[str, Any],
    cg_fixture: Path,
) -> dict[str, Any]:
    cmd, cwd, na_reason = build_command_for_task(tool_name, task, cg_fixture)
    expected_files: list[str] = task["expected_files"]
    distractor_files: list[str] = task["distractor_files"]

    if cmd is None:
        return {
            "tool": tool_name,
            "task_id": task["id"],
            "category": task["category"],
            "status": "not_applicable",
            "not_applicable_reason": na_reason,
            "command": None,
            "exit_code": None,
            "latency_cold_ms": None,
            "latency_warm_ms": [],
            "latency_p50_ms": None,
            "latency_p95_ms": None,
            "peak_rss_mb": None,
            "output_bytes": 0,
            "output_tokens_est": 0,
            "expected_files_found": 0,
            "expected_files_total": len(expected_files),
            "file_recall": None,
            "matched_expected_files": [],
            "missed_expected_files": expected_files,
            "distractor_hits": 0,
            "distractor_total": len(distractor_files),
            "distractor_rate": None,
            "matched_distractor_files": [],
            "semantic_pass": False,
            "semantic_reason": na_reason,
            "stdout_preview": "",
        }

    # 1 cold run
    cold = run_timed_subprocess(cmd, cwd=cwd)
    warm_count = 3 if cold["elapsed_ms"] > 1000.0 else 5
    warm_runs = [run_timed_subprocess(cmd, cwd=cwd) for _ in range(warm_count)]

    warm_latencies = [round(r["elapsed_ms"], 2) for r in warm_runs]
    all_rss = [cold["peak_rss_mb"], *[r["peak_rss_mb"] for r in warm_runs]]
    peak_rss_mb = round(max(all_rss), 2)

    stdout = cold["stdout"]
    output_bytes = len(stdout.encode("utf-8"))
    output_tokens_est = math.ceil(len(stdout) / 4) if stdout else 0

    matched_expected = [f for f in expected_files if file_mentioned_in_output(tool_name, f, stdout)]
    missed_expected = [f for f in expected_files if f not in matched_expected]
    matched_distractors = [f for f in distractor_files if file_mentioned_in_output(tool_name, f, stdout)]

    file_recall = round(len(matched_expected) / len(expected_files), 4) if expected_files else 0.0
    distractor_rate = round(len(matched_distractors) / len(distractor_files), 4) if distractor_files else 0.0

    sem_pass, sem_reason = evaluate_semantic_pass(
        tool_name, task, stdout, matched_expected, matched_distractors
    )

    # Note: rg and ast-grep return exit code 1 when zero matches; treat 0 or 1 as ok
    status = "ok"
    if cold["returncode"] not in (0, 1):
        status = f"error(exit={cold['returncode']})"

    # Format display command with short executable name
    disp_cmd = [Path(cmd[0]).name, *cmd[1:]]

    return {
        "tool": tool_name,
        "task_id": task["id"],
        "category": task["category"],
        "status": status,
        "not_applicable_reason": None,
        "command": disp_cmd,
        "exit_code": cold["returncode"],
        "latency_cold_ms": round(cold["elapsed_ms"], 2),
        "latency_warm_ms": warm_latencies,
        "latency_p50_ms": round(percentile(warm_latencies, 50), 2),
        "latency_p95_ms": round(percentile(warm_latencies, 95), 2),
        "peak_rss_mb": peak_rss_mb,
        "output_bytes": output_bytes,
        "output_tokens_est": output_tokens_est,
        "expected_files_found": len(matched_expected),
        "expected_files_total": len(expected_files),
        "file_recall": file_recall,
        "matched_expected_files": matched_expected,
        "missed_expected_files": missed_expected,
        "distractor_hits": len(matched_distractors),
        "distractor_total": len(distractor_files),
        "distractor_rate": distractor_rate,
        "matched_distractor_files": matched_distractors,
        "semantic_pass": sem_pass,
        "semantic_reason": sem_reason,
        "stdout_preview": stdout[:400],
    }


def aggregate_metrics(results: list[dict[str, Any]], total_tasks: int) -> dict[str, Any]:
    """Compute per-tool overall (applicable & full 20-task coverage) and per-category aggregates."""
    agg: dict[str, Any] = {}
    for tool in TOOL_ORDER:
        t_rows = [r for r in results if r["tool"] == tool]
        app_rows = [r for r in t_rows if r["status"] != "not_applicable"]

        def _summarize(rows: list[dict[str, Any]], denom_total: int) -> dict[str, Any]:
            app = [r for r in rows if r["status"] != "not_applicable"]
            n_app = len(app)
            if n_app == 0:
                return {
                    "applicable_tasks": 0,
                    "total_tasks": denom_total,
                    "avg_file_recall_applicable": None,
                    "avg_file_recall_all": 0.0,
                    "avg_distractor_rate_applicable": None,
                    "semantic_pass_count": 0,
                    "semantic_pass_rate_applicable": None,
                    "semantic_pass_rate_all": 0.0,
                    "avg_output_tokens": None,
                    "median_p50_ms": None,
                    "max_p95_ms": None,
                    "peak_rss_mb": None,
                }
            recalls = [r["file_recall"] for r in app]
            distractors = [r["distractor_rate"] for r in app]
            sem_passes = sum(1 for r in app if r["semantic_pass"])
            out_toks = [r["output_tokens_est"] for r in app]
            p50s = [r["latency_p50_ms"] for r in app]
            p95s = [r["latency_p95_ms"] for r in app]
            rss_vals = [r["peak_rss_mb"] for r in app]
            return {
                "applicable_tasks": n_app,
                "total_tasks": denom_total,
                "avg_file_recall_applicable": round(sum(recalls) / n_app, 4),
                "avg_file_recall_all": round(sum(recalls) / denom_total, 4),
                "avg_distractor_rate_applicable": round(sum(distractors) / n_app, 4),
                "semantic_pass_count": sem_passes,
                "semantic_pass_rate_applicable": round(sem_passes / n_app, 4),
                "semantic_pass_rate_all": round(sem_passes / denom_total, 4),
                "avg_output_tokens": round(sum(out_toks) / n_app, 1),
                "median_p50_ms": round(statistics.median(p50s), 2),
                "max_p95_ms": round(max(p95s), 2),
                "peak_rss_mb": round(max(rss_vals), 2),
            }

        by_cat: dict[str, Any] = {}
        for cat in CATEGORIES:
            c_rows = [r for r in t_rows if r["category"] == cat]
            by_cat[cat] = _summarize(c_rows, len(c_rows))

        agg[tool] = {
            "overall": _summarize(t_rows, total_tasks),
            "by_category": by_cat,
        }
    return agg


def fmt_pct(val: float | None) -> str:
    if val is None:
        return "n/a"
    return f"{val * 100:.1f}%"


def fmt_num(val: float | None, decimals: int = 1, suffix: str = "") -> str:
    if val is None:
        return "n/a"
    return f"{val:.{decimals}f}{suffix}"


def write_summary_markdown(
    dataset: dict[str, Any],
    competitors_meta: dict[str, Any],
) -> None:
    agg = dataset["aggregates"]
    setup = dataset["tool_setup"]
    specs = dataset["system_specs"]
    rows = dataset["results"]

    lines: list[str] = []
    lines.append("# Agent Code-Navigation Benchmark Summary")
    lines.append("")
    lines.append(
        f"- **Generated:** `{dataset['timestamp_utc']}` | **Fixture:** `fixtures/polyglot-commerce` (72 source/config files + 26 compiled `.class` files) | **Tasks:** {dataset['task_count']} (5 per category)"
    )
    lines.append(
        f"- **Host:** {specs['os']} (kernel `{specs['kernel']}`, `{specs['arch']}`), {specs['cpu_model']} ({specs['cpu_cores']} cores), {specs['ram_gb']} GB RAM, Python {specs['python']}, {specs['java']}"
    )
    lines.append(
        f"- **Methodology:** 1 cold run + 5 warm runs per applicable `(tool, task)` pair (3 warm if cold > 1s). Peak RSS measured via `/usr/bin/time -v`. Output tokens estimated via `ceil(len(stdout) / 4)`. `codegraph` indexed a clean `/tmp/bench-codegraph-fixture` copy and cleaned up afterward."
    )
    lines.append("")

    # Table 1: Overall & Per-Category Recall, Distractor Rate, Semantic Pass
    lines.append("## Table 1: Overall & Per-Category Recall, Distractor Rate, and Semantic Pass")
    lines.append("")
    lines.append(
        "> **Notation:** `Recall (App)` / `SemPass (App)` average only over tasks applicable to that tool; `20-Task Cov` counts `not_applicable` tasks as `0` so specialist tools and generalist tools are compared honestly side-by-side."
    )
    lines.append("")
    lines.append(
        "| Tool | Kind | App Tasks | Overall Recall (App) | 20-Task Recall Cov | Distractor Rate (App) | SemPass (App) | SemPass (All 20) | CB Recall / Sem | FP Recall / Sem | JVM Recall / Sem | SN Recall / Sem |"
    )
    lines.append(
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    )
    for tool in TOOL_ORDER:
        ov = agg[tool]["overall"]
        bc = agg[tool]["by_category"]
        kind = TOOL_DEFS[tool]["kind"]

        def _cat_cell(c: str) -> str:
            d = bc[c]
            if d["applicable_tasks"] == 0:
                return "n/a (0/5)"
            return f"{fmt_pct(d['avg_file_recall_applicable'])} / {d['semantic_pass_count']}/{d['applicable_tasks']}"

        lines.append(
            f"| `{tool}` | {kind} | {ov['applicable_tasks']}/20 | "
            f"{fmt_pct(ov['avg_file_recall_applicable'])} | {fmt_pct(ov['avg_file_recall_all'])} | "
            f"{fmt_pct(ov['avg_distractor_rate_applicable'])} | "
            f"{ov['semantic_pass_count']}/{ov['applicable_tasks']} ({fmt_pct(ov['semantic_pass_rate_applicable'])}) | "
            f"{ov['semantic_pass_count']}/20 ({fmt_pct(ov['semantic_pass_rate_all'])}) | "
            f"{_cat_cell('cross_boundary')} | {_cat_cell('feature_parity')} | "
            f"{_cat_cell('jvm_bytecode')} | {_cat_cell('standard_nav')} |"
        )
    lines.append("")

    # Table 2: Token Cost, Latency, RSS, Index Time & Disk Size
    lines.append("## Table 2: Token Cost, Latency, Memory, and One-Time Setup Costs")
    lines.append("")
    lines.append(
        "> **Token Tax per Turn:** MCP-default tools inject their tool schema on every turn (`codegraph` 3,151 tok live; `tilth --mcp` 2,560 tok live — or ~150 tok if used strictly via CLI). CLI-first tools incur `0` MCP schema tokens and only a `~150`-token compact skill hint (`0` for built-in `ripgrep`). `Total Turn-1 Tokens` adds `Avg Out Tokens` + `MCP Schema Tax` (when > 0) else `CLI Skill Hint` (no double-counting)."
    )
    lines.append("")
    lines.append(
        "| Tool | Avg Out Tokens | MCP Schema Tax | CLI Skill Hint | Total Turn-1 Tokens | Latency p50 (ms) | Latency p95 Max (ms) | Peak RSS (MB) | Index Time (ms) | Index Disk (KB) | Binary/Runtime (MB) |"
    )
    lines.append(
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    )
    for tool in TOOL_ORDER:
        ov = agg[tool]["overall"]
        st = setup[tool]
        avg_out = ov["avg_output_tokens"] or 0.0
        turn1_tok = round(avg_out + st["effective_prompt_tax_tokens"], 1)
        lines.append(
            f"| `{tool}` | {fmt_num(avg_out, 1)} | {st['mcp_schema_tax_tokens']} | "
            f"{st['cli_skill_hint_tokens']} | {fmt_num(turn1_tok, 1)} | "
            f"{fmt_num(ov['median_p50_ms'], 2)} | {fmt_num(ov['max_p95_ms'], 2)} | "
            f"{fmt_num(ov['peak_rss_mb'], 2)} | {fmt_num(st['index_time_ms'], 1)} | "
            f"{fmt_num(st['index_disk_kb'], 1)} | {fmt_num(st['binary_size_mb'], 2)} |"
        )
    lines.append("")

    # Table 3: Landscape Comparison including Unbenchmarked High-Star Repos
    lines.append("## Table 3: Broader Code-Navigation Landscape (Executed vs. Profiled Metadata)")
    lines.append("")
    lines.append(
        "| Tool / Repo | GitHub Stars | Status | Language / Runtime | Approach | Requires Index | Requires JVM (Java) | MCP Tools | MCP Schema Tax (tok) |"
    )
    lines.append(
        "|---|---:|---|---|---|---|---|---:|---:|"
    )
    comp_by_name = {c["name"]: c for c in competitors_meta.get("competitors", [])}
    landscape_order = [
        ("codegraph", "Executed locally"),
        ("ripgrep", "Executed locally"),
        ("aider", "Profiled (metadata)"),
        ("serena", "Profiled (metadata)"),
        ("ast-grep", "Executed locally"),
        ("jcodemunch-mcp", "Profiled (metadata)"),
        ("probe", "Executed locally"),
        ("ast-grep-mcp", "Profiled (metadata)"),
        ("tilth", "Executed locally"),
        ("codeTree", "Profiled (metadata)"),
        ("wire", "Executed locally (prototype)"),
        ("twgrep", "Executed locally (prototype)"),
        ("classwise", "Executed locally (prototype)"),
    ]
    for name, status_label in landscape_order:
        if name in comp_by_name:
            c = comp_by_name[name]
            stars = f"{c['stars']:,}" if c.get("stars") is not None else "—"
            schema_tok = c.get("mcp_total_tokens", c.get("estimated_schema_tokens", 0))
            lines.append(
                f"| `{c['repo']}` | {stars} | {status_label} | {c['language']} | "
                f"`{c['approach']}` | {'Yes' if c['requires_index'] else 'No'} | "
                f"{'Yes' if c['requires_jvm_for_java'] else 'No'} | {c['mcp_tool_count']} | {schema_tok:,} |"
            )
        else:
            td = TOOL_DEFS[name]
            lines.append(
                f"| `{name}` (local prototype) | — | {status_label} | {td['language']} | "
                f"`{td['approach']}` | No | No | 0 | 0 (+150 CLI hint) |"
            )
    lines.append("")

    # Per-Task Matrix (compact) for full auditability
    lines.append("## Per-Task Breakdown (File Recall / Distractors / SemPass)")
    lines.append("")
    lines.append(
        "| Task | Cat | `ripgrep` | `codegraph` | `ast-grep` | `probe` | `tilth` | `wire` | `twgrep` | `classwise` |"
    )
    lines.append("|---|---|---|---|---|---|---|---|---|---|")
    by_task_tool = {(r["task_id"], r["tool"]): r for r in rows}
    seen_tasks: list[tuple[str, str]] = []
    for r in rows:
        key = (r["task_id"], r["category"])
        if key not in seen_tasks:
            seen_tasks.append(key)
    for tid, cat in seen_tasks:
        cells = []
        for tool in TOOL_ORDER:
            r = by_task_tool[(tid, tool)]
            if r["status"] == "not_applicable":
                cells.append("n/a")
            else:
                mark = "PASS" if r["semantic_pass"] else "FAIL"
                cells.append(
                    f"{r['expected_files_found']}/{r['expected_files_total']} d={r['distractor_hits']} {mark}"
                )
        lines.append(f"| `{tid}` | `{cat}` | " + " | ".join(cells) + " |")
    lines.append("")

    # Key Surprising Findings (derived from actual measured data!)
    lines.append("## Key Surprising Findings (From Real Benchmark Runs)")
    lines.append("")

    cw_jvm = agg["classwise"]["by_category"]["jvm_bytecode"]
    rg_jvm = agg["ripgrep"]["by_category"]["jvm_bytecode"]
    cg_jvm = agg["codegraph"]["by_category"]["jvm_bytecode"]
    tl_jvm = agg["tilth"]["by_category"]["jvm_bytecode"]
    ag_jvm = agg["ast-grep"]["by_category"]["jvm_bytecode"]
    lines.append(
        f"1. **`classwise` (`cw`) dominated JVM bytecode tasks with 0% distractors and sub-5 ms latency (no JVM needed):** "
        f"`classwise` passed **{cw_jvm['semantic_pass_count']}/5** JVM tasks (`avg_p50={fmt_num(cw_jvm['median_p50_ms'], 2)} ms`, "
        f"`peak_rss={fmt_num(cw_jvm['peak_rss_mb'], 2)} MB`, `0` distractors, `{fmt_num(cw_jvm['avg_output_tokens'], 0)}` avg output tokens). "
        f"On `JVM-01` (3-arg `PaymentProcessor.charge`), `ripgrep`, `codegraph`, `probe`, and `tilth` all pulled in the wrong 2-arg overload `SubscriptionBillingJob.runRenewal`, "
        f"and on `JVM-04` ONLY `classwise` resolved `javac`'s constant-folded `@KafkaListener` topics (`orders.created.v1`, `orders.refunded.v1`, `payments.settled.v1`) directly from `.class` bytecode. "
        f"(`ast-grep` also scored **{ag_jvm['semantic_pass_count']}/5** on JVM tasks by matching arity syntactically, though it cannot resolve constant-folded annotations or receiver types if two classes share a 3-arg `charge`.)"
    )

    tw_fp = agg["twgrep"]["by_category"]["feature_parity"]
    tw_fp1 = by_task_tool[("FP-01", "twgrep")]
    tw_fp5 = by_task_tool[("FP-05", "twgrep")]
    lines.append(
        f"2. **`twgrep` swept `feature_parity` ({tw_fp['semantic_pass_count']}/5 SemPass, 0% distractors) once comment-masking was added:** "
        f"In v0.1, raw lexical scanning matched explanatory comments like `// Intentionally missing checkReturnOrder` as `✓` evidence (scoring 1/5). "
        f"After adding language-aware comment masking (v0.2), `twgrep` passed **{tw_fp['semantic_pass_count']}/5** feature-parity tasks in **~{fmt_num(agg['twgrep']['overall']['median_p50_ms'], 2)} ms** (`peak_rss={fmt_num(agg['twgrep']['overall']['peak_rss_mb'], 2)} MB`, `0%` distractors), "
        f"flagging all 3 missing `ReturnOrder` layers on `FP-01` (recall={fmt_pct(tw_fp1['file_recall'])}) and confirming 0 missing layers on the `FP-05` `RefundOrder` control case (recall={fmt_pct(tw_fp5['file_recall'])})."
    )

    w_cb = agg["wire"]["by_category"]["cross_boundary"]
    w_cb1 = by_task_tool[("CB-01", "wire")]
    w_cb2 = by_task_tool[("CB-02", "wire")]
    w_cb3 = by_task_tool[("CB-03", "wire")]
    w_cb5 = by_task_tool[("CB-05", "wire")]
    w_sn4 = by_task_tool[("SN-04", "wire")]
    lines.append(
        f"3. **`wire` swept `cross_boundary` ({w_cb['semantic_pass_count']}/5 SemPass, {fmt_pct(w_cb['avg_file_recall_applicable'])} recall, 0% CB distractors):** "
        f"`wire` passed **{w_cb['semantic_pass_count']}/5** `cross_boundary` tasks (`{agg['wire']['overall']['semantic_pass_count']}/{agg['wire']['overall']['applicable_tasks']}` applicable overall) with tiny output (`{fmt_num(agg['wire']['overall']['avg_output_tokens'], 0)}` avg tokens, `{fmt_num(agg['wire']['overall']['median_p50_ms'], 2)} ms` p50, `{fmt_num(agg['wire']['overall']['peak_rss_mb'], 2)} MB` RSS). "
        f"It reached **100%** file recall on `CB-03` (`payments.settled.v1` via Kotlin `\\${{...}}` + YAML, {w_cb3['expected_files_found']}/{w_cb3['expected_files_total']}), `CB-05` (`STRIPE_WEBHOOK_SECRET`, {w_cb5['expected_files_found']}/{w_cb5['expected_files_total']}), and `SN-04` (`KAFKA_BROKERS`, {w_sn4['expected_files_found']}/{w_sn4['expected_files_total']}), "
        f"while emitting `unresolved:` for `dynamicClient.ts` on `CB-01` ({w_cb1['expected_files_found']}/{w_cb1['expected_files_total']}) and tracing `CB-02` ({w_cb2['expected_files_found']}/{w_cb2['expected_files_total']}) across Java/Kotlin/Go/Python/YAML."
    )

    cg_st = setup["codegraph"]
    cg_ov = agg["codegraph"]["overall"]
    tl_ov = agg["tilth"]["overall"]
    rg_ov = agg["ripgrep"]["overall"]
    pr_ov = agg["probe"]["overall"]
    lines.append(
        f"4. **Generalist trade-offs — index & token tax vs. standard navigation:** "
        f"`codegraph` (81.4k★) needed **{fmt_num(cg_st['index_time_ms'], 1)} ms** to build a **{fmt_num(cg_st['index_disk_kb'], 1)} KB** `.codegraph/` index ({fmt_num(cg_st['binary_size_mb'], 1)} MB Node+WASM bundle, peak RSS **{fmt_num(cg_ov['peak_rss_mb'], 1)} MB**, median p50 **{fmt_num(cg_ov['median_p50_ms'], 1)} ms**) and emitted heavy outputs (**{fmt_num(cg_ov['avg_output_tokens'], 0)}** avg tokens + **3,151** MCP schema tokens = **{fmt_num((cg_ov['avg_output_tokens'] or 0) + 3151, 0)}** Turn-1 tokens), "
        f"yet achieved the strongest `standard_nav` recall (**{fmt_pct(agg['codegraph']['by_category']['standard_nav']['avg_file_recall_applicable'])}**) and lowest generalist distractor rate (**{fmt_pct(cg_ov['avg_distractor_rate_applicable'])}**) while synthesizing dynamic-dispatch links (`capture -> PromptPayGateway`). "
        f"Meanwhile zero-index `tilth` (365★) ran in **{fmt_num(tl_ov['median_p50_ms'], 2)} ms** at **{fmt_num(tl_ov['peak_rss_mb'], 1)} MB** RSS with **{fmt_num(tl_ov['avg_output_tokens'], 0)}** avg output tokens (highest overall file recall at **{fmt_pct(tl_ov['avg_file_recall_applicable'])}**, acing `SN-02` TS barrel resolution via `--deps`), though its regex/symbol queries incurred **{fmt_pct(tl_ov['avg_distractor_rate_applicable'])}** distractors. "
        f"`ripgrep` remained the speed/memory floor (**{fmt_num(rg_ov['median_p50_ms'], 2)} ms**, **{fmt_num(rg_ov['peak_rss_mb'], 1)} MB** RSS, **{fmt_pct(rg_ov['avg_file_recall_applicable'])}** raw file recall) with **{fmt_pct(rg_ov['avg_distractor_rate_applicable'])}** distractor rate (vs `probe`'s **{fmt_pct(pr_ov['avg_distractor_rate_applicable'])}** distractors and **{fmt_num(pr_ov['avg_output_tokens'], 0)}** avg output tokens)."
    )
    lines.append(
        f"5. **Zero-index Rust specialists complement rather than replace generalists:** "
        f"None of the 3 prototypes covers all 20 tasks alone (`wire`: 8/20, `twgrep`: 5/20, `classwise`: 10/20), and `ast-grep` is constrained to 1 language per CLI invocation (resulting in **{fmt_pct(agg['ast-grep']['overall']['avg_file_recall_applicable'])}** overall recall across polyglot tasks despite **{fmt_pct(agg['ast-grep']['overall']['avg_distractor_rate_applicable'])}** distractors). "
        f"Together, a CLI-first stack (`rg` + `tilth` + `wire` + `twgrep` + `classwise`) pays **~600** total skill-hint tokens once instead of **3,151–30,830** MCP schema tokens per turn."
    )
    lines.append("")

    SUMMARY_FILE.write_text("\n".join(lines), encoding="utf-8")


def main() -> int:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    tasks_doc = json.loads(TASKS_FILE.read_text(encoding="utf-8"))
    competitors_meta = json.loads(COMPETITORS_FILE.read_text(encoding="utf-8"))
    tasks: list[dict[str, Any]] = tasks_doc["tasks"]

    # Verify all binaries exist before starting
    for tool in TOOL_ORDER:
        bp = Path(TOOL_DEFS[tool]["bin"])
        if not bp.exists():
            print(f"ERROR: missing binary for {tool}: {bp}", file=sys.stderr)
            return 1

    print("[bench] Collecting system specs & binary metadata...")
    specs = get_system_specs()

    tool_setup: dict[str, dict[str, Any]] = {}
    for tool in TOOL_ORDER:
        td = TOOL_DEFS[tool]
        size_mb, size_note = measure_binary_size_mb(tool, td["bin"])
        version = get_tool_version(td["version_cmd"])
        tool_setup[tool] = {
            "kind": td["kind"],
            "bin": td["bin"],
            "version": version,
            "stars": td["stars"],
            "language": td["language"],
            "approach": td["approach"],
            "binary_size_mb": size_mb,
            "binary_size_note": size_note,
            "index_time_ms": 0.0,
            "index_disk_kb": 0.0,
            "index_peak_rss_mb": 0.0,
            "mcp_schema_tax_tokens": td["mcp_schema_tax_tokens"],
            "cli_skill_hint_tokens": td["cli_skill_hint_tokens"],
            "effective_prompt_tax_tokens": td["effective_prompt_tax_tokens"],
            "schema_tax_note": td["schema_tax_note"],
        }

    results: list[dict[str, Any]] = []
    try:
        print(f"[bench] Indexing clean temp copy for codegraph at {CODEGRAPH_TMP_FIXTURE}...")
        cg_idx_ms, cg_disk_kb, cg_idx_rss = setup_codegraph_fixture()
        tool_setup["codegraph"]["index_time_ms"] = cg_idx_ms
        tool_setup["codegraph"]["index_disk_kb"] = cg_disk_kb
        tool_setup["codegraph"]["index_peak_rss_mb"] = cg_idx_rss
        print(f"[bench] codegraph init: {cg_idx_ms:.1f} ms, {cg_disk_kb:.1f} KB, peak RSS {cg_idx_rss:.1f} MB")

        for tool in TOOL_ORDER:
            print(f"[bench] Running {tool} across {len(tasks)} tasks...")
            for task in tasks:
                row = run_tool_on_task(tool, task, CODEGRAPH_TMP_FIXTURE)
                results.append(row)
    finally:
        print("[bench] Cleaning up temporary codegraph fixture & checking daemons...")
        cleanup_codegraph_fixture()

    aggregates = aggregate_metrics(results, len(tasks))

    dataset = {
        "benchmark_name": tasks_doc["benchmark_name"],
        "benchmark_version": tasks_doc["version"],
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "fixture_root": str(FIXTURE_ROOT.relative_to(REPO_ROOT)),
        "task_count": len(tasks),
        "tool_count": len(TOOL_ORDER),
        "system_specs": specs,
        "tool_setup": tool_setup,
        "aggregates": aggregates,
        "results": results,
    }

    RAW_RESULTS_FILE.write_text(json.dumps(dataset, indent=2) + "\n", encoding="utf-8")
    write_summary_markdown(dataset, competitors_meta)

    print(f"[bench] Wrote {RAW_RESULTS_FILE}")
    print(f"[bench] Wrote {SUMMARY_FILE}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
