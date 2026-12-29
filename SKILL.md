---
name: codenav
description: Use zero-index Rust CLI tools (wire, twgrep, cw) for polyglot cross-boundary contract tracing, feature-parity checks, and zero-JVM Java bytecode navigation.
---

# codenav CLI (Zero-Index, 0 MCP Schema Tax)

Use these alongside `rg` + `Read` when plain grep misses structure or produces noise:

- **`wire` (cross-boundary contracts: HTTP routes, Kafka/CDC topics, SQL tables, Env/YAML, DI):**
  - `wire trace "<route|topic|table|env>" --root .` — both sides (`[SERVE]`/`[CALL]`/`[PRODUCE]`/`[CONSUME]`/`[CONFIG_DEF]`/`[CONFIG_READ]`) + `unresolved:` dynamic sites
  - `wire from <file:line> --root .` — trace the contract bound at a specific line
  - `wire ls --kind route|topic|table|env --root .` — list contracts & `[ORPHAN]` single-sided endpoints
- **`twgrep` (sibling feature parity across languages/configs):**
  - `twgrep compare RefA RefB --target NewFeature --root .` — parity matrix flagging missing layers (`?`, verify before assuming bug)
  - `twgrep show <slot> --refs RefA,RefB --target NewFeature --root .` — inspect evidence for one slot
- **`cw` (`classwise` — compiler-exact Java `.class`/`.jar` navigation, 0 JVM):**
  - `cw callers <fqn.method> [--desc <jvm_desc_or_arity>] --root <classes_dir>` — exact overload callers (`SourceFile:line`)
  - `cw impl <fqn.Interface> --root <classes_dir>` — concrete implementations + annotations
  - `cw annotations <AnnotationName> --root <classes_dir>` — constant-folded annotation values
  - `cw sig <fqn.Class> --root <classes_dir>` — compact class/method signatures
