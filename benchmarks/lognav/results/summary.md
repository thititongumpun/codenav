# lognav Benchmark Summary

- Generated: `2026-12-29T10:49:32Z`
- Platform: `Linux 6.6.87.2-microsoft-standard-WSL2 (x86_64)`
- Suite: `all` | Runs: `1` warmup + `3` measured | Timeout: `60.0s` | Budget: `4096 B`

## Tools

| Tool | Status |
| --- | --- |
| `lognav` | available |
| `rg` | available |
| `jq` | available |
| `jq_stream` | available |
| `rtk` | available |
| `python3` | available |
| `head` | available |
| `tail` | available |

## Results by Task

### SYN-01: Discover both singleton exceptions in 0-newline 15 MB JSON array

Suite: `synthetic` | Category: `discovery` | Target: `<BENCH_DATA>/single_line_events.json`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 113.9 | 113.9 | 6.9 | 2,061 | 516 | yes | 100% | 0 |
| `rg` | ok | 15.7 | 15.8 | 18.9 | 15,313,976 | 3,828,494 | no | 100% | 200 |
| `jq` | ok | 114.0 | 114.3 | 39.4 | 185 | 47 | yes | 100% | 0 |
| `jq_stream` | ok | 514.8 | 514.8 | 3.8 | 3,017 | 755 | yes | 100% | 0 |
| `rtk` | ok | 114.1 | 114.2 | 106.2 | 114 | 29 | yes | 0% | 0 |
| `python3` | ok | 63.8 | 108.9 | 52.4 | 136 | 34 | yes | 100% | 0 |
| `head` | ok | 3.4 | 3.5 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |
| `tail` | ok | 3.3 | 3.4 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### SYN-02: Filter ok=false without payload_b64 blowup or err:null traps

Suite: `synthetic` | Category: `targeted` | Target: `<BENCH_DATA>/single_line_events.json`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 114.2 | 114.2 | 6.9 | 3,892 | 973 | yes | 100% | 0 |
| `rg` | ok | 15.6 | 15.6 | 18.9 | 15,313,976 | 3,828,494 | no | 100% | 200 |
| `jq` | ok | 113.9 | 113.9 | 39.2 | 16,841 | 4,211 | no | 100% | 0 |
| `jq_stream` | ok | 515.0 | 560.0 | 3.8 | 16,841 | 4,211 | no | 100% | 0 |
| `rtk` | ok | 114.0 | 114.2 | 106.2 | 114 | 29 | yes | 0% | 0 |
| `python3` | ok | 114.1 | 114.1 | 52.4 | 16,841 | 4,211 | no | 100% | 0 |
| `head` | ok | 3.4 | 3.5 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |
| `tail` | ok | 3.3 | 3.4 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### SYN-03: Read post-NUL fatal error + nested logcat.txt.gz inside mixed zip

Suite: `synthetic` | Category: `archive_corrupt` | Target: `<BENCH_DATA>/bundle_mixed.zip`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 63.9 | 63.9 | 7.3 | 975 | 244 | yes | 100% | 0 |
| `rg` | ok | 3.4 | 3.4 | 4.3 | 54 | 14 | yes | 0% | 0 |
| `jq` | unsupported (jq cannot inspect zip archives or nested g) | - | - | - | - | - | - | - | - |
| `jq_stream` | unsupported (jq --stream cannot inspect zip archives or) | - | - | - | - | - | - | - | - |
| `rtk` | crash | 15.6 | 15.6 | 11.4 | 22 | 6 | yes | 0% | 0 |
| `python3` | ok | 63.9 | 63.9 | 18.2 | 2,047 | 512 | yes | 100% | 0 |
| `head` | ok | 3.3 | 3.4 | 7.7 | 4,096 | 1,024 | yes | 0% | 0 |
| `tail` | ok | 3.4 | 3.4 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### SYN-04: Discover Metaspace OOM singleton + PSQLException in 15 MB Compose log

Suite: `synthetic` | Category: `discovery` | Target: `<BENCH_DATA>/server_crash.log`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 264.3 | 309.3 | 7.3 | 1,249 | 313 | yes | 100% | 0 |
| `rg` | ok | 7.5 | 7.5 | 18.8 | 8,826 | 2,207 | no | 100% | 0 |
| `jq` | unsupported (jq cannot parse plain-text Docker Compose ) | - | - | - | - | - | - | - | - |
| `jq_stream` | unsupported (jq --stream cannot parse plain-text Docker) | - | - | - | - | - | - | - | - |
| `rtk` | ok | 214.2 | 214.2 | 33.0 | 1,306 | 327 | yes | 0% | 0 |
| `python3` | ok | 214.1 | 214.1 | 11.2 | 397 | 100 | yes | 100% | 0 |
| `head` | ok | 3.4 | 3.4 | 7.9 | 4,096 | 1,024 | yes | 0% | 1 |
| `tail` | ok | 3.4 | 3.4 | 7.7 | 4,096 | 1,024 | yes | 0% | 0 |

