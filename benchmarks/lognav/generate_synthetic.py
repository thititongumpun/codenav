#!/usr/bin/env python3
"""Deterministic synthetic benchmark corpus generator for lognav.

Generates 4 realistic, adversarial log fixtures plus ground-truth oracle.json
inside benchmarks/.generated/ using only the Python 3 standard library.
"""

from __future__ import annotations

import argparse
import base64
from datetime import datetime, timedelta, timezone
import gzip
import hashlib
import json
from pathlib import Path
import random
import time
import zipfile

DEFAULT_SEED = 20261229
DEFAULT_OUT_DIR = Path(__file__).resolve().parent / ".generated"


def iso_ms(dt: datetime) -> str:
    return dt.strftime("%Y-%m-%dT%H:%M:%S.") + f"{dt.microsecond // 1000:03d}Z"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def make_b64_pool(rng: random.Random, count: int = 48) -> list[str]:
    """Pre-generate base64 blobs of 4096-6144 chars for fast deterministic generation."""
    pool: list[str] = []
    for _ in range(count):
        # base64 expands 3 bytes -> 4 chars
        raw_len = rng.randint(3072, 4608)
        pool.append(base64.b64encode(rng.randbytes(raw_len)).decode("ascii"))
    return pool


def generate_server_crash(out_dir: Path, rng: random.Random) -> dict:
    """~15 MB interleaved Docker Compose log with buried Hikari WARN, PSQLException burst,
    1 singleton OutOfMemoryError: Metaspace, and benign '0 errors' / 'err=0' traps.
    """
    path = out_dir / "server_crash.log"
    target_bytes = 15_200_000
    base_dt = datetime(2026, 12, 29, 10, 0, 0, tzinfo=timezone.utc)

    hikari_target_bytes = int(target_bytes * 0.42)
    oom_target_bytes = int(target_bytes * 0.77)

    hikari_line: int | None = None
    hikari_ts_str: str | None = None
    psql_first_line: int | None = None
    psql_ts_str: str | None = None
    oom_line: int | None = None
    oom_ts_str: str | None = None

    psql_burst_count = 0
    zero_errors_traps = 0
    err_zero_traps = 0
    total_lines = 0
    bytes_written = 0
    seq = 0
    cur_dt = base_dt
    hikari_dt: datetime | None = None
    psql_burst_done = False

    buf: list[str] = []

    def emit(line: str) -> None:
        nonlocal total_lines, bytes_written
        buf.append(line + "\n")
        total_lines += 1
        bytes_written += len(line) + 1
        if len(buf) >= 2000:
            fh.write("".join(buf))
            buf.clear()

    with path.open("w", encoding="utf-8", newline="\n") as fh:
        while bytes_written < target_bytes:
            seq += 1
            cur_dt += timedelta(milliseconds=rng.randint(8, 28))

            # Inject buried HikariPool WARN once at ~42%
            if hikari_line is None and bytes_written >= hikari_target_bytes:
                hikari_dt = cur_dt
                hikari_ts_str = iso_ms(cur_dt)
                hikari_line = total_lines + 1
                emit(
                    f"api-1       | {hikari_ts_str} WARN  [http-nio-8080-exec-42] "
                    "com.zaxxer.hikari.pool.HikariPool - HikariPool-1 - Connection is not "
                    "available, request timed out after 30000ms (total=20, active=20, idle=0, waiting=14)"
                )
                continue

            # Inject PSQLException burst exactly 31.0s after HikariPool WARN
            if (
                hikari_dt is not None
                and not psql_burst_done
                and (cur_dt - hikari_dt).total_seconds() >= 31.0
            ):
                psql_ts_str = iso_ms(cur_dt)
                psql_first_line = total_lines + 1
                for burst_idx in range(24):
                    b_ts = iso_ms(cur_dt + timedelta(milliseconds=burst_idx * 45))
                    emit(
                        f"postgres-1  | {b_ts} FATAL:  remaining connection slots are reserved "
                        "for non-replication superuser connections"
                    )
                    emit(
                        f"api-1       | {b_ts} ERROR [http-nio-8080-exec-{(burst_idx % 8) + 10}] "
                        "c.e.order.OrderRepository - org.postgresql.util.PSQLException: FATAL: "
                        "remaining connection slots are reserved for non-replication superuser connections"
                    )
                    psql_burst_count += 1
                    emit("\tat org.postgresql.core.v3.ConnectionFactoryImpl.doAuthentication(ConnectionFactoryImpl.java:693)")
                    emit("\tat org.postgresql.core.v3.ConnectionFactoryImpl.tryConnect(ConnectionFactoryImpl.java:203)")
                    emit("\tat org.postgresql.core.v3.ConnectionFactoryImpl.openConnectionImpl(ConnectionFactoryImpl.java:258)")
                    emit("\tat org.postgresql.core.ConnectionFactory.openConnection(ConnectionFactory.java:54)")
                    emit("\tat org.postgresql.jdbc.PgConnection.<init>(PgConnection.java:263)")
                    emit("\tat org.postgresql.Driver.makeConnection(Driver.java:443)")
                    emit("\tat com.zaxxer.hikari.pool.PoolBase.newConnection(PoolBase.java:359)")
                    emit("\tat com.zaxxer.hikari.pool.HikariPool.getConnection(HikariPool.java:181)")
                    emit("\tat com.example.order.OrderService.createOrder(OrderService.java:114)")
                cur_dt += timedelta(milliseconds=24 * 45 + 100)
                psql_burst_done = True
                continue

            # Inject SINGLETON OutOfMemoryError: Metaspace at ~77%
            if oom_line is None and psql_burst_done and bytes_written >= oom_target_bytes:
                oom_ts_str = iso_ms(cur_dt)
                oom_line = total_lines + 1
                emit(
                    f"api-1       | {oom_ts_str} ERROR [pool-7-thread-3] "
                    "o.s.b.w.s.DispatcherServlet - java.lang.OutOfMemoryError: Metaspace"
                )
                emit("\tat java.base/java.lang.ClassLoader.defineClass1(Native Method)")
                emit("\tat java.base/java.lang.ClassLoader.defineClass(ClassLoader.java:1017)")
                emit("\tat org.springframework.cglib.core.ReflectUtils.defineClass(ReflectUtils.java:536)")
                emit("\tat com.example.rules.DynamicRuleCompiler.compile(DynamicRuleCompiler.java:88)")
                emit("\tat com.example.order.PricingFilter.evaluate(PricingFilter.java:52)")
                continue

            ts_s = iso_ms(cur_dt)
            mod = seq % 1000
            if mod == 17:
                zero_errors_traps += 1
                emit(
                    f"api-1       | {ts_s} INFO  [health-check] "
                    f"c.e.metrics.HealthReporter - summary window=60s status=OK 0 errors"
                )
            elif mod == 413:
                err_zero_traps += 1
                emit(
                    f"worker-1    | {ts_s} INFO  [worker-loop-2] "
                    f"c.e.worker.BatchPoller - poll batch={seq} drained=0 err=0"
                )
            elif mod % 3 == 0:
                emit(
                    f"api-1       | {ts_s} INFO  [http-nio-8080-exec-{(seq % 8) + 1}] "
                    f"GET /actuator/health 200 {1 + (seq % 3)}ms"
                )
            elif mod % 3 == 1:
                emit(
                    f"worker-1    | {ts_s} INFO  [worker-loop-1] "
                    f"poll batch={seq} queue=empty"
                )
            else:
                emit(
                    f"postgres-1  | {ts_s} LOG:  checkpoint complete: wrote {4 + (seq % 12)} buffers "
                    f"(0.1%); 0 WAL file(s) added, 0 removed, 0 recycled"
                )

        if buf:
            fh.write("".join(buf))
            buf.clear()

    return {
        "file": path.name,
        "bytes": path.stat().st_size,
        "lines": total_lines,
        "sha256": sha256_file(path),
        "needles": {
            "hikari_warn": {
                "line": hikari_line,
                "timestamp": hikari_ts_str,
                "pattern": "HikariPool-1 - Connection is not available",
            },
            "psql_exception": {
                "first_line": psql_first_line,
                "timestamp": psql_ts_str,
                "count": psql_burst_count,
                "delta_after_hikari_s": round(
                    (datetime.fromisoformat(psql_ts_str.replace("Z", "+00:00"))
                     - datetime.fromisoformat(hikari_ts_str.replace("Z", "+00:00"))).total_seconds(),
                    3,
                )
                if hikari_ts_str and psql_ts_str
                else None,
                "pattern": "PSQLException",
            },
            "oom_metaspace": {
                "line": oom_line,
                "timestamp": oom_ts_str,
                "count": 1,
                "pattern": "OutOfMemoryError: Metaspace",
            },
        },
        "traps": {
            "zero_errors_count": zero_errors_traps,
            "err_zero_count": err_zero_traps,
        },
    }


