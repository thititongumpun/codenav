#!/usr/bin/env python3
"""Fair, adversarial, reproducible benchmark harness for lognav vs. standard CLI baselines.

Writes sanitized results to benchmarks/results/raw_results.json and benchmarks/results/summary.md.
All prose in summary.md is derived strictly from measured numbers; personal paths are scrubbed.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

BENCH_DIR = Path(__file__).resolve().parent
DEFAULT_DATA_DIR = BENCH_DIR / ".generated"
DEFAULT_ORACLE_PATH = DEFAULT_DATA_DIR / "oracle.json"
DEFAULT_TASKS_PATH = BENCH_DIR / "tasks.json"
DEFAULT_RESULTS_DIR = BENCH_DIR / "results"
DEFAULT_LOGNAV_BIN = BENCH_DIR.parent.parent / "target" / "release" / "lognav"

ALL_TOOLS = ("lognav", "rg", "jq", "jq_stream", "rtk", "python3", "head", "tail")


def detect_time_cmd() -> tuple[list[str], str] | tuple[None, None]:
    """Detect GNU /usr/bin/time -v (Linux) or BSD /usr/bin/time -l (macOS)."""
    time_bin = shutil.which("time", path="/usr/bin:/bin")
    if not time_bin:
        return None, None
    system = platform.system().lower()
    if system == "darwin":
        return [time_bin, "-l"], "bsd"
    # Probe GNU time -v -o
    try:
        with tempfile.NamedTemporaryFile(delete=True) as tf:
            p = subprocess.run(
                [time_bin, "-v", "-o", tf.name, sys.executable, "-c", "pass"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=5,
            )
            if p.returncode == 0:
                return [time_bin, "-v"], "gnu"
    except Exception:
        pass
    return None, None


def parse_rss_mb(text: str, flavor: str | None) -> float | None:
    if not text or not flavor:
        return None
    if flavor == "gnu":
        m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", text)
        if m:
            return round(int(m.group(1)) / 1024.0, 2)
    elif flavor == "bsd":
        m = re.search(r"(\d+)\s+maximum resident set size", text)
        if m:
            return round(int(m.group(1)) / (1024.0 * 1024.0), 2)
    return None


def resolve_tools() -> dict[str, str | None]:
    """Auto-detect benchmark tools from env overrides and PATH."""
    def find_bin(env_name: str, candidates: list[str], default_path: Path | None = None) -> str | None:
        env_val = os.environ.get(env_name)
        if env_val:
            p = Path(env_val)
            if p.is_file() and os.access(p, os.X_OK):
                return str(p)
            return shutil.which(env_val)
        if default_path and default_path.is_file() and os.access(default_path, os.X_OK):
            return str(default_path)
        for c in candidates:
            found = shutil.which(c)
            if found:
                return found
        return None

    jq_bin = find_bin("JQ_BIN", ["jq"])
    return {
        "lognav": find_bin("LOGNAV_BIN", ["lognav"], DEFAULT_LOGNAV_BIN),
        "rg": find_bin("RG_BIN", ["rg"]),
        "jq": jq_bin,
        "jq_stream": jq_bin,
        "rtk": find_bin("RTK_BIN", ["rtk"]),
        "python3": find_bin("PYTHON_BIN", ["python3"]) or sys.executable,
        "head": find_bin("HEAD_BIN", ["head"]),
        "tail": find_bin("TAIL_BIN", ["tail"]),
    }


def sanitize(text: str, replacements: list[tuple[str, str]]) -> str:
    out = text
    for old, new in replacements:
        if old:
            out = out.replace(old, new)
    return out


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    s = sorted(values)
    k = (len(s) - 1) * (p / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return s[int(k)]
    return s[f] + (s[c] - s[f]) * (k - f)


PLACEHOLDER_KEYS = ("bin", "target", "budget", "anchor_ts", "singleton_row", "handle")


def render_cmd(template: list[str], ctx: dict[str, str]) -> list[str]:
    out: list[str] = []
    for arg in template:
        s = arg
        for key in PLACEHOLDER_KEYS:
            if key in ctx:
                s = s.replace("{" + key + "}", ctx[key])
        out.append(s)
    return out


def verify_output(stdout_bytes: bytes, task: dict, cmd: list[str], tool: str) -> dict:
    """Strict deterministic oracle verification on tool stdout bytes only."""
    text = stdout_bytes.decode("utf-8", errors="replace")
    oracle_spec = task.get("oracle", {})
    needles = oracle_spec.get("required_needles", [])
    traps = oracle_spec.get("trap_patterns", [])

    matched_needles: list[str] = []
    missed_needles: list[str] = []
    for n in needles:
        pat = n["pattern"]
        hit = bool(re.search(pat, text)) if n.get("regex") else (pat in text)
        if hit:
            matched_needles.append(n["label"])
        else:
            missed_needles.append(n["label"])

    tp = len(matched_needles)
    fn = len(missed_needles)
    recall = (tp / (tp + fn)) if (tp + fn) > 0 else None

    trap_hits: dict[str, int] = {}
    total_fp = 0
    for tr in traps:
        count = len(re.findall(tr["pattern"], text))
        if count > 0:
            trap_hits[tr["label"]] = count
            total_fp += count

    # Anti-cheat check for discovery tasks
    cheat_hits: list[str] = []
    if tool == "lognav":
        joined_args = " ".join(cmd[1:])
        for forbidden in task.get("discovery_forbidden_in_query", []):
            if forbidden in joined_args:
                cheat_hits.append(forbidden)

    return {
        "tp": tp,
        "fn": fn,
        "recall": round(recall, 4) if recall is not None else None,
        "matched_needles": matched_needles,
        "missed_needles": missed_needles,
        "false_positives": total_fp,
        "trap_hits": trap_hits,
        "anti_cheat_violations": cheat_hits,
    }


def resolve_task_target(task: dict, data_dir: Path, real_corpus: Path | None, real_jadx: Path | None) -> Path | None:
    if task["suite"] == "synthetic":
        p = data_dir / task["target"]
        return p if p.exists() else None

    # Real suite
    if task["id"] == "REAL-04" and real_jadx is not None:
        return real_jadx if real_jadx.exists() else None
    if real_corpus is None:
        return None
    p = real_corpus / task["target"]
    if p.exists():
        return p
    for alt in task.get("alt_targets", []):
        ap = (real_corpus / alt).resolve()
        if ap.exists():
            return ap
    return None


def run_once(
    cmd: list[str],
    timeout_s: float,
    time_prefix: list[str] | None,
    time_flavor: str | None,
) -> dict:
    """Execute one run measuring wall time, peak RSS, exit code, stdout bytes."""
    with tempfile.NamedTemporaryFile(delete=False) as out_f, \
         tempfile.NamedTemporaryFile(delete=False) as err_f, \
         tempfile.NamedTemporaryFile(delete=False) as time_f:
        out_path = Path(out_f.name)
        err_path = Path(err_f.name)
        time_path = Path(time_f.name)

    try:
        full_cmd = list(cmd)
        if time_prefix and time_flavor == "gnu":
            full_cmd = time_prefix + ["-o", str(time_path)] + cmd
        elif time_prefix and time_flavor == "bsd":
            full_cmd = time_prefix + cmd

        t0 = time.perf_counter()
        timed_out = False
        try:
            with out_path.open("wb") as out_fh, err_path.open("wb") as err_fh:
                proc = subprocess.run(
                    full_cmd,
                    stdout=out_fh,
                    stderr=err_fh,
                    timeout=timeout_s,
                    check=False,
                )
            rc = proc.returncode
        except subprocess.TimeoutExpired:
            timed_out = True
            rc = -1
        wall_ms = (time.perf_counter() - t0) * 1000.0

        rss_mb: float | None = None
        if not timed_out:
            if time_flavor == "gnu" and time_path.exists():
                rss_mb = parse_rss_mb(time_path.read_text(errors="replace"), "gnu")
            elif time_flavor == "bsd" and err_path.exists():
                rss_mb = parse_rss_mb(err_path.read_text(errors="replace"), "bsd")

        out_size = out_path.stat().st_size if out_path.exists() else 0
        # Read stdout for verification (cap in-memory copy at 32 MB to keep harness safe)
        with out_path.open("rb") as rf:
            stdout_sample = rf.read(32 * 1024 * 1024)
        stderr_snippet = ""
        if err_path.exists():
            stderr_snippet = err_path.read_text(errors="replace")[:300].strip()

        status = "ok"
        if timed_out:
            status = "timeout"
        elif rc in (137, -9):
            status = "oom"
        elif rc != 0:
            status = "crash"

        return {
            "status": status,
            "returncode": rc,
            "wall_ms": round(wall_ms, 2),
            "peak_rss_mb": rss_mb,
            "stdout_bytes": out_size,
            "stdout_sample": stdout_sample,
            "stderr_snippet": stderr_snippet,
        }
    finally:
        for p in (out_path, err_path, time_path):
            try:
                p.unlink(missing_ok=True)
            except OSError:
                pass


def build_summary_md(report: dict) -> str:
    """Generate markdown summary strictly from measured data (zero hardcoded claims)."""
    lines: list[str] = []
    meta = report["meta"]
    lines.append("# lognav Benchmark Summary")
    lines.append("")
    lines.append(f"- Generated: `{meta['timestamp_utc']}`")
    lines.append(f"- Platform: `{meta['platform']}`")
    lines.append(f"- Suite: `{meta['suite']}` | Runs: `{meta['warmup']}` warmup + `{meta['runs']}` measured | Timeout: `{meta['timeout_s']}s` | Budget: `{meta['budget_bytes']} B`")
    lines.append("")

    # Tool availability
    lines.append("## Tools")
    lines.append("")
    lines.append("| Tool | Status |")
    lines.append("| --- | --- |")
    for tool, info in meta["tools"].items():
        status = "available" if info["available"] else "skipped (not found)"
        lines.append(f"| `{tool}` | {status} |")
    lines.append("")

    # Per-task results table
    lines.append("## Results by Task")
    lines.append("")
    for task_res in report["tasks"]:
        lines.append(f"### {task_res['id']}: {task_res['title']}")
        lines.append("")
        lines.append(f"Suite: `{task_res['suite']}` | Category: `{task_res['category']}` | Target: `{task_res['target_display']}`")
        lines.append("")
        lines.append("| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |")
        lines.append("| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |")
        for r in task_res["results"]:
            med = f"{r['median_ms']:.1f}" if r.get("median_ms") is not None else "-"
            p95 = f"{r['p95_ms']:.1f}" if r.get("p95_ms") is not None else "-"
            rss = f"{r['max_rss_mb']:.1f}" if r.get("max_rss_mb") is not None else "-"
            ob = f"{r['output_bytes']:,}" if r.get("output_bytes") is not None else "-"
            tok = f"{r['est_tokens']:,}" if r.get("est_tokens") is not None else "-"
            bok = "yes" if r.get("within_budget") is True else ("no" if r.get("within_budget") is False else "-")
            rec = f"{r['oracle']['recall'] * 100:.0f}%" if r.get("oracle") and r["oracle"].get("recall") is not None else "-"
            fp = str(r["oracle"]["false_positives"]) if r.get("oracle") else "-"
            note = r["status"]
            if r.get("reason"):
                note = f"{r['status']} ({r['reason'][:42]})"
            lines.append(f"| `{r['tool']}` | {note} | {med} | {p95} | {rss} | {ob} | {tok} | {bok} | {rec} | {fp} |")
        lines.append("")

    # Data-derived aggregate rollup
    lines.append("## Aggregate Rollup (Measured Only)")
    lines.append("")
    lines.append("| Tool | Tasks Run | Full Recall & 0 FP & <=Budget | Median Speed (ms) | Timeouts/Crashes/OOM | Unsupported/Skipped |")
    lines.append("| --- | ---: | ---: | ---: | ---: | ---: |")
    tool_stats: dict[str, dict] = {
        t: {"run": 0, "perfect": 0, "meds": [], "fail": 0, "skip": 0}
        for t in meta["selected_tools"]
    }
    for task_res in report["tasks"]:
        for r in task_res["results"]:
            st = tool_stats[r["tool"]]
            if r["status"] in ("skipped", "unsupported"):
                st["skip"] += 1
            elif r["status"] in ("timeout", "crash", "oom"):
                st["run"] += 1
                st["fail"] += 1
            elif r["status"] == "ok":
                st["run"] += 1
                if r.get("median_ms") is not None:
                    st["meds"].append(r["median_ms"])
                oc = r.get("oracle") or {}
                if (
                    oc.get("recall") == 1.0
                    and oc.get("false_positives") == 0
                    and not oc.get("anti_cheat_violations")
                    and r.get("within_budget") is True
                ):
                    st["perfect"] += 1
    for t in meta["selected_tools"]:
        st = tool_stats[t]
        med_s = f"{statistics.median(st['meds']):.1f}" if st["meds"] else "-"
        lines.append(
            f"| `{t}` | {st['run']} | {st['perfect']}/{st['run']} | {med_s} | {st['fail']} | {st['skip']} |"
        )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Run reproducible lognav benchmark suite.")
    parser.add_argument("--suite", choices=("synthetic", "real", "all"), default="synthetic")
    parser.add_argument("--data-dir", type=Path, default=DEFAULT_DATA_DIR, help="Synthetic corpus dir")
    parser.add_argument("--oracle", type=Path, default=DEFAULT_ORACLE_PATH, help="Oracle JSON for synthetic suite")
    parser.add_argument("--tasks", type=Path, default=DEFAULT_TASKS_PATH, help="Tasks JSON definition file")
    parser.add_argument("--real-corpus", type=Path, default=None, help="Optional real-world logs directory")
    parser.add_argument("--real-jadx", type=Path, default=None, help="Optional path to jadx.log for REAL-04")
    parser.add_argument("--only", type=str, default=None, help="Comma-separated tool list (e.g. rg,jq,python3)")
    parser.add_argument("--task-ids", type=str, default=None, help="Comma-separated task IDs filter")
    parser.add_argument("--runs", type=int, default=5, help="Measured runs per task/tool (default: 5)")
    parser.add_argument("--warmup", type=int, default=1, help="Warmup runs per task/tool (default: 1)")
    parser.add_argument("--timeout", type=float, default=60.0, help="Per-run timeout in seconds (default: 60)")
    parser.add_argument("--budget-bytes", type=int, default=4096, help="Output budget in bytes (default: 4096)")
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_RESULTS_DIR, help="Output directory for results")
    args = parser.parse_args()

    tasks_doc = json.loads(args.tasks.read_text(encoding="utf-8"))
    selected_tools = [t.strip() for t in args.only.split(",") if t.strip()] if args.only else list(ALL_TOOLS)
    unknown = [t for t in selected_tools if t not in ALL_TOOLS]
    if unknown:
        print(f"ERROR: unknown tools: {unknown} (valid: {ALL_TOOLS})", file=sys.stderr)
        return 2

    task_filter = {t.strip() for t in args.task_ids.split(",") if t.strip()} if args.task_ids else None
    tools = resolve_tools()
    time_prefix, time_flavor = detect_time_cmd()

    # Load synthetic oracle if running synthetic tasks
    oracle_data: dict = {}
    if args.suite in ("synthetic", "all"):
        if not args.oracle.exists():
            print(f"ERROR: oracle not found at {args.oracle}; run generate_synthetic.py first.", file=sys.stderr)
            return 2
        oracle_data = json.loads(args.oracle.read_text(encoding="utf-8"))

    # Path sanitization replacements (most specific first)
    home_str = str(Path.home())
    replacements: list[tuple[str, str]] = [
        (str(args.data_dir.resolve()), "<BENCH_DATA>"),
        (str(BENCH_DIR.resolve()), "<BENCH_DIR>"),
    ]
    if args.real_corpus:
        replacements.append((str(args.real_corpus.resolve()), "<REAL_CORPUS>"))
    if args.real_jadx:
        replacements.append((str(args.real_jadx.resolve()), "<REAL_JADX>"))
    replacements.append((home_str, "<HOME>"))

    suites_to_run = ("synthetic", "real") if args.suite == "all" else (args.suite,)
    tasks_to_run: list[dict] = []
    for sname in suites_to_run:
        for t in tasks_doc["suites"].get(sname, []):
            if task_filter and t["id"] not in task_filter:
                continue
            tasks_to_run.append(t)

    # Dynamic oracle-supplied placeholder values for synthetic suite
    syn_ctx: dict[str, str] = {"budget": str(args.budget_bytes)}
    if oracle_data:
        sle = oracle_data["files"]["single_line_events.json"]
        syn_ctx["anchor_ts"] = str(sle["causal_window"]["anchor_ts"])
        syn_ctx["singleton_row"] = str(sle["needles"]["deadlock_singleton"]["row"])
        syn_ctx["handle"] = str((args.data_dir / sle["needles"]["deadlock_singleton"]["handle"]).resolve())

    report_tasks: list[dict] = []
    for task in tasks_to_run:
        target_path = resolve_task_target(task, args.data_dir, args.real_corpus, args.real_jadx)
        target_display = sanitize(str(target_path.resolve()), replacements) if target_path else f"<MISSING:{task['target']}>"
        print(f"=== {task['id']}: {task['title']} ({target_display}) ===")

        task_results: list[dict] = []
        for tool in selected_tools:
            spec = task["commands"].get(tool)
            if target_path is None:
                res = {"tool": tool, "status": "skipped", "reason": "target file missing"}
                task_results.append(res)
                print(f"  {tool:10s} -> skipped (target missing)")
                continue
            if isinstance(spec, dict) and spec.get("unsupported"):
                res = {"tool": tool, "status": "unsupported", "reason": spec["unsupported"]}
                task_results.append(res)
                print(f"  {tool:10s} -> unsupported")
                continue
            tool_bin = tools.get(tool)
            if not tool_bin:
                res = {"tool": tool, "status": "skipped", "reason": "tool binary not found"}
                task_results.append(res)
                print(f"  {tool:10s} -> skipped (binary not found)")
                continue
            if not isinstance(spec, list):
                res = {"tool": tool, "status": "skipped", "reason": "no command defined"}
                task_results.append(res)
                continue

            ctx = dict(syn_ctx)
            ctx["bin"] = tool_bin
            ctx["target"] = str(target_path.resolve())
            ctx["budget"] = str(args.budget_bytes)
            cmd = render_cmd(spec, ctx)
            sanitized_cmd = [sanitize(c, replacements) for c in cmd]
            sanitized_cmd[0] = tool  # avoid leaking local binary absolute paths

            # Warmup runs (not recorded in stats)
            for _ in range(args.warmup):
                w = run_once(cmd, args.timeout, time_prefix, time_flavor)
                if w["status"] in ("timeout", "oom"):
                    break

            runs_data: list[dict] = []
            last_stdout = b""
            for _ in range(args.runs):
                r = run_once(cmd, args.timeout, time_prefix, time_flavor)
                last_stdout = r.pop("stdout_sample", b"")
                r["stderr_snippet"] = sanitize(r["stderr_snippet"], replacements)
                runs_data.append(r)
                if r["status"] in ("timeout", "oom"):
                    break

            statuses = [r["status"] for r in runs_data]
            if "timeout" in statuses:
                agg_status = "timeout"
            elif "oom" in statuses:
                agg_status = "oom"
            elif "crash" in statuses and "ok" not in statuses:
                agg_status = "crash"
            else:
                agg_status = "ok"

            ok_runs = [r for r in runs_data if r["status"] == "ok"]
            wall_samples = [r["wall_ms"] for r in ok_runs] if ok_runs else [r["wall_ms"] for r in runs_data]
            rss_samples = [r["peak_rss_mb"] for r in runs_data if r.get("peak_rss_mb") is not None]
            out_bytes = runs_data[-1]["stdout_bytes"] if runs_data else 0
            est_tokens = math.ceil(out_bytes / 4) if out_bytes else 0
            within_budget = out_bytes <= args.budget_bytes

            oracle_check = verify_output(last_stdout, task, cmd, tool)
            med_ms = round(statistics.median(wall_samples), 2) if wall_samples else None
            p95_ms = round(percentile(wall_samples, 95.0), 2) if wall_samples else None
            max_rss = round(max(rss_samples), 2) if rss_samples else None

            res = {
                "tool": tool,
                "status": agg_status,
                "reason": runs_data[-1]["stderr_snippet"][:120] if agg_status == "crash" else None,
                "command": sanitized_cmd,
                "runs": runs_data,
                "median_ms": med_ms,
                "p95_ms": p95_ms,
                "max_rss_mb": max_rss,
                "output_bytes": out_bytes,
                "est_tokens": est_tokens,
                "within_budget": within_budget,
                "oracle": oracle_check,
            }
            task_results.append(res)
            rec_s = f"{oracle_check['recall']*100:.0f}%" if oracle_check["recall"] is not None else "-"
            print(
                f"  {tool:10s} -> {agg_status:7s} med={med_ms}ms rss={max_rss}MB "
                f"out={out_bytes:,}B ({est_tokens:,}tok) budget={'OK' if within_budget else 'OVER'} "
                f"recall={rec_s} fp={oracle_check['false_positives']}"
            )

        report_tasks.append({
            "id": task["id"],
            "suite": task["suite"],
            "category": task["category"],
            "title": task["title"],
            "target_display": target_display,
            "results": task_results,
        })

    report = {
        "meta": {
            "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "platform": f"{platform.system()} {platform.release()} ({platform.machine()})",
            "python_version": platform.python_version(),
            "suite": args.suite,
            "warmup": args.warmup,
            "runs": args.runs,
            "timeout_s": args.timeout,
            "budget_bytes": args.budget_bytes,
            "selected_tools": selected_tools,
            "tools": {t: {"available": tools.get(t) is not None} for t in selected_tools},
            "rss_measurement": time_flavor or "unavailable",
        },
        "tasks": report_tasks,
    }

    args.out_dir.mkdir(parents=True, exist_ok=True)
    raw_path = args.out_dir / "raw_results.json"
    md_path = args.out_dir / "summary.md"
    raw_text = sanitize(json.dumps(report, indent=2) + "\n", replacements)
    md_text = sanitize(build_summary_md(report), replacements)
    raw_path.write_text(raw_text, encoding="utf-8")
    md_path.write_text(md_text, encoding="utf-8")
    print(f"\nWrote {raw_path.name} and {md_path.name} in {sanitize(str(args.out_dir.resolve()), replacements)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
