use crate::engine::is_test_path;
use crate::expr::{
    named_arg, parse_template, re, split_array_or_single, split_commas, strip_outer_call_args, Piece,
    Style, Template,
};
use crate::extract::{fill_route_holes, new_clients, SEVERAL_BASES};
use crate::format::{is_secret, mask_secret_value};
use redact::{is_secret_key, MASK};
use crate::lex::Lexed;
use crate::model::{ContractKind, Lang};
use crate::mounts::{has_mounts, MountTable};
use crate::normalize::relaxed_config_key;
use crate::pyclients::PyClients;
use crate::sql::HOLE;
use crate::walker::{read_text_file, SourceFile};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
    pub file: String,
    pub line: usize,
    pub lang: Lang,
    /// Sets a process environment variable (`.env`, Compose `environment`, Dockerfile `ENV`), so somebody should read it.
    pub sets_env: bool,
}

#[derive(Debug, Clone)]
pub struct ConstEntry {
    pub name: String,
    pub qualified: Option<String>,
    pub value: String,
    pub file: String,
    pub line: usize,
    pub lang: Lang,
    /// Declared inside a function
    is_local: bool,
}

/// A constant built from other names; its value waits until every file is read.
#[derive(Debug, Clone)]
struct PendingConst {
    entry: ConstEntry,
    pieces: Vec<Piece>,
    style: Style,
}

/// Local name -> (name in the module, module path with `/` separators). `*` is the whole module and `default` its
/// default export. A path that starts with `/` counts from the scan root; any other is a tail of the real path.
pub type Imports = HashMap<String, (String, String)>;

/// 1-hop configuration & constant resolution tables built on the fly with zero persistent index.
#[derive(Debug, Default)]
pub struct IndirectionIndex {
    /// Exact config key -> entries (e.g., `app.topics.payment-settled` -> `payments.settled.v1`)
    pub config_by_key: HashMap<String, Vec<ConfigEntry>>,
    /// Relaxed uppercase snake key -> entries (e.g., `APP_TOPICS_PAYMENT_SETTLED`)
    pub config_by_relaxed: HashMap<String, Vec<ConfigEntry>>,
    /// Constant identifier (both short `FOO` and `ClassName.FOO`) -> entries
    pub const_by_name: HashMap<String, Vec<ConstEntry>>,
    /// JPA entity class -> tables named by its `@Table`; empty when the name is not known
    pub entity_tables: HashMap<String, Vec<String>>,
    /// Classes, interfaces, traits, and objects declared in the repo
    pub declared_types: HashSet<String>,
    /// Where every router is mounted, across files
    pub(crate) mounts: MountTable,
    /// File -> local name -> (name in the module, module path)
    imports: HashMap<String, Imports>,
    /// Files that may mount a router
    mount_files: HashSet<String>,
    /// `(file, imported name)` of what may be a router with routes in another file than its own
    route_receivers: Vec<(String, String)>,
    pending_consts: Vec<PendingConst>,
    /// `(entity class, @Table name, schema, file, language)`; expressions until every file is read
    pending_tables: Vec<(String, String, Option<String>, String, Lang)>,
    /// JS/TS file -> HTTP clients it creates; the base URL is an expression until every file is read
    clients: HashMap<String, Vec<(String, String)>>,
    /// Python classes that send requests
    pub(crate) py: PyClients,
    /// Leave `py` empty
    no_py: bool,
}

