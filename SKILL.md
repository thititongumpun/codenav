---
name: codenav
description: Zero-index CLIs (wire, twgrep, cw) for polyglot contracts, feature parity, and JVM bytecode.
---

For normal single-language lookup, stay on `rg` + `Read`. All support `--json` and `--full`:

- `wire` (HTTP/Kafka/SQL/env/DI): `wire trace "<anchor>" --root .` | `wire from <file:line> --root .` | `wire ls --kind route|topic|table|env --root .`
- `twgrep` (feature parity): `twgrep compare RefA RefB --target New --root .` | `twgrep show <slot> --refs RefA,RefB --target New --root .`
- `cw` (compiled `.class`/`.jar` dir like `build/classes`; skips `invokedynamic` lambdas): `cw callers|impl|annotations|sig <q> [--desc <d>] --root <dir>`