### SYN-05: Extract +/-5s time window around shuffled out-of-order anchor

Suite: `synthetic` | Category: `causal_window` | Target: `<BENCH_DATA>/single_line_events.json`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 63.8 | 63.8 | 6.9 | 4,014 | 1,004 | yes | 100% | 0 |
| `rg` | ok | 15.6 | 15.7 | 18.9 | 15,313,976 | 3,828,494 | no | 100% | 0 |
| `jq` | ok | 113.9 | 114.0 | 39.2 | 5,355 | 1,339 | no | 100% | 0 |
| `jq_stream` | ok | 515.0 | 515.0 | 3.8 | 0 | 0 | yes | 0% | 0 |
| `rtk` | ok | 114.1 | 114.1 | 106.2 | 114 | 29 | yes | 50% | 0 |
| `python3` | ok | 63.8 | 63.8 | 52.4 | 5,355 | 1,339 | no | 100% | 0 |
| `head` | ok | 3.4 | 3.4 | 7.7 | 4,096 | 1,024 | yes | 0% | 0 |
| `tail` | ok | 3.4 | 3.5 | 7.7 | 4,096 | 1,024 | yes | 0% | 0 |

### SYN-06: Separate Python traceback + Rust panic from ANSI, CR progress, and 0-failed noise

Suite: `synthetic` | Category: `ci_build` | Target: `<BENCH_DATA>/ci_build.log`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 114.4 | 114.5 | 7.3 | 905 | 227 | yes | 100% | 0 |
| `rg` | ok | 3.4 | 3.5 | 9.2 | 410 | 103 | yes | 100% | 0 |
| `jq` | unsupported (jq cannot parse plain-text CI build logs) | - | - | - | - | - | - | - | - |
| `jq_stream` | unsupported (jq --stream cannot parse plain-text CI bui) | - | - | - | - | - | - | - | - |
| `rtk` | ok | 63.9 | 64.0 | 11.9 | 836 | 209 | yes | 100% | 5 |
| `python3` | ok | 114.0 | 114.2 | 11.2 | 322 | 81 | yes | 100% | 0 |
| `head` | ok | 3.4 | 3.4 | 7.7 | 4,096 | 1,024 | yes | 0% | 0 |
| `tail` | ok | 3.3 | 3.4 | 7.7 | 4,096 | 1,024 | yes | 0% | 1 |

### SYN-07: Surface buried HikariPool WARN 31s before PSQLException burst

Suite: `synthetic` | Category: `precursor_window` | Target: `<BENCH_DATA>/server_crash.log`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 564.9 | 564.9 | 9.8 | 4,042 | 1,011 | yes | 100% | 0 |
| `rg` | ok | 7.5 | 7.5 | 18.8 | 5,448 | 1,362 | no | 50% | 0 |
| `jq` | unsupported (jq cannot parse plain-text Docker Compose ) | - | - | - | - | - | - | - | - |
| `jq_stream` | unsupported (jq --stream cannot parse plain-text Docker) | - | - | - | - | - | - | - | - |
| `rtk` | ok | 15.6 | 15.6 | 18.4 | 2,305 | 577 | yes | 50% | 0 |
| `python3` | ok | 164.1 | 164.2 | 55.5 | 7,513 | 1,879 | no | 100% | 0 |
| `head` | ok | 3.7 | 7.3 | 7.9 | 4,096 | 1,024 | yes | 0% | 1 |
| `tail` | ok | 3.4 | 3.5 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### SYN-08: Drill down to singleton row handle with fat payload_b64 capped <=4 KB

Suite: `synthetic` | Category: `drill_down` | Target: `<BENCH_DATA>/single_line_events.json`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 31.8 | 31.8 | 6.5 | 411 | 103 | yes | 100% | 0 |
| `rg` | ok | 15.8 | 15.8 | 18.9 | 15,313,976 | 3,828,494 | no | 100% | 200 |
| `jq` | ok | 114.0 | 114.0 | 39.2 | 168 | 42 | yes | 100% | 0 |
| `jq_stream` | ok | 514.9 | 514.9 | 3.8 | 168 | 42 | yes | 100% | 0 |
| `rtk` | ok | 114.0 | 114.0 | 106.2 | 114 | 29 | yes | 50% | 0 |
| `python3` | ok | 63.9 | 109.0 | 52.4 | 214 | 54 | yes | 100% | 0 |
| `head` | ok | 3.3 | 3.4 | 7.7 | 4,096 | 1,024 | yes | 0% | 0 |
| `tail` | ok | 3.4 | 3.5 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### REAL-01: Real 26.7 MB 0-newline rows.json singleton discovery