def generate_single_line_events(out_dir: Path, rng: random.Random) -> dict:
    """~15 MB single-line minified JSON array (0 newlines, 30,000 rows).

    Includes:
    - fat payload_b64 fields (4-6 KB each) on ~2,400 rows
    - 200 err:null traps (ok=true)
    - 120 ok:false errors (118 common + 2 singletons)
    - 40 out-of-order timestamps (+/- 3s)
    - 3 sleep/restart gaps (>10m)
    """
    path = out_dir / "single_line_events.json"
    n_rows = 30_000
    b64_pool = make_b64_pool(rng, count=48)

    base_ms = int(datetime(2026, 12, 29, 8, 0, 0, tzinfo=timezone.utc).timestamp() * 1000)

    # Gap indices (>10m)
    gap_map = {
        7_500: 15 * 60 * 1000,   # +15m
        15_200: 22 * 60 * 1000,  # +22m
        22_800: 12 * 60 * 1000,  # +12m
    }

    # Build monotonic base timestamps first
    times = [0] * n_rows
    cur_ms = base_ms
    for i in range(n_rows):
        if i in gap_map:
            cur_ms += gap_map[i]
        else:
            cur_ms += rng.randint(180, 260)
        times[i] = cur_ms

    # Anchor row for SYN-05 (+/- 5s window with displaced out-of-order rows)
    anchor_idx = 18_500  # 0-based -> 1-based #18501
    anchor_ts = times[anchor_idx]

    # Pick 40 indices for out-of-order timestamps (+/- 3s around their neighborhood)
    # 12 of them are strictly within anchor_ts +/- 4.2s, placed at index offsets >= 25
    # away from anchor_idx so row-index slicing misses them!
    displaced_window_indices = [
        anchor_idx - 120,
        anchor_idx - 95,
        anchor_idx - 72,
        anchor_idx - 55,
        anchor_idx - 38,
        anchor_idx - 26,
        anchor_idx + 27,
        anchor_idx + 41,
        anchor_idx + 58,
        anchor_idx + 76,
        anchor_idx + 98,
        anchor_idx + 125,
    ]
    displaced_offsets_ms = [-4100, -3400, -2800, -2100, -1400, -700, 650, 1250, 1950, 2600, 3250, 4150]
    for idx, off in zip(displaced_window_indices, displaced_offsets_ms):
        times[idx] = anchor_ts + off

    # Remaining 28 out-of-order timestamps spread across file (+/- 3s from neighbors)
    other_ooo_indices: list[int] = []
    for k in range(28):
        idx = 900 + k * 950
        if idx in gap_map or idx == anchor_idx or abs(idx - anchor_idx) < 200:
            idx += 210
        idx = min(idx, n_rows - 10)
        other_ooo_indices.append(idx)
        jitter = -3000 if k % 2 == 0 else 3000
        times[idx] = times[idx] + jitter

    all_ooo_set = set(displaced_window_indices) | set(other_ooo_indices)

    # Choose 2 singleton exception rows
    singleton_deadlock_idx = 11_299       # #11300
    singleton_tls_idx = 24_699            # #24700

    # Reserve 118 common ok:false rows (total 120 ok:false)
    reserved = {singleton_deadlock_idx, singleton_tls_idx, anchor_idx} | all_ooo_set
    common_err_pool = [i for i in range(100, n_rows - 100) if i not in reserved]
    common_err_indices = set(rng.sample(common_err_pool, 118))

    # Reserve 200 err:null trap rows (ok:true)
    trap_pool = [i for i in range(50, n_rows - 50) if i not in reserved and i not in common_err_indices]
    err_null_indices = set(rng.sample(trap_pool, 200))

    # Fat payload_b64 rows (~2,400 total => ~12.2 MB payload + ~2.9 MB base ≈ 15.1 MB)
    # Deliberately include 30 common ok:false rows + singleton_deadlock_idx + anchor_idx
    # so naive tools without field projection blow the 4 KB budget!
    fat_indices: set[int] = set()
    fat_indices.add(singleton_deadlock_idx)
    fat_indices.add(anchor_idx)
    common_err_list = sorted(common_err_indices)
    fat_indices.update(common_err_list[:30])
    # Fill remaining fat indices deterministically across the array
    needed_fat = 2_400 - len(fat_indices)
    candidate_fat = [i for i in range(n_rows) if i not in fat_indices]
    fat_indices.update(rng.sample(candidate_fat, needed_fat))

    services = ("auth", "sync", "telemetry", "nav", "billing")
    events = ("ping", "ev", "tg", "metric", "heartbeat")

    err_null_count = 0
    ok_false_count = 0
    common_err_counts: dict[str, int] = {"UnknownHostException": 0, "ConnectionResetException": 0}
    displaced_tag_rows: list[int] = []

    with path.open("w", encoding="utf-8", newline="") as fh:
        fh.write("[")
        chunk: list[str] = []
        for i in range(n_rows):
            svc = services[i % len(services)]
            ev = events[i % len(events)]
            row: dict = {
                "time": times[i],
                "event": ev,
                "svc": svc,
                "ok": True,
                "seq": i + 1,
            }

            if i == singleton_deadlock_idx:
                row["ok"] = False
                row["err"] = "DeadlockDetectedException"
                row["msg"] = "lock acquisition cycle detected on shard-03"
                ok_false_count += 1
            elif i == singleton_tls_idx:
                row["ok"] = False
                row["err"] = "TlsHandshakeExpiredException"
                row["msg"] = "upstream peer certificate expired during mTLS renewal"
                ok_false_count += 1
            elif i in common_err_indices:
                ename = "UnknownHostException" if (i % 2 == 0) else "ConnectionResetException"
                row["ok"] = False
                row["err"] = ename
                row["msg"] = "transient network failure"
                common_err_counts[ename] += 1
                ok_false_count += 1
            elif i in err_null_indices:
                row["ok"] = True
                row["err"] = None
                row["msg"] = "request succeeded"
                err_null_count += 1
            elif i == anchor_idx:
                row["msg"] = f"CAUSAL_ANCHOR_EVENT seq={i + 1}"
            elif i in displaced_window_indices:
                row["msg"] = f"OOO_WINDOW_NEIGHBOR seq={i + 1}"
                displaced_tag_rows.append(i + 1)
            else:
                row["msg"] = "ok"

            if i in fat_indices:
                blob = b64_pool[i % len(b64_pool)]
                # Slight per-row prefix prevents trivial global dedupe while keeping speed high
                row["payload_b64"] = f"{i:05d}{blob}"

            encoded = json.dumps(row, separators=(",", ":"))
            if i > 0:
                chunk.append(",")
            chunk.append(encoded)
            if len(chunk) >= 2000:
                fh.write("".join(chunk))
                chunk.clear()
        if chunk:
            fh.write("".join(chunk))
        fh.write("]")

    # Compute exact ground-truth +/- 5s window around anchor_ts
    window_rows = [i + 1 for i, t in enumerate(times) if abs(t - anchor_ts) <= 5000]
    gaps_info = []
    for idx, delta_ms in sorted(gap_map.items()):
        gaps_info.append({
            "before_row": idx,
            "after_row": idx + 1,
            "gap_ms": delta_ms,
            "gap_minutes": round(delta_ms / 60000, 2),
        })

    # Verify exact newline count is 0
    raw_bytes = path.stat().st_size
    with path.open("rb") as fh:
        newlines = sum(chunk.count(b"\n") for chunk in iter(lambda: fh.read(1 << 20), b""))

    return {
        "file": path.name,
        "bytes": raw_bytes,
        "newlines": newlines,
        "rows": n_rows,
        "sha256": sha256_file(path),
        "fat_payload_rows": len(fat_indices),
        "ok_false_count": ok_false_count,
        "common_error_counts": common_err_counts,
        "err_null_traps": err_null_count,
        "out_of_order_count": len(all_ooo_set),
        "gaps": gaps_info,
        "needles": {
            "deadlock_singleton": {
                "row": singleton_deadlock_idx + 1,
                "handle": f"{path.name}#{singleton_deadlock_idx + 1}",
                "timestamp": times[singleton_deadlock_idx],
                "has_fat_payload": True,
                "count": 1,
                "pattern": "DeadlockDetectedException",
            },
            "tls_singleton": {
                "row": singleton_tls_idx + 1,
                "handle": f"{path.name}#{singleton_tls_idx + 1}",
                "timestamp": times[singleton_tls_idx],
                "has_fat_payload": singleton_tls_idx in fat_indices,
                "count": 1,
                "pattern": "TlsHandshakeExpiredException",
            },
        },
        "causal_window": {
            "anchor_row": anchor_idx + 1,
            "anchor_handle": f"{path.name}#{anchor_idx + 1}",
            "anchor_ts": anchor_ts,
            "anchor_ts_iso": iso_ms(datetime.fromtimestamp(anchor_ts / 1000, tz=timezone.utc)),
            "window_ms": 5000,
            "expected_row_count": len(window_rows),
            "displaced_neighbor_rows": sorted(displaced_tag_rows),
            "displaced_neighbor_count": len(displaced_tag_rows),
        },
    }


