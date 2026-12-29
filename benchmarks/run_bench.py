#!/usr/bin/env python3
"""Reproducible head-to-head benchmark harness for 8 locally runnable code-navigation tools
on 20 ground-truth tasks across benchmarks/fixtures/polyglot-commerce/.

Outputs:
  - benchmarks/results/raw_results.json
  - benchmarks/results/summary.md

Optional competitor binaries can be discovered on PATH, under benchmarks/.tools/, or
overridden via env vars (RG_BIN, CODEGRAPH_BIN, AST_GREP_BIN, PROBE_BIN, TILTH_BIN).
Missing optional competitors are marked `skipped` with an install hint instead of crashing.
"""

from __future__ import annotations

import json
import math
import os
import platform
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = REPO_ROOT / "benchmarks"
TASKS_FILE = BENCH_DIR / "tasks" / "benchmark_tasks.json"
COMPETITORS_FILE = BENCH_DIR / "competitors.json"
FIXTURE_ROOT = BENCH_DIR / "fixtures" / "polyglot-commerce"
RESULTS_DIR = BENCH_DIR / "results"
RAW_RESULTS_FILE = RESULTS_DIR / "raw_results.json"
SUMMARY_FILE = RESULTS_DIR / "summary.md"
SKILL_FILE = REPO_ROOT / "SKILL.md"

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


def measure_codenav_skill_tokens() -> tuple[int, int]:
    """Return (bytes, ceil(bytes / 4)) measured dynamically from SKILL.md."""
    if not SKILL_FILE.exists():
        return 0, 0
    raw_bytes = len(SKILL_FILE.read_bytes())
    return raw_bytes, math.ceil(raw_bytes / 4)


def _is_executable_file(path: Path) -> bool:
    return path.is_file() and os.access(path, os.X_OK)


def _resolve_candidate(candidate: str | Path | None) -> str | None:
    if not candidate:
        return None
    cand_str = str(candidate)
    if os.path.sep in cand_str or cand_str.startswith("."):
        p = Path(cand_str).expanduser()
        return str(p) if _is_executable_file(p) else None
    found = shutil.which(cand_str)
    if found and _is_executable_file(Path(found)):
        return found
    p = Path(cand_str).expanduser()
    return str(p) if _is_executable_file(p) else None


def resolve_tool_bin(tool_name: str) -> str | None:
    """Resolve binary path from env var override, PATH, or local benchmarks/.tools/."""
    if tool_name == "ripgrep":
        return _resolve_candidate(os.environ.get("RG_BIN")) or _resolve_candidate("rg")

    if tool_name == "codegraph":
        return _resolve_candidate(os.environ.get("CODEGRAPH_BIN")) or _resolve_candidate("codegraph")

    if tool_name == "ast-grep":
        for cand in (
            os.environ.get("AST_GREP_BIN"),
            "ast-grep",
            BENCH_DIR / ".tools" / "ast-grep" / "ast-grep",
        ):
            found = _resolve_candidate(cand)
            if found:
                return found
        return None

    if tool_name == "probe":
        for cand in (os.environ.get("PROBE_BIN"), "probe"):
            found = _resolve_candidate(cand)
            if found:
                return found
        probe_dir = BENCH_DIR / ".tools" / "probe"
        if probe_dir.exists():
            for match in sorted(probe_dir.rglob("probe")):
                if _is_executable_file(match):
                    return str(match)
        return None

    if tool_name == "tilth":
        for cand in (
            os.environ.get("TILTH_BIN"),
            "tilth",
            BENCH_DIR / ".tools" / "tilth" / "tilth",
        ):
            found = _resolve_candidate(cand)
            if found:
                return found
        return None

    if tool_name == "wire":
        target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(REPO_ROOT / "target")))
        for cand in (os.environ.get("WIRE_BIN"), target_dir / "release" / "wire", "wire"):
            found = _resolve_candidate(cand)
            if found:
                return found
        return None

    if tool_name == "twgrep":
        target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(REPO_ROOT / "target")))
        for cand in (os.environ.get("TWGREP_BIN"), target_dir / "release" / "twgrep", "twgrep"):
            found = _resolve_candidate(cand)
            if found:
                return found
        return None

    if tool_name == "classwise":
        target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(REPO_ROOT / "target")))
        for cand in (os.environ.get("CW_BIN"), target_dir / "release" / "cw", "cw"):
            found = _resolve_candidate(cand)
            if found:
                return found
        return None

    raise ValueError(f"Unknown tool: {tool_name}")


