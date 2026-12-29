# `codenav`

> **Three ultra-thin, zero-index Rust CLIs for AI coding agents** — **`wire`**, **`twgrep`**, and **`cw` (`classwise`)**.
> No database. No background daemon. No stale index. No JVM. Zero MCP schema tax. `1.7–14 ms` latency, `3.4–10.6 MB` RAM.

Built to pair with `ripgrep` + `Read` and close the **3 exact blind spots** where raw grep, static code graphs (`CodeGraph`), AST tools (`ast-grep`), and single-language LSPs (`Serena`) all struggle on real polyglot codebases (**Python, Java, Kotlin, TypeScript/JS, Go, Rust, SQL, YAML, Docker Compose**).

---

## The 3 Tools

| Binary | Size | What it solves | Speed / RAM |
|---|---:|---|---:|
| **`wire`** | `3.9 MB` | **Cross-boundary contract tracer** — give it one route, Kafka/CDC topic, SQL table, or env key and get both ends (`[SERVE]`/`[CALL]`/`[PRODUCE]`/`[CONSUME]`/`[CONFIG_DEF]`/`[CONFIG_READ]`) across languages + honest `unresolved:` dynamic calls | `13.4 ms` / `10.6 MB` |
| **`twgrep`** | `2.1 MB` | **Feature-parity differ (`TwinGrep`)** — *"ripgrep finds occurrences; TwinGrep finds differences between implementations."* Compare sibling features across all languages/configs with zero framework rules and spot missing layers (`?`) | `3.4 ms` / `3.9 MB` |
| **`cw`** *(classwise)* | `2.1 MB` | **Zero-JVM bytecode navigator** — parses compiled `.class` / `.jar` directly in pure Rust (JVM Spec Ch. 4) for compiler-exact overload callers, interface impls, and constant-folded annotations without a 1–3 GB `jdtls` JVM | `1.7 ms` / `3.4 MB` |

---

## Quick Install

### Option 1: Install with your AI Agent (Copy & Paste)

Paste this prompt into **Claude Code, Codex, Cursor, Gemini, or any coding agent**:

```text
Install codenav from https://github.com/thititongumpun/codenav:
1. Clone it to a temporary directory (or ~/.local/share/codenav) and run ./install.sh to build and install `wire`, `twgrep`, and `cw` into ~/.local/bin (ensure ~/.local/bin is in PATH).
2. Verify with `wire --version && twgrep --version && cw --version`.
3. Install SKILL.md into my agent's skills directory (or add its rules to my global CLAUDE.md / AGENTS.md) so you use `wire`, `twgrep`, and `cw` automatically alongside `rg`.
```

### Option 2: Manual Install

Requires Rust (`cargo`). Installs `wire`, `twgrep`, and `cw` into `~/.local/bin`:

```bash
git clone https://github.com/thititongumpun/codenav.git
cd codenav
./install.sh
```

Or install any single crate directly with Cargo:

```bash
cargo install --git https://github.com/thititongumpun/codenav wire
cargo install --git https://github.com/thititongumpun/codenav twgrep
cargo install --git https://github.com/thititongumpun/codenav classwise
```

### Use with AI Coding Agents (0 MCP Schema Tax)

Drop [`SKILL.md`](SKILL.md) (~150 tokens total) into your agent's skills directory or `CLAUDE.md` / `AGENTS.md`. Unlike 20–90 tool MCP servers that inject `3,151–30,830` tokens of schema into every single turn, `codenav` runs as plain CLI commands on demand.

---

## Usage Examples

### 1. `wire` — Trace a contract across languages & configs

```bash
# Find every server, client, YAML indirection, and dynamic URL for a route
wire trace "/api/v1/orders/{id}" --root .

# Trace a Kafka topic through YAML placeholders (${app.topics.*}) and Debezium JSON
wire trace "payments.settled.v1" --root .

# Trace from a specific line in any file
wire from apps/studio/content_router.py:473 --root .

# Audit all routes/topics/tables/env vars and spot single-sided [ORPHAN] contracts
wire ls --kind route --root .
```

- Resolves **1-hop prefixes & indirections** (`@RequestMapping` + `@GetMapping`, Go 1.22+ `ServeMux` `"POST /ingest"`, FastAPI `APIRouter`, Axum `.nest`, Kotlin `\${app.topics.*}` → `application.yml`, constants).
- Always reports dynamic/interpolated URLs & topics honestly under `unresolved:` instead of silent false negatives.

### 2. `twgrep` — Find missing layers by comparing sibling features

```bash
# Compare 3 complete features against a new feature across Java/Kotlin/Go/Python/TS/SQL
twgrep compare CreateOrder CancelOrder RefundOrder --target ReturnOrder --root .

# Inspect exact reference lines for one missing slot
twgrep show OrderPermissionGuard.java --refs CreateOrder,CancelOrder,RefundOrder --target ReturnOrder --root .
```