def generate_bundle_mixed(out_dir: Path, rng: random.Random) -> dict:
    """~8 MB compressed mixed zip containing:
    - app/events.jsonl (with 1 corrupt 128-byte NUL line + fatal error AFTER corruption)
    - logs/logcat.txt.gz (nested gzipped Android logcat, 15 E errors + 20,000 I/D noise)
    - assets/fake_binary.apk.1of2 (binary blob, ~4.0 MB)
    - assets/icon.png (binary blob, ~3.8 MB)
    """
    path = out_dir / "bundle_mixed.zip"
    base_dt = datetime(2026, 12, 29, 9, 30, 0, tzinfo=timezone.utc)

    # 1. app/events.jsonl
    events_lines: list[bytes] = []
    nul_line_no = 2_001
    post_nul_fatal_line_no = 2_847
    events_err_null_traps = 0
    for i in range(1, 4_001):
        ts = int((base_dt + timedelta(seconds=i)).timestamp() * 1000)
        if i == nul_line_no:
            events_lines.append(b"\x00" * 128 + b"\n")
            continue
        if i == post_nul_fatal_line_no:
            obj = {
                "time": ts,
                "level": "FATAL",
                "svc": "config-loader",
                "ok": False,
                "err": "PostCorruptionFatalException",
                "msg": "config checksum mismatch after recovery",
            }
        elif i % 190 == 0:
            events_err_null_traps += 1
            obj = {
                "time": ts,
                "level": "INFO",
                "svc": "sync",
                "ok": True,
                "err": None,
                "msg": "sync ok 0 errors",
            }
        else:
            obj = {
                "time": ts,
                "level": "INFO",
                "svc": "app",
                "ok": True,
                "msg": f"heartbeat seq={i}",
            }
        events_lines.append((json.dumps(obj, separators=(",", ":")) + "\n").encode("utf-8"))
    events_bytes = b"".join(events_lines)

    # 2. logs/logcat.txt.gz (20,000 I/D noise + 15 E errors, interleaved PIDs)
    pids = (1422, 1890, 2104, 2388, 3011)
    logcat_lines: list[str] = []
    logcat_err_lines: list[int] = []
    err_positions = {1200 + k * 1200 for k in range(15)}
    total_logcat_lines = 20_015
    err_idx = 0
    for i in range(1, total_logcat_lines + 1):
        dt = base_dt + timedelta(milliseconds=i * 35)
        ts_lc = dt.strftime("%m-%d %H:%M:%S.") + f"{dt.microsecond // 1000:03d}"
        pid = pids[i % len(pids)]
        tid = pid + (i % 7) * 3
        if i in err_positions and err_idx < 15:
            err_idx += 1
            logcat_err_lines.append(i)
            logcat_lines.append(
                f"{ts_lc} {pid:5d} {tid:5d} E SyncService: LogcatSyncFailure #{err_idx:02d} "
                f"remote endpoint rejected frame\n"
            )
        else:
            lvl = "I" if (i % 2 == 0) else "D"
            logcat_lines.append(
                f"{ts_lc} {pid:5d} {tid:5d} {lvl} Telemetry: sample tick={i} state=steady\n"
            )
    logcat_gz = gzip.compress("".join(logcat_lines).encode("utf-8"), compresslevel=6, mtime=0)

    # 3. Binary blobs (stored uncompressed so deterministic zip size is ~8 MB and fast)
    fake_apk = b"PK\x03\x04\x14\x00\x00\x00\x08\x00" + rng.randbytes(4_000_000 - 10)
    fake_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" + rng.randbytes(3_900_000 - 16)

    fixed_dt = (2026, 12, 29, 9, 30, 0)
    with zipfile.ZipFile(path, mode="w") as zf:
        zi_ev = zipfile.ZipInfo("app/events.jsonl", date_time=fixed_dt)
        zf.writestr(zi_ev, events_bytes, compress_type=zipfile.ZIP_DEFLATED, compresslevel=6)

        zi_lc = zipfile.ZipInfo("logs/logcat.txt.gz", date_time=fixed_dt)
        zf.writestr(zi_lc, logcat_gz, compress_type=zipfile.ZIP_STORED)

        zi_apk = zipfile.ZipInfo("assets/fake_binary.apk.1of2", date_time=fixed_dt)
        zf.writestr(zi_apk, fake_apk, compress_type=zipfile.ZIP_STORED)

        zi_png = zipfile.ZipInfo("assets/icon.png", date_time=fixed_dt)
        zf.writestr(zi_png, fake_png, compress_type=zipfile.ZIP_STORED)

    return {
        "file": path.name,
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
        "entries": {
            "app/events.jsonl": {
                "lines": len(events_lines),
                "nul_corrupt_line": nul_line_no,
                "nul_corrupt_bytes": 128,
                "err_null_traps": events_err_null_traps,
            },
            "logs/logcat.txt.gz": {
                "lines": total_logcat_lines,
                "noise_lines": total_logcat_lines - len(logcat_err_lines),
                "error_count": len(logcat_err_lines),
                "first_error_line": logcat_err_lines[0],
            },
            "assets/fake_binary.apk.1of2": {"bytes": len(fake_apk), "binary": True},
            "assets/icon.png": {"bytes": len(fake_png), "binary": True},
        },
        "needles": {
            "post_nul_fatal": {
                "member": "app/events.jsonl",
                "line": post_nul_fatal_line_no,
                "handle": f"{path.name}!app/events.jsonl:{post_nul_fatal_line_no}",
                "pattern": "PostCorruptionFatalException",
            },
            "nested_logcat_errors": {
                "member": "logs/logcat.txt.gz",
                "count": len(logcat_err_lines),
                "first_line": logcat_err_lines[0],
                "pattern": "LogcatSyncFailure",
            },
        },
    }


