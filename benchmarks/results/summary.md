# Agent Code-Navigation Benchmark Summary

- **Generated:** `2026-12-29T15:58:57Z` | **Fixture:** `benchmarks/fixtures/polyglot-commerce` (72 source/config files + 26 compiled `.class` files) | **Tasks:** 20 (5 per category)
- **Host:** Ubuntu 26.04 LTS (kernel `6.6.87.2-microsoft-standard-WSL2`, `x86_64`), 13th Gen Intel(R) Core(TM) i7-13700 (24 cores), 15.6 GB RAM, Python 3.14.4, openjdk version "17.0.21.1" 2026-11-17
- **Methodology:** 1 cold run + 5 warm runs per applicable `(tool, task)` pair (3 warm if cold > 1s). Peak RSS measured via `/usr/bin/time -v Maximum resident set size (kbytes) / 1024`. Output tokens estimated via `ceil(len(stdout) / 4) (char/byte heuristic)`. `SKILL.md` prompt hint measured dynamically (`976` B = `244` tok, shared across `wire`, `twgrep`, and `cw`). On `JVM-05`, `classwise` runs 2 `cw sig` invocations (one per entity) with summed latency/tokens. `codegraph` indexed an isolated `TemporaryDirectory` copy and cleaned up afterward.

## Table 1: Overall & Per-Category File Recall, Distractor Rate, and StructuredPass

> **Metrics:** `File Recall` is raw retrieval of ground-truth files. `StructuredPass` requires task-specific structured verification beyond raw file recall: cross-boundary role tags + `unresolved:` dynamic-site flagging (`CB`), explicit missing-layer parity diffing (`FP`), exact JVM overload/implementation/annotation/descriptor resolution with 0 distractors (`JVM`), and clean intra-service navigation with 0 distractors (`SN`). `(App)` averages only over applicable tasks; `20-Task Cov` counts `not_applicable` tasks as `0` so specialist and generalist tools are compared honestly side-by-side.

| Tool | Kind | App Tasks | Overall Recall (App) | 20-Task Recall Cov | Distractor Rate (App) | StructuredPass (App) | StructuredPass (All 20) | CB Recall / Pass | FP Recall / Pass | JVM Recall / Pass | SN Recall / Pass |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ripgrep` | competitor | 20/20 | 72.6% | 72.6% | 42.0% | 3/20 (15.0%) | 3/20 (15.0%) | 87.7% / 0/5 | 79.2% / 0/5 | 66.7% / 1/5 | 57.0% / 2/5 |
| `codegraph` | competitor | 20/20 | 62.4% | 62.4% | 3.5% | 3/20 (15.0%) | 3/20 (15.0%) | 49.5% / 0/5 | 67.5% / 0/5 | 60.0% / 0/5 | 72.4% / 3/5 |
| `ast-grep` | competitor | 20/20 | 35.2% | 35.2% | 2.5% | 3/20 (15.0%) | 3/20 (15.0%) | 20.5% / 0/5 | 28.3% / 0/5 | 66.7% / 3/5 | 25.2% / 0/5 |
| `probe` | competitor | 20/20 | 73.1% | 73.1% | 36.8% | 3/20 (15.0%) | 3/20 (15.0%) | 74.3% / 0/5 | 64.2% / 0/5 | 83.3% / 1/5 | 70.6% / 2/5 |
| `tilth` | competitor | 20/20 | 76.0% | 76.0% | 44.3% | 3/20 (15.0%) | 3/20 (15.0%) | 87.7% / 0/5 | 79.2% / 0/5 | 73.3% / 0/5 | 64.0% / 3/5 |
| `wire` | prototype | 8/20 | 80.7% | 32.3% | 6.2% | 6/8 (75.0%) | 6/20 (30.0%) | 89.2% / 4/5 | n/a (0/5) | 66.7% / 1/1 | 66.7% / 1/2 |
| `twgrep` | prototype | 5/20 | 63.3% | 15.8% | 0.0% | 5/5 (100.0%) | 5/20 (25.0%) | n/a (0/5) | 63.3% / 5/5 | n/a (0/5) | n/a (0/5) |
| `classwise` | prototype | 10/20 | 52.9% | 26.5% | 0.0% | 5/10 (50.0%) | 5/20 (25.0%) | 15.6% / 0/4 | 50.0% / 0/1 | 83.3% / 5/5 | n/a (0/5) |

## Table 2: Token Cost, Latency, Memory, and One-Time Setup Costs

> **CLI vs. MCP Token Accounting:** MCP-mode tools inject tool schemas on every turn (`codegraph` 3,151 tok live; `tilth --mcp` 2,560 tok live). Because this benchmark executes `tilth` in CLI mode, `tilth` is shown in **both** CLI mode (`0` MCP tax + `~150` compact hint; full bundled `SKILL.md` is 2,036 tok) and `--mcp` mode (`2,560` MCP tax). `wire`, `twgrep`, and `classwise` incur `0` MCP tokens and share a single measured `SKILL.md` (`244` tok, `976` B once for all three). `Total Turn-1 Tokens` adds `Avg Out Tokens` + the active mode's prompt tax (no double-counting).

| Tool | Avg Out Tokens | MCP Schema Tax | CLI Skill Hint | Total Turn-1 Tokens | Latency p50 (ms) | Latency p95 Max (ms) | Peak RSS (MB) | Index Time (ms) | Index Disk (KB) | Binary/Runtime (MB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ripgrep` | 364.3 | 0 | 0 | 364.3 | 4.49 | 6.07 | 6.94 | 0.0 | 0.0 | 4.98 |
| `codegraph` | 1327.5 | 3151 | 150 | 4478.5 | 129.38 | 149.36 | 86.07 | 588.8 | 768.2 | 188.62 |
| `ast-grep` | 185.9 | 0 | 150 | 335.9 | 4.22 | 6.05 | 12.19 | 0.0 | 0.0 | 55.49 |
| `probe` | 1704.2 | 0 | 150 | 1854.2 | 61.38 | 126.97 | 28.39 | 0.0 | 0.0 | 55.78 |
| `tilth` (CLI mode) | 445.9 | 0 | 150 | 595.9 | 7.70 | 75.84 | 19.84 | 0.0 | 0.0 | 40.00 |
| `tilth` (`--mcp` mode) | 445.9 | 2560 | 0 | 3005.9 | 7.70 | 75.84 | 19.84 | 0.0 | 0.0 | 40.00 |
| `wire` | 261.6 | 0 | 244 | 505.6 | 12.99 | 16.93 | 21.75 | 0.0 | 0.0 | 3.58 |
| `twgrep` | 374.0 | 0 | 244 | 618.0 | 6.81 | 7.41 | 9.56 | 0.0 | 0.0 | 2.56 |
| `classwise` | 127.2 | 0 | 244 | 371.2 | 3.02 | 6.23 | 6.67 | 0.0 | 0.0 | 2.57 |

