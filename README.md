# `codenav`

[![CI](https://github.com/thititongumpun/codenav/actions/workflows/ci.yml/badge.svg)](https://github.com/thititongumpun/codenav/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/thititongumpun/codenav)](https://github.com/thititongumpun/codenav/releases/latest)

> **Three ultra-thin, zero-index Rust CLIs for AI coding agents** — **`wire`**, **`twgrep`**, and **`cw` (`classwise`)**.
> No database. No background daemon. No stale index. No JVM. Zero MCP schema tax. `1.4–8.9 ms` p50 latency and `3.4–13.2 MB` RSS on our 72-file polyglot benchmark fixture.

Built to pair with `ripgrep` + `Read` and close **3 specific blind spots** where plain grep, static syntax graphs (`CodeGraph`), single-language AST search (`ast-grep`), and language-scoped LSPs (`Serena`) lose structure or cross-boundary context on real polyglot repositories (**Python, Java, Kotlin, TypeScript/JS, Go, Rust, SQL, YAML, Docker Compose**).

---

## The 3 Tools

| Binary | Size | What it solves | 72-File Fixture p50 / RSS |
|---|---:|---|---:|
| **`wire`** | `2.6 MB` | **Cross-boundary contract tracer** — give it one route, Kafka/CDC topic, SQL table, env key, or DI interface and get both ends (`[SERVE]`/`[CALL]`/`[PRODUCE]`/`[CONSUME]`/`[CONFIG_DEF]`/`[CONFIG_READ]`) across languages + best-effort `unresolved:` dynamic calls | `8.88 ms` / `13.2 MB` |
| **`twgrep`** | `2.2 MB` | **Feature-parity differ (`TwinGrep`)** — *"ripgrep finds occurrences; TwinGrep finds differences between implementations."* Compare sibling features across all languages/configs with zero framework rules and spot missing layers (`?`) | `3.97 ms` / `4.3 MB` |
| **`cw`** *(classwise)* | `2.2 MB` | **Zero-JVM bytecode navigator** — parses compiled `.class` / `.jar` directly in pure Rust (JVM Spec Ch. 4) for compiler-exact overload callers, interface impls, and constant-folded annotations without a 1–3 GB `jdtls` JVM | `1.44 ms` / `3.4 MB` |

> *Note for Go developers:* If you already have `google/wire` on your `PATH`, install `wire` under a custom `PREFIX` or rename the binary after install.

---

## Quick Install

### Option 1: Zero-Rust 1-Line Install (Recommended)

Downloads prebuilt, SHA-256 verified binaries (`wire`, `twgrep`, `cw`) for Linux `x86_64` and macOS `arm64`/`x86_64` into `~/.local/bin` — **no Rust required**:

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
1. Run `curl -fsSL https://raw.githubusercontent.com/thititongumpun/codenav/main/install.sh | bash` to install prebuilt `wire`, `twgrep`, and `cw` binaries into ~/.local/bin (ensure ~/.local/bin is in PATH).
2. Verify with `wire --version && twgrep --version && cw --version`.
3. Download SKILL.md from https://raw.githubusercontent.com/thititongumpun/codenav/main/SKILL.md into my agent's skills directory (or add its rules to my global CLAUDE.md / AGENTS.md) so you use `wire`, `twgrep`, and `cw` automatically alongside `rg`.
```

### Option 3: Build from Source

Requires Rust (`cargo`, MSRV 1.75+). Builds and installs `wire`, `twgrep`, and `cw` into `~/.local/bin`:

```bash
git clone https://github.com/thititongumpun/codenav.git
cd codenav
./install.sh --from-source
```

Or install directly from GitHub in one Cargo invocation:

```bash
cargo install --git https://github.com/thititongumpun/codenav wire twgrep classwise
```

### Use with AI Coding Agents (0 MCP Schema Tax)

Drop [`SKILL.md`](SKILL.md) (**670 bytes ≈ 168 tokens**, shared across all 3 binaries) into your agent's skills directory or `CLAUDE.md` / `AGENTS.md`. Unlike MCP servers whose tool schemas can add `2,560–30,830` tokens to system/tool context (before prompt caching or deferred loading), `codenav` runs as plain CLI commands on demand with `--budget-bytes 4096` output caps by default.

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

## Repository Layout

```text
codenav/
├── Cargo.toml                 # Cargo workspace (wire, twgrep, classwise)
├── install.sh                 # Build & install all 3 binaries to ~/.local/bin
├── SKILL.md                   # 670-byte (~168-token) agent skill prompt
├── crates/
│   ├── wire/                  # Cross-boundary polyglot contract tracer (21 tests)
│   ├── twgrep/                # Feature-parity matrix differ (21 tests)
│   └── classwise/             # Zero-JVM bytecode navigator `cw` (12 tests)
└── benchmarks/                # Reproducible benchmark suite vs popular GitHub tools
    ├── run_bench.py
    ├── competitors.json
    ├── fixtures/polyglot-commerce/
    ├── tasks/benchmark_tasks.json
    └── results/
```

---

## Development & Reproducing Benchmarks

```bash
# Run all 54 Rust unit & integration tests across the workspace
cargo test --workspace

# Build all 3 release binaries into target/release/
cargo build --release --workspace

# Run the benchmark suite (skips optional competitors not installed on PATH)
python3 benchmarks/run_bench.py
```

## License

[MIT](LICENSE)