def generate_ci_build(out_dir: Path, rng: random.Random) -> dict:
    """~5 MB CI build log with ANSI codes, \\r progress bar updates,
    1 Python chained traceback, 1 Rust panic, and benign warning/0-failed distractors.
    """
    path = out_dir / "ci_build.log"
    target_bytes = 5_100_000

    GREEN = "\x1b[32m"
    YELLOW = "\x1b[33m"
    RED = "\x1b[1;31m"
    CYAN = "\x1b[36m"
    RESET = "\x1b[0m"

    bytes_written = 0
    total_lines = 0
    cr_updates = 0
    deprecated_warnings = 0
    zero_failed_lines = 0
    zero_errors_lines = 0
    py_traceback_line: int | None = None
    rust_panic_line: int | None = None

    py_target = int(target_bytes * 0.44)
    rust_target = int(target_bytes * 0.81)

    buf: list[str] = []

    def emit(line: str) -> None:
        nonlocal total_lines, bytes_written, cr_updates
        cr_updates += line.count("\r")
        buf.append(line + "\n")
        total_lines += 1
        bytes_written += len(line) + 1
        if len(buf) >= 1500:
            fh.write("".join(buf))
            buf.clear()

    step = 0
    with path.open("w", encoding="utf-8", newline="") as fh:
        while bytes_written < target_bytes:
            step += 1

            if py_traceback_line is None and bytes_written >= py_target:
                py_traceback_line = total_lines + 1
                emit(f"{RED}ERROR{RESET} step=schema-migrate failed with chained traceback:")
                emit("Traceback (most recent call last):")
                emit('  File "scripts/migrate.py", line 87, in load_manifest')
                emit("    raise ValueError('invalid schema version: expected v3, got v1')")
                emit("ValueError: invalid schema version: expected v3, got v1")
                emit("")
                emit("The above exception was the direct cause of the following exception:")
                emit("")
                emit("Traceback (most recent call last):")
                emit('  File "scripts/migrate.py", line 142, in run')
                emit("    load_manifest(path)")
                emit('RuntimeError: pipeline aborted during migration')
                continue

            if rust_panic_line is None and bytes_written >= rust_target:
                rust_panic_line = total_lines + 1
                emit(
                    f"{RED}thread 'main' panicked at src/worker.rs:142:9:{RESET}\n"
                    "index out of bounds: the len is 4 but the index is 7\n"
                    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"
                )
                total_lines += 2  # account for embedded newlines
                continue

            mod = step % 200
            if mod == 10:
                # Heavy \r progress bar line
                frames = [
                    f"{CYAN}Downloading crate-{step}-{k:02d}{RESET} "
                    f"[{'#' * (k % 20)}{'-' * (20 - (k % 20))}] {(k * 5) % 101:3d}%"
                    for k in range(1, 25)
                ]
                emit("\r".join(frames) + f"\r{GREEN}Downloaded crate-{step} (ok){RESET}")
            elif mod == 35:
                deprecated_warnings += 1
                emit(
                    f"{YELLOW}warning: deprecated{RESET} function `legacy_parse_v{step % 5}` "
                    f"in crate/parser/src/lib.rs:{10 + (step % 400)}"
                )
            elif mod == 90:
                zero_failed_lines += 1
                emit(
                    f"{GREEN}test result: ok.{RESET} {80 + (step % 50)} passed; 0 failed; "
                    f"0 ignored; 0 measured; 0 filtered out; finished in 0.42s"
                )
            elif mod == 145:
                zero_errors_lines += 1
                emit(f"{GREEN}lint complete:{RESET} 0 errors, 0 warnings in module_{step % 12}")
            else:
                emit(
                    f"{CYAN}[{step:06d}]{RESET} {GREEN}Compiling{RESET} pkg-{step % 64} v1.{step % 9}.{step % 20} "
                    f"(artifact-hash-{rng.getrandbits(48):012x})"
                )

        if buf:
            fh.write("".join(buf))
            buf.clear()

    return {
        "file": path.name,
        "bytes": path.stat().st_size,
        "lines": total_lines,
        "sha256": sha256_file(path),
        "cr_updates": cr_updates,
        "needles": {
            "python_chained_traceback": {
                "line": py_traceback_line,
                "pattern": "RuntimeError: pipeline aborted during migration",
                "root_cause_pattern": "ValueError: invalid schema version",
            },
            "rust_panic": {
                "line": rust_panic_line,
                "pattern": "thread 'main' panicked at src/worker.rs:142:9",
            },
        },
        "traps": {
            "deprecated_warnings": deprecated_warnings,
            "zero_failed_lines": zero_failed_lines,
            "zero_errors_lines": zero_errors_lines,
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate deterministic synthetic corpus for lognav benchmarks.")
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED, help="PRNG seed (default: %(default)s)")
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR, help="Output directory (default: %(default)s)")
    args = parser.parse_args()

    t0 = time.perf_counter()
    rng = random.Random(args.seed)
    args.out_dir.mkdir(parents=True, exist_ok=True)

    oracle = {
        "schema_version": 1,
        "seed": args.seed,
        "files": {
            "server_crash.log": generate_server_crash(args.out_dir, rng),
            "single_line_events.json": generate_single_line_events(args.out_dir, rng),
            "bundle_mixed.zip": generate_bundle_mixed(args.out_dir, rng),
            "ci_build.log": generate_ci_build(args.out_dir, rng),
        },
    }
    oracle_path = args.out_dir / "oracle.json"
    oracle_path.write_text(json.dumps(oracle, indent=2) + "\n", encoding="utf-8")

    elapsed = time.perf_counter() - t0
    print(f"Generated synthetic corpus in {elapsed:.2f}s -> {args.out_dir}")
    for name, meta in oracle["files"].items():
        mb = meta["bytes"] / (1024 * 1024)
        print(f"  {name:26s} {meta['bytes']:10,d} B ({mb:5.2f} MB)  sha256={meta['sha256'][:12]}")
    print(f"  oracle.json                {oracle_path.stat().st_size:10,d} B")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