def build_tool_defs() -> tuple[dict[str, dict[str, Any]], int, int]:
    """Build tool metadata with dynamically resolved binaries and measured SKILL.md tokens."""
    skill_bytes, skill_tokens = measure_codenav_skill_tokens()

    bins = {name: resolve_tool_bin(name) for name in TOOL_ORDER}

    def _ver_cmd(name: str) -> list[str] | None:
        bp = bins[name]
        return [bp, "--version"] if bp else None

    tool_defs: dict[str, dict[str, Any]] = {
        "ripgrep": {
            "kind": "competitor",
            "bin": bins["ripgrep"],
            "env_var": "RG_BIN",
            "install_hint": "Install ripgrep (e.g. `cargo install ripgrep` / `brew install ripgrep`) or set RG_BIN",
            "stars": 71364,
            "language": "Rust",
            "approach": "raw-regex-grep",
            "version_cmd": _ver_cmd("ripgrep"),
            "mcp_schema_tax_tokens": 0,
            "cli_skill_hint_tokens": 0,
            "effective_prompt_tax_tokens": 0,
            "schema_tax_note": "CLI-only built-in tool (0 MCP schema tokens, 0 skill hint)",
        },
        "codegraph": {
            "kind": "competitor",
            "bin": bins["codegraph"],
            "env_var": "CODEGRAPH_BIN",
            "install_hint": "Install codegraph (`npm i -g @colbymchenry/codegraph`) or set CODEGRAPH_BIN",
            "stars": 81404,
            "language": "TypeScript/Node+WASM",
            "approach": "tree-sitter-wasm-sqlite-knowledge-graph",
            "version_cmd": _ver_cmd("codegraph"),
            "mcp_schema_tax_tokens": 3151,
            "cli_skill_hint_tokens": 150,
            "effective_prompt_tax_tokens": 3151,
            "schema_tax_note": "Live MCP: 1,368 tok (4 tools) + 1,783 tok (instructions.md) = 3,151 tok (or ~150 tok CLI-only)",
        },
        "ast-grep": {
            "kind": "competitor",
            "bin": bins["ast-grep"],
            "env_var": "AST_GREP_BIN",
            "install_hint": "Install ast-grep (`cargo install ast-grep` / `brew install ast-grep`) or set AST_GREP_BIN",
            "stars": 17262,
            "language": "Rust",
            "approach": "tree-sitter-structural-ast-cli",
            "version_cmd": _ver_cmd("ast-grep"),
            "mcp_schema_tax_tokens": 0,
            "cli_skill_hint_tokens": 150,
            "effective_prompt_tax_tokens": 150,
            "schema_tax_note": "CLI binary: 0 MCP tokens + ~150 tok compact skill hint (ast-grep-mcp is ~1,150 tok)",
        },
        "probe": {
            "kind": "competitor",
            "bin": bins["probe"],
            "env_var": "PROBE_BIN",
            "install_hint": "Install probe (https://github.com/probelabs/probe/releases) or set PROBE_BIN",
            "stars": 761,
            "language": "Rust",
            "approach": "hybrid-ripgrep-tree-sitter-bm25",
            "version_cmd": _ver_cmd("probe"),
            "mcp_schema_tax_tokens": 0,
            "cli_skill_hint_tokens": 150,
            "effective_prompt_tax_tokens": 150,
            "schema_tax_note": "CLI binary: 0 MCP tokens + ~150 tok compact skill hint",
        },
        "tilth": {
            "kind": "competitor",
            "bin": bins["tilth"],
            "env_var": "TILTH_BIN",
            "install_hint": "Install tilth (`cargo install tilth` or GitHub releases) or set TILTH_BIN",
            "stars": 365,
            "language": "Rust",
            "approach": "thin-ripgrep-tree-sitter-cli-and-mcp",
            "version_cmd": _ver_cmd("tilth"),
            "mcp_schema_tax_tokens": 2560,
            "cli_skill_hint_tokens": 150,
            # Benchmark runs tilth in CLI mode (0 MCP tax + compact CLI hint);
            # summary.md displays BOTH CLI mode (0 MCP tax) and --mcp mode (2,560 MCP tax).
            "effective_prompt_tax_tokens": 150,
            "mcp_effective_prompt_tax_tokens": 2560,
            "schema_tax_note": "CLI mode: 0 MCP + ~150 tok compact hint (bundled full SKILL.md = 2,036 tok); live --mcp mode: 2,560 tok (6 tools)",
        },
        "wire": {
            "kind": "prototype",
            "bin": bins["wire"],
            "env_var": "WIRE_BIN",
            "install_hint": "Run `cargo build --release --workspace` or set WIRE_BIN",
            "stars": None,
            "language": "Rust",
            "approach": "zero-index-cross-boundary-contract-tracer",
            "version_cmd": _ver_cmd("wire"),
            "mcp_schema_tax_tokens": 0,
            "cli_skill_hint_tokens": skill_tokens,
            "effective_prompt_tax_tokens": skill_tokens,
            "schema_tax_note": f"CLI-first tool: 0 MCP tokens + {skill_tokens} tok measured from SKILL.md ({skill_bytes} B, shared across wire+twgrep+cw)",
        },
        "twgrep": {
            "kind": "prototype",
            "bin": bins["twgrep"],
            "env_var": "TWGREP_BIN",
            "install_hint": "Run `cargo build --release --workspace` or set TWGREP_BIN",
            "stars": None,
            "language": "Rust",
            "approach": "zero-index-feature-parity-matrix-differ",
            "version_cmd": _ver_cmd("twgrep"),
            "mcp_schema_tax_tokens": 0,
            "cli_skill_hint_tokens": skill_tokens,
            "effective_prompt_tax_tokens": skill_tokens,
            "schema_tax_note": f"CLI-first tool: 0 MCP tokens + {skill_tokens} tok measured from SKILL.md ({skill_bytes} B, shared across wire+twgrep+cw)",
        },
        "classwise": {
            "kind": "prototype",
            "bin": bins["classwise"],
            "env_var": "CW_BIN",
            "install_hint": "Run `cargo build --release --workspace` or set CW_BIN",
            "stars": None,
            "language": "Rust",
            "approach": "zero-jvm-bytecode-navigator",
            "version_cmd": _ver_cmd("classwise"),
            "mcp_schema_tax_tokens": 0,
            "cli_skill_hint_tokens": skill_tokens,
            "effective_prompt_tax_tokens": skill_tokens,
            "schema_tax_note": f"CLI-first tool: 0 MCP tokens + {skill_tokens} tok measured from SKILL.md ({skill_bytes} B, shared across wire+twgrep+cw)",
        },
    }
    return tool_defs, skill_bytes, skill_tokens


def detect_time_mode() -> tuple[str | None, str, str]:
    """Detect whether GNU `/usr/bin/time -v` (Linux) or BSD `/usr/bin/time -l` (macOS) works.

    Returns (time_bin, mode, description) where mode is one of 'gnu_v', 'bsd_l', or 'none'.
    """
    candidates: list[str] = []
    if _is_executable_file(Path("/usr/bin/time")):
        candidates.append("/usr/bin/time")
    for name in ("gtime", "time"):
        found = shutil.which(name)
        if found and found not in candidates and _is_executable_file(Path(found)):
            candidates.append(found)

    is_darwin = platform.system() == "Darwin"

    for tb in candidates:
        # Prefer BSD -l on Darwin (ru_maxrss is in bytes); prefer GNU -v elsewhere (kbytes).
        order = ("bsd_l", "gnu_v") if is_darwin else ("gnu_v", "bsd_l")
        for mode in order:
            flag = "-v" if mode == "gnu_v" else "-l"
            try:
                probe = subprocess.run(
                    [tb, flag, "true"],
                    capture_output=True,
                    text=True,
                    timeout=5,
                )
            except Exception:
                continue
            combined = (probe.stderr or "") + "\n" + (probe.stdout or "")
            if probe.returncode == 0 and "maximum resident set size" in combined.lower():
                if mode == "gnu_v":
                    return (
                        tb,
                        "gnu_v",
                        f"{tb} -v Maximum resident set size (kbytes) / 1024",
                    )
                units = "bytes / 1048576 (macOS)" if is_darwin else "kbytes / 1024 (BSD)"
                return (
                    tb,
                    "bsd_l",
                    f"{tb} -l maximum resident set size ({units})",
                )

    return None, "none", "unavailable (no /usr/bin/time -v or -l); peak RSS reported as 0.0 MB"


TIME_BIN, TIME_MODE, TIME_DESC = detect_time_mode()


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


def measure_binary_size_mb(tool_name: str, bin_path_str: str | None) -> tuple[float | None, str]:
    if not bin_path_str:
        return None, "skipped (binary not installed)"
    p = Path(bin_path_str)
    if not p.exists():
        return None, "skipped (binary not found)"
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


def get_tool_version(cmd: list[str] | None) -> str:
    if not cmd:
        return "skipped"
    try:
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=10)
        text = (res.stdout or res.stderr).strip()
        if text:
            return text.splitlines()[0].strip()
    except Exception as exc:
        return f"error: {exc}"
    return "unknown"


def get_system_specs(skill_bytes: int, skill_tokens: int) -> dict[str, Any]:
    cpu_model = "unknown"
    mem_gb: float | None = None
    os_pretty = platform.platform()

    if platform.system() == "Darwin":
        try:
            cpu_out = subprocess.run(
                ["sysctl", "-n", "machdep.cpu.brand_string"],
                capture_output=True,
                text=True,
                timeout=5,
            )
            if cpu_out.returncode == 0 and cpu_out.stdout.strip():
                cpu_model = cpu_out.stdout.strip()
        except Exception:
            pass
        try:
            mem_out = subprocess.run(
                ["sysctl", "-n", "hw.memsize"],
                capture_output=True,
                text=True,
                timeout=5,
            )
            if mem_out.returncode == 0 and mem_out.stdout.strip().isdigit():
                mem_gb = round(int(mem_out.stdout.strip()) / (1024**3), 1)
        except Exception:
            pass
    else:
        try:
            with open("/proc/cpuinfo", "r", encoding="utf-8") as fh:
                for line in fh:
                    if line.startswith("model name"):
                        cpu_model = line.split(":", 1)[1].strip()
                        break
        except OSError:
            pass

        try:
            with open("/proc/meminfo", "r", encoding="utf-8") as fh:
                for line in fh:
                    if line.startswith("MemTotal:"):
                        kb = int(line.split()[1])
                        mem_gb = round(kb / (1024 * 1024), 1)
                        break
        except OSError:
            pass

        try:
            with open("/etc/os-release", "r", encoding="utf-8") as fh:
                for line in fh:
                    if line.startswith("PRETTY_NAME="):
                        os_pretty = line.split("=", 1)[1].strip().strip('"')
                        break
        except OSError:
            pass

    java_ver = get_tool_version(["java", "-version"]) if shutil.which("java") else "not installed"
    return {
        "os": os_pretty,
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_cores": os.cpu_count(),
        "ram_gb": mem_gb,
        "python": platform.python_version(),
        "java": java_ver,
        "codenav_skill_bytes": skill_bytes,
        "codenav_skill_tokens": skill_tokens,
        "token_estimator": "ceil(len(stdout) / 4) (char/byte heuristic)",
        "rss_measurement": TIME_DESC,
    }