Suite: `real` | Category: `discovery` | Target: `<REAL_CORPUS>/l1227/rows.json`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 214.2 | 214.2 | 6.9 | 4,024 | 1,006 | yes | 100% | 0 |
| `rg` | crash | 7.5 | 7.5 | 29.8 | 0 | 0 | yes | 0% | 0 |
| `jq` | ok | 314.8 | 360.1 | 198.0 | 124 | 31 | yes | 100% | 0 |
| `jq_stream` | ok | 2319.6 | 2409.4 | 3.8 | 3,148 | 787 | yes | 100% | 0 |
| `rtk` | crash | 15.6 | 15.7 | 29.2 | 27 | 7 | yes | 0% | 0 |
| `python3` | ok | 464.9 | 510.2 | 230.8 | 87 | 22 | yes | 100% | 0 |
| `head` | ok | 3.4 | 3.5 | 7.9 | 4,096 | 1,024 | yes | 0% | 3 |
| `tail` | ok | 3.4 | 3.5 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### REAL-02: Real 13.4 MB all.jsonl 1/4,700 ok=false needle (#4048)

Suite: `real` | Category: `targeted` | Target: `<REAL_CORPUS>/l1204/all.jsonl`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 31.7 | 31.8 | 7.1 | 142 | 36 | yes | 100% | 0 |
| `rg` | ok | 7.5 | 7.6 | 17.1 | 97 | 25 | yes | 100% | 0 |
| `jq` | ok | 63.8 | 63.8 | 3.8 | 92 | 23 | yes | 100% | 0 |
| `jq_stream` | unsupported (use standard jq for JSONL; --stream is for) | - | - | - | - | - | - | - | - |
| `rtk` | ok | 15.8 | 30.1 | 16.5 | 114 | 29 | yes | 100% | 0 |
| `python3` | ok | 63.9 | 64.2 | 11.6 | 97 | 25 | yes | 100% | 0 |
| `head` | ok | 3.4 | 3.4 | 7.9 | 4,096 | 1,024 | yes | 0% | 2 |
| `tail` | ok | 3.4 | 3.4 | 7.9 | 4,096 | 1,024 | yes | 0% | 0 |

### REAL-03: Real full corpus directory stress test (334 MB, 1,500+ zips, dedupe, NUL corruption)

Suite: `real` | Category: `corpus_stress` | Target: `<REAL_CORPUS>`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 1918.7 | 1918.8 | 10.2 | 4,018 | 1,005 | yes | 100% | 0 |
| `rg` | ok | 114.2 | 114.3 | 120.1 | 26,738,340 | 6,684,585 | no | 100% | 0 |
| `jq` | unsupported (jq cannot walk heterogeneous directories c) | - | - | - | - | - | - | - | - |
| `jq_stream` | unsupported (jq --stream cannot walk heterogeneous dire) | - | - | - | - | - | - | - | - |
| `rtk` | ok | 264.6 | 264.7 | 177.5 | 288 | 72 | yes | 50% | 0 |
| `python3` | unsupported (recursive multi-format zip+gzip+jsonl+dedu) | - | - | - | - | - | - | - | - |
| `head` | unsupported (head cannot read a directory) | - | - | - | - | - | - | - | - |
| `tail` | unsupported (tail cannot read a directory) | - | - | - | - | - | - | - | - |

### REAL-04: Real jadx.log CR progress vs ERROR separation

Suite: `real` | Category: `cr_separation` | Target: `<REAL_JADX>`

| Tool | Status | Median ms | p95 ms | Peak RSS MB | Output B | Est. Tokens | Budget OK | Recall | FP |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| `lognav` | ok | 7.5 | 7.5 | 7.3 | 477 | 120 | yes | 100% | 0 |
| `rg` | ok | 3.4 | 3.4 | 4.3 | 683 | 171 | yes | 100% | 0 |
| `jq` | unsupported (jq cannot parse plain-text jadx.log) | - | - | - | - | - | - | - | - |
| `jq_stream` | unsupported (jq --stream cannot parse plain-text jadx.l) | - | - | - | - | - | - | - | - |
| `rtk` | ok | 15.6 | 15.7 | 7.0 | 216 | 54 | yes | 0% | 0 |
| `python3` | ok | 15.7 | 15.7 | 11.1 | 44 | 11 | yes | 100% | 0 |
| `head` | ok | 3.4 | 3.4 | 7.9 | 724 | 181 | yes | 100% | 0 |
| `tail` | ok | 3.4 | 3.4 | 7.9 | 724 | 181 | yes | 100% | 0 |

## Aggregate Rollup (Measured Only)

| Tool | Tasks Run | Full Recall & 0 FP & <=Budget | Median Speed (ms) | Timeouts/Crashes/OOM | Unsupported/Skipped |
| --- | ---: | ---: | ---: | ---: | ---: |
| `lognav` | 12 | 12/12 | 114.0 | 0 | 0 |
| `rg` | 12 | 3/12 | 7.5 | 1 | 0 |
| `jq` | 6 | 4/6 | 114.0 | 0 | 6 |
| `jq_stream` | 5 | 3/5 | 515.0 | 0 | 7 |
| `rtk` | 12 | 1/12 | 114.0 | 2 | 0 |
| `python3` | 11 | 8/11 | 63.9 | 0 | 1 |
| `head` | 11 | 1/11 | 3.4 | 0 | 1 |
| `tail` | 11 | 1/11 | 3.4 | 0 | 1 |
