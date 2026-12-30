# Changelog

All notable changes to `wire`, `twgrep`, `cw` and `lognav`. The four tools share one version.

## [Unreleased]

## [0.3.0] - 2026-12-30

The output is the same as in 0.2.2, byte for byte, except for the two fixes below and the time
`twgrep` prints.

### Changed

- `wire`: about half the time on a large repo (6,641 files: `trace` 244 to 111 ms, `ls` 379 to
  175 ms) and a fifth less on a small one. On the large repo it uses 6 to 8 MB more memory.
- `twgrep`: about half the time on a large repo (34 to 17 ms), with less than half the memory.
- `lognav`: JSON logs take about 35 to 40% less time, CI logs 26% less, a mixed set of 334 MB
  about 19% less.

### Fixed

- `wire`: a Rust file with a letter outside ASCII right after `=` (`n=été;`) ended the run with no
  output.
- `wire from` on a line with several keys lists them in the same order on every run.

## [0.2.2] - 2026-12-30

### Security

- All tools: a password in a URL whose scheme is not written (`"://user:password@" + host`,
  `//user:password@host`) is masked. 0.2.1 shows it.
- All tools: the value on the line after `--password \` is masked.

### Fixed

- A line with a secret name and brackets that hold a no-break space, an ideographic space or another
  wide space (`password: [a　b]`) ended the run with no output. Such a space now counts as a space.
- `wire`: a call through a client such as `axiosInstance.post(url, filter)` is a `[CALL]`, no longer
  a `[SERVE]`.
- `wire`: a call below a base URL that is only known at run time (`${API_BASE}/kites`, `cfg.base +
  "/kites"`) is a `[CALL]` with `[via base ...]` in every language; before, only in Go. With more
  than one unknown part before the path it stays `[CALL?]`.
- `wire`: where such a base may hold a prefix, a server route that ends with the called path is
  shown as a possible match: `[SERVE?]` in `trace`, `(maybe called at ...)` or `(maybe served as
  ...)` in `ls`.
- `wire`: `trace` with only the end of a path (`/kites/batch`) names the routes that end with it
  (`[SERVE?]` with the whole path) instead of `(no matches)`.
- `wire`: `trace 'DELETE /x'` uses the verb. Sites known to use another verb are left out and
  counted in a note; sites whose verb is not known stay. `wire from` on a handler follows the verb
  of that handler.
- `wire`: `trace` lists an unresolved call only when its known part ends like the query, on whole
  segments.
- `wire`: Next.js `basePath` from `next.config.{js,mjs,ts}` is part of every file route, and
  `[...path]` prints as `/**`.
- `wire`: Python client classes are followed: a method that passes its path to requests, httpx,
  aiohttp or urlopen makes its callers `[CALL]` rows, also through base classes, `super()`, factory
  functions and imports.
- `wire`: a Python loop or comprehension over literal paths or topics gives one row per literal.
- `wire`: new role `[DECLARE]` for queue declarations and bindings (pika, aio-pika, Spring `new
  Queue(..)` and `QueueBuilder`). It counts as neither producer nor consumer. pika `basic_get` and
  aio-pika `consume` are `[CONSUME]`.
- `wire`: Python queue and topic names are read from constants and from environment defaults
  (`os.getenv(K, "name")`), marked `[via env K (default)]`. An f-string topic keeps its known part,
  and a different suffix no longer matches.
- `wire`: `CREATE INDEX .. ON t`, Spring Data `@Document`, and `@Value("${key}")` inside a parameter
  list are read.
- `wire`: `ls` leaves out dotted config keys that nothing reads, such as `jobs.build.runs-on`. A
  line says how many; `--full` lists them last, and `trace KEY` still finds them. Java and Kotlin
  constants are no longer listed as environment keys.
- `wire`: `${X}` and `${{ env.X }}` in the script of a CI `run:` step are `[CONFIG_READ]` rows, and
  a step that starts with `- run: |` no longer hides the keys beside it.
- `wire`: JSON has new optional fields: `verbs`, `other_verbs`, `hint` and, in `ls`, `unread` with
  the config keys left out of `contracts`.
- `twgrep`: a file that is named after only one feature and has no sibling file is no longer
  compared as a shared file, so a passing mention of another feature in it is not reported as a gap.
- `twgrep`: files that each feature has its own copy of come before shared files in the table.
- `twgrep`: the table and the summary show the whole path of a slot outside `services/`, `apps/` and
  `packages/`; the short form looked like a file that does not exist. `twgrep show` takes both
  forms.
- `twgrep`: feature names of 2 and 3 letters (`AI`, `PDF`, `Tax`) can be compared. They match whole
  words only, never inside `Email` or `Syntax`, and not in hex numbers, file extensions or language
  keywords.
- `twgrep`: features that share their first word (`FetchTile`, `FetchBrush`) are paired when their
  files are named after the noun (`tile.py`, `brush.py`).
- `twgrep`: the layer of a file comes from its own folder (`models/`, `services/`, `controllers/`,
  `handler/`, `routes/` and so on) when the file name says nothing, instead of `py-svc`, `go-svc`,
  `rust-svc` or `code`.
- `cw`: `annotations` and `sig` read annotations on method and constructor parameters
  (`@PathVariable`, `@Value`), which were missed before. A hit is shown as `[param 2/3]`, or as
  `[param]` when the class file does not tell the position, as javac does for enum and inner class
  constructors. In JSON: `target_kind: "param"` and `param` on hits, `param_annotations` on methods.
- `cw`: a root where no `.class` file was read says so (`not built yet?`) instead of telling you to
  check the class name.
- `cw`: `impl` on a class no longer says both that it is not an interface and that more classes may
  implement it.
- `lognav`: `q . app.log`, and `q error app.log` next to a folder named `error`, search for the word
  instead of reading the whole folder, and a note says so. Write `error/` for the folder. With
  another filter (`-w`, `--changes`, `--around`, `--min-level`, `--since`, `--until`) and only
  folders after it, a folder name is still a folder, also with a note.
- `lognav`: a folder argument no longer reads version control, dependency and cache folders, or
  source and documentation files. They are counted in `skipped:`. A path named directly is always
  read.
- `lognav`: `--changes` no longer reports a change between the last line of one file and the first
  line of the next. Every file starts with its own `<init>` row, and files with changes come first.
- `lognav`: `q --count` prints how many files match (`matches=3 in 2 of 12 streams`, was `matches=3
  streams=12`). JSON has a new key, `matching_streams`.
- `lognav`: `map` says when its time span comes from only some of the records (`from 2 of 42
  records`).
- `lognav`: a banner such as `== stage two (a = b)` keeps its `=` signs in SHAPES; padding longer
  than three is shown as `===`, so banners of any width stay one shape.
- `lognav`: non-zero `5xx=` / `http5xx=` counters and `state: "error", count: N` on lines without a
  level are warnings in `map`.
- `lognav`: `map` names the largest fields of a shape in the same order on every run when their sizes
  are equal.

### Changed

- Building from source needs Rust 1.88 or newer. The README said 1.75, but the dependencies in
  `Cargo.lock` did not build with it.

### Removed

- The prebuilt binaries of 0.1.0 and 0.2.0, which mask few credentials. Their tags stay.

## [0.2.1] - 2026-12-29

### Security

- All four tools mask credentials with one set of rules, before a text is shortened, grouped or
  printed, in every mode (`--json`, `--full`, `show`). In 0.2.0 `twgrep` and `cw` masked nothing,
  and `wire` and `lognav` missed most kinds. If you ran 0.2.0 on files with real credentials, they
  may be in the transcripts of your agent.
- Masked: values whose name says that they are secret (`DB_PASS`, `clientSecret`, `X-API-Key`,
  `Cookie`, `--token x`), passwords in URLs and connection strings, tokens in query strings, private
  keys, tokens with a known provider prefix (AWS, GitHub, GitLab, Google, OpenAI, Anthropic, Slack,
  Stripe, JWT and others), and card and Thai citizen numbers in their printed form. Names,
  references such as `${DB_PASSWORD}`, and counts such as `max_tokens: 4096` stay readable.
- Also masked where the name stands apart from the value: `name: DB_PASSWORD` beside `value: x`,
  `jwt:` above `key: x`, `password for bob: x`, `API key provided: x`, "Your new password is:" above
  the password, SQL `INSERT`/`UPDATE` columns and their bound values (also when the log prints the
  parameters on the next line), constructors and calls such as
  `new SecretKeySpec("x")` and `getenv("TOKEN").orElse("x")`, command lines (`mysql -px`,
  `echo x | docker login`), and text with `%22`, `\u0022` or `&quot;` in place of quotes.
- If a tool crashes, it prints the place in its own code and not the text it was reading.
- `lognav` does not open credential files (`.env`, `*.pem`, `id_rsa`, `credentials.json`, a
  Kubernetes `Secret`) and says how many it skipped. `wire` lists the names in them.
- `lognav --no-redact` works only when a person runs it in a terminal. Through a pipe, as an agent
  runs it, it is refused.
- Not recognised: a random string that nothing names, a session ID outside a URL or a cookie, a
  password of plain lower-case words in a sentence, the later words of an unquoted password with
  spaces, one-time codes in a sentence, a value that looks like a reference (`password = $word`), and
  most values under vague names such as `auth` or `sid`. E-mail, IP and location stay visible in `lognav` unless you pass `--redact-pii`.
- Masking can hide a value that is no secret, for example a test password or a certificate.
- The rules cost a few milliseconds at each start: on the benchmark fixture `wire` takes 13 ms
  instead of 9, `twgrep` 7 instead of 4 and `cw` 3 instead of 1.4.

### wire

Fixed

- Tables come from an SQL reader instead of one pattern: `TRUNCATE`, `ALTER`, `CREATE VIEW`, `MERGE`,
  CTEs, quoted and schema-qualified names, and statements over several lines are reported with the
  line of each table. Prose, comments and `SELECT … INTO` variables no longer create tables.
- Tables with the same name in different schemas stay apart.
- Routes that a framework mounts with a prefix show their full path, also when the router is in
  another file: FastAPI, Flask, Django, Express, Koa, Hono, Fastify, axum, chi, gin, echo and NestJS.
  The `via` note says where the prefix comes from. A mount that cannot be resolved keeps the plain
  path and says so.
- `ls`, `trace` and `from` pair routes with the same rule. Catch-all and subtree routes are found for
  deeper paths.
- A local string is only used inside its own function, and a constant only through its import. A
  variable that another branch or method changes is reported as unresolved.
- An HTTP client's base URL applies only in the function that creates the client.
- Environment names in Compose files, Kubernetes manifests and CI workflows are reported under their
  bare name. Fields such as `resources.limits` are not settings.
- A half-written source file no longer ends the run without output, and large generated files, dumps
  with thousands of schemas and cyclic `export *` files no longer take minutes.

Added

- `[EXTERNAL]` marks contracts whose other side cannot be in the repository: public hosts, system
  tables, variables that a build tool sets.
- More HTTP clients and servers, typed environment readers, `@ConfigurationProperties`, ORM tables
  and messaging forms.

Changed

- The header counts orphans, external and unresolved contracts apart:
  `contracts: N (orphans, external, unresolved)`. Orphans come first.
- Not followed: mounts made in a loop and paths known only at run time. Those rows keep the plain
  path.
- `wire --help` lists the servers whose routes are read. Others, such as Tornado, Litestar, Javalin
  and Spark, give no row and no unresolved line.

### lognav

Fixed

- Times with an offset, without one, and without a year no longer mix on one clock. A time with no
  offset used to be read as UTC, which showed time jumps of several hours that never happened.
  `map` prints a separate span for each kind and says how many records have no offset.
- Only a time at the start of a line, or in a time field, counts as the time of the record. A date
  inside the message no longer does.
- Records without a time take the time of the record before them for `--since`, `--until` and
  `--around`. What could not be compared is reported in a `note:` line (`notes` in JSON).
- Levels are read from the header of the line or from the level field. `INFO registered
  ValidationError handler` is no longer an error, and `ERRO[0002]`, `[core:error]`,
  `production.ERROR:`, pino numbers, syslog priorities and similar forms no longer go missing.
- Errors of one message with different IDs, users or attributes are one cluster.
- The most frequent problem always appears among the first three clusters.
- Every handle that `map` and `q` print opens in `show`, for files, directories, archives and
  stdin. The `NEXT` line can be run as printed.
- Files that mix JSON and text lines are searched completely.
- The time of a record is printed once.
- `-w` splits at the leftmost operator, so `-w 'msg~a=b'` works.
- A match inside a very long field is shown with the text around it.
- A non-ASCII character next to a timestamp no longer crashes the tool.
- Counts and empty fields are not failures: `0 failed`, `ERROR: 0`, `"err": null`.
- Text after a JSON dump, and records after a broken object, are no longer lost.
- Times without a year follow each other across New Year.
- In a file with JSON rows and text lines, `a.log#2` and `a.log:2` open different records.

Added

- Formats: logfmt, syslog (RFC 3164 and 5424), klog, CRI, Docker `json-file`, GELF, journald,
  MongoDB, ECS, Serilog, Heroku, access logs, UTF-16, pretty-printed and concatenated JSON, and
  objects that wrap a list of records.
- `-w` and `--fields` work on logfmt fields.
- `show H PATH` opens a handle relative to the path that was searched.

Changed

- `map` lists errors and warnings by default.
- The stdin stream is called `stdin` instead of `<stdin>`.
- `map` takes 1.3 to 1.6 times as long as in 0.2.0 on text logs, for the checks above. A query that
  matches nearly every line of a large log takes up to twice as long, for the masking.

### twgrep

Fixed

- A mention of the target inside the file of another feature no longer counts as evidence that the
  layer exists. The missing slot names the place instead. Bare language keywords and names inside
  longer names do not count either.
- Files that only their path identifies, such as `app/return-order/page.tsx`, are found.
- Numbered and timestamped migrations share one slot.
- Acronyms, digits, interface prefixes and plurals match (`HTTPServer`, `oauth2`, `IReturnOrder`,
  `products.py`, `statuses`, `people`).
- A source folder named like a queried feature is scanned even if it is called `vendor` or `build`.
  Skipped folders are listed.
- `//` inside a JavaScript regular expression no longer hides the rest of the line.
- Layer labels come from whole words: `report.service.ts` is a service, not data.

Added

- Ruby, PHP, C#, Swift, Scala, Dart, C, C++, Elixir, Vue, Svelte, `.mjs`, `.cjs`, `.mts`, `.cts`,
  Prisma, GraphQL and Protobuf files are searched. A note counts files of other source types that
  name a feature, such as `.xml` or `.html`.

Changed

- Names with fewer than four letters are rejected with an error instead of being half searched.
- Slot IDs keep the feature folder: `src/<FEATURE>/service.ts`.
- `notes` and `path_match` are new in JSON.

### cw

Fixed

- `callers` includes calls that go through a subclass or an implementing class. Notes name calls on
  a supertype that may reach the method, calls on subtypes with their own version, and method
  references.
- `impl` names the classes that implement the interface with a lambda.
- A class with exactly the queried name is listed before nested classes of that name.
- A misspelled class or method is reported as such instead of "none".
- Nested classes can be written `Outer.Inner`, and methods `Class#method`.
- Repeated annotations are found.
- Classes with the same name in several modules or jars are judged separately, and
  multi-release jars no longer give duplicate hits.
- `--desc` accepts the start of a parameter list.
- `sig` marks compiler-generated methods as `synthetic` or `bridge`.

Added

- `.war` and `.ear` files are read. Nested jars and input past the size limit are reported.
- `notes` and `container` in JSON.

### install.sh

Fixed

- The installed tools are replaced only after all four new ones have run.
- `--from-source` refuses a Cargo project that is not codenav.
- A trailing slash in `PREFIX` and an unset `HOME` work.

## [0.2.0] - 2026-12-29

Added

- `lognav`: a streaming navigator for JSON, JSONL, text, logcat, `.zip` and `.gz` logs, with the
  commands `map`, `q` and `show`, secret redaction and a 4,096-byte output limit.
- A log benchmark with 12 tasks in `benchmarks/lognav`.

Fixed

- `install.sh` no longer fails on exit with an unbound `tmp_dir`.

## [0.1.0] - 2026-12-29

Added

- `wire`: traces HTTP routes, topics, SQL tables, env keys and DI interfaces across languages.
- `twgrep`: compares sibling features and shows the missing parts.
- `cw`: navigates compiled `.class` and `.jar` files without a JVM.
- Installer with prebuilt, checksum-verified binaries for Linux x86_64 and macOS arm64 and x86_64.
- A benchmark with 20 tasks against other code navigation tools.

[Unreleased]: https://github.com/thititongumpun/codenav/compare/v0.3.0...main
[0.3.0]: https://github.com/thititongumpun/codenav/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/thititongumpun/codenav/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/thititongumpun/codenav/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/thititongumpun/codenav/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/thititongumpun/codenav/tree/v0.1.0