## Table 3: Broader Code-Navigation Landscape (Executed vs. Profiled Metadata)

| Tool / Repo | GitHub Stars | Status | Language / Runtime | Approach | Requires Index | Requires JVM (Java) | MCP Tools | MCP Schema Tax (tok) |
|---|---:|---|---|---|---|---|---:|---:|
| `colbymchenry/codegraph` | 81,404 | Executed locally | TypeScript | `tree-sitter-wasm-sqlite-knowledge-graph` | Yes | No | 4 | 3,151 |
| `BurntSushi/ripgrep` | 71,364 | Executed locally | Rust | `raw-regex-grep` | No | No | 0 | 0 |
| `Aider-AI/aider` | 50,646 | Profiled (metadata) | Python | `tree-sitter-pagerank-repomap` | No | No | 0 | 0 |
| `oraios/serena` | 32,602 | Profiled (metadata) | Python | `lsp-semantic-mcp-toolkit` | No | Yes | 34 | 11,402 |
| `ast-grep/ast-grep` | 17,262 | Executed locally | Rust | `tree-sitter-structural-ast-cli` | No | No | 0 | 0 |
| `jgravelle/jcodemunch-mcp` | 2,933 | Profiled (metadata) | Python | `tree-sitter-symbol-index-mcp` | Yes | No | 91 | 30,830 |
| `probelabs/probe` | 761 | Executed locally | Rust | `hybrid-ripgrep-tree-sitter-bm25` | No | No | 0 | 0 |
| `ast-grep/ast-grep-mcp` | 514 | Profiled (metadata) | Python | `tree-sitter-structural-ast-mcp` | No | No | 4 | 1,150 |
| `jahala/tilth` | 365 | Executed locally | Rust | `thin-ripgrep-tree-sitter-cli-and-mcp` | No | No | 6 | 0 (CLI) / 2,560 (`--mcp`) |
| `ThinkyMiner/codeTree` | 31 | Profiled (metadata) | Python | `tree-sitter-mcp-server` | Yes | No | 23 | 3,484 |
| `wire` (local prototype) | — | Executed locally (prototype) | Rust | `zero-index-cross-boundary-contract-tracer` | No | No | 0 | 0 (+244 shared `SKILL.md`) |
| `twgrep` (local prototype) | — | Executed locally (prototype) | Rust | `zero-index-feature-parity-matrix-differ` | No | No | 0 | 0 (+244 shared `SKILL.md`) |
| `classwise` (local prototype) | — | Executed locally (prototype) | Rust | `zero-jvm-bytecode-navigator` | No | No | 0 | 0 (+244 shared `SKILL.md`) |