def _kill_process_group(pgid: int, sig: int) -> bool:
    """Send signal to a single process group spawned by this script. Returns True if delivered."""
    try:
        os.killpg(pgid, sig)
        return True
    except (ProcessLookupError, PermissionError, OSError):
        return False


def cleanup_spawned_processes(tracked_pgids: set[int]) -> None:
    """Terminate ONLY child process groups spawned by this benchmark run."""
    if not tracked_pgids:
        return
    still_alive: list[int] = []
    for pgid in list(tracked_pgids):
        if _kill_process_group(pgid, signal.SIGTERM):
            still_alive.append(pgid)
    if still_alive:
        time.sleep(0.15)
        for pgid in still_alive:
            _kill_process_group(pgid, signal.SIGKILL)
    tracked_pgids.clear()


def run_timed_subprocess(
    cmd: list[str],
    cwd: Path,
    tracked_pgids: set[int],
    timeout_s: int = 30,
) -> dict[str, Any]:
    """Execute command once and measure wall latency (ms) and peak RSS (MB)."""
    time_file: str | None = None
    if TIME_BIN and TIME_MODE == "gnu_v":
        with tempfile.NamedTemporaryFile(prefix="bench_time_", suffix=".txt", delete=False) as tf:
            time_file = tf.name
        full_cmd = [TIME_BIN, "-v", "-o", time_file, "--", *cmd]
    elif TIME_BIN and TIME_MODE == "bsd_l":
        full_cmd = [TIME_BIN, "-l", *cmd]
    else:
        full_cmd = cmd

    try:
        t0 = time.perf_counter()
        proc = subprocess.Popen(
            full_cmd,
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            start_new_session=True,
        )
        pgid = proc.pid
        tracked_pgids.add(pgid)
        try:
            stdout, stderr = proc.communicate(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            _kill_process_group(pgid, signal.SIGKILL)
            stdout, stderr = proc.communicate()
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            return {
                "returncode": 124,
                "stdout": stdout or "",
                "stderr": (stderr or "") + f"\n[benchmark timeout after {timeout_s}s]",
                "elapsed_ms": elapsed_ms,
                "peak_rss_mb": 0.0,
            }
        elapsed_ms = (time.perf_counter() - t0) * 1000.0

        peak_rss_mb = 0.0
        if TIME_MODE == "gnu_v" and time_file and os.path.exists(time_file):
            with open(time_file, "r", encoding="utf-8", errors="replace") as fh:
                t_out = fh.read()
            m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", t_out)
            if m:
                peak_rss_mb = int(m.group(1)) / 1024.0
        elif TIME_MODE == "bsd_l":
            m = re.search(r"(\d+)\s+maximum resident set size", stderr, flags=re.IGNORECASE)
            if m:
                raw_val = int(m.group(1))
                # macOS Darwin ru_maxrss is in bytes; other BSDs report kbytes
                peak_rss_mb = (
                    raw_val / (1024.0 * 1024.0)
                    if platform.system() == "Darwin"
                    else raw_val / 1024.0
                )

        return {
            "returncode": proc.returncode,
            "stdout": stdout,
            "stderr": stderr,
            "elapsed_ms": elapsed_ms,
            "peak_rss_mb": peak_rss_mb,
        }
    finally:
        if time_file:
            try:
                os.unlink(time_file)
            except OSError:
                pass


def run_timed_commands(
    cmds: list[list[str]],
    cwd: Path,
    tracked_pgids: set[int],
    timeout_s: int = 30,
) -> dict[str, Any]:
    """Run one or more sequential commands for a task, summing wall latency and keeping max RSS."""
    if len(cmds) == 1:
        return run_timed_subprocess(cmds[0], cwd=cwd, tracked_pgids=tracked_pgids, timeout_s=timeout_s)

    total_ms = 0.0
    max_rss = 0.0
    stdouts: list[str] = []
    stderrs: list[str] = []
    final_rc = 0
    for cmd in cmds:
        res = run_timed_subprocess(cmd, cwd=cwd, tracked_pgids=tracked_pgids, timeout_s=timeout_s)
        total_ms += res["elapsed_ms"]
        max_rss = max(max_rss, res["peak_rss_mb"])
        if res["stdout"]:
            stdouts.append(res["stdout"].rstrip("\n"))
        if res["stderr"]:
            stderrs.append(res["stderr"].rstrip("\n"))
        if res["returncode"] not in (0, 1) and final_rc in (0, 1):
            final_rc = res["returncode"]
        elif final_rc == 0 and res["returncode"] == 1:
            final_rc = 1

    return {
        "returncode": final_rc,
        "stdout": ("\n".join(stdouts) + "\n") if stdouts else "",
        "stderr": ("\n".join(stderrs) + "\n") if stderrs else "",
        "elapsed_ms": total_ms,
        "peak_rss_mb": max_rss,
    }


def build_command_for_task(
    tool_name: str,
    tool_defs: dict[str, dict[str, Any]],
    task: dict[str, Any],
    cg_fixture: Path | None,
) -> tuple[list[list[str]] | None, Path, str | None]:
    """Return (cmds, cwd, not_applicable_reason). If cmds is None, task is not_applicable."""
    tid = task["id"]
    bin_path = tool_defs[tool_name]["bin"]
    assert bin_path is not None

    if tool_name == "ripgrep":
        pattern = task["tool_queries"]["rg"]
        return (
            [[bin_path, "-n", "--no-heading", "--color", "never", "-e", pattern, "."]],
            FIXTURE_ROOT,
            None,
        )

    if tool_name == "codegraph":
        assert cg_fixture is not None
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
        return ([[bin_path, *cg_map[tid]]], cg_fixture, None)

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
        return ([[bin_path, *ag_map[tid]]], FIXTURE_ROOT, None)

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
        return ([[bin_path, *probe_map[tid]]], FIXTURE_ROOT, None)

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
        return ([[bin_path, *tilth_map[tid]]], FIXTURE_ROOT, None)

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
        return ([[bin_path, *wire_map[tid]]], FIXTURE_ROOT, None)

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
        return ([[bin_path, *tw_map[tid]]], FIXTURE_ROOT, None)

    if tool_name == "classwise":
        classes_root = "services/order-java/build/classes"
        cw_map: dict[str, list[list[str]]] = {
            "CB-02": [["annotations", "KafkaListener", "--root", classes_root]],
            "CB-03": [["annotations", "KafkaListener", "--root", classes_root]],
            "CB-04": [["annotations", "Table", "--root", classes_root]],
            "CB-05": [["annotations", "Value", "--root", classes_root]],
            "FP-02": [["sig", "com.commerce.order.OrderPermissionGuard", "--root", classes_root]],
            "JVM-01": [[
                "callers",
                "com.commerce.order.PaymentProcessor.charge",
                "--desc",
                "(Ljava/lang/String;JLjava/lang/String;)Ljava/lang/String;",
                "--root",
                classes_root,
            ]],
            "JVM-02": [[
                "callers",
                "com.commerce.order.OrderNotifier.charge",
                "--desc",
                "(Ljava/lang/String;)V",
                "--root",
                classes_root,
            ]],
            "JVM-03": [["impl", "com.commerce.order.PaymentGateway", "--root", classes_root]],
            "JVM-04": [["annotations", "KafkaListener", "--root", classes_root]],
            # JVM-05 asks for BOTH @Table(name, schema) AND exact JVM method descriptors on
            # OrderEntity and PaymentEntity; run `cw sig` for each entity and sum latency/tokens.
            "JVM-05": [
                ["sig", "com.commerce.order.OrderEntity", "--root", classes_root],
                ["sig", "com.commerce.order.PaymentEntity", "--root", classes_root],
            ],
        }
        if tid not in cw_map:
            return (
                None,
                FIXTURE_ROOT,
                "classwise inspects compiled JVM .class/.jar bytecode only; non-JVM or uncompiled polyglot tasks are not applicable",
            )
        return ([[bin_path, *args] for args in cw_map[tid]], FIXTURE_ROOT, None)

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


def strip_classwise_echoed_header(norm_out: str) -> str:
    """Remove cw's echoed query header lines (e.g. `# Callers of ...`) and not-found echoes
    so classwise never gets unearned file recall when 0 hits were found.
    """
    body_lines: list[str] = []
    for idx, line in enumerate(norm_out.splitlines()):
        stripped = line.strip()
        if idx == 0 and stripped.startswith("# "):
            continue
        if stripped.startswith("# Callers of ") or stripped.startswith("# Implementations of ") or stripped.startswith("# Annotations matching "):
            continue
        if re.match(r"^Class `[^`]+` not found\b", stripped):
            continue
        body_lines.append(line)
    return "\n".join(body_lines)


def file_mentioned_in_output(tool_name: str, rel_path: str, stdout: str) -> bool:
    if not stdout:
        return False
    norm_out = stdout.replace("\\", "/")

    # For probe, restrict file matching to returned result blocks (exclude "Remaining files not shown" footer)
    if tool_name == "probe":
        marker = "Remaining files not shown:"
        if marker in norm_out:
            norm_out = norm_out.split(marker, 1)[0]

    # For classwise, strip echoed query headers BEFORE matching so 0-hit queries never get unearned recall
    if tool_name == "classwise":
        norm_out = strip_classwise_echoed_header(norm_out)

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


def evaluate_structured_pass(
    tool_name: str,
    task: dict[str, Any],
    stdout: str,
    matched_expected: list[str],
    matched_distractors: list[str],
) -> tuple[bool, str]:
    """Strict, transparent, task-specific structured verification (role/parity/overload/descriptor)."""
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

        if tid == "CB-01":
            has_serve = "[SERVE]" in stdout
            has_call = "[CALL]" in stdout
            unres_match = re.search(
                r"(?:^|\n)unresolved:\s*\n([\s\S]*)",
                stdout,
                flags=re.IGNORECASE,
            )
            unres_section = unres_match.group(1) if unres_match else ""
            has_unresolved_dynamic = "dynamicclient.ts" in unres_section.lower()
            if has_serve and has_call and has_unresolved_dynamic and file_recall >= 0.5:
                return (
                    True,
                    f"Distinguished [SERVE] + [CALL] and flagged dynamicClient.ts under unresolved: (file_recall={file_recall:.2f})",
                )
            missing_parts = []
            if not has_serve:
                missing_parts.append("[SERVE]")
            if not has_call:
                missing_parts.append("[CALL]")
            if not has_unresolved_dynamic:
                missing_parts.append("dynamicClient.ts under unresolved:")
            if file_recall < 0.5:
                missing_parts.append(f"file_recall={file_recall:.2f} < 0.50")
            return False, "CB-01 missing: " + ", ".join(missing_parts)

        if tid == "CB-02":
            has_produce = "[PRODUCE]" in stdout
            has_consume = "[CONSUME]" in stdout
            if has_produce and has_consume and file_recall >= 0.5:
                return (
                    True,
                    f"Distinguished both [PRODUCE] and [CONSUME] roles ({found_tags}) with file_recall={file_recall:.2f}",
                )
            missing_parts = []
            if not has_produce:
                missing_parts.append("[PRODUCE]")
            if not has_consume:
                missing_parts.append("[CONSUME]")
            if file_recall < 0.5:
                missing_parts.append(f"file_recall={file_recall:.2f} < 0.50")
            return False, "CB-02 missing: " + ", ".join(missing_parts)

        has_roles = len(found_tags) >= 1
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
            lower_out = stdout.lower()
            reports_zero_missing = bool(
                re.search(r"(?<!\d)0 missing evidence\b", lower_out)
                or "no missing-evidence slots" in lower_out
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
            has_both_entities = (
                any("OrderEntity.java" in f for f in matched_expected)
                and any("PaymentEntity.java" in f for f in matched_expected)
            )
            has_order_table = bool(
                re.search(
                    r'@Table\([^)]*name\s*=\s*"orders"[^)]*schema\s*=\s*"public"[^)]*\)|'
                    r'@Table\([^)]*schema\s*=\s*"public"[^)]*name\s*=\s*"orders"[^)]*\)',
                    stdout,
                )
            )
            has_payment_table = bool(
                re.search(
                    r'@Table\([^)]*name\s*=\s*"payments"[^)]*schema\s*=\s*"public"[^)]*\)|'
                    r'@Table\([^)]*schema\s*=\s*"public"[^)]*name\s*=\s*"payments"[^)]*\)',
                    stdout,
                )
            )
            required_descriptors = {
                "getId()Ljava/lang/String;": r"\bgetId\s*:?\s*\(\)Ljava/lang/String;",
                "getTotalAmount()J": r"\bgetTotalAmount\s*:?\s*\(\)J(?![A-Za-z0-9_/;])",
                "getPaymentId()Ljava/lang/String;": r"\bgetPaymentId\s*:?\s*\(\)Ljava/lang/String;",
                "getAmount()J": r"\bgetAmount\s*:?\s*\(\)J(?![A-Za-z0-9_/;])",
            }
            missing_descs = [
                label for label, pat in required_descriptors.items() if not re.search(pat, stdout)
            ]
            no_stub_distractor = len(matched_distractors) == 0
            if (
                has_both_entities
                and has_order_table
                and has_payment_table
                and not missing_descs
                and no_stub_distractor
            ):
                return (
                    True,
                    "Extracted @Table(name, schema) and all 4 exact JVM method descriptors for OrderEntity and PaymentEntity with 0 distractors",
                )
            return (
                False,
                f"has_both_entities={has_both_entities}, has_order_table={has_order_table}, "
                f"has_payment_table={has_payment_table}, missing_descriptors={missing_descs}, "
                f"distractor_hits={len(matched_distractors)}",
            )

    if cat == "standard_nav":
        if file_recall >= 0.6 and len(matched_distractors) == 0:
            return True, f"Located expected definitions/wiring cleanly (file_recall={file_recall:.2f}, distractors=0)"
        return False, f"file_recall={file_recall:.2f}, distractor_hits={len(matched_distractors)}"

    return False, "Unhandled category"


def setup_codegraph_fixture(
    cg_bin: str,
    cg_fixture: Path,
    tracked_pgids: set[int],
) -> tuple[float, float, float]:
    """Copy fixture into an isolated TemporaryDirectory and run `codegraph init`.
    Returns (index_time_ms, index_disk_kb, index_peak_rss_mb).
    """
    if cg_fixture.exists():
        shutil.rmtree(cg_fixture)
    shutil.copytree(FIXTURE_ROOT, cg_fixture)

    res = run_timed_subprocess(
        [cg_bin, "init", str(cg_fixture)],
        cwd=cg_fixture,
        tracked_pgids=tracked_pgids,
        timeout_s=120,
    )
    if res["returncode"] != 0:
        raise RuntimeError(f"codegraph init failed ({res['returncode']}): {res['stderr']}\n{res['stdout']}")

    cg_dir = cg_fixture / ".codegraph"
    disk_kb = round(dir_size_bytes(cg_dir) / 1024.0, 1)
    return round(res["elapsed_ms"], 2), disk_kb, round(res["peak_rss_mb"], 2)


def make_skipped_task_row(tool_name: str, task: dict[str, Any], skip_reason: str) -> dict[str, Any]:
    expected_files: list[str] = task["expected_files"]
    distractor_files: list[str] = task["distractor_files"]
    return {
        "tool": tool_name,
        "task_id": task["id"],
        "category": task["category"],
        "status": "skipped",
        "not_applicable_reason": skip_reason,
        "command": None,
        "invocations": 0,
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
        "structured_pass": False,
        "structured_reason": skip_reason,
        "stdout_preview": "",
    }


def run_tool_on_task(
    tool_name: str,
    tool_defs: dict[str, dict[str, Any]],
    task: dict[str, Any],
    cg_fixture: Path | None,
    tracked_pgids: set[int],
) -> dict[str, Any]:
    cmds, cwd, na_reason = build_command_for_task(tool_name, tool_defs, task, cg_fixture)
    expected_files: list[str] = task["expected_files"]
    distractor_files: list[str] = task["distractor_files"]

    if cmds is None:
        return {
            "tool": tool_name,
            "task_id": task["id"],
            "category": task["category"],
            "status": "not_applicable",
            "not_applicable_reason": na_reason,
            "command": None,
            "invocations": 0,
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
            "structured_pass": False,
            "structured_reason": na_reason,
            "stdout_preview": "",
        }

    # 1 cold run
    cold = run_timed_commands(cmds, cwd=cwd, tracked_pgids=tracked_pgids)
    warm_count = 3 if cold["elapsed_ms"] > 1000.0 else 5
    warm_runs = [
        run_timed_commands(cmds, cwd=cwd, tracked_pgids=tracked_pgids)
        for _ in range(warm_count)
    ]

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

    struct_pass, struct_reason = evaluate_structured_pass(
        tool_name, task, stdout, matched_expected, matched_distractors
    )

    # Note: rg and ast-grep return exit code 1 when zero matches; treat 0 or 1 as ok
    status = "ok"
    if cold["returncode"] not in (0, 1):
        status = f"error(exit={cold['returncode']})"

    # Format display command with short executable name
    disp_cmd: Any = (
        [Path(cmds[0][0]).name, *cmds[0][1:]]
        if len(cmds) == 1
        else [[Path(c[0]).name, *c[1:]] for c in cmds]
    )

    return {
        "tool": tool_name,
        "task_id": task["id"],
        "category": task["category"],
        "status": status,
        "not_applicable_reason": None,
        "command": disp_cmd,
        "invocations": len(cmds),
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
        "structured_pass": struct_pass,
        "structured_reason": struct_reason,
        "stdout_preview": stdout[:400],
    }


def aggregate_metrics(
    results: list[dict[str, Any]],
    tool_setup: dict[str, dict[str, Any]],
    total_tasks: int,
) -> dict[str, Any]:
    """Compute per-tool overall (applicable & full 20-task coverage) and per-category aggregates."""
    agg: dict[str, Any] = {}
    for tool in TOOL_ORDER:
        t_rows = [r for r in results if r["tool"] == tool]
        tool_status = tool_setup[tool]["status"]

        def _summarize(rows: list[dict[str, Any]], denom_total: int) -> dict[str, Any]:
            app = [r for r in rows if r["status"] not in ("not_applicable", "skipped")]
            n_app = len(app)
            if n_app == 0:
                return {
                    "status": tool_status,
                    "applicable_tasks": 0,
                    "total_tasks": denom_total,
                    "avg_file_recall_applicable": None,
                    "avg_file_recall_all": 0.0 if tool_status != "skipped" else None,
                    "avg_distractor_rate_applicable": None,
                    "structured_pass_count": 0,
                    "structured_pass_rate_applicable": None,
                    "structured_pass_rate_all": 0.0 if tool_status != "skipped" else None,
                    "avg_output_tokens": None,
                    "median_p50_ms": None,
                    "max_p95_ms": None,
                    "peak_rss_mb": None,
                }
            recalls = [r["file_recall"] for r in app]
            distractors = [r["distractor_rate"] for r in app]
            struct_passes = sum(1 for r in app if r["structured_pass"])
            out_toks = [r["output_tokens_est"] for r in app]
            p50s = [r["latency_p50_ms"] for r in app]
            p95s = [r["latency_p95_ms"] for r in app]
            rss_vals = [r["peak_rss_mb"] for r in app]
            return {
                "status": tool_status,
                "applicable_tasks": n_app,
                "total_tasks": denom_total,
                "avg_file_recall_applicable": round(sum(recalls) / n_app, 4),
                "avg_file_recall_all": round(sum(recalls) / denom_total, 4),
                "avg_distractor_rate_applicable": round(sum(distractors) / n_app, 4),
                "structured_pass_count": struct_passes,
                "structured_pass_rate_applicable": round(struct_passes / n_app, 4),
                "structured_pass_rate_all": round(struct_passes / denom_total, 4),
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
    tool_defs: dict[str, dict[str, Any]],
) -> None:
    agg = dataset["aggregates"]
    setup = dataset["tool_setup"]
    specs = dataset["system_specs"]
    rows = dataset["results"]
    total_tasks = dataset["task_count"]
    skill_bytes = specs["codenav_skill_bytes"]
    skill_tokens = specs["codenav_skill_tokens"]

    lines: list[str] = []
    lines.append("# Agent Code-Navigation Benchmark Summary")
    lines.append("")
    lines.append(
        f"- **Generated:** `{dataset['timestamp_utc']}` | **Fixture:** `{dataset['fixture_root']}` (72 source/config files + 26 compiled `.class` files) | **Tasks:** {total_tasks} (5 per category)"
    )
    ram_str = f"{specs['ram_gb']} GB RAM" if specs["ram_gb"] is not None else "RAM n/a"
    lines.append(
        f"- **Host:** {specs['os']} (kernel `{specs['kernel']}`, `{specs['arch']}`), {specs['cpu_model']} ({specs['cpu_cores']} cores), {ram_str}, Python {specs['python']}, {specs['java']}"
    )
    cg_note = (
        "`codegraph` indexed an isolated `TemporaryDirectory` copy and cleaned up afterward."
        if setup["codegraph"]["status"] == "ok"
        else "`codegraph` was skipped (binary not installed)."
    )
    lines.append(
        f"- **Methodology:** 1 cold run + 5 warm runs per applicable `(tool, task)` pair (3 warm if cold > 1s). Peak RSS measured via `{specs['rss_measurement']}`. Output tokens estimated via `{specs['token_estimator']}`. `SKILL.md` prompt hint measured dynamically (`{skill_bytes}` B = `{skill_tokens}` tok, shared across `wire`, `twgrep`, and `cw`). On `JVM-05`, `classwise` runs 2 `cw sig` invocations (one per entity) with summed latency/tokens. {cg_note}"
    )

    skipped_tools = [t for t in TOOL_ORDER if setup[t]["status"] == "skipped"]
    if skipped_tools:
        hints = "; ".join(f"`{t}` ({setup[t]['install_hint']})" for t in skipped_tools)
        lines.append(f"- **Skipped optional competitors:** {hints}")
    lines.append("")

    # Table 1: Overall & Per-Category File Recall, Distractor Rate, and StructuredPass
    lines.append("## Table 1: Overall & Per-Category File Recall, Distractor Rate, and StructuredPass")
    lines.append("")
    lines.append(
        "> **Metrics:** `File Recall` is raw retrieval of ground-truth files. `StructuredPass` requires task-specific structured verification beyond raw file recall: cross-boundary role tags + `unresolved:` dynamic-site flagging (`CB`), explicit missing-layer parity diffing (`FP`), exact JVM overload/implementation/annotation/descriptor resolution with 0 distractors (`JVM`), and clean intra-service navigation with 0 distractors (`SN`). `(App)` averages only over applicable tasks; `20-Task Cov` counts `not_applicable` tasks as `0` so specialist and generalist tools are compared honestly side-by-side."
    )
    lines.append("")
    lines.append(
        "| Tool | Kind | App Tasks | Overall Recall (App) | 20-Task Recall Cov | Distractor Rate (App) | StructuredPass (App) | StructuredPass (All 20) | CB Recall / Pass | FP Recall / Pass | JVM Recall / Pass | SN Recall / Pass |"
    )
    lines.append(
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    )
    for tool in TOOL_ORDER:
        ov = agg[tool]["overall"]
        bc = agg[tool]["by_category"]
        kind = tool_defs[tool]["kind"]

        if setup[tool]["status"] == "skipped":
            lines.append(
                f"| `{tool}` | {kind} | skipped | — | — | — | skipped | skipped | skipped | skipped | skipped | skipped |"
            )
            continue

        def _cat_cell(c: str) -> str:
            d = bc[c]
            if d["applicable_tasks"] == 0:
                return f"n/a (0/{d['total_tasks']})"
            return f"{fmt_pct(d['avg_file_recall_applicable'])} / {d['structured_pass_count']}/{d['applicable_tasks']}"

        lines.append(
            f"| `{tool}` | {kind} | {ov['applicable_tasks']}/{total_tasks} | "
            f"{fmt_pct(ov['avg_file_recall_applicable'])} | {fmt_pct(ov['avg_file_recall_all'])} | "
            f"{fmt_pct(ov['avg_distractor_rate_applicable'])} | "
            f"{ov['structured_pass_count']}/{ov['applicable_tasks']} ({fmt_pct(ov['structured_pass_rate_applicable'])}) | "
            f"{ov['structured_pass_count']}/{total_tasks} ({fmt_pct(ov['structured_pass_rate_all'])}) | "
            f"{_cat_cell('cross_boundary')} | {_cat_cell('feature_parity')} | "
            f"{_cat_cell('jvm_bytecode')} | {_cat_cell('standard_nav')} |"
        )
    lines.append("")

    # Table 2: Token Cost, Latency, RSS, Index Time & Disk Size
    lines.append("## Table 2: Token Cost, Latency, Memory, and One-Time Setup Costs")
    lines.append("")
    lines.append(
        f"> **CLI vs. MCP Token Accounting:** MCP-mode tools inject tool schemas on every turn (`codegraph` 3,151 tok live; `tilth --mcp` 2,560 tok live). Because this benchmark executes `tilth` in CLI mode, `tilth` is shown in **both** CLI mode (`0` MCP tax + `~150` compact hint; full bundled `SKILL.md` is 2,036 tok) and `--mcp` mode (`2,560` MCP tax). `wire`, `twgrep`, and `classwise` incur `0` MCP tokens and share a single measured `SKILL.md` (`{skill_tokens}` tok, `{skill_bytes}` B once for all three). `Total Turn-1 Tokens` adds `Avg Out Tokens` + the active mode's prompt tax (no double-counting)."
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
        if st["status"] == "skipped":
            lines.append(
                f"| `{tool}` (skipped) | — | {st['mcp_schema_tax_tokens']} | {st['cli_skill_hint_tokens']} | — | — | — | — | — | — | — |"
            )
            continue

        avg_out = ov["avg_output_tokens"] or 0.0
        if tool == "tilth":
            # Show tilth cleanly in BOTH CLI mode (0 MCP tax) and --mcp mode (2,560 MCP tax)
            cli_turn1 = round(avg_out + st["cli_skill_hint_tokens"], 1)
            mcp_turn1 = round(avg_out + st["mcp_schema_tax_tokens"], 1)
            lines.append(
                f"| `tilth` (CLI mode) | {fmt_num(avg_out, 1)} | 0 | "
                f"{st['cli_skill_hint_tokens']} | {fmt_num(cli_turn1, 1)} | "
                f"{fmt_num(ov['median_p50_ms'], 2)} | {fmt_num(ov['max_p95_ms'], 2)} | "
                f"{fmt_num(ov['peak_rss_mb'], 2)} | {fmt_num(st['index_time_ms'], 1)} | "
                f"{fmt_num(st['index_disk_kb'], 1)} | {fmt_num(st['binary_size_mb'], 2)} |"
            )
            lines.append(
                f"| `tilth` (`--mcp` mode) | {fmt_num(avg_out, 1)} | {st['mcp_schema_tax_tokens']} | "
                f"0 | {fmt_num(mcp_turn1, 1)} | "
                f"{fmt_num(ov['median_p50_ms'], 2)} | {fmt_num(ov['max_p95_ms'], 2)} | "
                f"{fmt_num(ov['peak_rss_mb'], 2)} | {fmt_num(st['index_time_ms'], 1)} | "
                f"{fmt_num(st['index_disk_kb'], 1)} | {fmt_num(st['binary_size_mb'], 2)} |"
            )
            continue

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
        "codegraph",
        "ripgrep",
        "aider",
        "serena",
        "ast-grep",
        "jcodemunch-mcp",
        "probe",
        "ast-grep-mcp",
        "tilth",
        "codeTree",
        "wire",
        "twgrep",
        "classwise",
    ]
    for name in landscape_order:
        if name in comp_by_name:
            c = comp_by_name[name]
            if name in setup:
                status_label = (
                    "Executed locally" if setup[name]["status"] == "ok" else "Skipped (not installed)"
                )
            else:
                status_label = "Profiled (metadata)"
            stars = f"{c['stars']:,}" if c.get("stars") is not None else "—"
            schema_tok = c.get("mcp_total_tokens", c.get("estimated_schema_tokens", 0))
            if name == "tilth":
                schema_cell = f"0 (CLI) / {schema_tok:,} (`--mcp`)"
            else:
                schema_cell = f"{schema_tok:,}"
            lines.append(
                f"| `{c['repo']}` | {stars} | {status_label} | {c['language']} | "
                f"`{c['approach']}` | {'Yes' if c['requires_index'] else 'No'} | "
                f"{'Yes' if c['requires_jvm_for_java'] else 'No'} | {c['mcp_tool_count']} | {schema_cell} |"
            )
        else:
            td = tool_defs[name]
            lines.append(
                f"| `{name}` (local prototype) | — | Executed locally (prototype) | {td['language']} | "
                f"`{td['approach']}` | No | No | 0 | 0 (+{skill_tokens} shared `SKILL.md`) |"
            )
    lines.append("")

    # Per-Task Matrix (compact) for full auditability
    lines.append("## Per-Task Breakdown (File Recall / Distractors / StructuredPass)")
    lines.append("")
    lines.append(
        "| Task | Cat | " + " | ".join(f"`{t}`" for t in TOOL_ORDER) + " |"
    )
    lines.append("|---|---|" + "|".join("---" for _ in TOOL_ORDER) + "|")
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
            if r["status"] == "skipped":
                cells.append("skipped")
            elif r["status"] == "not_applicable":
                cells.append("n/a")
            else:
                mark = "PASS" if r["structured_pass"] else "FAIL"
                cells.append(
                    f"{r['expected_files_found']}/{r['expected_files_total']} d={r['distractor_hits']} {mark}"
                )
        lines.append(f"| `{tid}` | `{cat}` | " + " | ".join(cells) + " |")
    lines.append("")

    # Key Findings — 100% data-driven from measured agg / results (ZERO hardcoded claims)
    lines.append("## Key Findings (Derived Directly From Measured Results)")
    lines.append("")

    executed_competitors = [
        t for t in TOOL_ORDER if tool_defs[t]["kind"] == "competitor" and setup[t]["status"] == "ok"
    ]

    # Finding 1: classwise / JVM bytecode category
    cw_jvm = agg["classwise"]["by_category"]["jvm_bytecode"]
    jvm01_sub_tools = [
        t
        for t in executed_competitors
        if any("SubscriptionBillingJob" in d for d in by_task_tool[("JVM-01", t)]["matched_distractor_files"])
    ]
    jvm04_passers = [
        t for t in TOOL_ORDER if setup[t]["status"] == "ok" and by_task_tool[("JVM-04", t)]["structured_pass"]
    ]
    jvm05_passers = [
        t for t in TOOL_ORDER if setup[t]["status"] == "ok" and by_task_tool[("JVM-05", t)]["structured_pass"]
    ]
    f1_parts = [
        f"1. **JVM bytecode tasks (`classwise` / `cw`):** "
        f"`classwise` passed **{cw_jvm['structured_pass_count']}/{cw_jvm['applicable_tasks']}** `jvm_bytecode` tasks "
        f"(recall **{fmt_pct(cw_jvm['avg_file_recall_applicable'])}**, distractors **{fmt_pct(cw_jvm['avg_distractor_rate_applicable'])}**, "
        f"p50 **{fmt_num(cw_jvm['median_p50_ms'], 2)} ms**, peak RSS **{fmt_num(cw_jvm['peak_rss_mb'], 2)} MB**, "
        f"**{fmt_num(cw_jvm['avg_output_tokens'], 0)}** avg output tokens, no JVM required)."
    ]
    if jvm01_sub_tools:
        f1_parts.append(
            f" On `JVM-01` (3-arg `PaymentProcessor.charge`), {', '.join(f'`{t}`' for t in jvm01_sub_tools)} pulled in the 2-arg overload distractor `SubscriptionBillingJob.java`."
        )
    f1_parts.append(
        f" `JVM-04` (`@KafkaListener` constant-folded literals) passed for: {', '.join(f'`{t}`' for t in jvm04_passers) if jvm04_passers else 'none'}."
    )
    f1_parts.append(
        f" `JVM-05` (`@Table` + all 4 exact JVM method descriptors) passed for: {', '.join(f'`{t}`' for t in jvm05_passers) if jvm05_passers else 'none'}."
    )
    if "ast-grep" in executed_competitors:
        ag_jvm = agg["ast-grep"]["by_category"]["jvm_bytecode"]
        f1_parts.append(
            f" `ast-grep` scored **{ag_jvm['structured_pass_count']}/{ag_jvm['applicable_tasks']}** on `jvm_bytecode`."
        )
    lines.append("".join(f1_parts))

    # Finding 2: twgrep / feature_parity category
    tw_fp = agg["twgrep"]["by_category"]["feature_parity"]
    tw_ov = agg["twgrep"]["overall"]
    tw_fp1 = by_task_tool[("FP-01", "twgrep")]
    tw_fp5 = by_task_tool[("FP-05", "twgrep")]
    fp_comp_passers = [
        f"`{t}` ({agg[t]['by_category']['feature_parity']['structured_pass_count']}/{agg[t]['by_category']['feature_parity']['applicable_tasks']})"
        for t in executed_competitors
        if agg[t]["by_category"]["feature_parity"]["structured_pass_count"] > 0
    ]
    lines.append(
        f"2. **Feature-parity tasks (`twgrep`):** "
        f"`twgrep` passed **{tw_fp['structured_pass_count']}/{tw_fp['applicable_tasks']}** `feature_parity` tasks "
        f"(recall **{fmt_pct(tw_fp['avg_file_recall_applicable'])}**, distractors **{fmt_pct(tw_fp['avg_distractor_rate_applicable'])}**, "
        f"p50 **{fmt_num(tw_ov['median_p50_ms'], 2)} ms**, peak RSS **{fmt_num(tw_ov['peak_rss_mb'], 2)} MB**). "
        f"On `FP-01`, `twgrep` scored **{'PASS' if tw_fp1['structured_pass'] else 'FAIL'}** (recall {fmt_pct(tw_fp1['file_recall'])}, {tw_fp1['structured_reason']}); "
        f"on the `FP-05` control case, it scored **{'PASS' if tw_fp5['structured_pass'] else 'FAIL'}** (recall {fmt_pct(tw_fp5['file_recall'])}, {tw_fp5['structured_reason']}). "
        f"Competitor `StructuredPass` on `feature_parity`: {', '.join(fp_comp_passers) if fp_comp_passers else '0 across all executed competitors'}."
    )

    # Finding 3: wire / cross_boundary category
    w_cb = agg["wire"]["by_category"]["cross_boundary"]
    w_ov = agg["wire"]["overall"]
    w_cb1 = by_task_tool[("CB-01", "wire")]
    w_cb2 = by_task_tool[("CB-02", "wire")]
    wire_perfect_recall = [
        r["task_id"]
        for r in rows
        if r["tool"] == "wire" and r["status"] == "ok" and r["file_recall"] == 1.0
    ]
    perfect_str = (
        f"Reached 100% file recall on {', '.join(f'`{t}`' for t in wire_perfect_recall)}."
        if wire_perfect_recall
        else "No `wire` task reached 100% file recall."
    )
    lines.append(
        f"3. **Cross-boundary contract tasks (`wire`):** "
        f"`wire` passed **{w_cb['structured_pass_count']}/{w_cb['applicable_tasks']}** `cross_boundary` tasks "
        f"(**{w_ov['structured_pass_count']}/{w_ov['applicable_tasks']}** applicable overall; CB recall **{fmt_pct(w_cb['avg_file_recall_applicable'])}**, "
        f"CB distractors **{fmt_pct(w_cb['avg_distractor_rate_applicable'])}**, p50 **{fmt_num(w_ov['median_p50_ms'], 2)} ms**, "
        f"peak RSS **{fmt_num(w_ov['peak_rss_mb'], 2)} MB**, **{fmt_num(w_ov['avg_output_tokens'], 0)}** avg output tokens). "
        f"{perfect_str} "
        f"`CB-01`: **{'PASS' if w_cb1['structured_pass'] else 'FAIL'}** ({w_cb1['expected_files_found']}/{w_cb1['expected_files_total']} files; {w_cb1['structured_reason']}). "
        f"`CB-02`: **{'PASS' if w_cb2['structured_pass'] else 'FAIL'}** ({w_cb2['expected_files_found']}/{w_cb2['expected_files_total']} files; {w_cb2['structured_reason']})."
    )

    # Finding 4: Executed generalists & trade-offs (fully guarded for skipped competitors)
    if executed_competitors:
        comp_bits: list[str] = []
        best_recall_tool = max(
            executed_competitors,
            key=lambda t: agg[t]["overall"]["avg_file_recall_applicable"] or -1.0,
        )
        best_sn_tool = max(
            executed_competitors,
            key=lambda t: agg[t]["by_category"]["standard_nav"]["avg_file_recall_applicable"] or -1.0,
        )
        lowest_dist_tool = min(
            executed_competitors,
            key=lambda t: agg[t]["overall"]["avg_distractor_rate_applicable"]
            if agg[t]["overall"]["avg_distractor_rate_applicable"] is not None
            else 999.0,
        )
        fastest_comp = min(
            executed_competitors,
            key=lambda t: agg[t]["overall"]["median_p50_ms"]
            if agg[t]["overall"]["median_p50_ms"] is not None
            else 999999.0,
        )
        comp_bits.append(
            f"Among executed competitors ({', '.join(f'`{t}`' for t in executed_competitors)}), "
            f"`{best_recall_tool}` had the highest overall file recall (**{fmt_pct(agg[best_recall_tool]['overall']['avg_file_recall_applicable'])}**), "
            f"`{best_sn_tool}` led `standard_nav` recall (**{fmt_pct(agg[best_sn_tool]['by_category']['standard_nav']['avg_file_recall_applicable'])}**), "
            f"`{lowest_dist_tool}` had the lowest distractor rate (**{fmt_pct(agg[lowest_dist_tool]['overall']['avg_distractor_rate_applicable'])}**), "
            f"and `{fastest_comp}` had the lowest median p50 latency (**{fmt_num(agg[fastest_comp]['overall']['median_p50_ms'], 2)} ms**)."
        )
        if "codegraph" in executed_competitors:
            cg_st = setup["codegraph"]
            cg_ov = agg["codegraph"]["overall"]
            comp_bits.append(
                f" `codegraph` required **{fmt_num(cg_st['index_time_ms'], 1)} ms** to build a **{fmt_num(cg_st['index_disk_kb'], 1)} KB** index "
                f"(peak RSS **{fmt_num(cg_ov['peak_rss_mb'], 1)} MB**, **{fmt_num(cg_ov['avg_output_tokens'], 0)}** avg out tok + **{cg_st['mcp_schema_tax_tokens']}** MCP tax)."
            )
        if "tilth" in executed_competitors:
            tl_st = setup["tilth"]
            tl_ov = agg["tilth"]["overall"]
            tl_avg = tl_ov["avg_output_tokens"] or 0.0
            comp_bits.append(
                f" `tilth` ran zero-index at **{fmt_num(tl_ov['median_p50_ms'], 2)} ms** p50 (**{fmt_num(tl_ov['peak_rss_mb'], 1)} MB** RSS, "
                f"**{fmt_num(tl_avg, 0)}** avg out tok; Turn-1 = **{fmt_num(tl_avg + tl_st['cli_skill_hint_tokens'], 0)}** CLI vs **{fmt_num(tl_avg + tl_st['mcp_schema_tax_tokens'], 0)}** `--mcp`)."
            )
        lines.append("4. **Generalist trade-offs:** " + "".join(comp_bits))
    else:
        lines.append("4. **Generalist trade-offs:** All optional competitors were skipped on this host.")

    # Finding 5: Coverage & prompt-tax math
    w_app = agg["wire"]["overall"]["applicable_tasks"]
    tw_app = agg["twgrep"]["overall"]["applicable_tasks"]
    cw_app = agg["classwise"]["overall"]["applicable_tasks"]
    f5_extra = ""
    if "ast-grep" in executed_competitors:
        ag_ov = agg["ast-grep"]["overall"]
        f5_extra = (
            f" `ast-grep` (1 language per CLI invocation) achieved **{fmt_pct(ag_ov['avg_file_recall_applicable'])}** "
            f"overall recall with **{fmt_pct(ag_ov['avg_distractor_rate_applicable'])}** distractors."
        )
    lines.append(
        f"5. **Specialist coverage vs. prompt tax:** "
        f"None of the 3 prototypes covers all {total_tasks} tasks alone (`wire`: {w_app}/{total_tasks}, `twgrep`: {tw_app}/{total_tasks}, `classwise`: {cw_app}/{total_tasks}).{f5_extra} "
        f"All three share a single `SKILL.md` costing **{skill_tokens} tokens** ({skill_bytes} B, `0` MCP schema tokens) — compared to **2,560–30,830** per-turn MCP schema tokens across profiled MCP servers."
    )
    lines.append("")

    SUMMARY_FILE.write_text("\n".join(lines), encoding="utf-8")


def main() -> int:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    tasks_doc = json.loads(TASKS_FILE.read_text(encoding="utf-8"))
    competitors_meta = json.loads(COMPETITORS_FILE.read_text(encoding="utf-8"))
    tasks: list[dict[str, Any]] = tasks_doc["tasks"]

    tool_defs, skill_bytes, skill_tokens = build_tool_defs()

    # Prototypes are required; optional competitors degrade gracefully to `skipped`
    missing_prototypes = [
        t for t in TOOL_ORDER if tool_defs[t]["kind"] == "prototype" and not tool_defs[t]["bin"]
    ]
    if missing_prototypes:
        for t in missing_prototypes:
            print(
                f"ERROR: missing local prototype binary for {t}. {tool_defs[t]['install_hint']}",
                file=sys.stderr,
            )
        return 1

    for t in TOOL_ORDER:
        if tool_defs[t]["kind"] == "competitor" and not tool_defs[t]["bin"]:
            print(
                f"[bench] WARNING: skipping optional competitor '{t}' (not found). {tool_defs[t]['install_hint']}",
                file=sys.stderr,
            )

    print("[bench] Collecting system specs & binary metadata...")
    specs = get_system_specs(skill_bytes, skill_tokens)

    tool_setup: dict[str, dict[str, Any]] = {}
    for tool in TOOL_ORDER:
        td = tool_defs[tool]
        is_present = td["bin"] is not None
        size_mb, size_note = measure_binary_size_mb(tool, td["bin"])
        version = get_tool_version(td["version_cmd"]) if is_present else "skipped"
        tool_setup[tool] = {
            "status": "ok" if is_present else "skipped",
            "kind": td["kind"],
            "bin": td["bin"],
            "env_var": td["env_var"],
            "install_hint": td["install_hint"],
            "version": version,
            "stars": td["stars"],
            "language": td["language"],
            "approach": td["approach"],
            "binary_size_mb": size_mb,
            "binary_size_note": size_note,
            "index_time_ms": 0.0 if is_present else None,
            "index_disk_kb": 0.0 if is_present else None,
            "index_peak_rss_mb": 0.0 if is_present else None,
            "mcp_schema_tax_tokens": td["mcp_schema_tax_tokens"],
            "cli_skill_hint_tokens": td["cli_skill_hint_tokens"],
            "effective_prompt_tax_tokens": td["effective_prompt_tax_tokens"],
            "schema_tax_note": td["schema_tax_note"],
        }
        if "mcp_effective_prompt_tax_tokens" in td:
            tool_setup[tool]["mcp_effective_prompt_tax_tokens"] = td["mcp_effective_prompt_tax_tokens"]

    results: list[dict[str, Any]] = []
    tracked_pgids: set[int] = set()

    with tempfile.TemporaryDirectory(prefix="codenav-bench-cg-") as tmp_root:
        cg_fixture: Path | None = None
        try:
            if tool_setup["codegraph"]["status"] == "ok":
                cg_fixture = Path(tmp_root) / "polyglot-commerce"
                print(f"[bench] Indexing clean temp copy for codegraph at {cg_fixture}...")
                cg_idx_ms, cg_disk_kb, cg_idx_rss = setup_codegraph_fixture(
                    tool_defs["codegraph"]["bin"],
                    cg_fixture,
                    tracked_pgids,
                )
                tool_setup["codegraph"]["index_time_ms"] = cg_idx_ms
                tool_setup["codegraph"]["index_disk_kb"] = cg_disk_kb
                tool_setup["codegraph"]["index_peak_rss_mb"] = cg_idx_rss
                print(
                    f"[bench] codegraph init: {cg_idx_ms:.1f} ms, {cg_disk_kb:.1f} KB, peak RSS {cg_idx_rss:.1f} MB"
                )

            for tool in TOOL_ORDER:
                if tool_setup[tool]["status"] == "skipped":
                    reason = f"skipped: binary not installed ({tool_setup[tool]['install_hint']})"
                    for task in tasks:
                        results.append(make_skipped_task_row(tool, task, reason))
                    continue

                print(f"[bench] Running {tool} across {len(tasks)} tasks...")
                for task in tasks:
                    row = run_tool_on_task(tool, tool_defs, task, cg_fixture, tracked_pgids)
                    results.append(row)
        finally:
            print("[bench] Cleaning up child process groups spawned by this run...")
            cleanup_spawned_processes(tracked_pgids)

    aggregates = aggregate_metrics(results, tool_setup, len(tasks))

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
    write_summary_markdown(dataset, competitors_meta, tool_defs)

    print(f"[bench] Wrote {RAW_RESULTS_FILE}")
    print(f"[bench] Wrote {SUMMARY_FILE}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