- Expands naming variants automatically (`PascalCase`, `camelCase`, `snake_case`, `kebab-case`, `SCREAMING_SNAKE`, dot-case + verb stems).
- Masks language comments (`//`, `/* */`, `#`, `--`, Python docstrings) so `// TODO: implement returnOrder` never produces false `✓` hits.

### 3. `cw` (`classwise`) — Compiler-exact Java navigation, 0 JVM

```bash
# Distinguish exact overloads (3-arg vs 2-arg charge) with SourceFile:line
cw callers com.commerce.order.PaymentProcessor.charge --desc 3 --root build/classes

# List all concrete implementations of an interface + annotations
cw impl com.commerce.order.PaymentGateway --root build/classes

# Read javac constant-folded annotations (@KafkaListener, @Table, @Value)
cw annotations KafkaListener --root build/classes

# Compact class/method signature outline
cw sig com.commerce.order.OrderService --root build/classes
```

- Checks `.class` vs `.java` mtime and emits `[STALE]` when bytecode is older than source.

---

## Benchmarks vs. Popular GitHub Tools

Full reproducible harness in [`benchmarks/`](benchmarks/) comparing **8 locally executed binaries** (`ripgrep`, `CodeGraph`, `ast-grep`, `probe`, `tilth`, `wire`, `twgrep`, `cw`) across **20 ground-truth tasks** on a 6-language microservices fixture (72 source/config files + 26 compiled `.class` files), plus live-measured MCP schema tax of high-star GitHub ecosystems (`oraios/serena`, `Aider`, `jcodemunch-mcp`).

### Accuracy & Specialization (20 Ground-Truth Tasks)

| Tool | GitHub Stars | App Tasks | Recall (App) | Distractor Rate | SemPass (App) | Cross-Boundary (5) | Feature Parity (5) | JVM Bytecode (5) | Standard Nav (5) |
|---|---:|---:|---:|---:|---:|:---:|:---:|:---:|:---:|
| **`wire`** *(codenav)* | — | 8/20 | **76.1%** | 6.2% *(0% CB)* | **7/8 (87.5%)** | **81.8% / 5/5** | n/a | 66.7% / 1/1 | 66.7% / 1/2 |
| **`twgrep`** *(codenav)* | — | 5/20 | 63.3% | **0.0%** | **5/5 (100%)** | n/a | **63.3% / 5/5** | n/a | n/a |
| **`cw`** *(codenav)* | — | 10/20 | 56.2% | **0.0%** | **5/10 (50%)** | 15.6% / 0/4 | 50.0% / 0/1 | **90.0% / 5/5** | n/a |
| **`ripgrep`** | 71,364★ | 20/20 | 72.6% | 42.0% | 4/20 (20%) | 87.7% / 0/5 | 79.2% / 0/5 | 66.7% / 2/5 | 57.0% / 2/5 |
| **`codegraph`** | 81,404★ | 20/20 | 62.4% | **3.5%** | 4/20 (20%) | 49.5% / 0/5 | 67.5% / 0/5 | 60.0% / 1/5 | **72.4% / 3/5** |
| **`ast-grep`** | 17,262★ | 20/20 | 35.2% | **2.5%** | 4/20 (20%) | 20.5% / 0/5 | 28.3% / 0/5 | 66.7% / 4/5 | 25.2% / 0/5 |
| **`probe`** | 761★ | 20/20 | 73.1% | 36.8% | 4/20 (20%) | 74.3% / 0/5 | 64.2% / 0/5 | 83.3% / 2/5 | 70.6% / 2/5 |
| **`tilth`** | 365★ | 20/20 | **76.0%** | 44.3% | 4/20 (20%) | 87.7% / 0/5 | 79.2% / 0/5 | 73.3% / 1/5 | 64.0% / **3/5** |

### Token Cost, Latency, Memory & Hidden MCP Schema Tax

