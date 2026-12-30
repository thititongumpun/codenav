---
name: codenav
description: Zero-index CLIs (wire, twgrep, cw, lognav) for contracts, parity, JVM bytecode, and logs.
---

For normal lookup, stay on `rg` + `Read`. All support `--json` and `--full`; those can be large, so send them to a file.

Credentials print as `<redacted>`. Work with their names. Do not read the values another way (`cat .env`, `rg`), and do not repeat one you come across.

- `wire` (HTTP/Kafka/SQL/env/DI): `wire trace "<anchor>" --root .` | `wire from <file:line> --root .` | `wire ls --kind route|topic|table|env --root .`. `trace "DELETE /x"` filters by verb; `[SERVE?]`/`[CALL?]`/`(maybe ...)` rows are hints to check
- `twgrep` (feature parity): `twgrep compare RefA RefB --target New --root .` | `twgrep show <slot> --refs RefA,RefB --target New --root .`
- `cw` (`.class`/`.jar`; skips `invokedynamic` lambdas): `cw callers|impl|annotations|sig <q> [--desc <d>] --root <dir>`
- `lognav` (JSON/JSONL/text/logcat/zip/gz): `lognav map <path>...` | `lognav q [PAT] <path>... [-w k=v] [--around H|ts] [--changes f]` | `lognav show <H> [path]`. A bare folder name first is the pattern (`logs/` = folder); folder walks skip sources, docs, `.git`, `node_modules`