impl IndirectionIndex {
    /// `kind`: the only kind that is asked for. The name of a setting or an interface is in the source as it stands;
    /// a topic or a table may be a variable, and a client object hides a constant of the same name.
    pub fn build(files: &[SourceFile], kind: Option<ContractKind>) -> Self {
        let no_py = matches!(kind, Some(ContractKind::Env | ContractKind::Di));
        let empty = || IndirectionIndex { no_py, ..Self::default() };
        let eligible: Vec<&SourceFile> = files
            .iter()
            .filter(|sf| !matches!(sf.lang, Lang::Sql | Lang::Json))
            .collect();

        let mut idx = if eligible.len() <= 32 {
            let mut local = empty();
            for sf in eligible {
                if let Some(content) = read_text_file(&sf.abs_path) {
                    local.index_file(sf, &content);
                }
            }
            local
        } else {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get().min(8))
                .unwrap_or(4);
            let chunk_size = eligible.len().div_ceil(threads);
            let partials: Vec<IndirectionIndex> = std::thread::scope(|s| {
                let handles: Vec<_> = eligible
                    .chunks(chunk_size)
                    .map(|chunk| {
                        s.spawn(move || {
                            let mut part = empty();
                            for sf in chunk {
                                if let Some(content) = read_text_file(&sf.abs_path) {
                                    part.index_file(sf, &content);
                                }
                            }
                            part
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_default())
                    .collect()
            });

            let mut merged = Self::default();
            for part in partials {
                merged.merge(part);
            }
            merged
        };

        idx.resolve_pending_consts();
        idx.resolve_tables();
        idx.resolve_clients();
        idx.resolve_py_clients(files);
        let candidates = std::mem::take(&mut idx.mount_files);
        let receivers = std::mem::take(&mut idx.route_receivers);
        if !candidates.is_empty() || !receivers.is_empty() {
            idx.mounts = MountTable::build(files, &candidates, &receivers, &idx);
        }
        idx
    }

    fn merge(&mut self, other: Self) {
        for (k, v) in other.config_by_key {
            self.config_by_key.entry(k).or_default().extend(v);
        }
        for (k, v) in other.config_by_relaxed {
            self.config_by_relaxed.entry(k).or_default().extend(v);
        }
        for (k, v) in other.const_by_name {
            self.const_by_name.entry(k).or_default().extend(v);
        }
        self.declared_types.extend(other.declared_types);
        self.imports.extend(other.imports);
        self.mount_files.extend(other.mount_files);
        self.route_receivers.extend(other.route_receivers);
        self.pending_consts.extend(other.pending_consts);
        self.pending_tables.extend(other.pending_tables);
        self.clients.extend(other.clients);
        self.py.merge(other.py);
    }

    fn index_clients(&mut self, sf: &SourceFile, content: &str) {
        if !re!(r"\b(?:axios|ky|got|ofetch|\$fetch)\.(?:create|extend|defaults)\b").is_match(content) {
            return;
        }
        let lx = Lexed::new(content, sf.lang);
        let mut found = Vec::new();
        for (_, name, base) in new_clients(&lx) {
            let base = base.unwrap_or_default();
            let export = re!(r"\bexport\s+(?:default\s+(\w+)|\{\s*(\w+)\s+as\s+default\s*\})|\bmodule\.exports\s*=\s*(\w+)\s*(?:;|\n|$)");
            let is_default = export
                .captures_iter(&lx.mask)
                .any(|c| c.iter().skip(1).flatten().any(|m| m.as_str() == name));
            if is_default {
                found.push(("default".to_string(), base.clone()));
            }
            found.push((name, base));
        }
        self.clients.insert(sf.display_path.clone(), found);
    }

    fn resolve_clients(&mut self) {
        let mut clients = std::mem::take(&mut self.clients);
        for (file, found) in &mut clients {
            for (_, base) in found.iter_mut().filter(|(_, b)| !b.is_empty()) {
                let lang = Lang::TypeScript;
                let t = parse_template(base, lang).unwrap_or(Template {
                    pieces: vec![Piece::Expr(base.clone())],
                    style: Style::Literal,
                    raw: String::new(),
                });
                *base = self.text_of(&t.pieces, file, lang, |_| false).0;
            }
        }
        self.clients = clients;
    }

    fn resolve_tables(&mut self) {
        for (class, name, schema, file, lang) in std::mem::take(&mut self.pending_tables) {
            let known = |expr: &str| {
                let pieces = parse_template(expr, lang)
                    .map_or_else(|| vec![Piece::Expr(expr.to_string())], |t| t.pieces);
                let (text, is_known) = self.text_of(&pieces, &file, lang, |_| false);
                is_known.then_some(text)
            };
            let table = known(&name).unwrap_or_default();
            let full = match schema.as_deref().and_then(known) {
                Some(s) if !table.is_empty() => format!("{}.{}", s, table),
                _ => table,
            };
            self.entity_tables.entry(class).or_default().push(full);
        }
    }

    /// Base URL of a client that `file` imports under `name`, or that is set for all of `axios`.
    pub fn imported_client(&self, file: &str, name: &str) -> Option<String> {
        if self.clients.is_empty() {
            return None;
        }
        let one = |bases: Vec<&String>| {
            let first = *bases.first()?;
            Some(if bases.iter().all(|b| *b == first) {
                first.clone()
            } else {
                SEVERAL_BASES.to_string()
            })
        };
        if name == "axios" {
            // `axios.defaults.baseURL` in the entry point of the same package
            let shared = |f: &str| f.split('/').zip(file.split('/')).take_while(|(a, b)| a == b).count();
            let found = |(f, c): (&String, &Vec<(String, String)>)| {
                let base = c.iter().find(|(n, _)| n == "axios")?;
                Some((shared(f), base.1.clone()))
            };
            let all: Vec<(usize, String)> = self.clients.iter().filter_map(found).collect();
            let near = all.iter().map(|(n, _)| *n).max()?;
            // Another application of the same repository has its own.
            if near == 0 && file.contains('/') {
                return None;
            }
            return one(all.iter().filter(|(n, _)| *n == near).map(|(_, b)| b).collect());
        }
        let (export, module) = self.imports.get(file)?.get(name)?;
        let bases = self
            .clients
            .iter()
            .filter(|(f, _)| is_module_at(f, module))
            .flat_map(|(_, c)| c.iter().filter(|(n, _)| n == export).map(|(_, b)| b));
        one(bases.collect())
    }

    fn resolve_pending_consts(&mut self) {
        let mut pending = std::mem::take(&mut self.pending_consts);
        // One constant may build on another: go on while something new is known, then accept unknown parts.
        for _ in 0..6 {
            let before = pending.len();
            pending = self.resolve_consts(pending, false);
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        self.resolve_consts(pending, true);
    }

    /// Adds the constants whose parts are all known, or all of them when `last`; returns the others.
    fn resolve_consts(&mut self, pending: Vec<PendingConst>, last: bool) -> Vec<PendingConst> {
        let waiting: HashSet<(String, String)> = pending
            .iter()
            .map(|p| (p.entry.file.clone(), p.entry.name.clone()))
            .collect();
        let mut rest = Vec::new();
        for item in pending {
            // A name of this file that is not known yet must not be looked up elsewhere.
            let not_yet =
                |e: &str| !last && waiting.contains(&(item.entry.file.clone(), e.to_string()));
            let (mut value, is_known) =
                self.text_of(&item.pieces, &item.entry.file, item.entry.lang, not_yet);
            if !is_known && !last {
                rest.push(item);
                continue;
            }
            if value.starts_with('/') || value.contains("://") && !value.starts_with(HOLE) {
                value = fill_route_holes(&value, item.style);
            }
            self.insert_known_const(ConstEntry {
                value,
                ..item.entry
            });
        }
        rest
    }

    /// The text of `pieces`, with a `HOLE` for each unknown one, and whether all are known.
    pub(crate) fn text_of(
        &self,
        pieces: &[Piece],
        file: &str,
        lang: Lang,
        skip: impl Fn(&str) -> bool,
    ) -> (String, bool) {
        let mut value = String::new();
        let mut is_known = true;
        for piece in pieces {
            match piece {
                Piece::Lit(l) => value.push_str(l),
                Piece::Placeholder(p) => value.push_str(&format!("${{{}}}", p)),
                Piece::Expr(e) => {
                    let e = e.trim().trim_start_matches("this.").trim_start_matches("self.");
                    let found = self.lookup_const_scoped(e, file, lang).filter(|_| !skip(e));
                    is_known &= found.is_some();
                    value.push_str(found.map_or(&HOLE.to_string(), |c| &c.value));
                }
            }
        }
        (value, is_known)
    }

    fn insert_known_const(&mut self, entry: ConstEntry) {
        let v = entry.value.as_str();
        // Members of an object are often labels and messages, not contract names.
        let is_text = entry.is_object_member() && (v.len() > 200 || v.contains(char::is_whitespace));
        let is_known = !v.trim_matches([HOLE, '*']).is_empty();
        if is_known && v.len() <= 500 && !v.contains('\n') && !is_text {
            self.insert_const(entry);
        }
    }

    /// `entry` with the value that `rhs` gives it, now or once other files are read. Only text counts.
    fn define_const(&mut self, entry: ConstEntry, rhs: &str) {
        let rhs = rhs.trim().trim_end_matches(';');
        let Some(t) = parse_template(rhs, entry.lang) else {
            return;
        };
        if !t.pieces.iter().any(|p| matches!(p, Piece::Lit(l) if !l.is_empty())) && t.pieces.len() < 2 {
            return;
        }
        self.pending_consts.push(PendingConst {
            entry,
            pieces: t.pieces,
            style: t.style,
        });
    }

    pub fn index_file(&mut self, sf: &SourceFile, content: &str) {
        self.index_types_and_imports(sf, content);
        match sf.lang {
            Lang::Yaml => self.index_yaml(sf, content),
            Lang::Properties => self.index_properties(sf, content),
            Lang::Env => self.index_env(sf, content),
            Lang::Dockerfile => self.index_dockerfile(sf, content),
            Lang::Toml => self.index_toml(sf, content),
            Lang::TypeScript | Lang::JavaScript => {
                self.index_consts(sf, content);
                self.index_js_objects(sf, content);
                self.index_clients(sf, content);
            }
            Lang::Python => {
                self.index_consts(sf, content);
                if !self.no_py {
                    self.py.index_file(&sf.display_path, content);
                }
            }
            Lang::Java | Lang::Kotlin | Lang::Go | Lang::Rust => self.index_consts(sf, content),
            Lang::Sql | Lang::Json => {}
        }
    }

    fn index_types_and_imports(&mut self, sf: &SourceFile, content: &str) {
        let is_code = !matches!(
            sf.lang,
            Lang::Yaml
                | Lang::Properties
                | Lang::Env
                | Lang::Dockerfile
                | Lang::Toml
                | Lang::Sql
                | Lang::Json
        );
        if !is_code {
            return;
        }
        for caps in re!(r"(?m)\b(?:class|interface|object|trait|record|^(?:export\s+|pub\s+)?type)\s+([A-Za-z_]\w*)").captures_iter(content) {
            self.declared_types.insert(caps[1].to_string());
        }

        let mounts = !sf.display_path.ends_with(".d.ts") && has_mounts(content, sf.lang);
        if mounts {
            self.mount_files.insert(sf.display_path.clone());
        }

        let mut imports = Imports::new();
        let at = std::cell::Cell::new(0); // offset of the import
        let mut names = |list: &str, separator: &str, module: &str| {
            for item in list.split(',').map(str::trim).filter(|i| !i.is_empty()) {
                let (name, local) = item.split_once(separator).unwrap_or((item, item));
                if mounts {
                    imports.insert(
                        format!("{}#{}", local.trim(), at.get()),
                        (name.trim().to_string(), module.to_string()),
                    );
                }
                imports.insert(
                    local.trim().to_string(),
                    (name.trim().to_string(), module.to_string()),
                );
            }
        };
        match sf.lang {
            Lang::Python => {
                for caps in re!(r"(?m)^[ \t]*from\s+([\w.]+)\s+import\s+(?:\(([^)]*)\)|([^\n#]+))")
                    .captures_iter(content)
                {
                    at.set(caps.get(1).unwrap().start());
                    let path = caps[1].trim_start_matches('.').replace('.', "/");
                    let module = match caps[1].len() - caps[1].trim_start_matches('.').len() {
                        0 => path,
                        dots => {
                            let dir =
                                (1..dots).fold(parent_dir(&sf.display_path), |d, _| parent_dir(d));
                            [dir, path.as_str()]
                                .iter()
                                .filter(|p| !p.is_empty())
                                .fold(String::new(), |m, p| format!("{}/{}", m, p))
                        }
                    };
                    let module = if module.is_empty() {
                        "/"
                    } else {
                        module.as_str()
                    };
                    names(
                        caps.get(2).or(caps.get(3)).map_or("", |m| m.as_str()),
                        " as ",
                        module,
                    );
                }
                for caps in
                    re!(r"(?m)^[ \t]*import\s+([\w.]+)(?:\s+as\s+(\w+))?").captures_iter(content)
                {
                    let (module, name) = caps[1].rsplit_once('.').unwrap_or(("", &caps[1]));
                    let local = caps.get(2).map_or(&caps[1], |m| m.as_str());
                    at.set(caps.get(1).unwrap().start());
                    if !mounts && !local.contains('.') && caps.get(2).is_none() {
                        continue; // `import os`: the name says it all
                    }
                    names(
                        &format!("{} as {}", name, local),
                        " as ",
                        &module.replace('.', "/"),
                    );
                }
            }
            Lang::TypeScript | Lang::JavaScript => {
                let from = re!(
                    r#"\bimport\s+(?:type\s+)?(?:([A-Za-z0-9_$]+)\s*,?\s*)?(?:\*\s*as\s+([A-Za-z0-9_$]+)|\{([^}]*)\})?\s*from\s*['"]([^'"]+)['"]"#
                );
                let require = re!(
                    r#"\b(?:const|let|var|import)\s+(?:([A-Za-z0-9_$]+)|\{([^}]*)\})\s*=\s*require\s*\(\s*['"]([^'"]+)['"]\s*\)(?:\.([A-Za-z0-9_$]+))?(\s*\()?"#
                );
                for caps in from.captures_iter(content) {
                    let module = resolve_js_module(&sf.display_path, &caps[4]);
                    let whole = |i: usize, name: &str| {
                        caps.get(i)
                            .map_or(String::new(), |m| format!("{} as {}", name, m.as_str()))
                    };
                    names(&whole(1, "default"), " as ", &module);
                    names(&whole(2, "*"), " as ", &module);
                    names(
                        &caps.get(3).map_or("", |m| m.as_str()).replace("type ", ""),
                        " as ",
                        &module,
                    );
                }
                // `require("express").Router()` makes a new value; it does not name an import
                let required = if content.contains("require(") {
                    content
                } else {
                    ""
                };
                for caps in require
                    .captures_iter(required)
                    .filter(|c| c.get(5).is_none())
                {
                    at.set(caps.get(0).unwrap().start());
                    let module = resolve_js_module(&sf.display_path, &caps[3]);
                    let name = caps.get(4).map_or("*", |m| m.as_str());
                    names(
                        &caps
                            .get(1)
                            .map_or(String::new(), |m| format!("{} as {}", name, m.as_str())),
                        " as ",
                        &module,
                    );
                    names(caps.get(2).map_or("", |m| m.as_str()), ":", &module);
                }
            }
            Lang::Java | Lang::Kotlin => {
                for caps in
                    re!(r"(?m)^\s*import\s+(static\s+)?([\w.]+)\.(\w+)").captures_iter(content)
                {
                    let owner = caps[2].replace('.', "/");
                    let module = if caps.get(1).is_some() {
                        owner
                    } else {
                        format!("{}/{}", owner, &caps[3])
                    };
                    names(&caps[3], " as ", &module);
                }
                for caps in re!(r"(?s)@Table\s*\((.*?)\bclass\s+(\w+)").captures_iter(content) {
                    let args = split_commas(strip_outer_call_args(&caps[1]));
                    let arg = |n| named_arg(&args, n).map(str::to_string);
                    if let Some(table) = arg("name") {
                        self.pending_tables.push((
                            caps[2].to_string(),
                            table,
                            arg("schema"),
                            sf.display_path.clone(),
                            sf.lang,
                        ));
                    }
                }
            }
            _ => {}
        }
        let receiver = match sf.lang {
            _ if imports.is_empty() => None,
            Lang::Python => Some(re!(r"(?m)^[ \t]*(?:@(\w+)\.\w+|(\w+)\.(?:add_\w+|register))\s*\(")),
            Lang::TypeScript | Lang::JavaScript => Some(re!(
                r#"(?m)^[ \t]*([\w$]+)\s*\.(?:route\s*\(|(?:get|post|put|delete|patch|all|head|options)\s*\(\s*(?:'[^'\n]*'|"[^"\n]*"|`[^`\n]*`)\s*,)"#
            )),
            _ => None,
        };
        let mut receivers: Vec<&str> = receiver
            .into_iter()
            .flat_map(|re| re.captures_iter(content))
            .filter_map(|c| Some(c.get(1).or(c.get(2))?.as_str()))
            .filter(|name| {
                // An import from a package is no router of this project.
                let module = imports.get(*name).map_or("", |(_, module)| module.as_str());
                sf.lang == Lang::Python && imports.contains_key(*name) || module.contains('/')
            })
            .collect();
        receivers.sort_unstable();
        receivers.dedup();
        let file = &sf.display_path;
        self.route_receivers.extend(receivers.iter().map(|r| (file.clone(), r.to_string())));
        if !imports.is_empty() {
            self.imports.insert(sf.display_path.clone(), imports);
        }
    }

    /// The value of a setting as it may be shown. In a file such as `.env` any name can be secret.
    pub fn shown_value(&self, entry: &ConfigEntry) -> String {
        if redact::is_secret_file(&entry.file) {
            return redact::secret_source_value(&entry.value).into_owned();
        }
        mask_secret_value(&entry.key, &entry.value)
    }

    fn insert_config(&mut self, entry: ConfigEntry) {
        let relaxed = relaxed_config_key(&entry.key);
        self.config_by_key
            .entry(entry.key.clone())
            .or_default()
            .push(entry.clone());
        self.config_by_relaxed
            .entry(relaxed)
            .or_default()
            .push(entry);
    }

    fn insert_const(&mut self, entry: ConstEntry) {
        if let Some(ref q) = entry.qualified {
            self.const_by_name
                .entry(q.clone())
                .or_default()
                .push(entry.clone());
        }
        self.const_by_name
            .entry(entry.name.clone())
            .or_default()
            .push(entry);
    }

    /// Resolve a `${key}` or `${key:default}` placeholder, or a string containing `${...}` segments.
    /// Normalizes Kotlin-escaped `\${...}` placeholders before matching.
    /// Returns `Some((resolved_string, via_description))` if at least one placeholder was resolved.
    /// `file` is the caller: its own module's settings come first.
    pub fn resolve_placeholder(&self, input: &str, file: &str) -> Option<(String, String)> {
        self.resolve_placeholder_within(input, file, 4)
    }

    fn resolve_placeholder_within(
        &self,
        input: &str,
        file: &str,
        depth: usize,
    ) -> Option<(String, String)> {
        static RE_PH: OnceLock<Regex> = OnceLock::new();
        let re = RE_PH.get_or_init(|| Regex::new(r"\$\{((?:[^${}]|\$\{[^{}]*\})+)\}").unwrap());

        let normalized_input = if input.contains(r"\${") {
            std::borrow::Cow::Owned(input.replace(r"\${", "${"))
        } else {
            std::borrow::Cow::Borrowed(input)
        };

        if !re.is_match(&normalized_input) {
            return None;
        }

        let nested = |value: &str| match value.contains("${") && depth > 0 {
            true => self
                .resolve_placeholder_within(value, file, depth - 1)
                .map_or(value.to_string(), |(v, _)| v),
            false => value.to_string(),
        };
        let mut any_resolved = false;
        let mut vias = Vec::new();
        let resolved = re
            .replace_all(&normalized_input, |caps: &regex::Captures| {
                let inner = caps.get(1).unwrap().as_str().trim();
                let (key, default_val) = match inner.split_once(':') {
                    Some((k, d)) => (k.trim(), Some(d.trim())),
                    None => (inner, None),
                };
                if is_secret_key(key) {
                    return caps[0].to_string(); // never a contract name
                }
                if self.has_config(key) {
                    let Some(entry) = self.lookup_config(key, file) else {
                        return caps[0].to_string(); // several values, none closer than the others
                    };
                    any_resolved = true;
                    vias.push(format!("${{{}}} ({}:{})", key, entry.file, entry.line));
                    // A setting may itself read the environment: `topic: ${TOPIC:lamps.created}`
                    nested(&entry.value)
                } else if let Some(def) = default_val {
                    any_resolved = true;
                    vias.push(format!("${{{}}} (default)", key));
                    nested(def)
                } else {
                    caps.get(0).unwrap().as_str().to_string()
                }
            })
            .to_string();

        if any_resolved {
            Some((resolved, vias.join(", ")))
        } else {
            None
        }
    }

    fn has_config(&self, key: &str) -> bool {
        self.config_by_relaxed
            .contains_key(&relaxed_config_key(key))
    }

    /// The definition of `key` that `file` sees, relaxed spelling included.
    pub fn lookup_config(&self, key: &str, file: &str) -> Option<&ConfigEntry> {
        if self.config_by_key.contains_key(key) {
            return self.lookup_config_exact(key, file);
        }
        closest_config(self.config_by_relaxed.get(&relaxed_config_key(key))?, file)
    }

    pub fn lookup_config_exact(&self, key: &str, file: &str) -> Option<&ConfigEntry> {
        closest_config(self.config_by_key.get(key)?, file)
    }

    pub fn lookup_const(&self, expr: &str) -> Option<&ConstEntry> {
        let trimmed = expr.trim();
        if let Some(entries) = self.const_by_name.get(trimmed) {
            if trimmed.contains('.') || trimmed.contains("::") || is_upper_snake_const(trimmed) {
                return entries.first();
            }
        }
        if let Some((prefix, last)) = trimmed
            .rsplit_once('.')
            .or_else(|| trimmed.rsplit_once("::"))
        {
            let prefix_leaf = prefix.rsplit(['.', ':']).next().unwrap_or(prefix).trim();
            if !last.is_empty() && !prefix_leaf.is_empty() {
                if let Some(entries) = self.const_by_name.get(last) {
                    if let Some(matched) = entries.iter().find(|e| {
                        e.qualified
                            .as_deref()
                            .map(|q| q.eq_ignore_ascii_case(trimmed))
                            .unwrap_or(false)
                            || std::path::Path::new(&e.file)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .map(|stem| stem.eq_ignore_ascii_case(prefix_leaf))
                                .unwrap_or(false)
                    }) {
                        return Some(matched);
                    }
                }
            }
        }
        None
    }

    /// Scoped constant lookup:
    /// 1. Same-file constant first (allows local bare identifiers).
    /// 2. Same-language family & same directory next.
    /// 3. Same-language family across directories ONLY for qualified (`Foo.BAR`) or `UPPER_SNAKE_CASE` constants.
    ///    Never resolves bare lowercase/camelCase variable names (like `url` or `message`) across unrelated files/languages.
    pub fn lookup_const_scoped(
        &self,
        expr: &str,
        caller_file: &str,
        caller_lang: Lang,
    ) -> Option<&ConstEntry> {
        let trimmed = expr.trim();
        if trimmed.is_empty() {
            return None;
        }
        let caller_dir = parent_dir(caller_file);
        let is_qualified = trimmed.contains('.') || trimmed.contains("::");

        if let Some(entries) = self.const_by_name.get(trimmed) {
            // 1. Same file always wins
            let mut same_file = entries.iter().filter(|e| e.file == caller_file).peekable();
            if same_file.peek().is_some() {
                return only_value(same_file);
            }
        }
        if let Some(found) = self.lookup_imported(trimmed, caller_file, caller_lang) {
            return Some(found);
        }
        if let Some(entries) = self.const_by_name.get(trimmed) {
            // Bare identifier across files:
            // Never resolve generic lowercase/camelCase variable names like `url` or `message` across files!
            let crosses_dirs = is_qualified || is_upper_snake_const(trimmed);
            if crosses_dirs || is_pascal_exported_const(trimmed, caller_lang) {
                // `options.url` elsewhere says nothing about this file's `options`.
                let family = || {
                    entries
                        .iter()
                        .filter(|e| e.is_visible(caller_file, caller_lang) && !e.is_object_member())
                };
                let same_dir = family().filter(|e| parent_dir(&e.file) == caller_dir);
                if same_dir.clone().next().is_some() {
                    return only_value(same_dir);
                }
                if crosses_dirs {
                    if let Some(m) = only_value(family()) {
                        return Some(m);
                    }
                }
            }
            if !is_qualified {
                return None;
            }
        }

        // Qualified fallback after `.` or `::` (e.g., `facebook.GRAPH_BASE` -> `GRAPH_BASE` in `facebook.py`),
        // restricted to same language family and matching file stem or qualified container.
        if let Some((prefix, last)) = trimmed
            .rsplit_once('.')
            .or_else(|| trimmed.rsplit_once("::"))
        {
            let prefix_leaf = prefix.rsplit(['.', ':']).next().unwrap_or(prefix).trim();
            if !last.is_empty() && !prefix_leaf.is_empty() {
                if let Some(entries) = self.const_by_name.get(last) {
                    let matches_container = |e: &&ConstEntry| {
                        e.is_visible(caller_file, caller_lang)
                            && (e
                                .qualified
                                .as_deref()
                                .map(|q| q.eq_ignore_ascii_case(trimmed))
                                .unwrap_or(false)
                                || std::path::Path::new(&e.file)
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .map(|stem| stem.eq_ignore_ascii_case(prefix_leaf))
                                    .unwrap_or(false))
                    };
                    if let Some(m) = entries
                        .iter()
                        .find(|e| e.file == caller_file && matches_container(e))
                    {
                        return Some(m);
                    }
                    let same_dir = |e: &&ConstEntry| parent_dir(&e.file) == caller_dir;
                    if entries
                        .iter()
                        .filter(same_dir)
                        .any(|e| matches_container(&e))
                    {
                        return only_value(
                            entries.iter().filter(same_dir).filter(matches_container),
                        );
                    }
                    return only_value(entries.iter().filter(matches_container));
                }
            }
        }
        None
    }

    /// Follow the caller's own import: `from b import TOPIC`, `import { TOPIC } from "./b"`, `import com.a.Topics`.
    fn lookup_imported(
        &self,
        expr: &str,
        caller_file: &str,
        caller_lang: Lang,
    ) -> Option<&ConstEntry> {
        let imports = self.imports.get(caller_file)?;
        // An object: `Topics.CREATED`, `T.CREATED` for `Topics as T`, `topics.Topics.CREATED` for a whole module
        if let Some(((name, module), local, rest)) = expr
            .split_once('.')
            .and_then(|(l, rest)| Some((imports.get(l)?, l, rest)))
        {
            let key = match name.as_str() {
                "*" => rest.to_string(),
                "default" => format!("{}.{}", local, rest),
                _ => format!("{}.{}", name, rest),
            };
            let of_module = |e: &&ConstEntry| {
                e.is_object_member()
                    && e.is_visible(caller_file, caller_lang)
                    && is_module_at(&e.file, module)
            };
            let find = |key: &str| only_value(self.const_by_name.get(key)?.iter().filter(of_module));
            // `module.exports = { CREATED: "..." }`
            let is_whole = matches!(name.as_str(), "*" | "default");
            let member = || find(&format!("default.{}", rest)).filter(|_| is_whole);
            if let Some(found) = find(&key).or_else(member) {
                return Some(found);
            }
        }
        let (owner, member) = match expr.rsplit_once('.') {
            Some((o, m)) => (o.rsplit('.').next().unwrap_or(o), Some(m)),
            None => (expr, None),
        };
        let (name, module) = imports.get(owner)?;
        let name = if name == "default" || name == "*" {
            owner
        } else {
            name.as_str()
        };
        // `from pkg import topics` then `topics.CREATED`: the imported name is itself the module
        let as_module = join_module(module, name);
        let in_module = |e: &&ConstEntry| {
            e.is_visible(caller_file, caller_lang)
                && (is_module_at(&e.file, module)
                    || member.is_some() && is_module_at(&e.file, &as_module))
        };
        let find = |key: &str| only_value(self.const_by_name.get(key)?.iter().filter(in_module));
        // `const { CREATED } = require("./topics")`
        find(member.unwrap_or(name)).or_else(|| {
            let is_js = matches!(caller_lang, Lang::TypeScript | Lang::JavaScript);
            find(&format!("default.{}", name)).filter(|_| is_js && member.is_none())
        })
    }

    /// `name`, or `name#57` when `file` imports the name from several modules and the import at 57 is the one that
    /// holds at `at`. `block_end` gives the end of the block around an offset.
    pub fn import_at(
        &self,
        file: &str,
        name: &str,
        at: usize,
        block_end: impl Fn(usize) -> usize,
    ) -> String {
        let local = name.split(['.', '(']).next().unwrap_or(name);
        let found = self.imports.get(file).and_then(|imports| {
            let last = imports.get(local)?;
            let places = imports.iter().filter_map(|(k, v)| {
                let from: usize = k.strip_prefix(local)?.strip_prefix('#')?.parse().ok()?;
                Some((from, v))
            });
            if places.clone().all(|(_, v)| v == last) {
                return None;
            }
            let (from, import) = places
                .filter(|(from, _)| *from <= at && at < block_end(*from))
                .max_by_key(|(from, _)| *from)?;
            (import != last).then(|| format!("{}#{}{}", local, from, &name[local.len()..]))
        });
        found.unwrap_or_else(|| name.to_string())
    }

    pub fn imports_of(&self, file: &str) -> Option<&Imports> {
        self.imports.get(file)
    }

    /// Find config keys and constant names whose values relate to the user's trace query
    /// (for Stage 1 reverse-indirection prefiltering!).
    pub fn reverse_lookup_needles(&self, query: &str) -> Vec<String> {
        use crate::normalize::{normalize_route, route_domain_segments, routes_match};

        let mut needles = Vec::new();
        let q_lower = query.to_ascii_lowercase();
        let q_is_route = query.starts_with('/');

        let value_matches = |val: &str| -> bool {
            // `HOLE/lamps/HOLE`: what is known of the value still finds its users
            let known = val.replace(HOLE, "*");
            let val = match known.find('/') {
                Some(p) if known.starts_with('*') => &known[p..],
                _ => known.as_str(),
            };
            let v_lower = val.to_ascii_lowercase();
            if v_lower == q_lower
                || (!v_lower.is_empty() && q_lower.contains(&v_lower) && v_lower.len() >= 3)
                || (!q_lower.is_empty() && v_lower.contains(&q_lower) && q_lower.len() >= 3)
            {
                return true;
            }
            if q_is_route
                && (val.starts_with('/')
                    || val.starts_with("http://")
                    || val.starts_with("https://"))
            {
                let norm_v = normalize_route(val);
                let is_prefix = norm_v != "/"
                    && !route_domain_segments(&norm_v).is_empty()
                    && query.starts_with(&format!("{}/", norm_v));
                if routes_match(query, &norm_v) || is_prefix {
                    return true;
                }
            }
            false
        };

        for (key, entries) in &self.config_by_key {
            if entries.iter().any(|e| value_matches(&e.value)) {
                needles.push(key.clone());
                let relaxed = relaxed_config_key(key);
                if relaxed != *key {
                    needles.push(relaxed);
                }
            }
        }

        for (name, entries) in &self.const_by_name {
            if entries.iter().any(|e| value_matches(&e.value)) {
                needles.push(name.clone());
                // `Topics.CREATED` may be written `T.CREATED`.
                if let Some((_, member)) = name
                    .rsplit_once('.')
                    .filter(|_| entries[0].is_object_member())
                {
                    needles.push(format!(".{}", member));
                    if name.starts_with("default.") {
                        needles.push(member.to_string());
                    }
                }
            }
        }

        needles.sort();
        needles.dedup();
        needles
    }

    /// Line-aware YAML flattener (Spring `application*.yml`, Compose, Kubernetes, GitHub Actions).
    /// Keys that become environment variables keep their bare name; all other keys get their full path.
    fn index_yaml(&mut self, sf: &SourceFile, content: &str) {
        let is_compose = is_compose_path(&sf.display_path);
        let is_workflow = sf.display_path.contains(".github/workflows/");
        let lines: Vec<&str> = content.lines().collect();
        let indent_of = |l: &str| l.len() - l.trim_start_matches(' ').len();
        let entry = |key: &str, value: &str, line: usize, sets_env: bool| ConfigEntry {
            key: key.trim_matches(['"', '\'']).to_string(),
            value: value.trim_matches(['"', '\'']).to_string(),
            file: sf.display_path.clone(),
            line,
            lang: Lang::Yaml,
            sets_env,
        };
        // `kind:` of the YAML document that starts at `from`
        let kind_from = |from: usize| {
            lines[from..]
                .iter()
                .take_while(|l| l.trim_end() != "---")
                .filter(|l| l.starts_with(['k', '"', '\'']))
                .find_map(|l| kind_of(l))
                .unwrap_or("")
        };
        // Column of the key on a line, after `- `
        let column = |l: &str| l.len() - l.trim_start_matches(' ').trim_start_matches("- ").trim_start().len();
        // Does a key beside the one on line `at`, in the same mapping or list item, satisfy `test`?
        let has_sibling = |at: usize, test: &dyn Fn(&str) -> bool| {
            let own = column(lines[at]);
            let is_blank = |l: &str| l.trim().is_empty() || l.trim_start().starts_with('#');
            let inside = |l: &&&str| is_blank(l) || column(l) >= own && l.trim_end() != "---";
            let is_item = |l: &str| indent_of(l) < own && column(l) == own;
            let head = lines[..=at].iter().rev().take_while(inside);
            let first = head.clone().position(|l| is_item(l)).map_or(usize::MAX, |p| p + 1);
            let tail = lines[at + 1..].iter().take_while(inside).take_while(|l| !is_item(l));
            head.take(first)
                .chain(tail)
                .any(|l| column(l) == own && test(l.trim_start_matches([' ', '-'])))
        };
        let is_secret_data = |at: usize| has_sibling(at, &|l| kind_of(l) == Some("Secret"));
        // `value: x` or `default: x` beside `name: db_password`
        let is_named_secret = |at: usize| {
            has_sibling(at, &|l| {
                split_yaml_kv(l).is_some_and(|(k, v)| {
                    redact::is_name_field(k.trim().trim_matches(['"', '\'']))
                        && is_secret_key(strip_yaml_comment(v).trim().trim_matches(['"', '\'']))
                })
            })
        };
        let mut kind = kind_from(0);

        let mut stack: Vec<(usize, String)> = Vec::new();
        let mut env_block: Option<usize> = None; // indentation of the key that opened it
        let mut env_item: Option<usize> = None; // indentation of the last `- ...` in that block
        let mut scalar: Option<usize> = None; // inside `key: |`
        let mut secret: Option<usize> = None; // column of `data:` of a Secret
        for (idx, raw_line) in lines.iter().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            let indent = indent_of(raw_line);
            if trimmed.is_empty() || scalar.is_some_and(|i| indent > i) {
                continue;
            }
            scalar = None;
            if trimmed == "---" {
                kind = kind_from(idx + 1);
                stack.clear();
                env_block = None;
                continue;
            }
            if trimmed.starts_with('#') || trimmed == "..." {
                continue;
            }
            let is_item = trimmed == "-" || trimmed.starts_with("- ");
            if secret.is_some_and(|c| indent <= c) {
                secret = None;
            }
            // Whatever its keys look like
            if re!(r#"^(?:- +)?["']?(?:data|stringData)["']?\s*:"#).is_match(trimmed)
                && secret.is_none()
                && is_secret_data(idx)
            {
                secret = Some(column(raw_line));
            }
            if env_block.is_some_and(|i| indent < i || indent == i && !is_item) {
                env_block = None;
            }
            if env_block.is_none() {
                env_item = None;
            } else if !is_item && env_item.is_some_and(|i| indent > i) {
                continue; // `value:` or `valueFrom:` of `- name: KEY`
            }

            let (trimmed, indent) = if is_item {
                let item = trimmed[1..].trim_start();
                if env_block.is_some() {
                    env_item = Some(indent);
                    let item = strip_yaml_comment(item).trim_matches(['"', '\'']);
                    if item.starts_with('{') {
                        // `- {name: KEY, value: x}`
                        let props = split_array_or_single(item);
                        if let Some(name) = named_arg(&props, "name") {
                            let value = named_arg(&props, "value").unwrap_or("");
                            self.insert_config(entry(name, value, line_no, false));
                        }
                    } else if let Some(name) = item.strip_prefix("name:") {
                        // Kubernetes: `- name: KEY` with `value:` on a following line
                        let value = lines[idx + 1..]
                            .iter()
                            .take_while(|l| indent_of(l) > indent)
                            .find_map(|l| l.trim().strip_prefix("value:"))
                            .map_or("", |v| strip_yaml_comment(v).trim());
                        self.insert_config(entry(name.trim(), value, line_no, false));
                    } else if is_compose {
                        // `- KEY=VALUE`, or `- KEY` passed through from the host
                        let (key, value) = item.split_once('=').unwrap_or((item, ""));
                        if !key.trim().is_empty() {
                            self.insert_config(entry(key.trim(), value.trim(), line_no, true));
                        }
                    }
                    continue;
                }
                match split_yaml_kv(item) {
                    Some(("env", v)) if v.trim().is_empty() => (item, indent + 2),
                    _ => {
                        let opens_scalar = split_yaml_kv(item)
                            .is_some_and(|(_, v)| is_block_scalar(strip_yaml_comment(v).trim()));
                        // The keys beside `- run: |` stand deeper than its dash
                        scalar = opens_scalar.then(|| column(raw_line));
                        continue;
                    }
                }
            } else {
                (trimmed, indent)
            };

            while stack.last().is_some_and(|(top, _)| *top >= indent) {
                stack.pop();
            }
            let Some((raw_key, raw_val)) = split_yaml_kv(trimmed) else {
                continue;
            };
            let key = raw_key.trim().trim_matches(['"', '\'']);
            let value = strip_yaml_comment(raw_val).trim();
            // `environment: &defaults`
            let anchor = re!(r"^&[\w.-]+\s*").find(value).map_or(0, |m| m.end());
            let value = &value[anchor..];
            let opens_env = is_compose && key == "environment"
                || key == "env"
                || indent == 0
                    && matches!(kind, "ConfigMap" | "Secret")
                    && matches!(key, "data" | "stringData");
            if opens_env && value.is_empty() {
                env_block = Some(indent);
                stack.push((indent, key.to_string()));
                continue;
            }
            if opens_env && value.starts_with(['{', '[']) {
                // `environment: { A: 1, B: two }`, `environment: ["A=1"]`
                for item in split_array_or_single(value) {
                    let item = item.trim_matches(['"', '\'']);
                    if let Some((k, v)) = split_yaml_kv(item).or_else(|| item.split_once('=')) {
                        let v = if secret.is_some() { MASK } else { v };
                        self.insert_config(entry(k.trim(), v.trim(), line_no, is_compose));
                    }
                }
                continue;
            }
            let is_name = key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            let is_upper = is_name && !key.bytes().any(|b| b.is_ascii_lowercase());
            let is_env_key = env_block.is_some()
                && is_name
                && (is_upper || is_compose || is_workflow || !kind.is_empty());
            if is_block_scalar(value) {
                scalar = Some(indent);
            }
            let in_secret = secret.is_some();
            if is_env_key {
                let shown = match value {
                    _ if in_secret => MASK,
                    v if is_block_scalar(v) => "",
                    v => v,
                };
                self.insert_config(entry(key, shown, line_no, is_compose));
            } else if value.is_empty() {
                stack.push((indent, key.to_string()));
            } else if scalar.is_none() {
                let mut full_key: String = stack
                    .iter()
                    .flat_map(|(_, seg)| [seg.as_str(), "."])
                    .collect();
                full_key.push_str(key);
                let hide = in_secret || redact::is_value_field(key) && is_named_secret(idx);
                let shown = if hide { MASK } else { value };
                self.insert_config(entry(&full_key, shown, line_no, false));
            }
        }
    }

    fn index_properties(&mut self, sf: &SourceFile, content: &str) {
        for (idx, raw_line) in content.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                if !key.is_empty() {
                    self.insert_config(ConfigEntry {
                        key,
                        value: val,
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: Lang::Properties,
                        sets_env: false,
                    });
                }
            }
        }
    }

    fn index_env(&mut self, sf: &SourceFile, content: &str) {
        for (idx, raw_line) in content.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let body = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
            if let Some((k, v)) = body.split_once('=') {
                let key = k.trim().to_string();
                let val = strip_yaml_comment(v.trim())
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
                if !key.is_empty() {
                    self.insert_config(ConfigEntry {
                        key,
                        value: val,
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: Lang::Env,
                        sets_env: true,
                    });
                }
            }
        }
    }