## Per-Task Breakdown (File Recall / Distractors / StructuredPass)

| Task | Cat | `ripgrep` | `codegraph` | `ast-grep` | `probe` | `tilth` | `wire` | `twgrep` | `classwise` |
|---|---|---|---|---|---|---|---|---|---|
| `CB-01` | `cross_boundary` | 4/5 d=3 FAIL | 3/5 d=0 FAIL | 2/5 d=0 FAIL | 4/5 d=3 FAIL | 4/5 d=3 FAIL | 5/5 d=0 PASS | n/a | n/a |
| `CB-02` | `cross_boundary` | 6/8 d=4 FAIL | 3/8 d=0 FAIL | 1/8 d=0 FAIL | 6/8 d=3 FAIL | 6/8 d=4 FAIL | 5/8 d=0 FAIL | n/a | 1/8 d=0 FAIL |
| `CB-03` | `cross_boundary` | 5/6 d=4 FAIL | 3/6 d=0 FAIL | 1/6 d=0 FAIL | 6/6 d=2 FAIL | 5/6 d=4 FAIL | 6/6 d=0 PASS | n/a | 1/6 d=0 FAIL |
| `CB-04` | `cross_boundary` | 6/6 d=5 FAIL | 3/6 d=0 FAIL | 1/6 d=0 FAIL | 1/6 d=1 FAIL | 6/6 d=5 FAIL | 5/6 d=0 PASS | n/a | 1/6 d=0 FAIL |
| `CB-05` | `cross_boundary` | 6/6 d=5 FAIL | 3/6 d=0 FAIL | 1/6 d=0 FAIL | 6/6 d=3 FAIL | 6/6 d=5 FAIL | 6/6 d=0 PASS | n/a | 1/6 d=0 FAIL |
| `FP-01` | `feature_parity` | 6/8 d=2 FAIL | 5/8 d=0 FAIL | 1/8 d=0 FAIL | 2/8 d=0 FAIL | 6/8 d=2 FAIL | n/a | 8/8 d=0 PASS | n/a |
| `FP-02` | `feature_parity` | 2/2 d=0 FAIL | 2/2 d=0 FAIL | 1/2 d=0 FAIL | 2/2 d=1 FAIL | 2/2 d=0 FAIL | n/a | 1/2 d=0 PASS | 1/2 d=0 FAIL |
| `FP-03` | `feature_parity` | 2/3 d=3 FAIL | 2/3 d=0 FAIL | 1/3 d=0 FAIL | 2/3 d=0 FAIL | 2/3 d=3 FAIL | n/a | 1/3 d=0 PASS | n/a |
| `FP-04` | `feature_parity` | 2/3 d=0 FAIL | 1/3 d=0 FAIL | 1/3 d=1 FAIL | 2/3 d=1 FAIL | 2/3 d=0 FAIL | n/a | 1/3 d=0 PASS | n/a |
| `FP-05` | `feature_parity` | 7/8 d=2 FAIL | 6/8 d=0 FAIL | 1/8 d=0 FAIL | 5/8 d=2 FAIL | 7/8 d=2 FAIL | n/a | 8/8 d=0 PASS | n/a |
| `JVM-01` | `jvm_bytecode` | 2/3 d=2 FAIL | 2/3 d=1 FAIL | 2/3 d=0 PASS | 3/3 d=4 FAIL | 2/3 d=1 FAIL | n/a | n/a | 3/3 d=0 PASS |
| `JVM-02` | `jvm_bytecode` | 1/2 d=2 FAIL | 1/2 d=2 FAIL | 1/2 d=0 PASS | 2/2 d=4 FAIL | 1/2 d=2 FAIL | n/a | n/a | 2/2 d=0 PASS |
| `JVM-03` | `jvm_bytecode` | 2/3 d=0 PASS | 1/3 d=0 FAIL | 2/3 d=0 PASS | 2/3 d=0 PASS | 3/3 d=2 FAIL | 2/3 d=0 PASS | n/a | 2/3 d=0 PASS |
| `JVM-04` | `jvm_bytecode` | 1/2 d=0 FAIL | 1/2 d=0 FAIL | 1/2 d=0 FAIL | 1/2 d=0 FAIL | 1/2 d=0 FAIL | n/a | n/a | 1/2 d=0 PASS |
| `JVM-05` | `jvm_bytecode` | 2/2 d=0 FAIL | 2/2 d=0 FAIL | 2/2 d=0 FAIL | 2/2 d=0 FAIL | 2/2 d=0 FAIL | n/a | n/a | 2/2 d=0 PASS |
| `SN-01` | `standard_nav` | 2/3 d=0 PASS | 3/3 d=0 PASS | 1/3 d=0 FAIL | 3/3 d=1 FAIL | 2/3 d=0 PASS | 1/3 d=1 FAIL | n/a | n/a |
| `SN-02` | `standard_nav` | 2/5 d=0 FAIL | 4/5 d=0 PASS | 1/5 d=0 FAIL | 3/5 d=0 PASS | 5/5 d=0 PASS | n/a | n/a | n/a |
| `SN-03` | `standard_nav` | 2/4 d=0 FAIL | 3/4 d=0 PASS | 1/4 d=0 FAIL | 2/4 d=0 FAIL | 1/4 d=0 FAIL | n/a | n/a | n/a |
| `SN-04` | `standard_nav` | 6/6 d=0 PASS | 3/6 d=0 FAIL | 2/6 d=0 FAIL | 6/6 d=0 PASS | 6/6 d=0 PASS | 6/6 d=0 PASS | n/a | n/a |
| `SN-05` | `standard_nav` | 2/7 d=0 FAIL | 4/7 d=0 FAIL | 1/7 d=0 FAIL | 3/7 d=0 FAIL | 2/7 d=0 FAIL | n/a | n/a | n/a |

