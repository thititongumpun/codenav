# Agent Code-Navigation Benchmark Summary

- **Generated:** `2026-12-29T08:31:47Z` | **Fixture:** `fixtures/polyglot-commerce` (72 source/config files + 26 compiled `.class` files) | **Tasks:** 20 (5 per category)
- **Host:** Ubuntu 26.04 LTS (kernel `6.6.87.2-microsoft-standard-WSL2`, `x86_64`), 13th Gen Intel(R) Core(TM) i7-13700 (24 cores), 15.6 GB RAM, Python 3.14.4, openjdk version "17.0.21.1" 2026-11-17
- **Methodology:** 1 cold run + 5 warm runs per applicable `(tool, task)` pair (3 warm if cold > 1s). Peak RSS measured via `/usr/bin/time -v`. Output tokens estimated via `ceil(len(stdout) / 4)`. `codegraph` indexed a clean `/tmp/bench-codegraph-fixture` copy and cleaned up afterward.

## Table 1: Overall & Per-Category Recall, Distractor Rate, and Semantic Pass

> **Notation:** `Recall (App)` / `SemPass (App)` average only over tasks applicable to that tool; `20-Task Cov` counts `not_applicable` tasks as `0` so specialist tools and generalist tools are compared honestly side-by-side.

| Tool | Kind | App Tasks | Overall Recall (App) | 20-Task Recall Cov | Distractor Rate (App) | SemPass (App) | SemPass (All 20) | CB Recall / Sem | FP Recall / Sem | JVM Recall / Sem | SN Recall / Sem |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ripgrep` | competitor | 20/20 | 72.6% | 72.6% | 42.0% | 4/20 (20.0%) | 4/20 (20.0%) | 87.7% / 0/5 | 79.2% / 0/5 | 66.7% / 2/5 | 57.0% / 2/5 |
| `codegraph` | competitor | 20/20 | 62.4% | 62.4% | 3.5% | 4/20 (20.0%) | 4/20 (20.0%) | 49.5% / 0/5 | 67.5% / 0/5 | 60.0% / 1/5 | 72.4% / 3/5 |
| `ast-grep` | competitor | 20/20 | 35.2% | 35.2% | 2.5% | 4/20 (20.0%) | 4/20 (20.0%) | 20.5% / 0/5 | 28.3% / 0/5 | 66.7% / 4/5 | 25.2% / 0/5 |
| `probe` | competitor | 20/20 | 73.1% | 73.1% | 36.8% | 4/20 (20.0%) | 4/20 (20.0%) | 74.3% / 0/5 | 64.2% / 0/5 | 83.3% / 2/5 | 70.6% / 2/5 |
| `tilth` | competitor | 20/20 | 76.0% | 76.0% | 44.3% | 4/20 (20.0%) | 4/20 (20.0%) | 87.7% / 0/5 | 79.2% / 0/5 | 73.3% / 1/5 | 64.0% / 3/5 |
| `wire` | prototype | 8/20 | 76.1% | 30.5% | 6.2% | 7/8 (87.5%) | 7/20 (35.0%) | 81.8% / 5/5 | n/a (0/5) | 66.7% / 1/1 | 66.7% / 1/2 |
| `twgrep` | prototype | 5/20 | 63.3% | 15.8% | 0.0% | 5/5 (100.0%) | 5/20 (25.0%) | n/a (0/5) | 63.3% / 5/5 | n/a (0/5) | n/a (0/5) |
| `classwise` | prototype | 10/20 | 56.2% | 28.1% | 0.0% | 5/10 (50.0%) | 5/20 (25.0%) | 15.6% / 0/4 | 50.0% / 0/1 | 90.0% / 5/5 | n/a (0/5) |

## Table 2: Token Cost, Latency, Memory, and One-Time Setup Costs

> **Token Tax per Turn:** MCP-default tools inject their tool schema on every turn (`codegraph` 3,151 tok live; `tilth --mcp` 2,560 tok live — or ~150 tok if used strictly via CLI). CLI-first tools incur `0` MCP schema tokens and only a `~150`-token compact skill hint (`0` for built-in `ripgrep`). `Total Turn-1 Tokens` adds `Avg Out Tokens` + `MCP Schema Tax` (when > 0) else `CLI Skill Hint` (no double-counting).

| Tool | Avg Out Tokens | MCP Schema Tax | CLI Skill Hint | Total Turn-1 Tokens | Latency p50 (ms) | Latency p95 Max (ms) | Peak RSS (MB) | Index Time (ms) | Index Disk (KB) | Binary/Runtime (MB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `ripgrep` | 364.3 | 0 | 0 | 364.3 | 6.57 | 8.15 | 7.12 | 0.0 | 0.0 | 4.98 |
| `codegraph` | 1327.5 | 3151 | 150 | 4478.5 | 156.22 | 176.71 | 86.18 | 646.1 | 768.2 | 188.62 |
| `ast-grep` | 185.9 | 0 | 150 | 335.9 | 5.69 | 7.87 | 12.38 | 0.0 | 0.0 | 55.49 |
| `probe` | 1704.3 | 0 | 150 | 1854.3 | 75.21 | 156.21 | 28.24 | 0.0 | 0.0 | 55.78 |
| `tilth` | 446.1 | 2560 | 150 | 3006.1 | 10.52 | 87.40 | 20.16 | 0.0 | 0.0 | 40.00 |
| `wire` | 223.0 | 0 | 150 | 373.0 | 14.12 | 17.70 | 10.39 | 0.0 | 0.0 | 3.79 |
| `twgrep` | 352.0 | 0 | 150 | 502.0 | 3.42 | 3.88 | 3.94 | 0.0 | 0.0 | 2.00 |
| `classwise` | 103.3 | 0 | 150 | 253.3 | 1.71 | 2.99 | 3.38 | 0.0 | 0.0 | 2.08 |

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
| `jahala/tilth` | 365 | Executed locally | Rust | `thin-ripgrep-tree-sitter-cli-and-mcp` | No | No | 6 | 2,560 |
| `ThinkyMiner/codeTree` | 31 | Profiled (metadata) | Python | `tree-sitter-mcp-server` | Yes | No | 23 | 3,484 |
| `wire` (local prototype) | — | Executed locally (prototype) | Rust | `zero-index-cross-boundary-contract-tracer` | No | No | 0 | 0 (+150 CLI hint) |
| `twgrep` (local prototype) | — | Executed locally (prototype) | Rust | `zero-index-feature-parity-matrix-differ` | No | No | 0 | 0 (+150 CLI hint) |
| `classwise` (local prototype) | — | Executed locally (prototype) | Rust | `zero-jvm-bytecode-navigator` | No | No | 0 | 0 (+150 CLI hint) |

## Per-Task Breakdown (File Recall / Distractors / SemPass)

| Task | Cat | `ripgrep` | `codegraph` | `ast-grep` | `probe` | `tilth` | `wire` | `twgrep` | `classwise` |
|---|---|---|---|---|---|---|---|---|---|
| `CB-01` | `cross_boundary` | 4/5 d=3 FAIL | 3/5 d=0 FAIL | 2/5 d=0 FAIL | 4/5 d=3 FAIL | 4/5 d=3 FAIL | 4/5 d=0 PASS | n/a | n/a |
| `CB-02` | `cross_boundary` | 6/8 d=4 FAIL | 3/8 d=0 FAIL | 1/8 d=0 FAIL | 6/8 d=3 FAIL | 6/8 d=4 FAIL | 5/8 d=0 PASS | n/a | 1/8 d=0 FAIL |
| `CB-03` | `cross_boundary` | 5/6 d=4 FAIL | 3/6 d=0 FAIL | 1/6 d=0 FAIL | 6/6 d=2 FAIL | 5/6 d=4 FAIL | 6/6 d=0 PASS | n/a | 1/6 d=0 FAIL |
| `CB-04` | `cross_boundary` | 6/6 d=5 FAIL | 3/6 d=0 FAIL | 1/6 d=0 FAIL | 1/6 d=1 FAIL | 6/6 d=5 FAIL | 4/6 d=0 PASS | n/a | 1/6 d=0 FAIL |
| `CB-05` | `cross_boundary` | 6/6 d=5 FAIL | 3/6 d=0 FAIL | 1/6 d=0 FAIL | 6/6 d=3 FAIL | 6/6 d=5 FAIL | 6/6 d=0 PASS | n/a | 1/6 d=0 FAIL |
| `FP-01` | `feature_parity` | 6/8 d=2 FAIL | 5/8 d=0 FAIL | 1/8 d=0 FAIL | 2/8 d=0 FAIL | 6/8 d=2 FAIL | n/a | 8/8 d=0 PASS | n/a |
| `FP-02` | `feature_parity` | 2/2 d=0 FAIL | 2/2 d=0 FAIL | 1/2 d=0 FAIL | 2/2 d=1 FAIL | 2/2 d=0 FAIL | n/a | 1/2 d=0 PASS | 1/2 d=0 FAIL |
| `FP-03` | `feature_parity` | 2/3 d=3 FAIL | 2/3 d=0 FAIL | 1/3 d=0 FAIL | 2/3 d=0 FAIL | 2/3 d=3 FAIL | n/a | 1/3 d=0 PASS | n/a |
| `FP-04` | `feature_parity` | 2/3 d=0 FAIL | 1/3 d=0 FAIL | 1/3 d=1 FAIL | 2/3 d=1 FAIL | 2/3 d=0 FAIL | n/a | 1/3 d=0 PASS | n/a |
| `FP-05` | `feature_parity` | 7/8 d=2 FAIL | 6/8 d=0 FAIL | 1/8 d=0 FAIL | 5/8 d=2 FAIL | 7/8 d=2 FAIL | n/a | 8/8 d=0 PASS | n/a |
| `JVM-01` | `jvm_bytecode` | 2/3 d=2 FAIL | 2/3 d=1 FAIL | 2/3 d=0 PASS | 3/3 d=4 FAIL | 2/3 d=1 FAIL | n/a | n/a | 3/3 d=0 PASS |
| `JVM-02` | `jvm_bytecode` | 1/2 d=2 FAIL | 1/2 d=2 FAIL | 1/2 d=0 PASS | 2/2 d=4 FAIL | 1/2 d=2 FAIL | n/a | n/a | 2/2 d=0 PASS |
| `JVM-03` | `jvm_bytecode` | 2/3 d=0 PASS | 1/3 d=0 FAIL | 2/3 d=0 PASS | 2/3 d=0 PASS | 3/3 d=2 FAIL | 2/3 d=0 PASS | n/a | 3/3 d=0 PASS |
| `JVM-04` | `jvm_bytecode` | 1/2 d=0 FAIL | 1/2 d=0 FAIL | 1/2 d=0 FAIL | 1/2 d=0 FAIL | 1/2 d=0 FAIL | n/a | n/a | 1/2 d=0 PASS |
| `JVM-05` | `jvm_bytecode` | 2/2 d=0 PASS | 2/2 d=0 PASS | 2/2 d=0 PASS | 2/2 d=0 PASS | 2/2 d=0 PASS | n/a | n/a | 2/2 d=0 PASS |
| `SN-01` | `standard_nav` | 2/3 d=0 PASS | 3/3 d=0 PASS | 1/3 d=0 FAIL | 3/3 d=1 FAIL | 2/3 d=0 PASS | 1/3 d=1 FAIL | n/a | n/a |
| `SN-02` | `standard_nav` | 2/5 d=0 FAIL | 4/5 d=0 PASS | 1/5 d=0 FAIL | 3/5 d=0 PASS | 5/5 d=0 PASS | n/a | n/a | n/a |
| `SN-03` | `standard_nav` | 2/4 d=0 FAIL | 3/4 d=0 PASS | 1/4 d=0 FAIL | 2/4 d=0 FAIL | 1/4 d=0 FAIL | n/a | n/a | n/a |
| `SN-04` | `standard_nav` | 6/6 d=0 PASS | 3/6 d=0 FAIL | 2/6 d=0 FAIL | 6/6 d=0 PASS | 6/6 d=0 PASS | 6/6 d=0 PASS | n/a | n/a |
| `SN-05` | `standard_nav` | 2/7 d=0 FAIL | 4/7 d=0 FAIL | 1/7 d=0 FAIL | 3/7 d=0 FAIL | 2/7 d=0 FAIL | n/a | n/a | n/a |

## Key Surprising Findings (From Real Benchmark Runs)

1. **`classwise` (`cw`) dominated JVM bytecode tasks with 0% distractors and sub-5 ms latency (no JVM needed):** `classwise` passed **5/5** JVM tasks (`avg_p50=1.72 ms`, `peak_rss=3.38 MB`, `0` distractors, `113` avg output tokens). On `JVM-01` (3-arg `PaymentProcessor.charge`), `ripgrep`, `codegraph`, `probe`, and `tilth` all pulled in the wrong 2-arg overload `SubscriptionBillingJob.runRenewal`, and on `JVM-04` ONLY `classwise` resolved `javac`'s constant-folded `@KafkaListener` topics (`orders.created.v1`, `orders.refunded.v1`, `payments.settled.v1`) directly from `.class` bytecode. (`ast-grep` also scored **4/5** on JVM tasks by matching arity syntactically, though it cannot resolve constant-folded annotations or receiver types if two classes share a 3-arg `charge`.)
2. **`twgrep` swept `feature_parity` (5/5 SemPass, 0% distractors) once comment-masking was added:** In v0.1, raw lexical scanning matched explanatory comments like `// Intentionally missing checkReturnOrder` as `✓` evidence (scoring 1/5). After adding language-aware comment masking (v0.2), `twgrep` passed **5/5** feature-parity tasks in **~3.42 ms** (`peak_rss=3.94 MB`, `0%` distractors), flagging all 3 missing `ReturnOrder` layers on `FP-01` (recall=100.0%) and confirming 0 missing layers on the `FP-05` `RefundOrder` control case (recall=100.0%).
3. **`wire` swept `cross_boundary` (5/5 SemPass, 81.8% recall, 0% CB distractors):** `wire` passed **5/5** `cross_boundary` tasks (`7/8` applicable overall) with tiny output (`223` avg tokens, `14.12 ms` p50, `10.39 MB` RSS). It reached **100%** file recall on `CB-03` (`payments.settled.v1` via Kotlin `\${...}` + YAML, 6/6), `CB-05` (`STRIPE_WEBHOOK_SECRET`, 6/6), and `SN-04` (`KAFKA_BROKERS`, 6/6), while emitting `unresolved:` for `dynamicClient.ts` on `CB-01` (4/5) and tracing `CB-02` (5/8) across Java/Kotlin/Go/Python/YAML.
4. **Generalist trade-offs — index & token tax vs. standard navigation:** `codegraph` (81.4k★) needed **646.1 ms** to build a **768.2 KB** `.codegraph/` index (188.6 MB Node+WASM bundle, peak RSS **86.2 MB**, median p50 **156.2 ms**) and emitted heavy outputs (**1328** avg tokens + **3,151** MCP schema tokens = **4478** Turn-1 tokens), yet achieved the strongest `standard_nav` recall (**72.4%**) and lowest generalist distractor rate (**3.5%**) while synthesizing dynamic-dispatch links (`capture -> PromptPayGateway`). Meanwhile zero-index `tilth` (365★) ran in **10.52 ms** at **20.2 MB** RSS with **446** avg output tokens (highest overall file recall at **76.0%**, acing `SN-02` TS barrel resolution via `--deps`), though its regex/symbol queries incurred **44.3%** distractors. `ripgrep` remained the speed/memory floor (**6.57 ms**, **7.1 MB** RSS, **72.6%** raw file recall) with **42.0%** distractor rate (vs `probe`'s **36.8%** distractors and **1704** avg output tokens).
5. **Zero-index Rust specialists complement rather than replace generalists:** None of the 3 prototypes covers all 20 tasks alone (`wire`: 8/20, `twgrep`: 5/20, `classwise`: 10/20), and `ast-grep` is constrained to 1 language per CLI invocation (resulting in **35.2%** overall recall across polyglot tasks despite **2.5%** distractors). Together, a CLI-first stack (`rg` + `tilth` + `wire` + `twgrep` + `classwise`) pays **~600** total skill-hint tokens once instead of **3,151–30,830** MCP schema tokens per turn.