    /// `ENV A=1 B="x y" \` with continuation lines, `ENV A some value`, and `ARG A=1`.
    fn index_dockerfile(&mut self, sf: &SourceFile, content: &str) {
        let mut instruction: Option<String> = None; // of a line that continues
        for (idx, raw_line) in content.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (word, rest) = match instruction.take() {
                Some(w) => (w, trimmed),
                None => {
                    let (w, rest) = trimmed
                        .split_once(char::is_whitespace)
                        .unwrap_or((trimmed, ""));
                    (w.to_ascii_uppercase(), rest.trim())
                }
            };
            let body = rest.strip_suffix('\\').unwrap_or(rest).trim();
            let sets_env = word == "ENV";
            if sets_env || word == "ARG" {
                let pairs =
                    re!(r#"(?:^|\s)([A-Za-z_]\w*)=("(?:[^"\\]|\\.)*"|'[^']*'|(?:[^\s\\]|\\.)*)"#);
                let mut found: Vec<(String, String)> = pairs
                    .captures_iter(body)
                    .map(|c| (c[1].to_string(), c[2].to_string()))
                    .collect();
                if let Some(caps) = re!(r"^([A-Za-z_]\w*)\s+(.+)$")
                    .captures(body)
                    .filter(|_| sets_env)
                {
                    found = vec![(caps[1].to_string(), caps[2].to_string())];
                }
                for (key, value) in found {
                    self.insert_config(ConfigEntry {
                        key,
                        value: value.trim_matches(['"', '\'']).to_string(),
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: Lang::Dockerfile,
                        sets_env,
                    });
                }
            }
            if rest.ends_with('\\') {
                instruction = Some(word);
            }
        }
    }