## Key Findings (Derived Directly From Measured Results)

1. **JVM bytecode tasks (`classwise` / `cw`):** `classwise` passed **5/5** `jvm_bytecode` tasks (recall **83.3%**, distractors **0.0%**, p50 **3.01 ms**, peak RSS **5.74 MB**, **161** avg output tokens, no JVM required). On `JVM-01` (3-arg `PaymentProcessor.charge`), `ripgrep`, `codegraph`, `probe`, `tilth` pulled in the 2-arg overload distractor `SubscriptionBillingJob.java`. `JVM-04` (`@KafkaListener` constant-folded literals) passed for: `classwise`. `JVM-05` (`@Table` + all 4 exact JVM method descriptors) passed for: `classwise`. `ast-grep` scored **3/5** on `jvm_bytecode`.
2. **Feature-parity tasks (`twgrep`):** `twgrep` passed **5/5** `feature_parity` tasks (recall **63.3%**, distractors **0.0%**, p50 **6.81 ms**, peak RSS **9.56 MB**). On `FP-01`, `twgrep` scored **PASS** (recall 100.0%, Explicitly flagged all 3 missing target slots); on the `FP-05` control case, it scored **PASS** (recall 100.0%, Control case passed: explicitly reported 0 missing layers across all consensus slots with 0 distractors). Competitor `StructuredPass` on `feature_parity`: 0 across all executed competitors.
3. **Cross-boundary contract tasks (`wire`):** `wire` passed **4/5** `cross_boundary` tasks (**6/8** applicable overall; CB recall **89.2%**, CB distractors **0.0%**, p50 **12.99 ms**, peak RSS **21.75 MB**, **262** avg output tokens). Reached 100% file recall on `CB-01`, `CB-03`, `CB-05`, `SN-04`. `CB-01`: **PASS** (5/5 files; Distinguished [SERVE] + [CALL] and flagged dynamicClient.ts under unresolved: (file_recall=1.00)). `CB-02`: **FAIL** (5/8 files; CB-02 missing: [PRODUCE]).
4. **Generalist trade-offs:** Among executed competitors (`ripgrep`, `codegraph`, `ast-grep`, `probe`, `tilth`), `tilth` had the highest overall file recall (**76.0%**), `codegraph` led `standard_nav` recall (**72.4%**), `ast-grep` had the lowest distractor rate (**2.5%**), and `ast-grep` had the lowest median p50 latency (**4.22 ms**). `codegraph` required **588.8 ms** to build a **768.2 KB** index (peak RSS **86.1 MB**, **1328** avg out tok + **3151** MCP tax). `tilth` ran zero-index at **7.70 ms** p50 (**19.8 MB** RSS, **446** avg out tok; Turn-1 = **596** CLI vs **3006** `--mcp`).
5. **Specialist coverage vs. prompt tax:** None of the 3 prototypes covers all 20 tasks alone (`wire`: 8/20, `twgrep`: 5/20, `classwise`: 10/20). `ast-grep` (1 language per CLI invocation) achieved **35.2%** overall recall with **2.5%** distractors. All three share a single `SKILL.md` costing **244 tokens** (976 B, `0` MCP schema tokens) — compared to **2,560–30,830** per-turn MCP schema tokens across profiled MCP servers.
