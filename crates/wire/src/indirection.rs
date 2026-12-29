use crate::model::Lang;
use crate::normalize::relaxed_config_key;
use crate::walker::{read_text_file, SourceFile};
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
    pub file: String,
    pub line: usize,
    pub lang: Lang,
}

#[derive(Debug, Clone)]
pub struct ConstEntry {
    pub name: String,
    pub qualified: Option<String>,
    pub value: String,
    pub file: String,
    pub line: usize,
    pub lang: Lang,
}

#[derive(Debug, Clone)]
struct PendingConcat {
    name: String,
    qualified: Option<String>,
    base_ref: String,
    suffix: String,
    file: String,
    line: usize,
    lang: Lang,
}

/// 1-hop configuration & constant resolution tables built on the fly with zero persistent index.
#[derive(Debug, Default)]
pub struct IndirectionIndex {
    /// Exact config key -> entries (e.g., `app.topics.payment-settled` -> `payments.settled.v1`)
    pub config_by_key: HashMap<String, Vec<ConfigEntry>>,
    /// Relaxed uppercase snake key -> entries (e.g., `APP_TOPICS_PAYMENT_SETTLED`)
    pub config_by_relaxed: HashMap<String, Vec<ConfigEntry>>,
    /// Constant identifier (both short `FOO` and `ClassName.FOO`) -> entries
    pub const_by_name: HashMap<String, Vec<ConstEntry>>,
    pending_concats: Vec<PendingConcat>,
}