    fn index_toml(&mut self, sf: &SourceFile, content: &str) {
        let lower = sf.display_path.to_ascii_lowercase();
        if lower.ends_with("cargo.toml") || lower.ends_with("pyproject.toml") {
            return;
        }
        let mut section = String::new();
        for (idx, raw_line) in content.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed
                    .trim_matches(|c| c == '[' || c == ']')
                    .trim()
                    .to_string();
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key_part = k.trim().trim_matches('"');
                let val = strip_yaml_comment(v.trim())
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
                let full_key = if section.is_empty() {
                    key_part.to_string()
                } else {
                    format!("{}.{}", section, key_part)
                };
                self.insert_config(ConfigEntry {
                    key: full_key,
                    value: val,
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: Lang::Toml,
                    sets_env: false,
                });
            }
        }
    }

    /// Constants that hold text, wherever other code can name them: not locals of a function, and not commented out.
    fn index_consts(&mut self, sf: &SourceFile, content: &str) {
        const TEXT: &str = r#"[ \t]*(?:\(*[ \t]*(?:[rfbuRFBU]{0,2}["'`]|[\w.$]+\s*\+|String\.format\(|fmt\.Sprintf\()|\r?$)"#;
        let head = match sf.lang {
            Lang::Java => re!(format!(
                r"(?m)\b(?:final\s+String\s+(\w+)|String\s+([A-Z][A-Z0-9_]*))\s*={}",
                TEXT
            )),
            Lang::Kotlin => re!(format!(r"(?m)\bval\s+(\w+)(?:\s*:\s*String)?\s*={}", TEXT)),
            Lang::Python => re!(format!(
                r"(?m)^[ \t]*([A-Z][A-Z0-9_]+)\s*(?::[^=\n]*)?={}",
                TEXT
            )),
            Lang::Go => re!(format!(
                r"(?m)^(?:(?:[ \t]*const|var)\s+|[ \t]+)(\w+)(?:[ \t]+\w+)?[ \t]*={}",
                TEXT
            )),
            Lang::Rust => re!(format!(
                r"(?m)\b(?:const|static)\s+(\w+)\s*:\s*&(?:'static\s+)?str\s*={}",
                TEXT
            )),
            _ => re!(format!(
                r"(?m)(?:^(?:export\s+)?const\s+([\w$]+)|\bconst\s+([A-Z][A-Z0-9_]+))(?:\s*:\s*string)?\s*={}",
                TEXT
            )),
        };
        if !head.is_match(content) {
            return;
        }
        let lx = Lexed::new(content, sf.lang);
        let mask = lx.mask.as_bytes();
        let mut open: Vec<usize> = Vec::new(); // offsets of the brackets around `at`
        let mut at = 0;
        for caps in head.captures_iter(&lx.code) {
            let Some(name) = caps.get(1).or(caps.get(2)) else {
                continue;
            };
            for (i, c) in mask.iter().enumerate().take(name.start()).skip(at) {
                match c {
                    b'(' | b'[' | b'{' => open.push(i),
                    b')' | b']' | b'}' => {
                        open.pop();
                    }
                    _ => {}
                }
            }
            at = name.start();
            let outer = open.last().map(|&i| mask[i]);
            // Text before the innermost `{`, back to the end of the previous declaration
            let header = |i: usize| {
                let from = lx.mask[..i].rfind(['{', '}', ';']).map_or(0, |p| p + 1);
                re!(r"\b(?:class|interface|enum|record|object)\b(?:\s+(\w+))?").captures(&lx.mask[from..i])
            };
            let is_shared = match sf.lang {
                Lang::Java => outer == Some(b'{') && header(open[open.len() - 1]).is_some(),
                Lang::Kotlin => {
                    outer.is_none() || outer == Some(b'{') && header(open[open.len() - 1]).is_some()
                }
                Lang::Python => outer.is_none(),
                Lang::Go => match open.as_slice() {
                    _ if caps[0].trim_start().starts_with("const ") => true,
                    [p] => {
                        re!(r"(?m)^(?:const|var)\s*$").is_match(lx.mask[..*p].rsplit('\n').next().unwrap_or(""))
                    }
                    _ => false,
                },
                _ => true,
            };
            if !is_shared || lx.in_string(name.start()) {
                continue;
            }
            let class = match sf.lang {
                Lang::Java | Lang::Kotlin => open
                    .iter()
                    .rev()
                    .find_map(|&i| header(i)?.get(1))
                    .map(|c| c.as_str()),
                _ => None,
            };
            let eq = name.end() + lx.mask[name.end()..].find('=').map_or(0, |p| p + 1);
            let entry = ConstEntry {
                name: name.as_str().to_string(),
                qualified: class.map(|c| format!("{}.{}", c, name.as_str())),
                value: String::new(),
                file: sf.display_path.clone(),
                line: lx.line_of(name.start()),
                lang: sf.lang,
                is_local: sf.lang == Lang::Go && outer == Some(b'{'),
            };
            self.define_const(entry, lx.rhs(eq));
        }
    }

    fn index_js_objects(&mut self, sf: &SourceFile, content: &str) {
        // `const Topics = { CREATED: "order.created" } as const`, `Object.freeze({...})`
        let mut offset = 0;
        for (idx, line) in content.split_inclusive('\n').enumerate() {
            let start = offset;
            offset += line.len();
            if !["const ", "export const ", "module.exports", "export default"].iter().any(|s| line.starts_with(s)) {
                continue;
            }
            let Some(caps) = re!(r"^(?:(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=]+)?=|module\.exports\s*=|export\s+default\b)\s*(?:Object\.freeze\(\s*)?\{").captures(line) else {
                continue;
            };
            let open = start + caps.get(0).unwrap().end() - 1;
            // A module-level object ends on its own line or at the next `}` in the first column.
            let body = &content[open..];
            let first_line = body.find('\n').unwrap_or(body.len());
            let end = if body[..first_line].contains('}') {
                first_line
            } else {
                body.find("\n}").map_or(first_line, |e| e + 2)
            };
            if end > 20_000 || !body[..end].contains(['"', '\'', '`']) {
                continue;
            }
            let lx = Lexed::new(&body[..end], sf.lang);
            self.index_object(sf, &lx, 1, caps.get(1).map_or("default", |m| m.as_str()), idx);
        }
    }

    /// String members of the object literal whose content starts at `from`.
    fn index_object(
        &mut self,
        sf: &SourceFile,
        lx: &Lexed,
        from: usize,
        owner: &str,
        first_line: usize,
    ) {
        let mask = lx.mask.as_bytes();
        let (mut depth, mut start, mut i) = (0usize, from, from);
        while i <= mask.len() {
            let c = mask.get(i).copied().unwrap_or(b'}');
            match c {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth > 0 => depth -= 1,
                b',' | b'}' if depth == 0 => {
                    if let Some(p) =
                        re!(r#"^\s*['"]?([\w$]+)['"]?\s*:\s*"#).captures(&lx.code[start..i])
                    {
                        let at = start + p.get(0).unwrap().end();
                        let name = format!("{}.{}", owner, &p[1]);
                        if mask.get(at) == Some(&b'{') {
                            self.index_object(sf, lx, at + 1, &name, first_line);
                        } else {
                            let entry = ConstEntry {
                                name,
                                qualified: None,
                                value: String::new(),
                                file: sf.display_path.clone(),
                                line: first_line + lx.line_of(at),
                                lang: sf.lang,
                                is_local: false,
                            };
                            self.define_const(entry, &lx.code[at..i]);
                        }
                    }
                    start = i + 1;
                    if c == b'}' {
                        return;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

impl ConstEntry {
    /// `Topics.CREATED` of a JS object: only its own file and files that import it may use the name.
    fn is_object_member(&self) -> bool {
        self.name.contains('.')
    }

    fn is_visible(&self, file: &str, lang: Lang) -> bool {
        same_lang_family(self.lang, lang) && (!self.is_local || self.file == file)
    }
}

/// Marks `@/routes` and `~/routes`: a path alias inside the project, not a package name.
pub const ALIAS: &str = "@/";

/// Module path of a JS/TS specifier seen from `file`, without its extension.
pub fn resolve_js_module(file: &str, spec: &str) -> String {
    let ext = re!(r"\.(?:[cm]?[jt]s|[jt]sx)$");
    let spec = ext.replace(spec, "");
    if !spec.starts_with('.') {
        return match spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
            Some(path) => match path.strip_suffix("/index") {
                Some(dir) => format!("{}{}/", ALIAS, dir),
                None => format!("{}{}", ALIAS, path),
            },
            None => spec.trim_start_matches(['/', '@', '~']).to_string(),
        };
    }
    let mut parts: Vec<&str> = parent_dir(file)
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    // `./lamps/`, `..` and `./lamps/index` mean the directory, never `lamps.js`
    let mut slash = if spec.ends_with(['/', '.']) { "/" } else { "" };
    for p in spec.split('/') {
        match p {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    if parts.len() > 1 && parts.last() == Some(&"index") {
        parts.pop();
        slash = "/";
    }
    if parts.is_empty() {
        return "/index".to_string();
    }
    format!("/{}{}", parts.join("/"), slash)
}

pub fn join_module(module: &str, name: &str) -> String {
    match module {
        "" => name.to_string(),
        m => format!("{}/{}", m.trim_end_matches('/'), name),
    }
}

/// `a/lamps.py`, `a/lamps/__init__.py`, `a/lamps/index.ts` -> `a/lamps`
pub fn module_stem(file: &str) -> &str {
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    stem.strip_suffix("/index")
        .or_else(|| stem.strip_suffix("/__init__"))
        .unwrap_or(stem)
}

/// A `module` that ends with `/` is a directory: only its index file fits.
pub fn is_module_at(file: &str, module: &str) -> bool {
    let stem = module_stem(file);
    let module = match module.strip_suffix('/').filter(|m| !m.is_empty()) {
        Some(_) if file[stem.len()..].starts_with('.') => return false,
        Some(dir) => dir,
        None => module,
    };
    match module.strip_prefix('/') {
        Some(exact) => stem == exact,
        None => {
            let tail = module.strip_prefix(ALIAS).unwrap_or(module);
            stem == tail
                || stem
                    .strip_suffix(tail)
                    .is_some_and(|rest| rest.ends_with('/'))
        }
    }
}

/// `Secret` of `kind: "Secret" # note`
fn kind_of(line: &str) -> Option<&str> {
    let (key, value) = split_yaml_kv(line)?;
    let is_kind = key.trim().trim_matches(['"', '\'']) == "kind";
    is_kind.then(|| strip_yaml_comment(value).trim().trim_end_matches(',').trim_matches(['"', '\'']))
}

/// `|`, `>`, `|-`, `>+`, `|2`
pub(crate) fn is_block_scalar(value: &str) -> bool {
    re!(r"^[|>][+\-\d]*$").is_match(value)
}

/// Split a YAML `key: value` line without splitting on `:` inside URLs or quotes.
fn split_yaml_kv(trimmed: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = trimmed.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b':' if !in_single && !in_double => {
                let next_is_ws_or_end = i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace();
                if next_is_ws_or_end {
                    return Some((&trimmed[..i], &trimmed[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Strip an unquoted trailing `# comment` from a YAML/env/TOML value.
pub(crate) fn strip_yaml_comment(val: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = val.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return val[..i].trim_end();
            }
            _ => {}
        }
    }
    val
}

/// The entry in the nearest folder; a base file goes before its profiles (`application-local.yml`, `.env.production`).
/// `None` when equally good entries disagree, or when the value is a secret.
fn closest_config<'a>(entries: &'a [ConfigEntry], file: &str) -> Option<&'a ConfigEntry> {
    let common = |e: &ConfigEntry| {
        let dirs = parent_dir(&e.file).split('/');
        dirs.zip(parent_dir(file).split('/'))
            .take_while(|(a, b)| a == b)
            .count()
    };
    let is_base = |e: &ConfigEntry| {
        let name = e.file.rsplit('/').next().unwrap_or(&e.file);
        !is_test_path(&e.file)
            && !re!(r"^\.env\..|^(?:application|bootstrap|values|config|(?:docker-)?compose)[-._].+\.\w+$")
                .is_match(name)
    };
    let rank = |e: &&ConfigEntry| (common(e), is_base(e));
    let best = entries.iter().map(|e| rank(&e)).max()?;
    let mut nearest = entries.iter().filter(|e| rank(e) == best);
    let first = nearest.next()?;
    (nearest.all(|e| e.value == first.value) && !is_secret(&first.key, &first.value))
        .then_some(first)
}

/// The first entry, unless candidates disagree about the value.
fn only_value<'a>(mut entries: impl Iterator<Item = &'a ConstEntry>) -> Option<&'a ConstEntry> {
    let first = entries.next()?;
    entries.all(|e| e.value == first.value).then_some(first)
}

/// `docker-compose.yml`, `docker-compose.dev.yaml`, `compose.yml`, `compose.prod.yaml`
pub fn is_compose_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    re!(r"^(?:docker-)?compose(?:[.\-_].*)?\.ya?ml$").is_match(&name)
}

pub fn same_lang_family(a: Lang, b: Lang) -> bool {
    a == b
        || matches!(
            (a, b),
            (Lang::Java, Lang::Kotlin)
                | (Lang::Kotlin, Lang::Java)
                | (Lang::TypeScript, Lang::JavaScript)
                | (Lang::JavaScript, Lang::TypeScript)
        )
}

pub fn parent_dir(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

fn is_upper_snake_const(name: &str) -> bool {
    name.len() >= 2
        && name.chars().any(|c| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn is_pascal_exported_const(name: &str, lang: Lang) -> bool {
    matches!(lang, Lang::Go)
        && name.len() >= 2
        && name
            .chars()
            .next()
            .map(|c| c.is_ascii_uppercase())
            .unwrap_or(false)
}