| Tool | Avg Out Tok | MCP Schema Tax / Turn | Turn-1 Total Tok | Latency p50 | Peak RSS | Index Time / Disk | Binary / Runtime |
|---|---:|---:|---:|---:|---:|---:|---:|
| **`cw`** *(codenav)* | **103** | 0 (+150 CLI) | **253** | **1.71 ms** | **3.38 MB** | 0 ms / 0 KB | **2.08 MB** |
| **`ast-grep`** | 186 | 0 (+150 CLI) | 336 | 5.69 ms | 12.38 MB | 0 ms / 0 KB | 55.49 MB |
| **`ripgrep`** | 364 | 0 | 364 | 6.57 ms | 7.12 MB | 0 ms / 0 KB | 4.98 MB |
| **`wire`** *(codenav)* | 228 | 0 (+150 CLI) | 378 | 13.43 ms | 10.58 MB | 0 ms / 0 KB | **3.79 MB** |
| **`twgrep`** *(codenav)* | 352 | 0 (+150 CLI) | 502 | 3.42 ms | 3.94 MB | 0 ms / 0 KB | **2.00 MB** |
| **`probe`** | 1,704 | 0 (+150 CLI) | 1,854 | 75.21 ms | 28.24 MB | 0 ms / 0 KB | 55.78 MB |
| **`tilth`** *(CLI mode)* | 446 | 0 (+150 CLI) | 596 | 10.52 ms | 20.16 MB | 0 ms / 0 KB | 40.00 MB |
| **`tilth`** *(MCP mode)* | 446 | 2,560 | 3,006 | 10.52 ms | 20.16 MB | 0 ms / 0 KB | 40.00 MB |
| **`codegraph`** *(MCP)* | 1,328 | **3,151** | **4,479** | 156.22 ms | 86.18 MB | 646 ms / 768 KB | 188.62 MB |

> **Profiled High-Star MCP Ecosystems:** `oraios/serena` (32.6k★) injects **6,370–11,402 tok/turn** (34–52 tools, requires JRE 21+ for Java); `jgravelle/jcodemunch-mcp` (2.9k★) injects **6,640–30,830 tok/turn** (17–91 tools). See [`benchmarks/results/summary.md`](benchmarks/results/summary.md) and [`benchmarks/competitors.json`](benchmarks/competitors.json) for full tables and methodology.

### Methodology, Caveats & Fairness

To keep this benchmark honest and non-misleading:
1. **Synthetic polyglot fixture (not SWE-bench):** The 20 tasks run against our own 72-file, 6-language fixture (`benchmarks/fixtures/polyglot-commerce`) designed specifically to probe cross-boundary contracts, sibling feature parity, and JVM bytecode resolution alongside 5 standard navigation tasks. Treat these numbers as controlled micro-benchmarks, not universal multi-turn SWE-bench solve rates.
2. **Single-shot CLI output, not multi-turn LLM solve rate:** Why do `ripgrep` and `tilth` show `87.7%` raw file recall on Cross-Boundary tasks yet `0/5` on `SemPass`? Because `SemPass` checks whether a single command classifies structured roles (`[SERVE]`/`[CALL]`/`[CONSUME]`) or explicitly flags missing sibling layers (`?`). An agent using raw `rg` + `Read` can still solve those tasks over multiple turns—it just pays more turns and distractor noise (`42%`–`44%`).
3. **Specialists vs. generalists:** None of `wire`, `twgrep`, or `cw` replaces `rg`, `tilth`, or `CodeGraph` on general single-language navigation (`codegraph` and `tilth` both lead `Standard Nav` at `3/5` SemPass). `codenav` tools are intentionally narrow CLI companions for the exact gaps where generalists lose precision or pay heavy index/MCP overhead.
4. **Fair CLI vs. MCP comparison:** `tilth` is shown in both CLI mode (`596` Turn-1 tokens, `0` MCP schema tax) and MCP mode (`3,006` Turn-1 tokens). Similarly, `codegraph` can be invoked via CLI to avoid its `3,151`-token MCP schema tax, though its index build (`646 ms` / `768 KB` here; `23 MB` on larger repos) and `156 ms` p50 remain.
5. **Reproducible raw data & v0.1 baseline preserved:** Every run (1 cold + 5 warm, `/usr/bin/time -v` Peak RSS) is saved in [`benchmarks/results/raw_results.json`](benchmarks/results/raw_results.json), and our flawed initial prototype run (where `twgrep` scored `1/5` due to matching comments) is preserved in [`benchmarks/results/v0.1_baseline_summary.md`](benchmarks/results/v0.1_baseline_summary.md).

---

## Repository Layout

```text
codenav/
├── Cargo.toml                 # Cargo workspace (wire, twgrep, classwise)
├── install.sh                 # Build & install all 3 binaries to ~/.local/bin
├── SKILL.md                   # ~150-token agent skill prompt
├── crates/
│   ├── wire/                  # Cross-boundary polyglot contract tracer (14 unit tests)
│   ├── twgrep/                # Feature-parity matrix differ (12 unit tests)
│   └── classwise/             # Zero-JVM bytecode navigator `cw` (5 unit tests)
└── benchmarks/                # Reproducible benchmark suite vs top GitHub tools
    ├── run_bench.py
    ├── competitors.json
    ├── fixtures/polyglot-commerce/
    ├── tasks/benchmark_tasks.json
    └── results/
```

---

## Development & Reproducing Benchmarks

```bash
# Run all 31 Rust unit tests across the workspace
cargo test --workspace

# Build all 3 release binaries into target/release/
cargo build --release --workspace

# Run the full 8-tool × 20-task benchmark suite
python3 benchmarks/run_bench.py
```

## License

[MIT](LICENSE)