impl IndirectionIndex {
    pub fn build(files: &[SourceFile]) -> Self {
        let eligible: Vec<&SourceFile> = files
            .iter()
            .filter(|sf| !matches!(sf.lang, Lang::Sql | Lang::Json))
            .collect();

        let mut idx = if eligible.len() <= 32 {
            let mut local = Self::default();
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
                            let mut part = IndirectionIndex::default();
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

        idx.resolve_pending_concats();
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
        self.pending_concats.extend(other.pending_concats);
    }

    fn resolve_pending_concats(&mut self) {
        let pending = std::mem::take(&mut self.pending_concats);
        for item in pending {
            if let Some(base) = self.lookup_const_scoped(&item.base_ref, &item.file, item.lang) {
                let val = format!("{}{}", base.value, item.suffix);
                self.insert_const(ConstEntry {
                    name: item.name,
                    qualified: item.qualified,
                    value: val,
                    file: item.file,
                    line: item.line,
                    lang: item.lang,
                });
            }
        }
    }

    pub fn index_file(&mut self, sf: &SourceFile, content: &str) {
        match sf.lang {
            Lang::Yaml => self.index_yaml(sf, content),
            Lang::Properties => self.index_properties(sf, content),
            Lang::Env => self.index_env(sf, content),
            Lang::Dockerfile => self.index_dockerfile(sf, content),
            Lang::Toml => self.index_toml(sf, content),
            Lang::Java | Lang::Kotlin => self.index_java_kotlin_consts(sf, content),
            Lang::TypeScript | Lang::JavaScript => self.index_ts_js_consts(sf, content),
            Lang::Python => self.index_python_consts(sf, content),
            Lang::Go => self.index_go_consts(sf, content),
            Lang::Rust => self.index_rust_consts(sf, content),
            Lang::Sql | Lang::Json => {}
        }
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
    pub fn resolve_placeholder(&self, input: &str) -> Option<(String, String)> {
        static RE_PH: OnceLock<Regex> = OnceLock::new();
        let re = RE_PH.get_or_init(|| Regex::new(r"\$\{([^}]+)\}").unwrap());

        let normalized_input = if input.contains(r"\${") {
            std::borrow::Cow::Owned(input.replace(r"\${", "${"))
        } else {
            std::borrow::Cow::Borrowed(input)
        };

        if !re.is_match(&normalized_input) {
            return None;
        }

        let mut any_resolved = false;
        let mut vias = Vec::new();
        let resolved = re
            .replace_all(&normalized_input, |caps: &regex::Captures| {
                let inner = caps.get(1).unwrap().as_str().trim();
                let (key, default_val) = match inner.split_once(':') {
                    Some((k, d)) => (k.trim(), Some(d.trim())),
                    None => (inner, None),
                };
                if let Some(entry) = self.lookup_config(key) {
                    any_resolved = true;
                    vias.push(format!("${{{}}} ({}:{})", key, entry.file, entry.line));
                    entry.value.clone()
                } else if let Some(def) = default_val {
                    any_resolved = true;
                    vias.push(format!("${{{}}} (default)", key));
                    def.to_string()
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

    pub fn lookup_config(&self, key: &str) -> Option<&ConfigEntry> {
        if let Some(entries) = self.config_by_key.get(key) {
            return entries.first();
        }
        let relaxed = relaxed_config_key(key);
        self.config_by_relaxed.get(&relaxed).and_then(|v| v.first())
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
    /// Never resolves bare lowercase/camelCase variable names (like `url` or `message`) across unrelated files/languages.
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
            if let Some(same_file) = entries.iter().find(|e| e.file == caller_file) {
                return Some(same_file);
            }

            if is_qualified {
                // 2. Qualified constant in same language family + same dir
                if let Some(m) = entries.iter().find(|e| {
                    same_lang_family(e.lang, caller_lang) && parent_dir(&e.file) == caller_dir
                }) {
                    return Some(m);
                }
                // 3. Qualified constant in same language family
                if let Some(m) = entries.iter().find(|e| same_lang_family(e.lang, caller_lang)) {
                    return Some(m);
                }
            } else {
                // Bare identifier across files:
                // Never resolve generic lowercase/camelCase variable names like `url` or `message` across files!
                let allow_same_dir =
                    is_upper_snake_const(trimmed) || is_pascal_exported_const(trimmed, caller_lang);
                if allow_same_dir {
                    if let Some(m) = entries.iter().find(|e| {
                        same_lang_family(e.lang, caller_lang) && parent_dir(&e.file) == caller_dir
                    }) {
                        return Some(m);
                    }
                }
                if is_upper_snake_const(trimmed) {
                    if let Some(m) = entries.iter().find(|e| same_lang_family(e.lang, caller_lang)) {
                        return Some(m);
                    }
                }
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
                        same_lang_family(e.lang, caller_lang)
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
                    if let Some(m) = entries
                        .iter()
                        .find(|e| parent_dir(&e.file) == caller_dir && matches_container(e))
                    {
                        return Some(m);
                    }
                    if let Some(m) = entries.iter().find(matches_container) {
                        return Some(m);
                    }
                }
            }
        }
        None
    }

    /// Find config keys and constant names whose values relate to the user's trace query
    /// (for Stage 1 reverse-indirection prefiltering!).
    pub fn reverse_lookup_needles(&self, query: &str) -> Vec<String> {
        use crate::normalize::{normalize_route, route_domain_segments, routes_match};

        let mut needles = Vec::new();
        let q_lower = query.to_ascii_lowercase();
        let q_is_route = query.starts_with('/');

        let value_matches = |val: &str| -> bool {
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
            }
        }

        needles.sort();
        needles.dedup();
        needles
    }

    /// Line-aware YAML flattener (works cleanly for Spring `application*.yml` and `docker-compose*.yml`).
    fn index_yaml(&mut self, sf: &SourceFile, content: &str) {
        let lower_path = sf.display_path.to_ascii_lowercase();
        let is_compose = lower_path.contains("docker-compose")
            || lower_path.ends_with("/compose.yml")
            || lower_path.ends_with("/compose.yaml")
            || lower_path == "compose.yml"
            || lower_path == "compose.yaml";

        // Extract exact line numbers while tracking indentation stack
        let mut stack: Vec<(usize, String)> = Vec::new();
        let mut in_compose_env_indent: Option<usize> = None;

        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" || trimmed == "..."
            {
                continue;
            }
            let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();

            // Check if we exited docker-compose `environment:` block
            if let Some(env_indent) = in_compose_env_indent {
                if indent <= env_indent && !trimmed.starts_with('-') {
                    in_compose_env_indent = None;
                }
            }

            // Docker Compose list-style environment: `- KEY=VALUE`
            if is_compose && in_compose_env_indent.is_some() && trimmed.starts_with('-') {
                let item = trimmed.trim_start_matches('-').trim();
                let item = strip_yaml_comment(item).trim_matches(|c| c == '"' || c == '\'');
                if let Some((k, v)) = item.split_once('=') {
                    let key = k.trim().to_string();
                    let val = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
                    if !key.is_empty() {
                        self.insert_config(ConfigEntry {
                            key,
                            value: val,
                            file: sf.display_path.clone(),
                            line: line_no,
                            lang: Lang::Yaml,
                        });
                    }
                }
                continue;
            }

            if trimmed.starts_with('-') {
                continue;
            }

            // Pop stack levels with indent >= current
            while let Some((top_indent, _)) = stack.last() {
                if *top_indent >= indent {
                    stack.pop();
                } else {
                    break;
                }
            }

            if let Some((raw_key, raw_val)) = split_yaml_kv(trimmed) {
                let key_part = raw_key
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
                let val_part = strip_yaml_comment(raw_val).trim();

                if is_compose && key_part == "environment" && val_part.is_empty() {
                    in_compose_env_indent = Some(indent);
                    stack.push((indent, key_part));
                    continue;
                }

                if val_part.is_empty() || val_part == "|" || val_part == ">" || val_part == "|-" {
                    stack.push((indent, key_part));
                } else {
                    let clean_val = val_part
                        .trim_matches(|c| c == '"' || c == '\'')
                        .to_string();

                    if is_compose && in_compose_env_indent.is_some() {
                        // Docker compose map-style environment: `KEY: VALUE`
                        self.insert_config(ConfigEntry {
                            key: key_part,
                            value: clean_val,
                            file: sf.display_path.clone(),
                            line: line_no,
                            lang: Lang::Yaml,
                        });
                    } else {
                        let mut full_key = String::new();
                        for (_, seg) in &stack {
                            if !full_key.is_empty() {
                                full_key.push('.');
                            }
                            full_key.push_str(seg);
                        }
                        if !full_key.is_empty() {
                            full_key.push('.');
                        }
                        full_key.push_str(&key_part);

                        self.insert_config(ConfigEntry {
                            key: full_key,
                            value: clean_val,
                            file: sf.display_path.clone(),
                            line: line_no,
                            lang: Lang::Yaml,
                        });
                    }
                }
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
                    });
                }
            }
        }
    }

    fn index_dockerfile(&mut self, sf: &SourceFile, content: &str) {
        static RE_DOCKER_ENV: OnceLock<Regex> = OnceLock::new();
        let re = RE_DOCKER_ENV
            .get_or_init(|| Regex::new(r"^(?i)(?:ENV|ARG)\s+([A-Za-z_][A-Za-z0-9_]*)(?:=|\s+)(.*)$").unwrap());

        for (idx, raw_line) in content.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(caps) = re.captures(trimmed) {
                let key = caps.get(1).unwrap().as_str().to_string();
                let val = caps
                    .get(2)
                    .unwrap()
                    .as_str()
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
                self.insert_config(ConfigEntry {
                    key,
                    value: val,
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: Lang::Dockerfile,
                });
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
                });
            }
        }
    }

    fn index_java_kotlin_consts(&mut self, sf: &SourceFile, content: &str) {
        static RE_CLASS: OnceLock<Regex> = OnceLock::new();
        static RE_JAVA_CONST: OnceLock<Regex> = OnceLock::new();
        static RE_JAVA_CONCAT: OnceLock<Regex> = OnceLock::new();
        static RE_KT_CONST: OnceLock<Regex> = OnceLock::new();
        static RE_KT_CONCAT: OnceLock<Regex> = OnceLock::new();

        let re_class = RE_CLASS.get_or_init(|| {
            Regex::new(r"\b(?:class|interface|object)\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
        });
        let re_java = RE_JAVA_CONST.get_or_init(|| {
            Regex::new(r#"\bfinal\s+String\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]+)""#).unwrap()
        });
        let re_java_concat = RE_JAVA_CONCAT.get_or_init(|| {
            Regex::new(r#"\bfinal\s+String\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*([A-Za-z_][A-Za-z0-9_.]*)\s*\+\s*"([^"]+)""#).unwrap()
        });
        let re_kt = RE_KT_CONST.get_or_init(|| {
            Regex::new(r#"\b(?:const\s+)?val\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*String)?\s*=\s*"([^"]+)""#).unwrap()
        });
        let re_kt_concat = RE_KT_CONCAT.get_or_init(|| {
            Regex::new(r#"\b(?:const\s+)?val\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*String)?\s*=\s*([A-Za-z_][A-Za-z0-9_.]*)\s*\+\s*"([^"]+)""#).unwrap()
        });

        let mut current_class: Option<String> = None;
        let mut local_consts: HashMap<String, String> = HashMap::new();
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || trimmed.starts_with('*') || trimmed.starts_with("/*") {
                continue;
            }
            if let Some(caps) = re_class.captures(line) {
                current_class = Some(caps.get(1).unwrap().as_str().to_string());
            }
            if let Some(caps) = re_java.captures(line) {
                let name = caps.get(1).unwrap().as_str().to_string();
                let val = caps.get(2).unwrap().as_str().to_string();
                let qualified = current_class.as_ref().map(|c| format!("{}.{}", c, name));
                local_consts.insert(name.clone(), val.clone());
                self.insert_const(ConstEntry {
                    name,
                    qualified,
                    value: val,
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: sf.lang,
                });
            } else if let Some(caps) = re_java_concat.captures(line) {
                let name = caps.get(1).unwrap().as_str().to_string();
                let base_ref = caps.get(2).unwrap().as_str();
                let suffix = caps.get(3).unwrap().as_str();
                let qualified = current_class.as_ref().map(|c| format!("{}.{}", c, name));
                let base_val = local_consts.get(base_ref).cloned().or_else(|| {
                    self.lookup_const_scoped(base_ref, &sf.display_path, sf.lang)
                        .map(|c| c.value.clone())
                });
                if let Some(bv) = base_val {
                    let val = format!("{}{}", bv, suffix);
                    local_consts.insert(name.clone(), val.clone());
                    self.insert_const(ConstEntry {
                        name,
                        qualified,
                        value: val,
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: sf.lang,
                    });
                } else {
                    self.pending_concats.push(PendingConcat {
                        name,
                        qualified,
                        base_ref: base_ref.to_string(),
                        suffix: suffix.to_string(),
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: sf.lang,
                    });
                }
            } else if sf.lang == Lang::Kotlin {
                if let Some(caps) = re_kt.captures(line) {
                    let name = caps.get(1).unwrap().as_str().to_string();
                    let val = caps.get(2).unwrap().as_str().to_string();
                    let qualified = current_class.as_ref().map(|c| format!("{}.{}", c, name));
                    local_consts.insert(name.clone(), val.clone());
                    self.insert_const(ConstEntry {
                        name,
                        qualified,
                        value: val,
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: sf.lang,
                    });
                } else if let Some(caps) = re_kt_concat.captures(line) {
                    let name = caps.get(1).unwrap().as_str().to_string();
                    let base_ref = caps.get(2).unwrap().as_str();
                    let suffix = caps.get(3).unwrap().as_str();
                    let qualified = current_class.as_ref().map(|c| format!("{}.{}", c, name));
                    let base_val = local_consts.get(base_ref).cloned().or_else(|| {
                        self.lookup_const_scoped(base_ref, &sf.display_path, sf.lang)
                            .map(|c| c.value.clone())
                    });
                    if let Some(bv) = base_val {
                        let val = format!("{}{}", bv, suffix);
                        local_consts.insert(name.clone(), val.clone());
                        self.insert_const(ConstEntry {
                            name,
                            qualified,
                            value: val,
                            file: sf.display_path.clone(),
                            line: idx + 1,
                            lang: sf.lang,
                        });
                    } else {
                        self.pending_concats.push(PendingConcat {
                            name,
                            qualified,
                            base_ref: base_ref.to_string(),
                            suffix: suffix.to_string(),
                            file: sf.display_path.clone(),
                            line: idx + 1,
                            lang: sf.lang,
                        });
                    }
                }
            }
        }
    }

    fn index_ts_js_consts(&mut self, sf: &SourceFile, content: &str) {
        static RE_TS_CONST: OnceLock<Regex> = OnceLock::new();
        let re = RE_TS_CONST.get_or_init(|| {
            Regex::new(r#"\b(?:export\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*string)?\s*=\s*['"]([^'"]+)['"]"#).unwrap()
        });
        for (idx, line) in content.lines().enumerate() {
            if let Some(caps) = re.captures(line) {
                let name = caps.get(1).unwrap().as_str().to_string();
                let val = caps.get(2).unwrap().as_str().to_string();
                self.insert_const(ConstEntry {
                    name,
                    qualified: None,
                    value: val,
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: sf.lang,
                });
            }
        }
    }

    fn index_python_consts(&mut self, sf: &SourceFile, content: &str) {
        static RE_PY_CONST: OnceLock<Regex> = OnceLock::new();
        let re = RE_PY_CONST.get_or_init(|| {
            Regex::new(r#"^([A-Z][A-Z0-9_]{1,})\s*(?::\s*str)?\s*=\s*['"]([^'"]+)['"]"#).unwrap()
        });
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            if let Some(caps) = re.captures(trimmed) {
                let name = caps.get(1).unwrap().as_str().to_string();
                let val = caps.get(2).unwrap().as_str().to_string();
                self.insert_const(ConstEntry {
                    name,
                    qualified: None,
                    value: val,
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: Lang::Python,
                });
            }
        }
    }

    fn index_go_consts(&mut self, sf: &SourceFile, content: &str) {
        static RE_GO_CONST: OnceLock<Regex> = OnceLock::new();
        static RE_GO_BLOCK_ITEM: OnceLock<Regex> = OnceLock::new();
        let re_single = RE_GO_CONST.get_or_init(|| {
            Regex::new(r#"^\s*(?:const|var)\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s+string)?\s*=\s*["`]([^"`]+)["`]"#).unwrap()
        });
        let re_item = RE_GO_BLOCK_ITEM.get_or_init(|| {
            Regex::new(r#"^\s*([A-Za-z_][A-Za-z0-9_]*)(?:\s+string)?\s*=\s*["`]([^"`]+)["`]"#).unwrap()
        });

        let mut in_const_block = false;
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("const (") || trimmed == "const(" {
                in_const_block = true;
                continue;
            }
            if in_const_block {
                if trimmed == ")" {
                    in_const_block = false;
                    continue;
                }
                if let Some(caps) = re_item.captures(line) {
                    self.insert_const(ConstEntry {
                        name: caps.get(1).unwrap().as_str().to_string(),
                        qualified: None,
                        value: caps.get(2).unwrap().as_str().to_string(),
                        file: sf.display_path.clone(),
                        line: idx + 1,
                        lang: Lang::Go,
                    });
                }
                continue;
            }
            if let Some(caps) = re_single.captures(line) {
                self.insert_const(ConstEntry {
                    name: caps.get(1).unwrap().as_str().to_string(),
                    qualified: None,
                    value: caps.get(2).unwrap().as_str().to_string(),
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: Lang::Go,
                });
            }
        }
    }

    fn index_rust_consts(&mut self, sf: &SourceFile, content: &str) {
        static RE_RS_CONST: OnceLock<Regex> = OnceLock::new();
        let re = RE_RS_CONST.get_or_init(|| {
            Regex::new(r#"\b(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*&(?:'static\s+)?str\s*=\s*"([^"]+)""#).unwrap()
        });
        for (idx, line) in content.lines().enumerate() {
            if let Some(caps) = re.captures(line) {
                self.insert_const(ConstEntry {
                    name: caps.get(1).unwrap().as_str().to_string(),
                    qualified: None,
                    value: caps.get(2).unwrap().as_str().to_string(),
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    lang: Lang::Rust,
                });
            }
        }
    }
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
fn strip_yaml_comment(val: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = val.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double => {
                if i == 0 || bytes[i - 1].is_ascii_whitespace() {
                    return val[..i].trim_end();
                }
            }
            _ => {}
        }
    }
    val
}

fn same_lang_family(a: Lang, b: Lang) -> bool {
    a == b
        || matches!(
            (a, b),
            (Lang::Java, Lang::Kotlin)
                | (Lang::Kotlin, Lang::Java)
                | (Lang::TypeScript, Lang::JavaScript)
                | (Lang::JavaScript, Lang::TypeScript)
        )
}

fn parent_dir(path: &str) -> &str {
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
