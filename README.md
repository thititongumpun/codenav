# `codenav`

[![CI](https://github.com/thititongumpun/codenav/actions/workflows/ci.yml/badge.svg)](https://github.com/thititongumpun/codenav/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/thititongumpun/codenav)](https://github.com/thititongumpun/codenav/releases/latest)

> **Four ultra-thin, zero-index Rust CLIs for AI coding agents** — **`wire`**, **`twgrep`**, **`cw` (`classwise`)**, and **`lognav`**.
> No database. No background daemon. No stale index. No JVM. Zero MCP schema tax.

Built to pair with `ripgrep` + `Read` and close **4 specific blind spots** where plain grep, static syntax graphs (`CodeGraph`), single-language AST search (`ast-grep`), language-scoped LSPs (`Serena`), and `jq`/`rg` lose structure, cross-boundary context, or blow token/RAM budgets on real polyglot repositories (**Python, Java, Kotlin, TypeScript/JS, Go, Rust, SQL, YAML, Docker Compose**) and giant logs (**JSON, JSONL, plain text, logcat, `.zip`, `.gz`**).

---

## The 4 Tools

| Binary | Size | What it solves | Typical Latency / RSS |
|---|---:|---|---:|
| **`wire`** | `2.6 MB` | **Cross-boundary contract tracer** — give it one route, Kafka/CDC topic, SQL table, env key, or DI interface and get both ends (`[SERVE]`/`[CALL]`/`[PRODUCE]`/`[CONSUME]`/`[CONFIG_DEF]`/`[CONFIG_READ]`) across languages + best-effort `unresolved:` dynamic calls | `8.88 ms` / `13.2 MB` *(72-file fixture)* |
| **`twgrep`** | `2.2 MB` | **Feature-parity differ (`TwinGrep`)** — *"ripgrep finds occurrences; TwinGrep finds differences between implementations."* Compare sibling features across all languages/configs with zero framework rules and spot missing layers (`?`) | `3.97 ms` / `4.3 MB` *(72-file fixture)* |
| **`cw`** *(classwise)* | `2.2 MB` | **Zero-JVM bytecode navigator** — parses compiled `.class` / `.jar` directly in pure Rust (JVM Spec Ch. 4) for compiler-exact overload callers, interface impls, and constant-folded annotations without a 1–3 GB `jdtls` JVM | `1.44 ms` / `3.4 MB` *(72-file fixture)* |
| **`lognav`** | `3.4 MB` | **Streaming log & archive navigator** — scans 0-newline JSON arrays, JSONL, Docker/CI text, logcat, `.zip`, and nested `.gz` with rare-first clustering, NUL-corruption recovery, secret redaction, and `<= 4 KB` output caps | `114.0 ms` / `6.5–10.2 MB` *(12-task suite, up to 334 MB)* |

> *Note for Go developers:* If you already have `google/wire` on your `PATH`, install `wire` under a custom `PREFIX` or rename the binary after install.

---

## Quick Install

### Option 1: Zero-Rust 1-Line Install (Recommended)

Downloads prebuilt, SHA-256 verified binaries (`wire`, `twgrep`, `cw`, `lognav`) for Linux `x86_64` and macOS `arm64`/`x86_64` into `~/.local/bin` — **no Rust required**:

```bash
curl -fsSL https://raw.githubusercontent.com/thititongumpun/codenav/main/install.sh | bash
```

Override the install directory with `PREFIX=/custom/bin`:

```bash
curl -fsSL https://raw.githubusercontent.com/thititongumpun/codenav/main/install.sh | PREFIX=/custom/bin bash
```

### Option 2: Install with your AI Agent (Copy & Paste)

Paste this prompt into **Claude Code, Codex, Cursor, Gemini, or any coding agent**:

```text
Install codenav from https://github.com/thititongumpun/codenav:
1. Run `curl -fsSL https://raw.githubusercontent.com/thititongumpun/codenav/main/install.sh | bash` to install prebuilt `wire`, `twgrep`, `cw`, and `lognav` binaries into ~/.local/bin (ensure ~/.local/bin is in PATH).
2. Verify with `wire --version && twgrep --version && cw --version && lognav --version`.
3. Download SKILL.md from https://raw.githubusercontent.com/thititongumpun/codenav/main/SKILL.md into my agent's skills directory (or add its rules to my global CLAUDE.md / AGENTS.md) so you use `wire`, `twgrep`, `cw`, and `lognav` automatically alongside `rg`.
```

### Option 3: Build from Source

Requires Rust (`cargo`, MSRV 1.75+). Builds and installs `wire`, `twgrep`, `cw`, and `lognav` into `~/.local/bin`:

```bash
git clone https://github.com/thititongumpun/codenav.git
cd codenav
./install.sh --from-source
```

Or install directly from GitHub in one Cargo invocation:

```bash
cargo install --git https://github.com/thititongumpun/codenav wire twgrep classwise lognav
```

### Use with AI Coding Agents (0 MCP Schema Tax)

Drop [`SKILL.md`](SKILL.md) (**772 bytes ≈ 193 tokens**, shared across all 4 binaries) into your agent's skills directory or `CLAUDE.md` / `AGENTS.md`. Unlike MCP servers whose tool schemas can add `2,560–30,830` tokens to system/tool context (before prompt caching or deferred loading), `codenav` runs as plain CLI commands on demand with `--budget-bytes 4096` output caps by default.

---

## Usage Examples

### 1. `wire` — Trace a contract across languages & configs

```bash
# Find every server, client, YAML indirection, and dynamic URL for a route
wire trace "/api/v1/orders/{id}" --root benchmarks/fixtures/polyglot-commerce

# Trace a Kafka topic through YAML placeholders (${app.topics.*}) and Debezium JSON
wire trace "payments.settled.v1" --root benchmarks/fixtures/polyglot-commerce

# Trace the contract bound at a specific file:line
wire from benchmarks/fixtures/polyglot-commerce/services/order-kotlin/src/main/kotlin/com/commerce/order/OrderController.kt:15 --root benchmarks/fixtures/polyglot-commerce

# Audit all routes/topics/tables/env/di contracts and spot single-sided [ORPHAN] contracts
wire ls --kind route --root benchmarks/fixtures/polyglot-commerce
```

- Resolves **1-hop in-file prefixes & config indirections** (`@RequestMapping` + `@GetMapping`, Go 1.22+ `ServeMux` `"POST /ingest"`, FastAPI `APIRouter`, Axum `.nest`, Kotlin `\${app.topics.*}` → `application.yml`, constants).
- **Best-effort `unresolved:` reporting** for dynamic/interpolated URLs & topics (e.g., template-literal `const endpoint = \`${getApiBase()}/orders/${action}\`; fetch(endpoint)`).
- Automatically masks secret-like config values (`*secret*`, `*password*`, `*token*`, `*api_key*`) as `<redacted>`.

### 2. `twgrep` — Find missing layers by comparing sibling features

```bash
# Compare 3 complete features against a new feature across Java/Kotlin/Go/Python/TS/SQL
twgrep compare CreateOrder CancelOrder RefundOrder --target ReturnOrder --root benchmarks/fixtures/polyglot-commerce

# Inspect exact reference lines for one missing slot
twgrep show OrderPermissionGuard.java --refs CreateOrder,CancelOrder,RefundOrder --target ReturnOrder --root benchmarks/fixtures/polyglot-commerce
```

- Expands naming variants automatically (`PascalCase`, `camelCase`, `snake_case`, `kebab-case`, `SCREAMING_SNAKE`, dot-case + verb stems).
- Masks language comments (`//`, `/* */`, `#`, `--`, Python docstrings) so `// TODO: implement returnOrder` never counts as `✓` evidence.

### 3. `cw` (`classwise`) — Compiler-exact Java navigation, 0 JVM

```bash
# Distinguish exact overloads (3-arg vs 2-arg charge) with SourceFile:line
cw callers com.commerce.order.PaymentProcessor.charge --desc 3 --root benchmarks/fixtures/polyglot-commerce/services/order-java/build/classes

# List all concrete implementations of an interface + annotations
cw impl com.commerce.order.PaymentGateway --root benchmarks/fixtures/polyglot-commerce/services/order-java/build/classes

# Read javac constant-folded annotations (@KafkaListener, @Table, @Value)
cw annotations KafkaListener --root benchmarks/fixtures/polyglot-commerce/services/order-java/build/classes

# Compact class/field/method signature outline
cw sig com.commerce.order.OrderEntity --root benchmarks/fixtures/polyglot-commerce/services/order-java/build/classes
```

- Reports `fresh` / `stale` / `unknown` staleness against `.java` mtimes, enforces bounded JAR reads, and skips `Code` disassembly unless needed (`callers` prefilters via the constant pool). Does not trace `invokedynamic` lambdas/method references.

### 4. `lognav` — Stream giant logs & nested archives in `<= 4 KB`

```bash
# Instant overview: rare-first errors, gaps, shapes, and drill-down handles
lognav map app.log
lognav map bundle.zip ./logs/

# Query with field filters, +/-5s window around out-of-order anchor, and field diffs
lognav q "Exception" server.log --no-noise
lognav q -w ok=false single_line_events.json --around 2025-01-01T00:00:10Z --window 5s
lognav q --changes status all.jsonl

# Drill down into one record handle without blowing context on fat base64 payloads
lognav show "<handle>" --around 3
```

- Streams 0-newline JSON arrays, JSONL (resyncing past NUL corruption), plain text, Docker Compose, CI ANSI/CR build logs, Android logcat, `.zip`, and nested `.gz` with compression-ratio bomb guards.
- Auto-redacts secret-like fields/values and caps output at `4,096 B` by default (`--full` / `--json` available).

---

## Benchmarks vs. Popular GitHub Tools

Reproducible single-shot CLI harness in [`benchmarks/`](benchmarks/) comparing **8 locally executed binaries** (`ripgrep`, `CodeGraph`, `ast-grep`, `probe`, `tilth`, `wire`, `twgrep`, `cw`) across **20 ground-truth tasks** on our 6-language microservices fixture (72 source/config files + 26 compiled `.class` files), alongside source-estimated MCP schema sizes for unexecuted high-star ecosystems (`oraios/serena`, `Aider`, `jcodemunch-mcp`).

> Every number below is taken directly from [`benchmarks/results/summary.md`](benchmarks/results/summary.md) and [`benchmarks/results/raw_results.json`](benchmarks/results/raw_results.json) measured on this repository's `HEAD`.

### 1. File Recall & `StructuredPass` by Category (20 Ground-Truth Tasks)

| Tool | Stars | App Tasks | Recall (App) | 20-Task Cov | Distractor Rate | StructuredPass (App / All-20) | Cross-Boundary (5) | Feature Parity (5) | JVM Bytecode (5) | Standard Nav (5) |
|---|---:|---:|---:|---:|---:|---:|:---:|:---:|:---:|:---:|
| **`ripgrep`** | 71,364★ | 20/20 | 72.6% | 72.6% | 42.0% | 3/20 (15.0%) | 87.7% / 0/5 | 79.2% / 0/5 | 66.7% / 1/5 | 57.0% / 2/5 |
| **`codegraph`** | 81,404★ | 20/20 | 62.4% | 62.4% | 3.5% | 3/20 (15.0%) | 49.5% / 0/5 | 67.5% / 0/5 | 60.0% / 0/5 | **72.4% / 3/5** |
| **`ast-grep`** | 17,262★ | 20/20 | 35.2% | 35.2% | **2.5%** | 3/20 (15.0%) | 20.5% / 0/5 | 28.3% / 0/5 | 66.7% / 3/5 | 25.2% / 0/5 |
| **`probe`** | 761★ | 20/20 | 73.1% | 73.1% | 36.8% | 3/20 (15.0%) | 74.3% / 0/5 | 64.2% / 0/5 | 83.3% / 1/5 | 70.6% / 2/5 |
| **`tilth`** | 365★ | 20/20 | **76.0%** | **76.0%** | 44.3% | 3/20 (15.0%) | 87.7% / 0/5 | 79.2% / 0/5 | 73.3% / 0/5 | 64.0% / **3/5** |
| **`wire`** *(codenav)* | — | 8/20 | 78.6% | 31.5% | 6.2% *(0% CB)* | 6/8 (75.0%) / 6/20 | **85.8% / 4/5** | n/a | 66.7% / 1/1 | 66.7% / 1/2 |
| **`twgrep`** *(codenav)* | — | 5/20 | 63.3% | 15.8% | **0.0%** | **5/5 (100%)** / 5/20 | n/a | **63.3% / 5/5** | n/a | n/a |
| **`cw`** *(codenav)* | — | 10/20 | 52.9% | 26.5% | **0.0%** | 5/10 (50.0%) / 5/20 | 15.6% / 0/4 | 50.0% / 0/1 | **83.3% / 5/5** | n/a |

### 2. Token Cost, Latency, Memory & Setup Costs (72-File Fixture)

| Tool | Avg Out Tok | MCP Schema Tax | CLI Hint | Turn-1 Total Tok | Latency p50 | Peak RSS | Index Time / Disk | Binary / Runtime |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **`cw`** *(codenav)* | **127** | 0 | 168* | **295** | **1.44 ms** | **3.38 MB** | 0 ms / 0 KB | **2.18 MB** |
| **`ast-grep`** | 186 | 0 | 150 | 336 | 4.31 ms | 12.38 MB | 0 ms / 0 KB | 55.49 MB |
| **`ripgrep`** | 364 | 0 | 0 | 364 | 4.89 ms | 7.12 MB | 0 ms / 0 KB | 4.98 MB |
| **`wire`** *(codenav)* | 232 | 0 | 168* | 400 | 8.88 ms | 13.23 MB | 0 ms / 0 KB | **2.59 MB** |
| **`twgrep`** *(codenav)* | 352 | 0 | 168* | 520 | 3.97 ms | 4.31 MB | 0 ms / 0 KB | **2.18 MB** |
| **`tilth`** *(CLI mode)* | 446 | 0 | 150 | 596 | 8.16 ms | 19.77 MB | 0 ms / 0 KB | 40.00 MB |
| **`probe`** | 1,704 | 0 | 150 | 1,854 | 62.66 ms | 28.30 MB | 0 ms / 0 KB | 55.78 MB |
| **`tilth`** *(`--mcp` mode)* | 446 | 2,560 | 0 | 3,006 | 8.16 ms | 19.77 MB | 0 ms / 0 KB | 40.00 MB |
| **`codegraph`** *(MCP)* | 1,328 | **3,151** | — | **4,479** | 131.20 ms | 86.44 MB | 884 ms / 768 KB | 188.62 MB |

*\*`wire`, `twgrep`, and `cw` share a single measured `SKILL.md` (`670` B = `168` tok once for all three, not `168 × 3`).*

> **Profiled (Not Locally Executed) High-Star Ecosystems** (source-estimated in [`benchmarks/competitors.json`](benchmarks/competitors.json)):
> - `Aider-AI/aider` (50,646★) — Tree-sitter PageRank Repo Map (`0` MCP tools).
> - `oraios/serena` (32,602★) — Multi-language LSP MCP toolkit (source-estimated `6,370` tok for 26 core tools to `11,402` tok for 40 non-JetBrains tools; requires JRE 21+ for Java).
> - `jgravelle/jcodemunch-mcp` (2,933★) — Tree-sitter symbol index MCP (source-estimated `6,640` tok for 17 `CORE` tools to `30,830` tok for all 91 tools).

### Methodology, Caveats & Fairness

To keep this benchmark honest and non-misleading:
1. **Synthetic 72-file fixture (not SWE-bench):** The 20 tasks run against our own 72-file, 6-language fixture (`benchmarks/fixtures/polyglot-commerce`). Latency numbers (`1.4–8.9 ms`) are measured on this 72-file tree; on 10k+ file monorepos, zero-index scans scale with repository size (hundreds of milliseconds rather than single-digit milliseconds).
2. **Single-shot CLI output, not multi-turn LLM solve rate:** `ripgrep` and `tilth` reach `87.7%` raw file recall on Cross-Boundary tasks yet score `0/5` on `StructuredPass` because `StructuredPass` checks whether a single command emits structured role tags (`[SERVE]`/`[CALL]`/`[PRODUCE]`/`[CONSUME]`), flags `unresolved:` dynamic sites, or explicitly identifies missing sibling layers (`?`). An agent using raw `rg` + `Read` can still solve those tasks over multiple turns—it just pays more turns and distractor noise (`42%–44%`). Notice `wire` itself honestly scores `4/5` (failing `CB-02` for missing a Java `[PRODUCE]` edge under the strict grader).
3. **Specialists vs. generalists:** None of `wire`, `twgrep`, or `cw` replaces `rg`, `tilth`, or `CodeGraph` on general single-language navigation (`codegraph` and `tilth` both lead `Standard Nav` at `3/5`, and `tilth` leads overall 20-task recall at `76.0%`). `codenav` tools are intentionally narrow CLI companions.
4. **Fair CLI vs. MCP accounting:** `tilth` is shown in both CLI mode (`596` Turn-1 tokens, `0` MCP tax) and `--mcp` mode (`3,006` Turn-1 tokens). Similarly, `codegraph` can be invoked via CLI to avoid its `3,151`-token MCP schema tax, and modern APIs reduce repeated MCP schema cost via prompt caching or deferred tool loading.
5. **Running the benchmark on a fresh clone:** `benchmarks/run_bench.py` runs `wire`, `twgrep`, `cw`, and `ripgrep` out of the box and gracefully marks optional competitors (`codegraph`, `ast-grep`, `probe`, `tilth`) as `skipped` with install instructions if they are not on `PATH` or overridden via `*_BIN` env vars. Both our initial flawed `v0.1` run ([`v0.1_baseline_summary.md`](benchmarks/results/v0.1_baseline_summary.md)) and current `HEAD` raw measurements ([`raw_results.json`](benchmarks/results/raw_results.json)) are preserved.

---

## `lognav` Benchmarks vs. Standard CLI Baselines

Reproducible 12-task harness in [`benchmarks/lognav/`](benchmarks/lognav/) comparing **`lognav`** against **`rg`**, **`jq`**, **`jq --stream`**, **`rtk`**, **`python3`**, **`head`**, and **`tail`** (`1` warmup + `3` measured runs, `60s` timeout, `4,096 B` output budget) across:
- **8 public synthetic tasks (`SYN-01..08`)** generated deterministically by `generate_synthetic.py` (15 MB 0-newline JSON array, 15 MB Docker Compose log, 7.7 MB mixed `.zip` with nested `.gz` & NUL corruption, 4.9 MB ANSI/CR CI build log).
- **4 private real-world stress tasks (`REAL-01..04`)** on a **334 MB** mobile/telemetry log corpus (26.7 MB 0-newline `rows.json`, 13.4 MB `all.jsonl`, 1,500+ nested zips, `jadx.log`).

> Every number below comes verbatim from [`benchmarks/lognav/results/summary.md`](benchmarks/lognav/results/summary.md) and [`benchmarks/lognav/results/raw_results.json`](benchmarks/lognav/results/raw_results.json) (paths sanitized).

| Tool | Tasks Run | Full Recall & 0 FP & `<=4 KB` | Median Speed (ms) | Timeouts / Crashes / OOM | Unsupported | Peak RSS *(REAL-01, 26.7 MB JSON)* | Peak RSS *(REAL-03, 334 MB dirs)* |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`lognav`** | 12 | **12/12** | 114.0 | **0** | 0 | **6.9 MB** *(214.2 ms)* | **10.2 MB** *(1,918.7 ms)* |
| **`rg`** | 12 | 3/12 | **7.5** | 1 *(crash on REAL-01)* | 0 | 29.8 MB *(crash)* | 120.1 MB *(dumps 26.7 MB / 6.7M tok)* |
| **`jq`** | 6 | 4/6 | 114.0 | 0 | 6 | 198.0 MB *(314.8 ms)* | unsupported |
| **`jq_stream`** | 5 | 3/5 | 515.0 | 0 | 7 | **3.8 MB** *(2,319.6 ms)* | unsupported |
| **`rtk`** | 12 | 1/12 | 114.0 | 2 *(zip & REAL-01)* | 0 | 29.2 MB *(crash)* | 177.5 MB *(50% recall)* |
| **`python3`** | 11 | 8/11 | 63.9 | 0 | 1 | 230.8 MB *(464.9 ms)* | unsupported |
| **`head`** | 11 | 1/11 | 3.4 | 0 | 1 | 7.9 MB *(0% recall)* | unsupported |
| **`tail`** | 11 | 1/11 | 3.4 | 0 | 1 | 7.9 MB *(0% recall)* | unsupported |

**Honest takeaways & caveats:**
1. **Token & RAM safety:** On 0-newline JSON (`SYN-01/02/05/08`, `REAL-01`), `rg` either crashes (`REAL-01`) or dumps the entire `15.3 MB` (`~3.8M` tokens) single line. On `REAL-01`, `lognav` uses **28.7× less RSS than `jq`** (`6.9` vs `198.0 MB`) and **33.4× less RSS than `python3`** (`6.9` vs `230.8 MB`), while staying `<= 4,096 B` across all 12 tasks (`142–4,042 B`).
2. **Wall time vs. raw `rg`:** `lognav` is **~15× slower in median latency** than raw `rg` (`114.0 ms` vs `7.5 ms`) because it parses JSON, timestamps, shapes, rarity clusters, and redacts secrets in a single streaming pass. For simple substring grep on well-formed line-delimited logs, stay on `rg`.
3. **Wall time & RSS vs. `jq --stream`:** On `REAL-01`, `lognav` is **10.8× faster** than `jq --stream` (`214.2` vs `2,319.6 ms`), though `jq --stream` has a smaller RSS footprint (`3.8` vs `6.9 MB`).
4. **Private real-world tasks:** `REAL-01..04` require a private corpus not committed to this repo; running `python3 benchmarks/lognav/run_bench.py --suite synthetic` reproduces `SYN-01..08` on any fresh clone.

---

## Repository Layout

```text
codenav/
├── Cargo.toml                 # Cargo workspace (wire, twgrep, classwise, lognav)
├── install.sh                 # Build & install all 4 binaries to ~/.local/bin
├── SKILL.md                   # 772-byte (~193-token) agent skill prompt
├── crates/
│   ├── wire/                  # Cross-boundary polyglot contract tracer (21 tests)
│   ├── twgrep/                # Feature-parity matrix differ (21 tests)
│   ├── classwise/             # Zero-JVM bytecode navigator `cw` (12 tests)
│   └── lognav/                # Streaming log & archive navigator (20 tests)
└── benchmarks/                # Reproducible benchmark suites
    ├── run_bench.py           # Polyglot code-nav benchmark vs popular GitHub tools
    ├── competitors.json
    ├── fixtures/polyglot-commerce/
    ├── tasks/benchmark_tasks.json
    ├── results/
    └── lognav/                # 12-task lognav benchmark (SYN-01..08 + REAL-01..04)
```

---

## Development & Reproducing Benchmarks

```bash
# Run all 74 Rust unit & integration tests across the workspace
cargo test --workspace

# Build all 4 release binaries into target/release/
cargo build --release --workspace

# Run the code-nav benchmark suite (skips optional competitors not installed on PATH)
python3 benchmarks/run_bench.py

# Run the public synthetic lognav benchmark suite (SYN-01..08)
python3 benchmarks/lognav/generate_synthetic.py
python3 benchmarks/lognav/run_bench.py --suite synthetic --runs 3 --warmup 1
```

## License

[MIT](LICENSE)
