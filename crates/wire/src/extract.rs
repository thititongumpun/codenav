use crate::format::{is_secret_key, mask_secret_value};
use crate::indirection::IndirectionIndex;
use crate::model::{ContractKind, Hit, Lang, Role, UnresolvedHit};
use crate::normalize::{
    detect_dynamic_prefix_route, join_route_paths, normalize_route, normalize_table,
    route_has_literal_segment, split_http_verb,
};
use crate::walker::SourceFile;
use aho_corasick::AhoCorasick;
use regex::Regex;
use serde_json::Value as JsonValue;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Default)]
pub struct FileExtractions {
    pub hits: Vec<Hit>,
    pub unresolved: Vec<UnresolvedHit>,
}

enum LocalVar {
    Exact {
        value: String,
        via: Option<String>,
    },
    DynamicRoute {
        partial_route: Option<String>,
        reason: String,
    },
}

impl LocalVar {
    fn exact(value: String, via: Option<String>) -> Self {
        Self::Exact { value, via }
    }

    fn as_exact(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::Exact { value, via } => Some((value.as_str(), via.as_deref())),
            Self::DynamicRoute { .. } => None,
        }
    }
}

enum ResolvedExpr {
    Exact {
        value: String,
        raw: String,
        via: Option<String>,
    },
    Dynamic {
        partial_route: Option<String>,
        reason: String,
    },
}

const SQL_STOP_WORDS: &[&str] = &[
    "select",
    "where",
    "set",
    "values",
    "from",
    "join",
    "inner",
    "left",
    "right",
    "outer",
    "cross",
    "on",
    "as",
    "and",
    "or",
    "not",
    "null",
    "true",
    "false",
    "case",
    "when",
    "then",
    "else",
    "end",
    "group",
    "order",
    "by",
    "having",
    "limit",
    "offset",
    "union",
    "all",
    "distinct",
    "into",
    "table",
    "if",
    "exists",
    "only",
    "lateral",
    "unnest",
    "dual",
    "generate_series",
    "json_each",
    "information_schema",
];

const STD_SKIP_INTERFACES: &[&str] = &[
    "Serializable",
    "Comparable",
    "Cloneable",
    "Runnable",
    "AutoCloseable",
    "Closeable",
    "Iterable",
    "Comparator",
    "Object",
    "Exception",
    "RuntimeException",
    "Error",
    "BaseModel",
    "Enum",
    "Protocol",
    "ABC",
    "TypedDict",
    "NamedTuple",
    "Default",
    "Debug",
    "Display",
    "Clone",
    "Copy",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "Hash",
    "From",
    "Into",
    "TryFrom",
    "TryInto",
    "Drop",
    "Send",
    "Sync",
    "Iterator",
    "Serialize",
    "Deserialize",
    "Deref",
    "AsRef",
];

/// Extract all contract hits and unresolved dynamic contract sites from a single file.
pub fn extract_file(sf: &SourceFile, content: &str, indirection: &IndirectionIndex) -> FileExtractions {
    let mut out = FileExtractions::default();
    match sf.lang {
        Lang::Java | Lang::Kotlin => extract_java_kotlin(sf, content, indirection, &mut out),
        Lang::Python => extract_python(sf, content, indirection, &mut out),
        Lang::TypeScript | Lang::JavaScript => extract_ts_js(sf, content, indirection, &mut out),
        Lang::Go => extract_go(sf, content, indirection, &mut out),
        Lang::Rust => extract_rust(sf, content, indirection, &mut out),
        Lang::Sql => extract_sql(sf, content, &mut out),
        Lang::Json => extract_json(sf, content, &mut out),
        Lang::Yaml | Lang::Properties | Lang::Env | Lang::Dockerfile | Lang::Toml => {
            extract_config_file(sf, content, indirection, &mut out)
        }
    }
    out
}

fn clean_snippet(line: &str) -> String {
    let t = line.trim();
    if t.len() <= 140 {
        t.to_string()
    } else {
        let mut end = 137;
        while !t.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &t[..end])
    }
}

/// Resolve a quoted string, template literal, placeholder, or constant identifier.
fn resolve_expr(
    raw_expr: &str,
    sf: &SourceFile,
    indirection: &IndirectionIndex,
    local_vars: &HashMap<String, LocalVar>,
    is_route: bool,
) -> ResolvedExpr {
    let expr = raw_expr.trim();
    if expr.is_empty() {
        return ResolvedExpr::Dynamic {
            partial_route: None,
            reason: "empty expression".to_string(),
        };
    }

    // Check quoted strings (including Python f"..." / r"...", JS `...`, Go `...`)
    let is_fstring = expr.starts_with("f\"")
        || expr.starts_with("f'")
        || expr.starts_with("F\"")
        || expr.starts_with("F'");
    let stripped_prefix = if is_fstring
        || expr.starts_with("r\"")
        || expr.starts_with("r'")
    {
        &expr[1..]
    } else {
        expr
    };

    let is_backtick = stripped_prefix.starts_with('`') && stripped_prefix.ends_with('`') && stripped_prefix.len() >= 2;
    let is_quoted = is_backtick
        || (stripped_prefix.starts_with('"') && stripped_prefix.ends_with('"') && stripped_prefix.len() >= 2)
        || (stripped_prefix.starts_with('\'') && stripped_prefix.ends_with('\'') && stripped_prefix.len() >= 2);

    if is_quoted {
        let raw_inner = &stripped_prefix[1..stripped_prefix.len() - 1];
        // Normalize Kotlin-escaped `\${...}` placeholders to `${...}`
        let inner_owned;
        let inner: &str = if raw_inner.contains(r"\${") {
            inner_owned = raw_inner.replace(r"\${", "${");
            &inner_owned
        } else {
            raw_inner
        };

        // First try resolving ${config.key} placeholders from YAML/properties/env
        if inner.contains("${") {
            if let Some((resolved, via)) = indirection.resolve_placeholder(inner) {
                // If no unresolved ${...} left at prefix, return Exact!
                if !is_route || detect_dynamic_prefix_route(&resolved).is_none() {
                    return ResolvedExpr::Exact {
                        value: resolved,
                        raw: inner.to_string(),
                        via: Some(via),
                    };
                }
            }
        }

        // For routes, check dynamic leading prefix: `${baseUrl}/orders/${id}`, `f"{base}/orders/{id}"`, `$base/orders/$id`
        if is_route {
            if let Some((lead_var_opt, partial_suffix)) = detect_dynamic_prefix_route(inner) {
                if let Some(ref var_name) = lead_var_opt {
                    // Try local variable first, then scoped global const/config
                    if let Some((val, via)) = local_vars.get(var_name).and_then(LocalVar::as_exact) {
                        let joined = join_route_paths(val, &partial_suffix);
                        return ResolvedExpr::Exact {
                            value: joined,
                            raw: inner.to_string(),
                            via: via.map(|s| s.to_string()).or_else(|| Some(format!("local {}", var_name))),
                        };
                    }
                    if let Some(c) = indirection.lookup_const_scoped(var_name, &sf.display_path, sf.lang) {
                        let joined = join_route_paths(&c.value, &partial_suffix);
                        return ResolvedExpr::Exact {
                            value: joined,
                            raw: inner.to_string(),
                            via: Some(format!("const {} ({}:{})", var_name, c.file, c.line)),
                        };
                    }
                    if let Some(cfg) = indirection.lookup_config(var_name) {
                        let joined = join_route_paths(&cfg.value, &partial_suffix);
                        return ResolvedExpr::Exact {
                            value: joined,
                            raw: inner.to_string(),
                            via: Some(format!("config {} ({}:{})", var_name, cfg.file, cfg.line)),
                        };
                    }
                }
                return ResolvedExpr::Dynamic {
                    partial_route: Some(partial_suffix),
                    reason: format!(
                        "dynamic base URL interpolation{}",
                        lead_var_opt
                            .map(|v| format!(" (`{}`)", v))
                            .unwrap_or_default()
                    ),
                };
            }

            // Pure dynamic interpolation like `${url}` or `{url}` with no path slash
            if (inner.starts_with("${") && inner.ends_with('}') && !inner.contains('/'))
                || (is_fstring && inner.starts_with('{') && inner.ends_with('}') && !inner.contains('/'))
            {
                return ResolvedExpr::Dynamic {
                    partial_route: None,
                    reason: format!("dynamic URL interpolation `{}`", inner),
                };
            }
        } else {
            // Non-route (topic/table) with unresolved ${...} or f-string {var}
            if inner.contains("${") || (is_fstring && inner.contains('{')) {
                let partial_topic = extract_partial_topic_pattern(inner);
                return ResolvedExpr::Dynamic {
                    partial_route: partial_topic,
                    reason: format!("unresolved placeholder `{}`", inner),
                };
            }
        }

        return ResolvedExpr::Exact {
            value: inner.to_string(),
            raw: inner.to_string(),
            via: None,
        };
    }

    // String concatenation in Java/JS/TS/Python/Go: `baseUrl + "/orders/" + id`
    if is_route && expr.contains('+') {
        let parts: Vec<String> = split_top_level_plus(expr);
        if let Some(first_owned) = parts.first() {
            let first = first_owned.trim();
            if unquote_literal(first).is_some() {
                // Static leading literal + dynamic path segments: `"/api/v1/orders/" + id + "/items"`
                let mut assembled = String::new();
                for (i, part_raw) in parts.iter().enumerate() {
                    let part = part_raw.trim();
                    if let Some(lit) = unquote_literal(part) {
                        assembled.push_str(lit);
                    } else if let Some(c) = indirection.lookup_const_scoped(part, &sf.display_path, sf.lang) {
                        assembled.push_str(&c.value);
                    } else if !assembled.contains('?') {
                        if !assembled.ends_with('/') && i > 0 {
                            assembled.push('/');
                        }
                        assembled.push('*');
                    }
                }
                if assembled.contains('/') {
                    return ResolvedExpr::Exact {
                        value: assembled,
                        raw: expr.to_string(),
                        via: None,
                    };
                }
            } else {
                // Leading dynamic expression! Assemble any literal `/...` path suffix from `parts[1..]`
                let has_static_lit = parts[1..].iter().any(|p| unquote_literal(p.trim()).is_some());
                let suffix = if has_static_lit {
                    let mut assembled = String::new();
                    for (i, part_raw) in parts[1..].iter().enumerate() {
                        let part = part_raw.trim();
                        if let Some(lit) = unquote_literal(part) {
                            assembled.push_str(lit);
                        } else if let Some(c) = indirection.lookup_const_scoped(part, &sf.display_path, sf.lang) {
                            assembled.push_str(&c.value);
                        } else if !assembled.contains('?') {
                            if !assembled.ends_with('/') && i > 0 {
                                assembled.push('/');
                            }
                            assembled.push('*');
                        }
                    }
                    if assembled.contains('/') {
                        Some(normalize_route(&assembled))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some((val, via)) = local_vars.get(first).and_then(LocalVar::as_exact) {
                    if let Some(ref suf) = suffix {
                        return ResolvedExpr::Exact {
                            value: join_route_paths(val, suf),
                            raw: expr.to_string(),
                            via: via.map(|s| s.to_string()).or_else(|| Some(format!("local {}", first))),
                        };
                    }
                }
                if let Some(c) = indirection.lookup_const_scoped(first, &sf.display_path, sf.lang) {
                    if let Some(ref suf) = suffix {
                        return ResolvedExpr::Exact {
                            value: join_route_paths(&c.value, suf),
                            raw: expr.to_string(),
                            via: Some(format!("const {} ({}:{})", first, c.file, c.line)),
                        };
                    }
                }
                if let Some(cfg) = indirection.lookup_config(first) {
                    if let Some(ref suf) = suffix {
                        return ResolvedExpr::Exact {
                            value: join_route_paths(&cfg.value, suf),
                            raw: expr.to_string(),
                            via: Some(format!("config {} ({}:{})", first, cfg.file, cfg.line)),
                        };
                    }
                }
                return ResolvedExpr::Dynamic {
                    partial_route: suffix,
                    reason: format!("dynamic URL concatenation (`{}`)", first),
                };
            }
        }
    }

    // String concatenation for topics: `"orders." + eventType`
    if !is_route && expr.contains('+') {
        static RE_TOPIC_LIT: OnceLock<Regex> = OnceLock::new();
        let re_lit = RE_TOPIC_LIT.get_or_init(|| Regex::new(r#"["'`]([^"'`]+)["'`]"#).unwrap());
        let mut assembled = String::new();
        for part in expr.split('+').map(|p| p.trim()) {
            if let Some(c) = re_lit.captures(part) {
                assembled.push_str(c.get(1).unwrap().as_str());
            } else if let Some(c) = indirection.lookup_const_scoped(part, &sf.display_path, sf.lang) {
                assembled.push_str(&c.value);
            } else {
                assembled.push('*');
            }
        }
        if let Some(pat) = extract_partial_topic_pattern(&assembled) {
            return ResolvedExpr::Dynamic {
                partial_route: Some(pat),
                reason: format!("dynamic topic concatenation `{}`", expr),
            };
        }
    }

    // Format calls: fmt.Sprintf("%s/api/v1/orders/%s", baseURL, id) or format!("{}/orders/{}", base, id)
    if expr.starts_with("fmt.Sprintf(")
        || expr.starts_with("format!(")
        || expr.starts_with("String.format(")
    {
        static RE_FMT_FIRST: OnceLock<Regex> = OnceLock::new();
        let re = RE_FMT_FIRST.get_or_init(|| Regex::new(r#"\(\s*"([^"]+)"(?:\s*,\s*([^,)]+))?"#).unwrap());
        if let Some(caps) = re.captures(expr) {
            let fmt_str = caps.get(1).unwrap().as_str();
            let first_arg = caps.get(2).map(|m| m.as_str().trim());
            if is_route {
                if let Some((_, partial_suffix)) = detect_dynamic_prefix_route(fmt_str) {
                    if let Some(arg) = first_arg {
                        if let Some((val, via)) = local_vars.get(arg).and_then(LocalVar::as_exact) {
                            return ResolvedExpr::Exact {
                                value: join_route_paths(val, &partial_suffix),
                                raw: expr.to_string(),
                                via: via.map(|s| s.to_string()).or_else(|| Some(format!("local {}", arg))),
                            };
                        }
                        if let Some(c) = indirection.lookup_const_scoped(arg, &sf.display_path, sf.lang) {
                            return ResolvedExpr::Exact {
                                value: join_route_paths(&c.value, &partial_suffix),
                                raw: expr.to_string(),
                                via: Some(format!("const {} ({}:{})", arg, c.file, c.line)),
                            };
                        }
                    }
                    if is_qualified_api_route(&partial_suffix) {
                        return ResolvedExpr::Exact {
                            value: partial_suffix,
                            raw: fmt_str.to_string(),
                            via: first_arg.map(|a| format!("format base `{}`", a)),
                        };
                    }
                    return ResolvedExpr::Dynamic {
                        partial_route: Some(partial_suffix),
                        reason: format!(
                            "dynamic format URL{}",
                            first_arg.map(|a| format!(" (`{}`)", a)).unwrap_or_default()
                        ),
                    };
                }
                return ResolvedExpr::Exact {
                    value: fmt_str.to_string(),
                    raw: fmt_str.to_string(),
                    via: None,
                };
            } else {
                let partial_topic = extract_partial_topic_pattern(fmt_str);
                return ResolvedExpr::Dynamic {
                    partial_route: partial_topic,
                    reason: format!("dynamic format topic `{}`", fmt_str),
                };
            }
        }
    }

    // Try local variable binding (e.g. `@Value("${app.topics.x}") private String topic;` or `const endpoint = ...`)
    let clean_ident = expr.strip_prefix("this.").unwrap_or(expr).trim();
    if let Some(local) = local_vars.get(clean_ident) {
        match local {
            LocalVar::Exact { value, via } => {
                return ResolvedExpr::Exact {
                    value: value.clone(),
                    raw: expr.to_string(),
                    via: via.clone().or_else(|| Some(format!("local {}", clean_ident))),
                };
            }
            LocalVar::DynamicRoute {
                partial_route,
                reason,
            } if is_route => {
                return ResolvedExpr::Dynamic {
                    partial_route: partial_route.clone(),
                    reason: format!("{} (via `{}`)", reason, clean_ident),
                };
            }
            LocalVar::DynamicRoute { .. } => {}
        }
    }

    // Try 1-hop scoped constant lookup (e.g. `TopicNames.PAYMENT_SETTLED`, `ORDER_TOPIC`)
    if let Some(c) = indirection.lookup_const_scoped(clean_ident, &sf.display_path, sf.lang) {
        return ResolvedExpr::Exact {
            value: c.value.clone(),
            raw: expr.to_string(),
            via: Some(format!("const {} ({}:{})", clean_ident, c.file, c.line)),
        };
    }

    ResolvedExpr::Dynamic {
        partial_route: None,
        reason: format!("unresolved dynamic expression `{}`", expr),
    }
}

/// Extract SQL query table references (`FROM`, `JOIN`, `INSERT INTO`, `UPDATE`, `DELETE FROM`).
fn extract_sql_queries_from_str(
    sql: &str,
    sf: &SourceFile,
    line: usize,
    snippet: &str,
    out: &mut FileExtractions,
) {
    static RE_SQL_QUERY: OnceLock<Regex> = OnceLock::new();
    let re = RE_SQL_QUERY.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:FROM|JOIN|INTO|UPDATE)\s+([`"\[]?[A-Za-z_][A-Za-z0-9_]*[`"\]]?(?:\s*\.\s*[`"\[]?[A-Za-z_][A-Za-z0-9_]*[`"\]]?)?)"#,
        )
        .unwrap()
    });

    // Guard: require at least one SQL DML verb so English comments like "from users" don't false-positive
    static RE_SQL_VERB: OnceLock<Regex> = OnceLock::new();
    let re_verb = RE_SQL_VERB.get_or_init(|| {
        Regex::new(r"(?i)\b(SELECT|INSERT|UPDATE|DELETE)\b").unwrap()
    });
    if !re_verb.is_match(sql) {
        return;
    }

    for caps in re.captures_iter(sql) {
        let raw_tbl = caps.get(1).unwrap().as_str();
        let norm = normalize_table(raw_tbl);
        let base = norm.rsplit('.').next().unwrap_or(&norm);
        if norm.is_empty() || SQL_STOP_WORDS.contains(&base) {
            continue;
        }
        out.hits.push(Hit {
            role: Role::Query,
            kind: ContractKind::Table,
            anchor: norm,
            raw_anchor: raw_tbl.to_string(),
            lang: sf.lang,
            file: sf.display_path.clone(),
            line,
            symbol: None,
            snippet: clean_snippet(snippet),
            via: None,
        });
    }
}

/// Extract `CREATE TABLE` DDL from SQL text.
fn extract_sql_ddl_from_str(
    sql: &str,
    sf: &SourceFile,
    line: usize,
    snippet: &str,
    out: &mut FileExtractions,
) {
    static RE_CREATE_TABLE: OnceLock<Regex> = OnceLock::new();
    let re = RE_CREATE_TABLE.get_or_init(|| {
        Regex::new(
            r#"(?i)\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:TEMP(?:ORARY)?\s+|UNLOGGED\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([`"\[]?[A-Za-z_][A-Za-z0-9_]*[`"\]]?(?:\s*\.\s*[`"\[]?[A-Za-z_][A-Za-z0-9_]*[`"\]]?)?)"#,
        )
        .unwrap()
    });

    for caps in re.captures_iter(sql) {
        let raw_tbl = caps.get(1).unwrap().as_str();
        let norm = normalize_table(raw_tbl);
        if !norm.is_empty() {
            out.hits.push(Hit {
                role: Role::TableDef,
                kind: ContractKind::Table,
                anchor: norm,
                raw_anchor: raw_tbl.to_string(),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line,
                symbol: None,
                snippet: clean_snippet(snippet),
                via: None,
            });
        }
    }
}

fn find_next_method_name(lines: &[&str], start_idx: usize, lang: Lang) -> Option<String> {
    static RE_JAVA_METHOD: OnceLock<Regex> = OnceLock::new();
    static RE_PY_DEF: OnceLock<Regex> = OnceLock::new();
    static RE_RS_FN: OnceLock<Regex> = OnceLock::new();
    static RE_TS_METHOD: OnceLock<Regex> = OnceLock::new();

    let end = (start_idx + 5).min(lines.len());
    for line in &lines[start_idx..end] {
        let t = line.trim();
        if t.is_empty() || t.starts_with('@') || t.starts_with('#') || t.starts_with("//") {
            continue;
        }
        match lang {
            Lang::Java | Lang::Kotlin => {
                let re = RE_JAVA_METHOD.get_or_init(|| {
                    Regex::new(r"\b(?:fun\s+|(?:public|private|protected|suspend|override|static|final)\s+[\w<>\[\], ?]+\s+)([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap()
                });
                if let Some(c) = re.captures(t) {
                    return Some(c.get(1).unwrap().as_str().to_string());
                }
            }
            Lang::Python => {
                let re = RE_PY_DEF.get_or_init(|| {
                    Regex::new(r"\b(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap()
                });
                if let Some(c) = re.captures(t) {
                    return Some(c.get(1).unwrap().as_str().to_string());
                }
            }
            Lang::Rust => {
                let re = RE_RS_FN.get_or_init(|| {
                    Regex::new(r"\b(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
                });
                if let Some(c) = re.captures(t) {
                    return Some(c.get(1).unwrap().as_str().to_string());
                }
            }
            Lang::TypeScript | Lang::JavaScript => {
                let re = RE_TS_METHOD.get_or_init(|| {
                    Regex::new(r"(?:async\s+)?(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap()
                });
                if let Some(c) = re.captures(t) {
                    let name = c.get(1).unwrap().as_str();
                    if !matches!(name, "if" | "for" | "while" | "switch" | "catch" | "return") {
                        return Some(name.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Collect a possibly multi-line `@Annotation(...)` starting at `lines[idx]`.
fn collect_annotation(lines: &[&str], idx: usize) -> (String, usize) {
    let first = lines[idx].trim();
    if !first.contains('(') {
        return (first.to_string(), idx);
    }
    let mut buf = first.to_string();
    let mut depth: i32 = 0;
    for ch in first.chars() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        }
    }
    let mut cur = idx;
    while depth > 0 && cur + 1 < lines.len() && cur - idx < 10 {
        cur += 1;
        let next = lines[cur].trim();
        buf.push(' ');
        buf.push_str(next);
        for ch in next.chars() {
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
            }
        }
    }
    (buf, cur)
}

/// Extract annotation value expressions from `@Mapping("...")`, `@Mapping(value = "...")`, `@Mapping(path = {"/a", "/b"})`, or `@Mapping(Routes.BASE)`.
fn extract_annotation_args(ann_body: &str, key_names: &[&str]) -> Vec<String> {
    static RE_ANN_NAMED: OnceLock<Regex> = OnceLock::new();
    let re_named = RE_ANN_NAMED.get_or_init(|| {
        Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(\{[^}]*\}|\[[^\]]*\]|[^,)]+)").unwrap()
    });

    let Some(open) = ann_body.find('(') else {
        return Vec::new();
    };
    let Some(close) = ann_body.rfind(')') else {
        return Vec::new();
    };
    if close <= open + 1 {
        return Vec::new();
    }
    let inner = ann_body[open + 1..close].trim();
    if inner.is_empty() {
        return Vec::new();
    }

    // Try named parameter first (preserving key_names priority order: e.g. `topics` -> `queues` -> `value`)
    for key in key_names {
        for caps in re_named.captures_iter(inner) {
            if caps.get(1).map(|m| m.as_str()) == Some(*key) {
                let raw = caps.get(2).unwrap().as_str().trim();
                return split_array_or_single(raw);
            }
        }
    }

    // Positional argument: check if the first top-level argument is positional (not `key = value`)
    if let Some(first_arg) = split_top_level_comma(inner).into_iter().next() {
        let first_trimmed = first_arg.trim();
        let looks_named = !first_trimmed.starts_with('"')
            && !first_trimmed.starts_with('\'')
            && !first_trimmed.starts_with('{')
            && !first_trimmed.starts_with('[')
            && first_trimmed.contains('=');
        if !looks_named && !first_trimmed.is_empty() {
            return split_array_or_single(first_trimmed);
        }
    }

    Vec::new()
}

fn has_unclosed_paren(line: &str) -> bool {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut in_backtick = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && (in_double || in_single) {
            escaped = true;
            continue;
        }
        match ch {
            '"' if !in_single && !in_backtick => in_double = !in_double,
            '\'' if !in_double && !in_backtick => in_single = !in_single,
            '`' if !in_double && !in_single => in_backtick = !in_backtick,
            '(' if !in_double && !in_single && !in_backtick => depth += 1,
            ')' if !in_double && !in_single && !in_backtick => depth -= 1,
            _ => {}
        }
    }
    depth > 0
}

/// Join up to `max_extra` continuation lines when a call spans multiple lines with an unclosed `(`.
fn join_multiline_call(lines: &[&str], idx: usize, max_extra: usize) -> (String, usize) {
    let first = lines[idx].trim();
    let mut buf = first.to_string();
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut in_backtick = false;
    let mut escaped = false;

    let advance = |s: &str,
                   depth: &mut i32,
                   in_d: &mut bool,
                   in_s: &mut bool,
                   in_b: &mut bool,
                   esc: &mut bool| {
        for ch in s.chars() {
            if *esc {
                *esc = false;
                continue;
            }
            if ch == '\\' && (*in_d || *in_s) {
                *esc = true;
                continue;
            }
            match ch {
                '"' if !*in_s && !*in_b => *in_d = !*in_d,
                '\'' if !*in_d && !*in_b => *in_s = !*in_s,
                '`' if !*in_d && !*in_s => *in_b = !*in_b,
                '(' if !*in_d && !*in_s && !*in_b => *depth += 1,
                ')' if !*in_d && !*in_s && !*in_b => *depth -= 1,
                _ => {}
            }
        }
    };

    advance(
        first,
        &mut depth,
        &mut in_double,
        &mut in_single,
        &mut in_backtick,
        &mut escaped,
    );

    let mut cur = idx;
    while depth > 0 && cur + 1 < lines.len() && cur - idx < max_extra {
        cur += 1;
        let next = lines[cur].trim();
        if next.is_empty() || next.starts_with("//") || next.starts_with('#') {
            continue;
        }
        buf.push(' ');
        buf.push_str(next);
        advance(
            next,
            &mut depth,
            &mut in_double,
            &mut in_single,
            &mut in_backtick,
            &mut escaped,
        );
    }
    (buf, cur)
}

fn split_array_or_single(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let unwrapped = if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    split_top_level_comma(unwrapped)
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn split_top_level_comma(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut in_backtick = false;
    let mut depth = 0i32;

    for ch in s.chars() {
        match ch {
            '"' if !in_single && !in_backtick => {
                in_double = !in_double;
                cur.push(ch);
            }
            '\'' if !in_double && !in_backtick => {
                in_single = !in_single;
                cur.push(ch);
            }
            '`' if !in_double && !in_single => {
                in_backtick = !in_backtick;
                cur.push(ch);
            }
            '(' | '[' | '{' if !in_double && !in_single && !in_backtick => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' if !in_double && !in_single && !in_backtick => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if !in_double && !in_single && !in_backtick && depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn extract_partial_topic_pattern(raw: &str) -> Option<String> {
    static RE_PH: OnceLock<Regex> = OnceLock::new();
    static RE_BRACE: OnceLock<Regex> = OnceLock::new();
    static RE_PCT: OnceLock<Regex> = OnceLock::new();
    let re_ph = RE_PH.get_or_init(|| Regex::new(r"\$\{[^}]+\}").unwrap());
    let re_brace = RE_BRACE.get_or_init(|| Regex::new(r"\{[^}]*\}").unwrap());
    let re_pct = RE_PCT.get_or_init(|| Regex::new(r"%[sdvfuxXo]").unwrap());

    let s = re_ph.replace_all(raw, "*");
    let s = re_brace.replace_all(&s, "*");
    let s = re_pct.replace_all(&s, "*");
    let has_literal = s
        .split(['.', '-', '_', '*', '/'])
        .any(|p| p.trim().len() >= 2 && p.chars().all(|c| c.is_ascii_alphanumeric()));
    if has_literal {
        Some(s.to_string())
    } else {
        None
    }
}

fn is_qualified_api_route(normalized_route: &str) -> bool {
    let segs: Vec<&str> = normalized_route
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 2 {
        return false;
    }
    let first = segs[0].to_ascii_lowercase();
    let has_api_prefix = matches!(first.as_str(), "api" | "v1" | "v2" | "v3" | "v4");
    let has_domain = segs
        .iter()
        .any(|s| !crate::normalize::is_generic_route_segment(s));
    has_api_prefix && has_domain
}

fn looks_like_contract_const_value(val: &str) -> bool {
    if val.is_empty() || val.len() > 200 || val.chars().any(|c| c.is_whitespace()) {
        return false;
    }
    if val.starts_with('/') || val.starts_with("http://") || val.starts_with("https://") {
        return val.len() >= 2;
    }
    // Topic-like or env-like identifier with separator (`.`, `-`, `_`)
    (val.contains('.') || val.contains('-') || val.contains('_'))
        && val
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '/' | '{' | '}'))
}

fn unquote_literal(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"'))
            || (t.starts_with('\'') && t.ends_with('\''))
            || (t.starts_with('`') && t.ends_with('`')))
    {
        Some(&t[1..t.len() - 1])
    } else {
        None
    }
}

fn split_top_level_plus(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut in_backtick = false;
    let mut escaped = false;
    let mut depth = 0i32;

    for ch in s.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && (in_double || in_single) {
            cur.push(ch);
            escaped = true;
            continue;
        }
        match ch {
            '"' if !in_single && !in_backtick => {
                in_double = !in_double;
                cur.push(ch);
            }
            '\'' if !in_double && !in_backtick => {
                in_single = !in_single;
                cur.push(ch);
            }
            '`' if !in_double && !in_single => {
                in_backtick = !in_backtick;
                cur.push(ch);
            }
            '(' | '[' | '{' if !in_double && !in_single && !in_backtick => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' if !in_double && !in_single && !in_backtick => {
                depth -= 1;
                cur.push(ch);
            }
            '+' if !in_double && !in_single && !in_backtick && depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn is_non_route_receiver(obj: &str) -> bool {
    let lower = obj.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "header"
            | "headers"
            | "hdr"
            | "query"
            | "q"
            | "values"
            | "form"
            | "postform"
            | "env"
            | "os"
            | "viper"
            | "map"
            | "dict"
            | "params"
            | "searchparams"
            | "pathparams"
            | "queryparams"
            | "cookies"
            | "cookie"
            | "store"
            | "cache"
            | "config"
            | "cfg"
            | "settings"
            | "options"
            | "opts"
            | "ctx"
            | "context"
            | "meta"
            | "metadata"
            | "attr"
            | "attrs"
            | "props"
            | "properties"
            | "state"
            | "storage"
            | "localstorage"
            | "sessionstorage"
            | "formdata"
            | "flags"
            | "redis"
            | "rdb"
            | "db"
            | "kv"
            | "bucket"
            | "axios"
            | "api"
            | "client"
            | "httpclient"
            | "ky"
            | "got"
    )
}

fn is_go_non_router_receiver(obj: &str) -> bool {
    let lower = obj.to_ascii_lowercase();
    is_non_route_receiver(obj)
        || lower == "http"
        || lower.ends_with("http")
        || lower.ends_with("client")
        || lower.contains("httpclient")
}

/// Returns true if `path` looks like an HTTP server route registration pattern:
/// starts with `/`, or is a Go 1.22+ ServeMux `METHOD /...` / `METHOD host/...` pattern,
/// or is empty when combined with a non-empty router prefix. Rejects bare header/dict keys
/// like `"Authorization"`, `"X-Hub-Key"`, `"Content-Type"`, `"after"` as well as full URLs.
fn is_valid_server_route_arg(path: &str, has_prefix: bool) -> bool {
    let p = path.trim();
    if p.is_empty() {
        return has_prefix;
    }
    if p.starts_with("http://") || p.starts_with("https://") {
        return false;
    }
    if p.starts_with('/') {
        return true;
    }
    let (verb, rest) = split_http_verb(p);
    verb.is_some() && !rest.starts_with("http://") && !rest.starts_with("https://")
}

fn strip_outer_call_args(after_open_paren: &str) -> &str {
    let mut depth = 1i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut in_backtick = false;
    let mut escaped = false;
    for (idx, ch) in after_open_paren.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && (in_double || in_single) {
            escaped = true;
            continue;
        }
        match ch {
            '"' if !in_single && !in_backtick => in_double = !in_double,
            '\'' if !in_double && !in_backtick => in_single = !in_single,
            '`' if !in_double && !in_single => in_backtick = !in_backtick,
            '(' if !in_double && !in_single && !in_backtick => depth += 1,
            ')' if !in_double && !in_single && !in_backtick => {
                depth -= 1;
                if depth == 0 {
                    return &after_open_paren[..idx];
                }
            }
            _ => {}
        }
    }
    after_open_paren
}

// ============================================================================
// Java & Kotlin Extractor
// ============================================================================

fn extract_java_kotlin(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
    out: &mut FileExtractions,
) {
    static RE_CLASS_DECL: OnceLock<Regex> = OnceLock::new();
    static RE_VALUE_ANN: OnceLock<Regex> = OnceLock::new();
    static RE_FIELD_NAME: OnceLock<Regex> = OnceLock::new();
    static RE_CONFIG_PROPS: OnceLock<Regex> = OnceLock::new();
    static RE_ENV_GET: OnceLock<Regex> = OnceLock::new();
    static RE_TABLE_ANN: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_SEND: OnceLock<Regex> = OnceLock::new();
    static RE_REST_TEMPLATE: OnceLock<Regex> = OnceLock::new();
    static RE_WEBCLIENT_BASE: OnceLock<Regex> = OnceLock::new();
    static RE_WEBCLIENT_URI: OnceLock<Regex> = OnceLock::new();
    static RE_KTOR_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_KTOR_METHOD: OnceLock<Regex> = OnceLock::new();
    static RE_JAVA_IMPLEMENTS: OnceLock<Regex> = OnceLock::new();
    static RE_KT_IMPLEMENTS: OnceLock<Regex> = OnceLock::new();
    static RE_SQL_QUOTED: OnceLock<Regex> = OnceLock::new();
    static RE_JAXRS_PATH: OnceLock<Regex> = OnceLock::new();

    let re_class_decl = RE_CLASS_DECL.get_or_init(|| {
        Regex::new(r"\b(?:class|interface|object)\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
    });
    let re_value_ann = RE_VALUE_ANN.get_or_init(|| {
        Regex::new(r#"@Value\s*\(\s*"\\?\$\{([^}]+)\}""#).unwrap()
    });
    let re_field_name = RE_FIELD_NAME.get_or_init(|| {
        Regex::new(r"\b(?:String|val|var)\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
    });
    let re_config_props = RE_CONFIG_PROPS.get_or_init(|| {
        Regex::new(r#"@ConfigurationProperties\s*\(\s*(?:prefix\s*=\s*|value\s*=\s*)?"([^"]+)""#).unwrap()
    });
    let re_env_get = RE_ENV_GET.get_or_init(|| {
        Regex::new(r#"(?:System\.getenv|env\.getProperty|environment\.getProperty)\s*\(\s*"([^"]+)""#).unwrap()
    });
    let re_table_ann = RE_TABLE_ANN.get_or_init(|| {
        Regex::new(r#"@Table\s*\(([^)]+)\)"#).unwrap()
    });
    let re_kafka_send = RE_KAFKA_SEND.get_or_init(|| {
        Regex::new(r#"(?:([A-Za-z_][A-Za-z0-9_]*)\.)?(?:send|convertAndSend)\s*\(\s*([^,)]+)|(?:new\s+ProducerRecord(?:<[^>]*>)?|\bProducerRecord)\s*\(\s*([^,)]+)"#).unwrap()
    });
    static RE_JAVA_CONST_DEF: OnceLock<Regex> = OnceLock::new();
    let re_java_const_def = RE_JAVA_CONST_DEF.get_or_init(|| {
        Regex::new(r#"\b(?:static\s+final|final\s+static)\s+String\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]+)""#).unwrap()
    });
    static RE_KT_CONST_DEF: OnceLock<Regex> = OnceLock::new();
    let re_kt_const_def = RE_KT_CONST_DEF.get_or_init(|| {
        Regex::new(r#"\bconst\s+val\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*String)?\s*=\s*"([^"]+)""#).unwrap()
    });
    let re_rest_template = RE_REST_TEMPLATE.get_or_init(|| {
        Regex::new(r#"(?:restTemplate|RestTemplate)\.(?:getForObject|getForEntity|postForObject|postForEntity|exchange|put|delete)\s*\(\s*((?:[^(),]+|\([^()]*\))+)"#).unwrap()
    });
    let re_webclient_base = RE_WEBCLIENT_BASE.get_or_init(|| {
        Regex::new(r#"\.baseUrl\s*\(\s*"([^"]+)""#).unwrap()
    });
    let re_webclient_uri = RE_WEBCLIENT_URI.get_or_init(|| {
        Regex::new(r#"\.uri\s*\(\s*([^,)]+)"#).unwrap()
    });
    let re_ktor_route = RE_KTOR_ROUTE.get_or_init(|| {
        Regex::new(r#"\broute\s*\(\s*"([^"]+)"\s*\)"#).unwrap()
    });
    let re_ktor_method = RE_KTOR_METHOD.get_or_init(|| {
        Regex::new(r#"\b(get|post|put|delete|patch)\s*\(\s*"([^"]+)"\s*\)"#).unwrap()
    });
    let re_java_impl = RE_JAVA_IMPLEMENTS.get_or_init(|| {
        Regex::new(r"\bclass\s+([A-Za-z_][A-Za-z0-9_]*)[^{]*\bimplements\s+([A-Za-z0-9_,\s<>]+)").unwrap()
    });
    let re_kt_impl = RE_KT_IMPLEMENTS.get_or_init(|| {
        Regex::new(r"\bclass\s+([A-Za-z_][A-Za-z0-9_]*)(?:\([^)]*\))?\s*:\s*([A-Za-z_][A-Za-z0-9_]*)").unwrap()
    });
    let re_sql_quoted = RE_SQL_QUOTED.get_or_init(|| {
        Regex::new(r#""([^"]*(?i)(?:SELECT|INSERT|UPDATE|DELETE)\s+[^"]+)""#).unwrap()
    });
    let re_jaxrs_path = RE_JAXRS_PATH.get_or_init(|| Regex::new(r"^@Path\s*\(").unwrap());

    let lines: Vec<&str> = content.lines().collect();

    // First pass: capture local `@Value("${key}") private String fieldName;` bindings & WebClient baseUrl
    let mut local_vars: HashMap<String, LocalVar> = HashMap::new();
    let mut webclient_base: Option<String> = None;

    for (i, line) in lines.iter().enumerate() {
        if let Some(caps) = re_webclient_base.captures(line) {
            webclient_base = Some(caps.get(1).unwrap().as_str().to_string());
        }
        if let Some(caps) = re_value_ann.captures(line) {
            let ph_inner = caps.get(1).unwrap().as_str().trim();
            let ph = format!("${{{}}}", ph_inner);
            if let Some((resolved, via)) = indirection.resolve_placeholder(&ph) {
                // Find field name on same line or next line
                for j in i..(i + 3).min(lines.len()) {
                    if let Some(fc) = re_field_name.captures(lines[j]) {
                        let fname = fc.get(1).unwrap().as_str().to_string();
                        local_vars.insert(fname, LocalVar::exact(resolved.clone(), Some(via.clone())));
                        break;
                    }
                }
            }
        }
    }

    // State for class-level prefix & FeignClient & Ktor route blocks
    let mut pending_class_prefix: Option<(String, String, Option<String>)> = None; // (resolved, raw, via)
    let mut pending_is_feign = false;
    let mut active_class_prefix: Option<(String, String, Option<String>, i32)> = None; // (..., open_brace_depth)
    let mut active_is_feign = false;
    let mut current_class_name: Option<String> = None;
    let mut ktor_prefixes: Vec<(String, i32)> = Vec::new();
    let mut brace_depth: i32 = 0;

    let mut i = 0;
    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();
        let line_no = i + 1;

        // Skip single-line comments
        if trimmed.starts_with("//") || trimmed.starts_with('*') || trimmed.starts_with("/*") {
            i += 1;
            continue;
        }

        // Check `@Value("${...}")`
        if let Some(caps) = re_value_ann.captures(trimmed) {
            let inner = caps.get(1).unwrap().as_str().trim();
            let key = inner.split(':').next().unwrap_or(inner).trim();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: format!("${{{}}}", inner),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // Check `@ConfigurationProperties(prefix = "...")`
        if let Some(caps) = re_config_props.captures(trimmed) {
            let key = caps.get(1).unwrap().as_str().trim();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // Check `System.getenv` / `env.getProperty`
        for caps in re_env_get.captures_iter(trimmed) {
            let key = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // Check `@Table(name = "...", schema = "...")`
        if let Some(caps) = re_table_ann.captures(trimmed) {
            let args = caps.get(1).unwrap().as_str();
            let name = extract_named_quoted(args, "name");
            let schema = extract_named_quoted(args, "schema");
            if let Some(tbl) = name {
                let full = match schema {
                    Some(sch) => format!("{}.{}", sch, tbl),
                    None => tbl.clone(),
                };
                out.hits.push(Hit {
                    role: Role::TableDef,
                    kind: ContractKind::Table,
                    anchor: normalize_table(&full),
                    raw_anchor: full,
                    lang: sf.lang,
                    file: sf.display_path.clone(),
                    line: line_no,
                    symbol: None,
                    snippet: clean_snippet(trimmed),
                    via: None,
                });
            }
        }

        // Check `@FeignClient(...)`
        if trimmed.starts_with("@FeignClient") {
            let (ann, end_i) = collect_annotation(&lines, i);
            pending_is_feign = true;
            let path_args = extract_annotation_args(&ann, &["path"]);
            if let Some(first_arg) = path_args.first() {
                if let ResolvedExpr::Exact { value, raw, via } =
                    resolve_expr(first_arg, sf, indirection, &local_vars, true)
                {
                    pending_class_prefix = Some((value, raw, via));
                }
            }
            i = end_i + 1;
            continue;
        }

        // Check Spring / JAX-RS route mapping annotations (match `^@Path\s*\(` so `@PathVariable` never matches!)
        if trimmed.starts_with("@RequestMapping")
            || trimmed.starts_with("@GetMapping")
            || trimmed.starts_with("@PostMapping")
            || trimmed.starts_with("@PutMapping")
            || trimmed.starts_with("@DeleteMapping")
            || trimmed.starts_with("@PatchMapping")
            || re_jaxrs_path.is_match(trimmed)
        {
            let (ann, end_i) = collect_annotation(&lines, i);
            let is_class_level = brace_depth == 0
                || lookahead_is_class_decl(&lines, end_i + 1);

            let path_args = extract_annotation_args(&ann, &["path", "value"]);

            if is_class_level {
                if let Some(first_arg) = path_args.first() {
                    if let ResolvedExpr::Exact { value, raw, via } =
                        resolve_expr(first_arg, sf, indirection, &local_vars, true)
                    {
                        pending_class_prefix = Some((value, raw, via));
                    }
                }
            } else {
                let role = if active_is_feign {
                    Role::Call
                } else {
                    Role::Serve
                };
                let sym = find_next_method_name(&lines, end_i + 1, sf.lang);
                let (cls_val, cls_raw, cls_via) = match &active_class_prefix {
                    Some((v, r, via, _)) => (v.as_str(), Some(r.as_str()), via.clone()),
                    None => ("", None, None),
                };

                let args_to_process: Vec<Option<&String>> = if path_args.is_empty() {
                    vec![None]
                } else {
                    path_args.iter().map(Some).collect()
                };

                for arg_opt in args_to_process {
                    match arg_opt {
                        None => {
                            if !cls_val.is_empty() {
                                let norm = normalize_route(cls_val);
                                let snippet = match cls_raw {
                                    Some(cr) => format!("@RequestMapping(\"{}\") + {}", cr, clean_snippet(&ann)),
                                    None => clean_snippet(&ann),
                                };
                                out.hits.push(Hit {
                                    role,
                                    kind: ContractKind::Route,
                                    anchor: norm,
                                    raw_anchor: cls_val.to_string(),
                                    lang: sf.lang,
                                    file: sf.display_path.clone(),
                                    line: line_no,
                                    symbol: sym.clone(),
                                    snippet,
                                    via: cls_via.clone(),
                                });
                            }
                        }
                        Some(arg_expr) => {
                            match resolve_expr(arg_expr, sf, indirection, &local_vars, true) {
                                ResolvedExpr::Exact { value, raw, via } => {
                                    let joined = join_route_paths(cls_val, &value);
                                    let norm = normalize_route(&joined);
                                    let combined_via = match (&cls_via, via) {
                                        (Some(a), Some(b)) => Some(format!("{}; {}", a, b)),
                                        (Some(a), None) => Some(a.clone()),
                                        (None, Some(b)) => Some(b),
                                        (None, None) => None,
                                    };
                                    let snippet = match cls_raw {
                                        Some(cr) => format!(
                                            "@RequestMapping(\"{}\") + {}",
                                            cr,
                                            clean_snippet(&ann)
                                        ),
                                        None => clean_snippet(&ann),
                                    };
                                    out.hits.push(Hit {
                                        role,
                                        kind: ContractKind::Route,
                                        anchor: norm,
                                        raw_anchor: join_route_paths(cls_val, &raw),
                                        lang: sf.lang,
                                        file: sf.display_path.clone(),
                                        line: line_no,
                                        symbol: sym.clone(),
                                        snippet,
                                        via: combined_via,
                                    });
                                }
                                ResolvedExpr::Dynamic { partial_route, reason } => {
                                    out.unresolved.push(UnresolvedHit {
                                        role_hint: role,
                                        kind: ContractKind::Route,
                                        partial_anchor: partial_route,
                                        lang: sf.lang,
                                        file: sf.display_path.clone(),
                                        line: line_no,
                                        reason,
                                        snippet: clean_snippet(&ann),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            i = end_i + 1;
            continue;
        }

        // Check `@KafkaListener` / `@RabbitListener`
        if trimmed.starts_with("@KafkaListener") || trimmed.starts_with("@RabbitListener") {
            let (ann, end_i) = collect_annotation(&lines, i);
            let sym = find_next_method_name(&lines, end_i + 1, sf.lang);
            let args = extract_annotation_args(&ann, &["topics", "queues", "value"]);
            for arg in args {
                match resolve_expr(&arg, sf, indirection, &local_vars, false) {
                    ResolvedExpr::Exact { value, raw, via } => {
                        out.hits.push(Hit {
                            role: Role::Consume,
                            kind: ContractKind::Topic,
                            anchor: value,
                            raw_anchor: raw,
                            lang: sf.lang,
                            file: sf.display_path.clone(),
                            line: line_no,
                            symbol: sym.clone(),
                            snippet: clean_snippet(&ann),
                            via,
                        });
                    }
                    ResolvedExpr::Dynamic { reason, .. } => {
                        out.unresolved.push(UnresolvedHit {
                            role_hint: Role::Consume,
                            kind: ContractKind::Topic,
                            partial_anchor: None,
                            lang: sf.lang,
                            file: sf.display_path.clone(),
                            line: line_no,
                            reason,
                            snippet: clean_snippet(&ann),
                        });
                    }
                }
            }
            i = end_i + 1;
            continue;
        }

        // Check class/interface declaration (activates pending prefix & checks DI implements)
        if re_class_decl.is_match(trimmed) {
            if let Some(cls_caps) = re_class_decl.captures(trimmed) {
                current_class_name = Some(cls_caps.get(1).unwrap().as_str().to_string());
            }
            if let Some((v, r, via)) = pending_class_prefix.take() {
                active_class_prefix = Some((v, r, via, brace_depth));
            }
            if pending_is_feign {
                active_is_feign = true;
                pending_is_feign = false;
            }

            if let Some(caps) = re_java_impl.captures(trimmed) {
                let impl_cls = caps.get(1).unwrap().as_str();
                let ifaces = caps.get(2).unwrap().as_str();
                for iface in ifaces.split(',') {
                    let clean_iface = iface
                        .trim()
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !clean_iface.is_empty() && !STD_SKIP_INTERFACES.contains(&clean_iface) {
                        out.hits.push(Hit {
                            role: Role::DiImpl,
                            kind: ContractKind::Di,
                            anchor: clean_iface.to_string(),
                            raw_anchor: clean_iface.to_string(),
                            lang: sf.lang,
                            file: sf.display_path.clone(),
                            line: line_no,
                            symbol: Some(impl_cls.to_string()),
                            snippet: clean_snippet(trimmed),
                            via: None,
                        });
                    }
                }
            } else if sf.lang == Lang::Kotlin {
                if let Some(caps) = re_kt_impl.captures(trimmed) {
                    let impl_cls = caps.get(1).unwrap().as_str();
                    let iface = caps.get(2).unwrap().as_str();
                    if !STD_SKIP_INTERFACES.contains(&iface) {
                        out.hits.push(Hit {
                            role: Role::DiImpl,
                            kind: ContractKind::Di,
                            anchor: iface.to_string(),
                            raw_anchor: iface.to_string(),
                            lang: sf.lang,
                            file: sf.display_path.clone(),
                            line: line_no,
                            symbol: Some(impl_cls.to_string()),
                            snippet: clean_snippet(trimmed),
                            via: None,
                        });
                    }
                }
            }
        }

        // Ktor routing (`route("/api/v1/orders") { get("/{id}") { ... } }`)
        if sf.lang == Lang::Kotlin {
            if let Some(caps) = re_ktor_route.captures(trimmed) {
                let seg = caps.get(1).unwrap().as_str().to_string();
                ktor_prefixes.push((seg, brace_depth));
            }
            if let Some(caps) = re_ktor_method.captures(trimmed) {
                let m_start = caps.get(0).unwrap().start();
                let preceded_by_dot = m_start > 0 && trimmed.as_bytes()[m_start - 1] == b'.';
                let sub = caps.get(2).unwrap().as_str();
                if !preceded_by_dot && is_valid_server_route_arg(sub, !ktor_prefixes.is_empty()) {
                    let mut full = String::new();
                    for (p, _) in &ktor_prefixes {
                        full = join_route_paths(&full, p);
                    }
                    full = join_route_paths(&full, sub);
                    out.hits.push(Hit {
                        role: Role::Serve,
                        kind: ContractKind::Route,
                        anchor: normalize_route(&full),
                        raw_anchor: full,
                        lang: sf.lang,
                        file: sf.display_path.clone(),
                        line: line_no,
                        symbol: None,
                        snippet: clean_snippet(trimmed),
                        via: None,
                    });
                }
            }
        }

        // Constant definitions (`public static final String X = "value"` / Kotlin `const val X = "value"`)
        let const_cap = re_java_const_def
            .captures(trimmed)
            .or_else(|| {
                if sf.lang == Lang::Kotlin {
                    re_kt_const_def.captures(trimmed)
                } else {
                    None
                }
            });
        if let Some(caps) = const_cap {
            let const_name = caps.get(1).unwrap().as_str();
            let const_val = caps.get(2).unwrap().as_str();
            if looks_like_contract_const_value(const_val) {
                let anchor = match &current_class_name {
                    Some(cls) => format!("{}.{}", cls, const_name),
                    None => const_name.to_string(),
                };
                let display_val = mask_secret_value(&anchor, const_val);
                let snippet = if is_secret_key(&anchor) {
                    format!("{} = <redacted>", anchor)
                } else {
                    clean_snippet(trimmed)
                };
                out.hits.push(Hit {
                    role: Role::ConfigDef,
                    kind: ContractKind::Env,
                    anchor,
                    raw_anchor: display_val.to_string(),
                    lang: sf.lang,
                    file: sf.display_path.clone(),
                    line: line_no,
                    symbol: current_class_name.clone(),
                    snippet,
                    via: Some(format!("defines {}", display_val)),
                });
            }
        }

        // Kafka producer calls (generic `send(...)`, `convertAndSend(...)`, `ProducerRecord(...)`)
        for caps in re_kafka_send.captures_iter(trimmed) {
            let is_producer_record = caps.get(3).is_some();
            let topic_arg = caps
                .get(2)
                .or_else(|| caps.get(3))
                .map(|m| m.as_str().trim())
                .unwrap_or("");
            if topic_arg.is_empty() {
                continue;
            }
            let receiver = caps.get(1).map(|m| m.as_str());
            if let Some(recv) = receiver {
                let recv_lower = recv.to_ascii_lowercase();
                if matches!(
                    recv_lower.as_str(),
                    "http"
                        | "httpclient"
                        | "client"
                        | "rest"
                        | "response"
                        | "resp"
                        | "res"
                        | "ws"
                        | "websocket"
                        | "socket"
                        | "mail"
                        | "email"
                        | "mailsender"
                        | "smtp"
                        | "sms"
                        | "notification"
                        | "push"
                        | "slack"
                        | "writer"
                        | "output"
                        | "channel"
                ) || recv_lower.contains("mail")
                    || recv_lower.contains("http")
                {
                    continue;
                }
            }
            let is_explicit_kafka = is_producer_record
                || receiver
                    .map(|r| {
                        let rl = r.to_ascii_lowercase();
                        rl.contains("kafka")
                            || rl.contains("producer")
                            || rl.contains("template")
                            || rl.contains("rabbit")
                            || rl.contains("amqp")
                            || rl.contains("publisher")
                    })
                    .unwrap_or(false);

            match resolve_expr(topic_arg, sf, indirection, &local_vars, false) {
                ResolvedExpr::Exact { value, raw, via } => {
                    let is_bare_send = receiver.is_none() && !is_producer_record;
                    if is_bare_send && !is_explicit_kafka && via.is_none() && !looks_like_contract_const_value(&value) {
                        continue;
                    }
                    if is_bare_send && value.starts_with('/') {
                        continue;
                    }
                    out.hits.push(Hit {
                        role: Role::Produce,
                        kind: ContractKind::Topic,
                        anchor: value,
                        raw_anchor: raw,
                        lang: sf.lang,
                        file: sf.display_path.clone(),
                        line: line_no,
                        symbol: None,
                        snippet: clean_snippet(trimmed),
                        via,
                    });
                }
                ResolvedExpr::Dynamic { partial_route, reason } => {
                    if is_explicit_kafka {
                        out.unresolved.push(UnresolvedHit {
                            role_hint: Role::Produce,
                            kind: ContractKind::Topic,
                            partial_anchor: partial_route,
                            lang: sf.lang,
                            file: sf.display_path.clone(),
                            line: line_no,
                            reason,
                            snippet: clean_snippet(trimmed),
                        });
                    }
                }
            }
        }

        // RestTemplate / WebClient HTTP calls
        for caps in re_rest_template.captures_iter(trimmed) {
            let url_arg = caps.get(1).unwrap().as_str().trim();
            emit_http_call(url_arg, sf, line_no, trimmed, indirection, &local_vars, None, out);
        }
        for caps in re_webclient_uri.captures_iter(trimmed) {
            let url_arg = caps.get(1).unwrap().as_str().trim();
            emit_http_call(
                url_arg,
                sf,
                line_no,
                trimmed,
                indirection,
                &local_vars,
                webclient_base.as_deref(),
                out,
            );
        }

        // Inline SQL queries (`@Query("SELECT ...")`, `jdbcTemplate.query("SELECT ...")`)
        for caps in re_sql_quoted.captures_iter(trimmed) {
            let sql_str = caps.get(1).unwrap().as_str();
            extract_sql_queries_from_str(sql_str, sf, line_no, trimmed, out);
        }

        // Update brace depth
        for ch in raw_line.chars() {
            if ch == '{' {
                brace_depth += 1;
            } else if ch == '}' {
                brace_depth = (brace_depth - 1).max(0);
                if let Some((_, _, _, open_d)) = &active_class_prefix {
                    if brace_depth <= *open_d {
                        active_class_prefix = None;
                        active_is_feign = false;
                    }
                }
                while let Some((_, open_d)) = ktor_prefixes.last() {
                    if brace_depth <= *open_d {
                        ktor_prefixes.pop();
                    } else {
                        break;
                    }
                }
            }
        }

        i += 1;
    }
}

fn lookahead_is_class_decl(lines: &[&str], start_idx: usize) -> bool {
    static RE_CLS: OnceLock<Regex> = OnceLock::new();
    let re = RE_CLS.get_or_init(|| Regex::new(r"\b(?:class|interface|object|record)\s+").unwrap());
    let end = (start_idx + 8).min(lines.len());
    for line in &lines[start_idx..end] {
        let t = line.trim();
        if t.is_empty() || t.starts_with('@') || t.starts_with("//") {
            continue;
        }
        return re.is_match(t);
    }
    false
}

fn extract_named_quoted(args: &str, name: &str) -> Option<String> {
    static RE_NAMED_QUOTED: OnceLock<Regex> = OnceLock::new();
    let re = RE_NAMED_QUOTED
        .get_or_init(|| Regex::new(r#"\b([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]+)""#).unwrap());
    for caps in re.captures_iter(args) {
        if caps.get(1).map(|m| m.as_str()) == Some(name) {
            return caps.get(2).map(|m| m.as_str().to_string());
        }
    }
    None
}

fn emit_http_call(
    url_arg: &str,
    sf: &SourceFile,
    line_no: usize,
    snippet: &str,
    indirection: &IndirectionIndex,
    local_vars: &HashMap<String, LocalVar>,
    base_prefix: Option<&str>,
    out: &mut FileExtractions,
) {
    emit_http_call_impl(
        url_arg,
        sf,
        line_no,
        snippet,
        indirection,
        local_vars,
        base_prefix,
        false,
        out,
    );
}

fn emit_go_http_call(
    url_arg: &str,
    sf: &SourceFile,
    line_no: usize,
    snippet: &str,
    indirection: &IndirectionIndex,
    local_vars: &HashMap<String, LocalVar>,
    out: &mut FileExtractions,
) {
    emit_http_call_impl(
        url_arg,
        sf,
        line_no,
        snippet,
        indirection,
        local_vars,
        None,
        true,
        out,
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_http_call_impl(
    url_arg: &str,
    sf: &SourceFile,
    line_no: usize,
    snippet: &str,
    indirection: &IndirectionIndex,
    local_vars: &HashMap<String, LocalVar>,
    base_prefix: Option<&str>,
    promote_dynamic_base_concat: bool,
    out: &mut FileExtractions,
) {
    match resolve_expr(url_arg, sf, indirection, local_vars, true) {
        ResolvedExpr::Exact { value, raw, via } => {
            let full = match base_prefix {
                Some(bp) if !value.starts_with("http://") && !value.starts_with("https://") => {
                    join_route_paths(bp, &value)
                }
                _ => value,
            };
            let trimmed_full = full.trim();
            let (_, after_verb) = split_http_verb(trimmed_full);
            let is_url_or_path = after_verb.starts_with('/')
                || after_verb.starts_with("http://")
                || after_verb.starts_with("https://")
                || after_verb.starts_with("ws://")
                || after_verb.starts_with("wss://");
            if !is_url_or_path {
                // Dynamic interpolation without leading `/` (e.g. `f"{BASE}{slug}/"`) -> unresolved
                if trimmed_full.contains('/')
                    && (trimmed_full.contains('{') || trimmed_full.contains("${"))
                {
                    let norm = normalize_route(trimmed_full);
                    out.unresolved.push(UnresolvedHit {
                        role_hint: Role::Call,
                        kind: ContractKind::Route,
                        partial_anchor: Some(norm),
                        lang: sf.lang,
                        file: sf.display_path.clone(),
                        line: line_no,
                        reason: format!("dynamic URL interpolation `{}`", raw),
                        snippet: clean_snippet(snippet),
                    });
                }
                return;
            }
            let norm = normalize_route(&full);
            // An all-wildcard route (`/*`, `/*/*`, `/*/*/*`) has zero literal route segments
            // and must be recorded as unresolved rather than a verified concrete `[CALL]`.
            if norm.contains('*') && !route_has_literal_segment(&norm) {
                out.unresolved.push(UnresolvedHit {
                    role_hint: Role::Call,
                    kind: ContractKind::Route,
                    partial_anchor: Some(norm),
                    lang: sf.lang,
                    file: sf.display_path.clone(),
                    line: line_no,
                    reason: format!("all-wildcard dynamic URL `{}` (no literal route segments)", raw),
                    snippet: clean_snippet(snippet),
                });
                return;
            }
            out.hits.push(Hit {
                role: Role::Call,
                kind: ContractKind::Route,
                anchor: norm,
                raw_anchor: raw,
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(snippet),
                via,
            });
        }
        ResolvedExpr::Dynamic { partial_route, reason } => {
            if promote_dynamic_base_concat && reason.starts_with("dynamic URL concatenation") {
                if let Some(ref suf) = partial_route {
                    if route_has_literal_segment(suf) {
                        let base_via = reason
                            .split('`')
                            .nth(1)
                            .map(|b| format!("base `{}`", b));
                        out.hits.push(Hit {
                            role: Role::Call,
                            kind: ContractKind::Route,
                            anchor: suf.clone(),
                            raw_anchor: url_arg.to_string(),
                            lang: sf.lang,
                            file: sf.display_path.clone(),
                            line: line_no,
                            symbol: None,
                            snippet: clean_snippet(snippet),
                            via: base_via,
                        });
                        return;
                    }
                }
            }
            out.unresolved.push(UnresolvedHit {
                role_hint: Role::Call,
                kind: ContractKind::Route,
                partial_anchor: partial_route,
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                reason,
                snippet: clean_snippet(snippet),
            });
        }
    }
}

// ============================================================================
// Python Extractor
// ============================================================================

fn extract_python(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
    out: &mut FileExtractions,
) {
    static RE_ROUTER_DEF: OnceLock<Regex> = OnceLock::new();
    static RE_BP_DEF: OnceLock<Regex> = OnceLock::new();
    static RE_ROUTE_DEC: OnceLock<Regex> = OnceLock::new();
    static RE_DJANGO_PATH: OnceLock<Regex> = OnceLock::new();
    static RE_HTTP_CALL: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_PRODUCE: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_CONSUME_CTOR: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_SUB: OnceLock<Regex> = OnceLock::new();
    static RE_TOPICS_ASSIGN: OnceLock<Regex> = OnceLock::new();
    static RE_TABLENAME: OnceLock<Regex> = OnceLock::new();
    static RE_ENV_READ: OnceLock<Regex> = OnceLock::new();
    static RE_PY_CLASS: OnceLock<Regex> = OnceLock::new();
    static RE_SQL_LIT: OnceLock<Regex> = OnceLock::new();

    let re_router = RE_ROUTER_DEF.get_or_init(|| {
        Regex::new(r#"^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*APIRouter\s*\([^)]*prefix\s*=\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_bp = RE_BP_DEF.get_or_init(|| {
        Regex::new(r#"^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*Blueprint\s*\([^)]*url_prefix\s*=\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_dec = RE_ROUTE_DEC.get_or_init(|| {
        Regex::new(r#"^@([A-Za-z_][A-Za-z0-9_]*)\.(get|post|put|delete|patch|route|api_route)\s*\(\s*([^,)]+)"#).unwrap()
    });
    let re_django = RE_DJANGO_PATH.get_or_init(|| {
        Regex::new(r#"\bpath\s*\(\s*['"]([^'"]+)['"]\s*,"#).unwrap()
    });
    let re_http = RE_HTTP_CALL.get_or_init(|| {
        Regex::new(r#"\b(?:requests|httpx|client|session|http_client|aiohttp)\.(?:get|post|put|delete|patch)\s*\(\s*((?:[^(),]+|\([^()]*\))+)"#).unwrap()
    });
    let re_produce = RE_KAFKA_PRODUCE.get_or_init(|| {
        Regex::new(r#"\bproducer\.(?:send|produce|send_and_wait)\s*\(\s*([^,)]+)"#).unwrap()
    });
    let re_consume_ctor = RE_KAFKA_CONSUME_CTOR.get_or_init(|| {
        Regex::new(r#"\b(?:KafkaConsumer|AIOKafkaConsumer)\s*\("#).unwrap()
    });
    let re_sub = RE_KAFKA_SUB.get_or_init(|| {
        Regex::new(r#"(?:([A-Za-z_][A-Za-z0-9_.]*)\.)?subscribe\s*\("#).unwrap()
    });
    let re_topics_assign = RE_TOPICS_ASSIGN.get_or_init(|| {
        Regex::new(r#"^topics\s*=\s*\[([^\]]+)\]"#).unwrap()
    });
    let re_tablename = RE_TABLENAME.get_or_init(|| {
        Regex::new(r#"__tablename__\s*=\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_env = RE_ENV_READ.get_or_init(|| {
        Regex::new(r#"(?:os\.environ(?:\.get)?\s*[\[\(]\s*|os\.getenv\s*\(\s*)['"]([^'"]+)['"]"#).unwrap()
    });
    let re_class = RE_PY_CLASS.get_or_init(|| {
        Regex::new(r"^class\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(([^)]+)\)\s*:").unwrap()
    });
    let re_sql_lit = RE_SQL_LIT.get_or_init(|| {
        Regex::new(r#"['"]([^'"]*(?i)(?:SELECT|INSERT|UPDATE|DELETE)\s+[^'"]+)['"]"#).unwrap()
    });

    let lines: Vec<&str> = content.lines().collect();
    let mut router_prefixes: HashMap<String, String> = HashMap::new();
    let mut local_vars: HashMap<String, LocalVar> = HashMap::new();

    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        let line_no = idx + 1;
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if let Some(caps) = re_router.captures(trimmed) {
            router_prefixes.insert(
                caps.get(1).unwrap().as_str().to_string(),
                caps.get(2).unwrap().as_str().to_string(),
            );
        } else if trimmed.contains("APIRouter") && has_unclosed_paren(trimmed) {
            let (joined, _) = join_multiline_call(&lines, idx, 6);
            if let Some(caps) = re_router.captures(&joined) {
                router_prefixes.insert(
                    caps.get(1).unwrap().as_str().to_string(),
                    caps.get(2).unwrap().as_str().to_string(),
                );
            }
        }
        if let Some(caps) = re_bp.captures(trimmed) {
            router_prefixes.insert(
                caps.get(1).unwrap().as_str().to_string(),
                caps.get(2).unwrap().as_str().to_string(),
            );
        } else if trimmed.contains("Blueprint") && has_unclosed_paren(trimmed) {
            let (joined, _) = join_multiline_call(&lines, idx, 6);
            if let Some(caps) = re_bp.captures(&joined) {
                router_prefixes.insert(
                    caps.get(1).unwrap().as_str().to_string(),
                    caps.get(2).unwrap().as_str().to_string(),
                );
            }
        }

        // Track simple local string & dynamic f-string var assignments (for 1-hop resolution within file)
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let lhs = lhs.trim();
            let rhs = rhs.trim();
            if !lhs.is_empty()
                && !lhs.contains(' ')
                && !lhs.contains('.')
                && !lhs.contains('(')
            {
                if (rhs.starts_with('"') && rhs.ends_with('"') && rhs.len() >= 2)
                    || (rhs.starts_with('\'') && rhs.ends_with('\'') && rhs.len() >= 2)
                {
                    let val = &rhs[1..rhs.len() - 1];
                    local_vars.insert(lhs.to_string(), LocalVar::exact(val.to_string(), None));
                } else if (rhs.starts_with("f\"") && rhs.ends_with('"'))
                    || (rhs.starts_with("f'") && rhs.ends_with('\''))
                {
                    match resolve_expr(rhs, sf, indirection, &local_vars, true) {
                        ResolvedExpr::Exact { value, via, .. }
                            if value.starts_with('/')
                                || value.starts_with("http://")
                                || value.starts_with("https://") =>
                        {
                            local_vars.insert(lhs.to_string(), LocalVar::exact(value, via));
                        }
                        ResolvedExpr::Dynamic {
                            partial_route,
                            reason,
                        } => {
                            local_vars.insert(
                                lhs.to_string(),
                                LocalVar::DynamicRoute {
                                    partial_route,
                                    reason,
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
        }

        // FastAPI / Flask decorators (single-line or multi-line `@router.post(\n "/path",\n)`)
        let (dec_line, dec_end_idx): (Cow<'_, str>, usize) = if trimmed.starts_with('@') {
            if re_dec.is_match(trimmed) {
                (Cow::Borrowed(trimmed), idx)
            } else if has_unclosed_paren(trimmed) {
                let (joined, end_i) = join_multiline_call(&lines, idx, 6);
                (Cow::Owned(joined), end_i)
            } else {
                (Cow::Borrowed(trimmed), idx)
            }
        } else {
            (Cow::Borrowed(trimmed), idx)
        };
        if let Some(caps) = re_dec.captures(&dec_line) {
            let obj = caps.get(1).unwrap().as_str();
            if !is_non_route_receiver(obj) {
                let path_expr = caps.get(3).unwrap().as_str().trim();
                let sym = find_next_method_name(&lines, dec_end_idx + 1, Lang::Python);
                let prefix = router_prefixes.get(obj).map(|s| s.as_str()).unwrap_or("");
                match resolve_expr(path_expr, sf, indirection, &local_vars, true) {
                    ResolvedExpr::Exact { value, raw, via } => {
                        if is_valid_server_route_arg(&value, !prefix.is_empty()) {
                            let full = join_route_paths(prefix, &value);
                            let snippet = if !prefix.is_empty() {
                                format!("prefix=\"{}\" + {}", prefix, clean_snippet(&dec_line))
                            } else {
                                clean_snippet(&dec_line)
                            };
                            out.hits.push(Hit {
                                role: Role::Serve,
                                kind: ContractKind::Route,
                                anchor: normalize_route(&full),
                                raw_anchor: join_route_paths(prefix, &raw),
                                lang: Lang::Python,
                                file: sf.display_path.clone(),
                                line: line_no,
                                symbol: sym,
                                snippet,
                                via,
                            });
                        }
                    }
                    ResolvedExpr::Dynamic { partial_route, reason } => {
                        out.unresolved.push(UnresolvedHit {
                            role_hint: Role::Serve,
                            kind: ContractKind::Route,
                            partial_anchor: partial_route,
                            lang: Lang::Python,
                            file: sf.display_path.clone(),
                            line: line_no,
                            reason,
                            snippet: clean_snippet(&dec_line),
                        });
                    }
                }
            }
        }

        // Django path(...)
        if let Some(caps) = re_django.captures(trimmed) {
            let p = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::Serve,
                kind: ContractKind::Route,
                anchor: normalize_route(p),
                raw_anchor: p.to_string(),
                lang: Lang::Python,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // HTTP client calls (single-line or multi-line `requests.post(\n "http://...",\n)`)
        let http_line: Cow<'_, str> = if re_http.is_match(trimmed) {
            Cow::Borrowed(trimmed)
        } else if has_unclosed_paren(trimmed)
            && (trimmed.contains("requests.")
                || trimmed.contains("httpx.")
                || trimmed.contains("client.")
                || trimmed.contains("session.")
                || trimmed.contains("http_client.")
                || trimmed.contains("aiohttp."))
        {
            Cow::Owned(join_multiline_call(&lines, idx, 6).0)
        } else {
            Cow::Borrowed(trimmed)
        };
        for caps in re_http.captures_iter(&http_line) {
            let raw_arg = caps.get(1).unwrap().as_str().trim();
            let url_arg = raw_arg
                .strip_prefix("url")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
                .map(|s| s.trim())
                .unwrap_or(raw_arg);
            emit_http_call(url_arg, sf, line_no, &http_line, indirection, &local_vars, None, out);
        }

        // Kafka produce
        for caps in re_produce.captures_iter(trimmed) {
            let arg = caps.get(1).unwrap().as_str().trim();
            emit_topic_arg(arg, Role::Produce, sf, line_no, trimmed, indirection, &local_vars, out);
        }

        // Kafka consume ctor: KafkaConsumer("t1", "t2", ...) / AIOKafkaConsumer(...)
        if let Some(m) = re_consume_ctor.find(trimmed) {
            let window = if trimmed[m.end()..].contains(')') {
                trimmed[m.end()..].to_string()
            } else {
                let joined = lines[idx..(idx + 6).min(lines.len())].join(" ");
                joined.find('(').map(|p| joined[p + 1..].to_string()).unwrap_or_default()
            };
            let args_inner = strip_outer_call_args(&window);
            for raw_arg in split_top_level_comma(args_inner) {
                let arg = raw_arg.trim();
                if arg.is_empty() {
                    continue;
                }
                if arg.contains('=') {
                    break;
                }
                emit_topic_arg(arg, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
            }
        }

        // Generic subscribe(...) including `c.subscribe([...])`, `Consumer(...).subscribe([...])`, `subscribe(["..."])`
        if let Some(caps) = re_sub.captures(trimmed) {
            let full_match = caps.get(0).unwrap();
            let receiver = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let after_open = if trimmed[full_match.end()..].contains(')') {
                trimmed[full_match.end()..].to_string()
            } else {
                let joined = lines[idx..(idx + 6).min(lines.len())].join(" ");
                if let Some(pos) = joined.find("subscribe(") {
                    joined[pos + "subscribe(".len()..].to_string()
                } else {
                    trimmed[full_match.end()..].to_string()
                }
            };
            let args_inner = strip_outer_call_args(&after_open);
            let first_arg = split_top_level_comma(args_inner)
                .into_iter()
                .next()
                .unwrap_or_default();
            let raw_arg = first_arg.trim();
            let recv_lower = receiver.to_ascii_lowercase();
            let is_kafka_recv = recv_lower.contains("consumer")
                || recv_lower.contains("kafka")
                || trimmed.contains("Consumer(")
                || raw_arg.starts_with('[')
                || raw_arg.starts_with('"')
                || raw_arg.starts_with('\'');
            if is_kafka_recv && !raw_arg.is_empty() {
                if raw_arg.starts_with('[') && raw_arg.ends_with(']') {
                    for item in split_array_or_single(raw_arg) {
                        emit_topic_arg(&item, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
                    }
                } else {
                    emit_topic_arg(raw_arg, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
                }
            }
        }

        // `topics = [variable]` dynamic topic list detection!
        if let Some(caps) = re_topics_assign.captures(trimmed) {
            let inner = caps.get(1).unwrap().as_str();
            for item in split_top_level_comma(inner) {
                let it = item.trim();
                if it.is_empty() {
                    continue;
                }
                if let ResolvedExpr::Dynamic { reason, .. } =
                    resolve_expr(it, sf, indirection, &local_vars, false)
                {
                    out.unresolved.push(UnresolvedHit {
                        role_hint: Role::Consume,
                        kind: ContractKind::Topic,
                        partial_anchor: None,
                        lang: Lang::Python,
                        file: sf.display_path.clone(),
                        line: line_no,
                        reason: format!("dynamic topic list: {}", reason),
                        snippet: clean_snippet(trimmed),
                    });
                }
            }
        }

        // SQLAlchemy __tablename__
        if let Some(caps) = re_tablename.captures(trimmed) {
            let tbl = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::TableDef,
                kind: ContractKind::Table,
                anchor: normalize_table(tbl),
                raw_anchor: tbl.to_string(),
                lang: Lang::Python,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // Env reads
        for caps in re_env.captures_iter(trimmed) {
            let key = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: Lang::Python,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // DI / Subclassing
        if let Some(caps) = re_class.captures(trimmed) {
            let cls = caps.get(1).unwrap().as_str();
            let bases = caps.get(2).unwrap().as_str();
            for base in bases.split(',') {
                let b = base.trim().split('[').next().unwrap_or("").trim();
                if !b.is_empty() && !STD_SKIP_INTERFACES.contains(&b) {
                    out.hits.push(Hit {
                        role: Role::DiImpl,
                        kind: ContractKind::Di,
                        anchor: b.to_string(),
                        raw_anchor: b.to_string(),
                        lang: Lang::Python,
                        file: sf.display_path.clone(),
                        line: line_no,
                        symbol: Some(cls.to_string()),
                        snippet: clean_snippet(trimmed),
                        via: None,
                    });
                }
            }
        }

        // Inline SQL
        for caps in re_sql_lit.captures_iter(trimmed) {
            extract_sql_queries_from_str(caps.get(1).unwrap().as_str(), sf, line_no, trimmed, out);
        }
    }
}

fn emit_topic_arg(
    arg: &str,
    role: Role,
    sf: &SourceFile,
    line_no: usize,
    snippet: &str,
    indirection: &IndirectionIndex,
    local_vars: &HashMap<String, LocalVar>,
    out: &mut FileExtractions,
) {
    match resolve_expr(arg, sf, indirection, local_vars, false) {
        ResolvedExpr::Exact { value, raw, via } => {
            out.hits.push(Hit {
                role,
                kind: ContractKind::Topic,
                anchor: value,
                raw_anchor: raw,
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(snippet),
                via,
            });
        }
        ResolvedExpr::Dynamic { partial_route, reason } => {
            out.unresolved.push(UnresolvedHit {
                role_hint: role,
                kind: ContractKind::Topic,
                partial_anchor: partial_route,
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                reason,
                snippet: clean_snippet(snippet),
            });
        }
    }
}

// ============================================================================
// TypeScript & JavaScript Extractor
// ============================================================================

fn extract_ts_js(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
    out: &mut FileExtractions,
) {
    static RE_APP_USE: OnceLock<Regex> = OnceLock::new();
    static RE_EXPRESS_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_NEST_CTRL: OnceLock<Regex> = OnceLock::new();
    static RE_NEST_METHOD: OnceLock<Regex> = OnceLock::new();
    static RE_FETCH: OnceLock<Regex> = OnceLock::new();
    static RE_AXIOS_CALL: OnceLock<Regex> = OnceLock::new();
    static RE_AXIOS_CREATE: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKAJS_PRODUCE: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKAJS_SUB: OnceLock<Regex> = OnceLock::new();
    static RE_JS_TOPICS_ARR: OnceLock<Regex> = OnceLock::new();
    static RE_ENTITY_TABLE: OnceLock<Regex> = OnceLock::new();
    static RE_ENV_DOT: OnceLock<Regex> = OnceLock::new();
    static RE_ENV_BRACKET: OnceLock<Regex> = OnceLock::new();
    static RE_TS_IMPL: OnceLock<Regex> = OnceLock::new();
    static RE_SQL_LIT: OnceLock<Regex> = OnceLock::new();
    static RE_NEXT_EXPORT: OnceLock<Regex> = OnceLock::new();

    let re_app_use = RE_APP_USE.get_or_init(|| {
        Regex::new(r#"\.use\s*\(\s*['"]([^'"]+)['"]\s*,\s*([A-Za-z_][A-Za-z0-9_]*)"#).unwrap()
    });
    let re_express = RE_EXPRESS_ROUTE.get_or_init(|| {
        Regex::new(r#"\b([A-Za-z_][A-Za-z0-9_]*)\.(get|post|put|delete|patch|all)\s*\(\s*(['"`][^'"`]+['"`])(\s*,)?"#).unwrap()
    });
    let re_nest_ctrl = RE_NEST_CTRL.get_or_init(|| {
        Regex::new(r#"@Controller\s*\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap()
    });
    let re_nest_method = RE_NEST_METHOD.get_or_init(|| {
        Regex::new(r#"@(Get|Post|Put|Delete|Patch)\s*\(\s*(?:['"]([^'"]*)['"])?\s*\)"#).unwrap()
    });
    let re_fetch = RE_FETCH.get_or_init(|| {
        Regex::new(r#"\bfetch\s*\(\s*((?:[^(),]+|\([^()]*\))+)"#).unwrap()
    });
    let re_axios_call = RE_AXIOS_CALL.get_or_init(|| {
        Regex::new(r#"\b(axios|api|client|http|httpClient|ky|got)\.(get|post|put|delete|patch)\s*(?:<[^>]*>)?\s*\(\s*((?:[^(),]+|\([^()]*\))+)"#).unwrap()
    });
    let re_axios_create = RE_AXIOS_CREATE.get_or_init(|| {
        Regex::new(r#"(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*axios\.create\s*\([^)]*baseURL\s*:\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_kafka_produce = RE_KAFKAJS_PRODUCE.get_or_init(|| {
        Regex::new(r#"producer\.send\s*\(\s*\{[^}]*topic\s*:\s*([^,}]+)"#).unwrap()
    });
    let re_kafka_sub = RE_KAFKAJS_SUB.get_or_init(|| {
        Regex::new(r#"consumer\.subscribe\s*\(\s*\{[^}]*topics?\s*:\s*(\[[^\]]+\]|[^,}\s]+)"#).unwrap()
    });
    let re_js_topics_arr = RE_JS_TOPICS_ARR.get_or_init(|| {
        Regex::new(r#"\btopics\s*[:=]\s*\[([^\]]+)\]"#).unwrap()
    });
    let re_entity = RE_ENTITY_TABLE.get_or_init(|| {
        Regex::new(r#"(?:@Entity|pgTable|mysqlTable|sqliteTable)\s*\(\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_env_dot = RE_ENV_DOT.get_or_init(|| {
        Regex::new(r"\b(?:process\.env|import\.meta\.env)\.([A-Za-z_][A-Za-z0-9_]*)").unwrap()
    });
    let re_env_br = RE_ENV_BRACKET.get_or_init(|| {
        Regex::new(r#"\bprocess\.env\s*\[\s*['"]([^'"]+)['"]\s*\]"#).unwrap()
    });
    let re_ts_impl = RE_TS_IMPL.get_or_init(|| {
        Regex::new(r"\bclass\s+([A-Za-z_][A-Za-z0-9_]*)[^{]*\bimplements\s+([A-Za-z0-9_,\s<>]+)").unwrap()
    });
    let re_sql_lit = RE_SQL_LIT.get_or_init(|| {
        Regex::new(r#"['"`]([^'"`]*(?i)(?:SELECT|INSERT|UPDATE|DELETE)\s+[^'"`]+)['"`]"#).unwrap()
    });
    let re_next_export = RE_NEXT_EXPORT.get_or_init(|| {
        Regex::new(r"\bexport\s+(?:async\s+)?function\s+(GET|POST|PUT|DELETE|PATCH)\b|\bexport\s+default\b").unwrap()
    });

    let lines: Vec<&str> = content.lines().collect();
    let mut router_prefixes: HashMap<String, String> = HashMap::new();
    let mut client_base_urls: HashMap<String, String> = HashMap::new();
    let mut local_vars: HashMap<String, LocalVar> = HashMap::new();

    // Check Next.js App Router / Pages API file-based routes
    if let Some(next_route) = derive_nextjs_api_route(&sf.display_path) {
        for (idx, line) in lines.iter().enumerate() {
            if let Some(caps) = re_next_export.captures(line) {
                let sym = caps.get(1).map(|m| m.as_str().to_string());
                out.hits.push(Hit {
                    role: Role::Serve,
                    kind: ContractKind::Route,
                    anchor: normalize_route(&next_route),
                    raw_anchor: next_route.clone(),
                    lang: sf.lang,
                    file: sf.display_path.clone(),
                    line: idx + 1,
                    symbol: sym,
                    snippet: clean_snippet(line),
                    via: Some("Next.js file route".to_string()),
                });
            }
        }
    }

    // Pass 1: collect router prefixes (`app.use("/api/v1/orders", router)`), axios.create baseURLs
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(caps) = re_app_use.captures(trimmed) {
            router_prefixes.insert(
                caps.get(2).unwrap().as_str().to_string(),
                caps.get(1).unwrap().as_str().to_string(),
            );
        }
        if let Some(caps) = re_axios_create.captures(trimmed) {
            client_base_urls.insert(
                caps.get(1).unwrap().as_str().to_string(),
                caps.get(2).unwrap().as_str().to_string(),
            );
        } else if trimmed.contains("axios.create(") && has_unclosed_paren(trimmed) {
            let (joined, _) = join_multiline_call(&lines, idx, 6);
            if let Some(caps) = re_axios_create.captures(&joined) {
                client_base_urls.insert(
                    caps.get(1).unwrap().as_str().to_string(),
                    caps.get(2).unwrap().as_str().to_string(),
                );
            }
        }
    }

    let mut nest_ctrl_prefix: Option<String> = None;

    static RE_LOCAL_BINDING: OnceLock<Regex> = OnceLock::new();
    let re_local_binding = RE_LOCAL_BINDING.get_or_init(|| {
        Regex::new(r#"^(?:export\s+)?(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*[^=]+)?\s*=\s*(.+?)\s*;?\s*$"#).unwrap()
    });

    // Multi-line helper for KafkaJS `producer.send({\n topic: ... \n})`
    let mut i = 0;
    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();
        let line_no = i + 1;
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('*') {
            i += 1;
            continue;
        }

        // Local string, template literal (`const endpoint = `${getApiBase()}/orders/${action}``), or route concat binding
        if let Some(caps) = re_local_binding.captures(trimmed) {
            let var_name = caps.get(1).unwrap().as_str();
            let rhs = caps.get(2).unwrap().as_str().trim();
            if (rhs.starts_with('"') && rhs.ends_with('"') && rhs.len() >= 2)
                || (rhs.starts_with('\'') && rhs.ends_with('\'') && rhs.len() >= 2)
            {
                local_vars.insert(
                    var_name.to_string(),
                    LocalVar::exact(rhs[1..rhs.len() - 1].to_string(), None),
                );
            } else if rhs.starts_with('`') && rhs.ends_with('`') && rhs.len() >= 2 {
                if !rhs.contains("${") {
                    local_vars.insert(
                        var_name.to_string(),
                        LocalVar::exact(rhs[1..rhs.len() - 1].to_string(), None),
                    );
                } else {
                    match resolve_expr(rhs, sf, indirection, &local_vars, true) {
                        ResolvedExpr::Exact { value, via, .. }
                            if value.starts_with('/')
                                || value.starts_with("http://")
                                || value.starts_with("https://") =>
                        {
                            local_vars.insert(var_name.to_string(), LocalVar::exact(value, via));
                        }
                        ResolvedExpr::Dynamic {
                            partial_route,
                            reason,
                        } => {
                            local_vars.insert(
                                var_name.to_string(),
                                LocalVar::DynamicRoute {
                                    partial_route,
                                    reason,
                                },
                            );
                        }
                        _ => {}
                    }
                }
            } else if rhs.contains('+') && rhs.contains('/') {
                match resolve_expr(rhs, sf, indirection, &local_vars, true) {
                    ResolvedExpr::Exact { value, via, .. }
                        if value.starts_with('/')
                            || value.starts_with("http://")
                            || value.starts_with("https://") =>
                    {
                        local_vars.insert(var_name.to_string(), LocalVar::exact(value, via));
                    }
                    ResolvedExpr::Dynamic {
                        partial_route: Some(pr),
                        reason,
                    } => {
                        local_vars.insert(
                            var_name.to_string(),
                            LocalVar::DynamicRoute {
                                partial_route: Some(pr),
                                reason,
                            },
                        );
                    }
                    _ => {}
                }
            }
        }

        // NestJS @Controller + @Get/@Post...
        if let Some(caps) = re_nest_ctrl.captures(trimmed) {
            nest_ctrl_prefix = Some(caps.get(1).unwrap().as_str().to_string());
        }
        if let Some(caps) = re_nest_method.captures(trimmed) {
            let sub = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let prefix = nest_ctrl_prefix.as_deref().unwrap_or("");
            let full = join_route_paths(prefix, sub);
            let sym = find_next_method_name(&lines, i + 1, sf.lang);
            out.hits.push(Hit {
                role: Role::Serve,
                kind: ContractKind::Route,
                anchor: normalize_route(&full),
                raw_anchor: full,
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: sym,
                snippet: if !prefix.is_empty() {
                    format!("@Controller(\"{}\") + {}", prefix, clean_snippet(trimmed))
                } else {
                    clean_snippet(trimmed)
                },
                via: None,
            });
        }

        // Express / Fastify / Hono routes (exclude HTTP clients, headers, maps, dicts, caches)
        if let Some(caps) = re_express.captures(trimmed) {
            let obj = caps.get(1).unwrap().as_str();
            let has_comma = caps.get(4).is_some();
            if !is_non_route_receiver(obj) && obj != "http" && has_comma {
                let path_lit = caps.get(3).unwrap().as_str();
                let inner = &path_lit[1..path_lit.len() - 1];
                if is_valid_server_route_arg(inner, router_prefixes.contains_key(obj)) {
                    let prefix = router_prefixes.get(obj).map(|s| s.as_str()).unwrap_or("");
                    let full = join_route_paths(prefix, inner);
                    out.hits.push(Hit {
                        role: Role::Serve,
                        kind: ContractKind::Route,
                        anchor: normalize_route(&full),
                        raw_anchor: full,
                        lang: sf.lang,
                        file: sf.display_path.clone(),
                        line: line_no,
                        symbol: None,
                        snippet: clean_snippet(trimmed),
                        via: None,
                    });
                }
            }
        }

        // fetch(...) (single-line or multi-line `fetch(\n "/api/...",\n)`)
        static RE_FETCH_OPEN: OnceLock<Regex> = OnceLock::new();
        let re_fetch_open = RE_FETCH_OPEN.get_or_init(|| Regex::new(r"\bfetch\s*\(").unwrap());
        let fetch_line: Cow<'_, str> = if re_fetch.is_match(trimmed) {
            Cow::Borrowed(trimmed)
        } else if has_unclosed_paren(trimmed) && re_fetch_open.is_match(trimmed) {
            Cow::Owned(join_multiline_call(&lines, i, 6).0)
        } else {
            Cow::Borrowed(trimmed)
        };
        for caps in re_fetch.captures_iter(&fetch_line) {
            let url_arg = caps.get(1).unwrap().as_str().trim();
            emit_http_call(url_arg, sf, line_no, &fetch_line, indirection, &local_vars, None, out);
        }

        // axios / api / client HTTP calls (single-line or multi-line `axios.post(\n "/api/...",\n)`)
        let axios_line: Cow<'_, str> = if re_axios_call.is_match(trimmed) {
            Cow::Borrowed(trimmed)
        } else if has_unclosed_paren(trimmed)
            && (trimmed.contains("axios.")
                || trimmed.contains("api.")
                || trimmed.contains("client.")
                || trimmed.contains("http.")
                || trimmed.contains("httpClient.")
                || trimmed.contains("ky.")
                || trimmed.contains("got."))
        {
            Cow::Owned(join_multiline_call(&lines, i, 6).0)
        } else {
            Cow::Borrowed(trimmed)
        };
        for caps in re_axios_call.captures_iter(&axios_line) {
            let client_name = caps.get(1).unwrap().as_str();
            let url_arg = caps.get(3).unwrap().as_str().trim();
            let base = client_base_urls.get(client_name).map(|s| s.as_str());
            emit_http_call(url_arg, sf, line_no, &axios_line, indirection, &local_vars, base, out);
        }

        // KafkaJS producer.send / consumer.subscribe (check window of 1..4 lines)
        if trimmed.contains("producer.send(") {
            let window = lines[i..(i + 4).min(lines.len())].join(" ");
            if let Some(caps) = re_kafka_produce.captures(&window) {
                let arg = caps.get(1).unwrap().as_str().trim();
                emit_topic_arg(arg, Role::Produce, sf, line_no, trimmed, indirection, &local_vars, out);
            }
        }
        if trimmed.contains("consumer.subscribe(") {
            let window = lines[i..(i + 4).min(lines.len())].join(" ");
            if let Some(caps) = re_kafka_sub.captures(&window) {
                let arg = caps.get(1).unwrap().as_str().trim();
                if arg.starts_with('[') && arg.ends_with(']') {
                    for item in split_array_or_single(arg) {
                        emit_topic_arg(&item, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
                    }
                } else {
                    emit_topic_arg(arg, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
                }
            }
        } else if let Some(caps) = re_js_topics_arr.captures(trimmed) {
            let inner = caps.get(1).unwrap().as_str();
            for item in split_top_level_comma(inner) {
                let it = item.trim();
                if it.is_empty() {
                    continue;
                }
                if let ResolvedExpr::Dynamic { reason, .. } =
                    resolve_expr(it, sf, indirection, &local_vars, false)
                {
                    out.unresolved.push(UnresolvedHit {
                        role_hint: Role::Consume,
                        kind: ContractKind::Topic,
                        partial_anchor: None,
                        lang: sf.lang,
                        file: sf.display_path.clone(),
                        line: line_no,
                        reason: format!("dynamic topic list: {}", reason),
                        snippet: clean_snippet(trimmed),
                    });
                }
            }
        }

        // Table definitions (TypeORM / Drizzle)
        if let Some(caps) = re_entity.captures(trimmed) {
            let tbl = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::TableDef,
                kind: ContractKind::Table,
                anchor: normalize_table(tbl),
                raw_anchor: tbl.to_string(),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // Env reads
        for caps in re_env_dot.captures_iter(trimmed) {
            let key = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }
        for caps in re_env_br.captures_iter(trimmed) {
            let key = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: sf.lang,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // DI implements
        if let Some(caps) = re_ts_impl.captures(trimmed) {
            let cls = caps.get(1).unwrap().as_str();
            for iface in caps.get(2).unwrap().as_str().split(',') {
                let clean = iface.trim().split('<').next().unwrap_or("").trim();
                if !clean.is_empty() && !STD_SKIP_INTERFACES.contains(&clean) {
                    out.hits.push(Hit {
                        role: Role::DiImpl,
                        kind: ContractKind::Di,
                        anchor: clean.to_string(),
                        raw_anchor: clean.to_string(),
                        lang: sf.lang,
                        file: sf.display_path.clone(),
                        line: line_no,
                        symbol: Some(cls.to_string()),
                        snippet: clean_snippet(trimmed),
                        via: None,
                    });
                }
            }
        }

        // Inline SQL
        for caps in re_sql_lit.captures_iter(trimmed) {
            extract_sql_queries_from_str(caps.get(1).unwrap().as_str(), sf, line_no, trimmed, out);
        }

        i += 1;
    }
}

fn derive_nextjs_api_route(display_path: &str) -> Option<String> {
    let p = format!("/{}", display_path.replace('\\', "/").trim_start_matches('/'));
    if let Some(idx) = p.find("/app/api/") {
        let rest = &p[idx + 4..]; // starts with `/api/...`
        if let Some(stripped) = rest
            .strip_suffix("/route.ts")
            .or_else(|| rest.strip_suffix("/route.tsx"))
            .or_else(|| rest.strip_suffix("/route.js"))
            .or_else(|| rest.strip_suffix("/route.jsx"))
        {
            return Some(stripped.to_string());
        }
    }
    if let Some(idx) = p.find("/pages/api/") {
        let rest = &p[idx + 6..]; // starts with `/api/...`
        let without_ext = rest
            .strip_suffix(".ts")
            .or_else(|| rest.strip_suffix(".tsx"))
            .or_else(|| rest.strip_suffix(".js"))
            .or_else(|| rest.strip_suffix(".jsx"))?;
        let cleaned = without_ext.strip_suffix("/index").unwrap_or(without_ext);
        return Some(cleaned.to_string());
    }
    None
}

// ============================================================================
// Go Extractor
// ============================================================================

fn extract_go(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
    out: &mut FileExtractions,
) {
    static RE_GROUP: OnceLock<Regex> = OnceLock::new();
    static RE_ROUTE_CALL: OnceLock<Regex> = OnceLock::new();
    static RE_HTTP_CLIENT: OnceLock<Regex> = OnceLock::new();
    static RE_FMT_SPRINTF: OnceLock<Regex> = OnceLock::new();
    static RE_GO_VAR_ASSIGN: OnceLock<Regex> = OnceLock::new();
    static RE_GO_STR_ASSIGN: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_PRODUCE_OPEN: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_CONSUME_OPEN: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_TOPIC_FIELD: OnceLock<Regex> = OnceLock::new();
    static RE_KAFKA_TOPICS_SLICE: OnceLock<Regex> = OnceLock::new();
    static RE_SUB_TOPICS: OnceLock<Regex> = OnceLock::new();
    static RE_TABLE_NAME: OnceLock<Regex> = OnceLock::new();
    static RE_ENV_GO: OnceLock<Regex> = OnceLock::new();
    static RE_SQL_GO: OnceLock<Regex> = OnceLock::new();

    let re_group = RE_GROUP.get_or_init(|| {
        Regex::new(r#"([A-Za-z_][A-Za-z0-9_]*)\s*:=\s*[A-Za-z_][A-Za-z0-9_]*\.Group\s*\(\s*"([^"]+)""#).unwrap()
    });
    let re_route = RE_ROUTE_CALL.get_or_init(|| {
        Regex::new(r#"\b([A-Za-z_][A-Za-z0-9_]*)\.(HandleFunc|Handle|GET|POST|PUT|DELETE|PATCH|Get|Post|Put|Delete|Patch)\s*\(\s*"([^"]*)"(\s*,)?"#).unwrap()
    });
    let re_http_client = RE_HTTP_CLIENT.get_or_init(|| {
        Regex::new(r#"\b([A-Za-z_][A-Za-z0-9_]*)\.(Get|Post|Head|PostForm|Do)\s*\("#).unwrap()
    });
    let re_fmt_sprintf = RE_FMT_SPRINTF.get_or_init(|| {
        Regex::new(r#"\bfmt\.Sprintf\s*\(\s*"([^"]+)"(?:\s*,\s*([^,)]+))?"#).unwrap()
    });
    let re_var_assign = RE_GO_VAR_ASSIGN.get_or_init(|| {
        Regex::new(r#"^\s*(?:var\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:?=\s*(fmt\.Sprintf\s*\([^;]+)"#).unwrap()
    });
    let re_str_assign = RE_GO_STR_ASSIGN.get_or_init(|| {
        Regex::new(r#"^\s*(?:const|var)?\s*([A-Za-z_][A-Za-z0-9_]*)(?:\s+string)?\s*:?=\s*"([^"]+)""#).unwrap()
    });
    let re_produce_open = RE_KAFKA_PRODUCE_OPEN.get_or_init(|| {
        Regex::new(r"\b(?:kafka\.Writer|kafka\.Message|sarama\.ProducerMessage|ProducerConfig)\s*\{").unwrap()
    });
    let re_consume_open = RE_KAFKA_CONSUME_OPEN.get_or_init(|| {
        Regex::new(r"\b(?:kafka\.ReaderConfig|kafka\.Reader|ConsumerConfig|ConsumerGroupConfig|ReaderConfig)\s*\{").unwrap()
    });
    let re_topic_field = RE_KAFKA_TOPIC_FIELD.get_or_init(|| {
        Regex::new(r#"\bTopic\s*:\s*([^,}\s]+)"#).unwrap()
    });
    let re_topics_slice = RE_KAFKA_TOPICS_SLICE.get_or_init(|| {
        Regex::new(r#"\bTopics\s*:\s*\[\]string\s*\{([^}]+)\}"#).unwrap()
    });
    let re_sub_topics = RE_SUB_TOPICS.get_or_init(|| {
        Regex::new(r#"\bSubscribeTopics\s*\("#).unwrap()
    });
    let re_table_name = RE_TABLE_NAME.get_or_init(|| {
        Regex::new(r#"TableName\s*\(\)\s*string\s*\{\s*return\s*"([^"]+)""#).unwrap()
    });
    let re_env_go = RE_ENV_GO.get_or_init(|| {
        Regex::new(r#"\b(?:os\.Getenv|os\.LookupEnv|viper\.Get\w*)\s*\(\s*"([^"]+)""#).unwrap()
    });
    let re_sql_go = RE_SQL_GO.get_or_init(|| {
        Regex::new(r#"["`]([^"`]*(?i)(?:SELECT|INSERT|UPDATE|DELETE)\s+[^"`]+)["`]"#).unwrap()
    });

    let lines: Vec<&str> = content.lines().collect();
    let mut group_prefixes: HashMap<String, String> = HashMap::new();
    let mut local_vars: HashMap<String, LocalVar> = HashMap::new();
    let mut kafka_role_stack: Vec<(Role, i32)> = Vec::new();
    let mut brace_depth: i32 = 0;

    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        let line_no = idx + 1;
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }

        if let Some(caps) = re_group.captures(trimmed) {
            group_prefixes.insert(
                caps.get(1).unwrap().as_str().to_string(),
                caps.get(2).unwrap().as_str().to_string(),
            );
        }

        if let Some(caps) = re_str_assign.captures(trimmed) {
            local_vars.insert(
                caps.get(1).unwrap().as_str().to_string(),
                LocalVar::exact(caps.get(2).unwrap().as_str().to_string(), None),
            );
        } else if trimmed.contains('+') && trimmed.contains('/') {
            // Track local URL concatenation assignments like `u := baseURL + "/ingest"` for 1-hop HTTP calls
            static RE_GO_CONCAT_ASSIGN: OnceLock<Regex> = OnceLock::new();
            let re_ca = RE_GO_CONCAT_ASSIGN.get_or_init(|| {
                Regex::new(r#"^\s*(?:var\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:?=\s*(.+)$"#).unwrap()
            });
            if let Some(caps) = re_ca.captures(trimmed) {
                let var_name = caps.get(1).unwrap().as_str();
                let rhs = caps.get(2).unwrap().as_str().trim();
                match resolve_expr(rhs, sf, indirection, &local_vars, true) {
                    ResolvedExpr::Exact { value, via, .. } if value.contains('/') => {
                        local_vars.insert(var_name.to_string(), LocalVar::exact(value, via));
                    }
                    ResolvedExpr::Dynamic {
                        partial_route: Some(suf),
                        reason,
                    } if reason.starts_with("dynamic URL concatenation")
                        && route_has_literal_segment(&suf) =>
                    {
                        let base_via = reason.split('`').nth(1).map(|b| format!("base `{}`", b));
                        local_vars.insert(var_name.to_string(), LocalVar::exact(suf, base_via));
                    }
                    _ => {}
                }
            }
        }

        // Track entering Kafka producer/consumer struct literals (supports multi-line structs of any length)
        if re_produce_open.is_match(trimmed) {
            kafka_role_stack.push((Role::Produce, brace_depth));
        } else if re_consume_open.is_match(trimmed) {
            kafka_role_stack.push((Role::Consume, brace_depth));
        }

        let mut line_handled_route = false;
        if let Some(caps) = re_route.captures(trimmed) {
            let obj = caps.get(1).unwrap().as_str();
            let method = caps.get(2).unwrap().as_str();
            let path = caps.get(3).unwrap().as_str();
            let has_comma = caps.get(4).is_some();
            let is_servemux_method = matches!(method, "HandleFunc" | "Handle");
            let is_title_method = matches!(method, "Get" | "Post" | "Put" | "Delete" | "Patch");

            let receiver_ok = is_servemux_method || !is_go_non_router_receiver(obj);
            let arity_ok = !is_title_method || has_comma;
            let path_ok = is_valid_server_route_arg(path, group_prefixes.contains_key(obj));

            if receiver_ok && arity_ok && path_ok {
                let prefix = group_prefixes.get(obj).map(|s| s.as_str()).unwrap_or("");
                let full = join_route_paths(prefix, path);
                let norm = normalize_route(&full);
                line_handled_route = true;
                out.hits.push(Hit {
                    role: Role::Serve,
                    kind: ContractKind::Route,
                    anchor: norm,
                    raw_anchor: if prefix.is_empty() {
                        path.to_string()
                    } else {
                        full
                    },
                    lang: Lang::Go,
                    file: sf.display_path.clone(),
                    line: line_no,
                    symbol: None,
                    snippet: clean_snippet(trimmed),
                    via: None,
                });
            }
        }

        let mut line_handled_http = false;
        for caps in re_http_client.captures_iter(trimmed) {
            let full_m = caps.get(0).unwrap();
            let obj = caps.get(1).unwrap().as_str();
            let method = caps.get(2).unwrap().as_str();
            // Skip obvious non-HTTP-client getters (headers, query params, maps, dicts, caches, env, db)
            let obj_lower = obj.to_ascii_lowercase();
            let is_getter_receiver = is_non_route_receiver(obj)
                && !matches!(obj_lower.as_str(), "client" | "httpclient" | "api");
            if is_getter_receiver {
                continue;
            }
            // If this line was already recognized as a server router registration (e.g. `r.Get("/users", handler)`), don't treat it as an HTTP client call
            if line_handled_route && matches!(method, "Get" | "Post") {
                continue;
            }

            let after_open = if trimmed[full_m.end()..].contains(')') {
                trimmed[full_m.end()..].to_string()
            } else {
                let joined = lines[idx..(idx + 6).min(lines.len())].join(" ");
                if let Some(pos) = joined.find(full_m.as_str()) {
                    joined[pos + full_m.as_str().len()..].to_string()
                } else {
                    trimmed[full_m.end()..].to_string()
                }
            };
            let args_slice = strip_outer_call_args(&after_open);
            let args = split_top_level_comma(args_slice);
            if args.is_empty() {
                continue;
            }

            if method == "Do" {
                if trimmed.contains("http.NewRequest") {
                    continue;
                }
                // Only treat `<ident>.Do(...)` as a direct URL call if an argument is a URL literal or `<expr> + "/..."` concat
                for raw_arg in &args {
                    let a = raw_arg.trim();
                    let is_url_expr = unquote_literal(a)
                        .map(|s| s.starts_with("http://") || s.starts_with("https://"))
                        .unwrap_or(false)
                        || (a.contains('+') && a.contains('/'));
                    if is_url_expr {
                        line_handled_http = true;
                        emit_go_http_call(a, sf, line_no, trimmed, indirection, &local_vars, out);
                    }
                }
                continue;
            }

            let arg0 = args[0].trim();
            let arg0_is_http_lit = unquote_literal(arg0)
                .map(|s| s.starts_with("http://") || s.starts_with("https://"))
                .unwrap_or(false);
            let arg0_is_route_concat = arg0.contains('+')
                && split_top_level_plus(arg0)
                    .iter()
                    .any(|p| unquote_literal(p.trim()).map(|s| s.contains('/')).unwrap_or(false));
            let arg0_is_sprintf = arg0.starts_with("fmt.Sprintf(");
            let looks_like_http_client = obj == "http"
                || method == "PostForm"
                || obj_lower.contains("http")
                || obj_lower.contains("client")
                || arg0_is_http_lit
                || arg0_is_route_concat
                || arg0_is_sprintf;

            if looks_like_http_client && !arg0.is_empty() {
                line_handled_http = true;
                emit_go_http_call(arg0, sf, line_no, trimmed, indirection, &local_vars, out);
            }
        }
        if trimmed.contains("http.NewRequest") {
            // Handle NewRequest(method, url, body) vs NewRequestWithContext(ctx, method, url, body)
            // (supports both single-line and multi-line calls)
            if let Some(open) = trimmed.find("http.NewRequest") {
                let is_ctx = trimmed[open..].starts_with("http.NewRequestWithContext");
                if let Some(paren) = trimmed[open..].find('(') {
                    let after_start = open + paren + 1;
                    let after_open = if trimmed[after_start..].contains(')') {
                        trimmed[after_start..].to_string()
                    } else {
                        let joined = lines[idx..(idx + 6).min(lines.len())].join(" ");
                        let needle = if is_ctx {
                            "http.NewRequestWithContext("
                        } else {
                            "http.NewRequest("
                        };
                        if let Some(pos) = joined.find(needle) {
                            joined[pos + needle.len()..].to_string()
                        } else {
                            trimmed[after_start..].to_string()
                        }
                    };
                    let args_slice = strip_outer_call_args(&after_open);
                    let args = split_top_level_comma(args_slice);
                    let url_idx = if is_ctx { 2 } else { 1 };
                    if let Some(url_arg) = args.get(url_idx) {
                        line_handled_http = true;
                        emit_go_http_call(
                            url_arg.trim(),
                            sf,
                            line_no,
                            trimmed,
                            indirection,
                            &local_vars,
                            out,
                        );
                    }
                }
            }
        }

        // Standalone Go HTTP URLs built with `fmt.Sprintf("%s/api/v1/orders/%s", baseURL, id)`
        if !line_handled_http && trimmed.contains("fmt.Sprintf(") {
            let assign_var = re_var_assign
                .captures(trimmed)
                .and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
            for caps in re_fmt_sprintf.captures_iter(trimmed) {
                let fmt_str = caps.get(1).unwrap().as_str();
                if is_go_sprintf_file_path(fmt_str) {
                    continue;
                }
                let is_http_fmt = fmt_str.starts_with("http://")
                    || fmt_str.starts_with("https://")
                    || detect_dynamic_prefix_route(fmt_str)
                        .map(|(_, suf)| {
                            is_qualified_api_route(&suf)
                                || assign_var
                                    .as_deref()
                                    .map(|v| {
                                        let vl = v.to_ascii_lowercase();
                                        vl.contains("url") || vl.contains("endpoint") || vl.contains("uri")
                                    })
                                    .unwrap_or(false)
                        })
                        .unwrap_or(false);
                if is_http_fmt {
                    let full_call = if let Some(start) = trimmed.find("fmt.Sprintf(") {
                        let inner = strip_outer_call_args(&trimmed[start + "fmt.Sprintf(".len()..]);
                        format!("fmt.Sprintf({})", inner)
                    } else {
                        caps.get(0).unwrap().as_str().to_string()
                    };
                    match resolve_expr(&full_call, sf, indirection, &local_vars, true) {
                        ResolvedExpr::Exact { value, raw, via } => {
                            let norm = normalize_route(&value);
                            if norm.contains('*') && !route_has_literal_segment(&norm) {
                                out.unresolved.push(UnresolvedHit {
                                    role_hint: Role::Call,
                                    kind: ContractKind::Route,
                                    partial_anchor: Some(norm),
                                    lang: Lang::Go,
                                    file: sf.display_path.clone(),
                                    line: line_no,
                                    reason: format!(
                                        "all-wildcard dynamic format URL `{}` (no literal route segments)",
                                        raw
                                    ),
                                    snippet: clean_snippet(trimmed),
                                });
                            } else {
                                if let Some(ref v) = assign_var {
                                    local_vars.insert(v.clone(), LocalVar::exact(norm.clone(), via.clone()));
                                }
                                out.hits.push(Hit {
                                    role: Role::Call,
                                    kind: ContractKind::Route,
                                    anchor: norm,
                                    raw_anchor: raw,
                                    lang: Lang::Go,
                                    file: sf.display_path.clone(),
                                    line: line_no,
                                    symbol: None,
                                    snippet: clean_snippet(trimmed),
                                    via,
                                });
                            }
                        }
                        ResolvedExpr::Dynamic { partial_route, reason } => {
                            out.unresolved.push(UnresolvedHit {
                                role_hint: Role::Call,
                                kind: ContractKind::Route,
                                partial_anchor: partial_route,
                                lang: Lang::Go,
                                file: sf.display_path.clone(),
                                line: line_no,
                                reason,
                                snippet: clean_snippet(trimmed),
                            });
                        }
                    }
                }
            }
        }

        // Kafka Topic field (`Topic: "..."`) inside active Producer/Consumer struct OR standalone consumer config
        let current_kafka_role = kafka_role_stack.last().map(|(r, _)| *r);
        let inline_producer = re_produce_open.is_match(trimmed);
        let inline_consumer = re_consume_open.is_match(trimmed);
        if let Some(caps) = re_topic_field.captures(trimmed) {
            let arg = caps.get(1).unwrap().as_str().trim();
            let role = if inline_producer {
                Role::Produce
            } else if inline_consumer {
                Role::Consume
            } else if let Some(r) = current_kafka_role {
                r
            } else {
                // Standalone `Topic: "..."` config defaults to CONSUME when it looks like a topic literal or const
                Role::Consume
            };
            let is_contextual = inline_producer || inline_consumer || current_kafka_role.is_some();
            if is_contextual || arg.starts_with('"') || arg.starts_with('`') || arg.starts_with("fmt.Sprintf(") {
                emit_topic_arg(arg, role, sf, line_no, trimmed, indirection, &local_vars, out);
            }
        }

        // `Topics: []string{"...", "..."}` (single or multi-line)
        if trimmed.contains("Topics:") {
            let window = if trimmed.contains('}') {
                trimmed.to_string()
            } else {
                lines[idx..(idx + 8).min(lines.len())].join(" ")
            };
            if let Some(caps) = re_topics_slice.captures(&window) {
                let role = if inline_producer {
                    Role::Produce
                } else {
                    current_kafka_role.unwrap_or(Role::Consume)
                };
                for item in split_top_level_comma(caps.get(1).unwrap().as_str()) {
                    let it = item.trim();
                    if !it.is_empty() {
                        emit_topic_arg(it, role, sf, line_no, trimmed, indirection, &local_vars, out);
                    }
                }
            }
        }

        // `SubscribeTopics([]string{"...", "..."}, ...)` (single or multi-line, literal or variable)
        if let Some(m) = re_sub_topics.find(trimmed) {
            let after_open = if trimmed[m.end()..].contains(')') {
                trimmed[m.end()..].to_string()
            } else {
                let joined = lines[idx..(idx + 8).min(lines.len())].join(" ");
                if let Some(pos) = joined.find("SubscribeTopics(") {
                    joined[pos + "SubscribeTopics(".len()..].to_string()
                } else {
                    trimmed[m.end()..].to_string()
                }
            };
            let args_inner = strip_outer_call_args(&after_open);
            let first_arg = split_top_level_comma(args_inner)
                .into_iter()
                .next()
                .unwrap_or_default();
            let first_trimmed = first_arg.trim();
            if let (Some(open_b), Some(close_b)) = (first_trimmed.find('{'), first_trimmed.rfind('}')) {
                if close_b > open_b {
                    for item in split_top_level_comma(&first_trimmed[open_b + 1..close_b]) {
                        let it = item.trim();
                        if !it.is_empty() {
                            emit_topic_arg(it, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
                        }
                    }
                }
            } else if !first_trimmed.is_empty() {
                emit_topic_arg(first_trimmed, Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
            }
        }

        if let Some(caps) = re_table_name.captures(trimmed) {
            let tbl = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::TableDef,
                kind: ContractKind::Table,
                anchor: normalize_table(tbl),
                raw_anchor: tbl.to_string(),
                lang: Lang::Go,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        for caps in re_env_go.captures_iter(trimmed) {
            let key = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: Lang::Go,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        for caps in re_sql_go.captures_iter(trimmed) {
            extract_sql_queries_from_str(caps.get(1).unwrap().as_str(), sf, line_no, trimmed, out);
        }

        // Update brace depth and pop closed Kafka struct literals
        for ch in raw_line.chars() {
            if ch == '{' {
                brace_depth += 1;
            } else if ch == '}' {
                brace_depth = (brace_depth - 1).max(0);
                while let Some((_, open_d)) = kafka_role_stack.last() {
                    if brace_depth <= *open_d {
                        kafka_role_stack.pop();
                    } else {
                        break;
                    }
                }
            }
        }
    }
}

fn is_go_sprintf_file_path(fmt_str: &str) -> bool {
    let lower = fmt_str.to_ascii_lowercase();
    [
        ".txt", ".json", ".yaml", ".yml", ".log", ".csv", ".pem", ".crt", ".key", ".sql", ".html",
        ".xml", ".go", ".md", ".toml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

// ============================================================================
// Rust Extractor
// ============================================================================

fn extract_rust(
    sf: &SourceFile,
    content: &str,
    indirection: &IndirectionIndex,
    out: &mut FileExtractions,
) {
    static RE_AXUM_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_AXUM_NEST: OnceLock<Regex> = OnceLock::new();
    static RE_ACTIX_ATTR: OnceLock<Regex> = OnceLock::new();
    static RE_REQWEST: OnceLock<Regex> = OnceLock::new();
    static RE_RDKAFKA_PROD: OnceLock<Regex> = OnceLock::new();
    static RE_RDKAFKA_SUB: OnceLock<Regex> = OnceLock::new();
    static RE_SEAORM_TBL: OnceLock<Regex> = OnceLock::new();
    static RE_DIESEL_TBL: OnceLock<Regex> = OnceLock::new();
    static RE_RS_ENV: OnceLock<Regex> = OnceLock::new();
    static RE_RS_IMPL: OnceLock<Regex> = OnceLock::new();
    static RE_SQL_RS: OnceLock<Regex> = OnceLock::new();

    let re_axum_route = RE_AXUM_ROUTE.get_or_init(|| {
        Regex::new(r#"\.route\s*\(\s*([^,)]+)"#).unwrap()
    });
    let re_axum_nest = RE_AXUM_NEST.get_or_init(|| {
        Regex::new(r#"\.nest\s*\(\s*"([^"]+)"\s*,\s*([A-Za-z_][A-Za-z0-9_]*)"#).unwrap()
    });
    let re_actix = RE_ACTIX_ATTR.get_or_init(|| {
        Regex::new(r#"#\[\s*(?:get|post|put|delete|patch)\s*\(\s*"([^"]+)"\s*\)\s*\]"#).unwrap()
    });
    let re_reqwest = RE_REQWEST.get_or_init(|| {
        Regex::new(r#"\b(?:reqwest::get|(?:client|http_client)\.(?:get|post|put|delete|patch))\s*\(\s*((?:[^()]+|\([^()]*\))+)\)"#).unwrap()
    });
    let re_rdkafka_prod = RE_RDKAFKA_PROD.get_or_init(|| {
        Regex::new(r#"\b(?:FutureRecord|BaseRecord)::to\s*\(\s*([^)]+)\)"#).unwrap()
    });
    let re_rdkafka_sub = RE_RDKAFKA_SUB.get_or_init(|| {
        Regex::new(r#"\.subscribe\s*\(\s*&?\[([^\]]+)\]"#).unwrap()
    });
    let re_seaorm = RE_SEAORM_TBL.get_or_init(|| {
        Regex::new(r#"table_name\s*=\s*"([^"]+)""#).unwrap()
    });
    let re_diesel = RE_DIESEL_TBL.get_or_init(|| {
        Regex::new(r"\bdiesel::table!\s*\{\s*([A-Za-z_][A-Za-z0-9_]*)|\btable!\s*\{\s*([A-Za-z_][A-Za-z0-9_]*)").unwrap()
    });
    let re_env = RE_RS_ENV.get_or_init(|| {
        Regex::new(r#"\b(?:std::env::var|env::var|env!|option_env!)\s*\(\s*"([^"]+)""#).unwrap()
    });
    let re_impl = RE_RS_IMPL.get_or_init(|| {
        Regex::new(r"\bimpl(?:<[^>]*>)?\s+([A-Za-z_][A-Za-z0-9_]*)(?:<[^>]*>)?\s+for\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
    });
    let re_sql_rs = RE_SQL_RS.get_or_init(|| {
        Regex::new(r#""([^"]*(?i)(?:SELECT|INSERT|UPDATE|DELETE)\s+[^"]+)""#).unwrap()
    });

    let lines: Vec<&str> = content.lines().collect();
    let local_vars: HashMap<String, LocalVar> = HashMap::new();

    // Pass 1: find `.nest("/api/v1/orders", orders_router)` so routes built for `orders_router` get prefixed!
    let mut nest_prefixes: HashMap<String, String> = HashMap::new();
    for line in &lines {
        if let Some(caps) = re_axum_nest.captures(line) {
            nest_prefixes.insert(
                caps.get(2).unwrap().as_str().to_string(),
                caps.get(1).unwrap().as_str().to_string(),
            );
        }
    }

    let mut current_router_var: Option<String> = None;

    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        let line_no = idx + 1;
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("let ") {
            if let Some((var_part, rhs)) = rest.split_once('=') {
                if rhs.contains("Router::new") {
                    let var_name = var_part
                        .trim()
                        .trim_start_matches("mut ")
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .trim();
                    current_router_var = Some(var_name.to_string());
                } else {
                    current_router_var = None;
                }
            }
        }

        // Axum `.route(...)`
        for caps in re_axum_route.captures_iter(trimmed) {
            let arg = caps.get(1).unwrap().as_str().trim();
            let prefix = current_router_var
                .as_ref()
                .and_then(|v| nest_prefixes.get(v))
                .map(|s| s.as_str())
                .unwrap_or("");
            match resolve_expr(arg, sf, indirection, &local_vars, true) {
                ResolvedExpr::Exact { value, raw, via } => {
                    let full = join_route_paths(prefix, &value);
                    out.hits.push(Hit {
                        role: Role::Serve,
                        kind: ContractKind::Route,
                        anchor: normalize_route(&full),
                        raw_anchor: join_route_paths(prefix, &raw),
                        lang: Lang::Rust,
                        file: sf.display_path.clone(),
                        line: line_no,
                        symbol: None,
                        snippet: clean_snippet(trimmed),
                        via,
                    });
                }
                ResolvedExpr::Dynamic { partial_route, reason } => {
                    out.unresolved.push(UnresolvedHit {
                        role_hint: Role::Serve,
                        kind: ContractKind::Route,
                        partial_anchor: partial_route,
                        lang: Lang::Rust,
                        file: sf.display_path.clone(),
                        line: line_no,
                        reason,
                        snippet: clean_snippet(trimmed),
                    });
                }
            }
        }

        // Actix/Rocket #[get("/...")]
        if let Some(caps) = re_actix.captures(trimmed) {
            let path = caps.get(1).unwrap().as_str();
            let sym = find_next_method_name(&lines, idx + 1, Lang::Rust);
            out.hits.push(Hit {
                role: Role::Serve,
                kind: ContractKind::Route,
                anchor: normalize_route(path),
                raw_anchor: path.to_string(),
                lang: Lang::Rust,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: sym,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // Reqwest calls
        for caps in re_reqwest.captures_iter(trimmed) {
            let arg = caps.get(1).unwrap().as_str().trim();
            emit_http_call(arg, sf, line_no, trimmed, indirection, &local_vars, None, out);
        }

        // rdkafka produce / consume
        for caps in re_rdkafka_prod.captures_iter(trimmed) {
            let arg = caps.get(1).unwrap().as_str().trim();
            emit_topic_arg(arg, Role::Produce, sf, line_no, trimmed, indirection, &local_vars, out);
        }
        if let Some(caps) = re_rdkafka_sub.captures(trimmed) {
            for item in split_top_level_comma(caps.get(1).unwrap().as_str()) {
                emit_topic_arg(item.trim(), Role::Consume, sf, line_no, trimmed, indirection, &local_vars, out);
            }
        }

        // SeaORM / Diesel tables
        if let Some(caps) = re_seaorm.captures(trimmed) {
            let tbl = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::TableDef,
                kind: ContractKind::Table,
                anchor: normalize_table(tbl),
                raw_anchor: tbl.to_string(),
                lang: Lang::Rust,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }
        if let Some(caps) = re_diesel.captures(trimmed) {
            if let Some(m) = caps.get(1).or_else(|| caps.get(2)) {
                let tbl = m.as_str();
                out.hits.push(Hit {
                    role: Role::TableDef,
                    kind: ContractKind::Table,
                    anchor: normalize_table(tbl),
                    raw_anchor: tbl.to_string(),
                    lang: Lang::Rust,
                    file: sf.display_path.clone(),
                    line: line_no,
                    symbol: None,
                    snippet: clean_snippet(trimmed),
                    via: None,
                });
            }
        }

        // Env reads
        for caps in re_env.captures_iter(trimmed) {
            let key = caps.get(1).unwrap().as_str();
            out.hits.push(Hit {
                role: Role::ConfigRead,
                kind: ContractKind::Env,
                anchor: key.to_string(),
                raw_anchor: key.to_string(),
                lang: Lang::Rust,
                file: sf.display_path.clone(),
                line: line_no,
                symbol: None,
                snippet: clean_snippet(trimmed),
                via: None,
            });
        }

        // DI impl Trait for Struct
        if let Some(caps) = re_impl.captures(trimmed) {
            let tr = caps.get(1).unwrap().as_str();
            let st = caps.get(2).unwrap().as_str();
            if !STD_SKIP_INTERFACES.contains(&tr) {
                out.hits.push(Hit {
                    role: Role::DiImpl,
                    kind: ContractKind::Di,
                    anchor: tr.to_string(),
                    raw_anchor: tr.to_string(),
                    lang: Lang::Rust,
                    file: sf.display_path.clone(),
                    line: line_no,
                    symbol: Some(st.to_string()),
                    snippet: clean_snippet(trimmed),
                    via: None,
                });
            }
        }

        // Inline SQL
        for caps in re_sql_rs.captures_iter(trimmed) {
            extract_sql_queries_from_str(caps.get(1).unwrap().as_str(), sf, line_no, trimmed, out);
        }
    }
}

// ============================================================================
// SQL Extractor
// ============================================================================

fn extract_sql(sf: &SourceFile, content: &str, out: &mut FileExtractions) {
    // Process statement-by-statement while preserving exact line numbers
    let lines: Vec<&str> = content.lines().collect();
    let mut stmt = String::new();
    let mut stmt_start_line = 1usize;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        // Check line-level CREATE TABLE first for exact line number
        extract_sql_ddl_from_str(trimmed, sf, line_no, trimmed, out);

        if stmt.is_empty() {
            stmt_start_line = line_no;
        }
        stmt.push(' ');
        stmt.push_str(trimmed);

        if trimmed.contains(';') {
            if !stmt.to_ascii_uppercase().contains("CREATE TABLE")
                && !stmt.to_ascii_uppercase().contains("CREATE TEMP")
            {
                extract_sql_queries_from_str(&stmt, sf, stmt_start_line, &stmt, out);
            }
            stmt.clear();
        }
    }
    if !stmt.is_empty() && !stmt.to_ascii_uppercase().contains("CREATE TABLE") {
        extract_sql_queries_from_str(&stmt, sf, stmt_start_line, &stmt, out);
    }
}

// ============================================================================
// JSON Extractor (Debezium & Kafka Connect)
// ============================================================================

fn extract_json(sf: &SourceFile, content: &str, out: &mut FileExtractions) {
    static AC_JSON_KEYS: OnceLock<AhoCorasick> = OnceLock::new();
    let ac = AC_JSON_KEYS.get_or_init(|| {
        AhoCorasick::new([
            "\"connector.class\"",
            "\"table.include.list\"",
            "\"table.whitelist\"",
            "\"topics\"",
            "\"topics.regex\"",
        ])
        .unwrap()
    });
    if !ac.is_match(content) {
        return;
    }

    let Ok(val) = serde_json::from_str::<JsonValue>(content) else {
        return;
    };
    let Some(root_obj) = val.as_object() else {
        return;
    };

    // Debezium / Kafka Connect configs can have properties at root OR nested under `"config": { ... }`
    let cfg_obj = root_obj
        .get("config")
        .and_then(|v| v.as_object())
        .unwrap_or(root_obj);

    let connector_class = cfg_obj
        .get("connector.class")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let connector_name = root_obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let is_debezium = connector_class.to_ascii_lowercase().contains("debezium")
        || cfg_obj.contains_key("table.include.list")
        || cfg_obj.contains_key("table.whitelist");

    let topic_prefix = cfg_obj
        .get("topic.prefix")
        .or_else(|| cfg_obj.get("database.server.name"))
        .and_then(|v| v.as_str());

    if is_debezium {
        if let Some(table_list) = cfg_obj
            .get("table.include.list")
            .or_else(|| cfg_obj.get("table.whitelist"))
            .and_then(|v| v.as_str())
        {
            let line = find_json_key_line(content, "table.include.list")
                .or_else(|| find_json_key_line(content, "table.whitelist"))
                .unwrap_or(1);

            for raw_tbl in table_list.split(',') {
                let t = raw_tbl.trim();
                if t.is_empty() {
                    continue;
                }
                let norm_tbl = normalize_table(t);
                out.hits.push(Hit {
                    role: Role::Cdc,
                    kind: ContractKind::Table,
                    anchor: norm_tbl,
                    raw_anchor: t.to_string(),
                    lang: Lang::Json,
                    file: sf.display_path.clone(),
                    line,
                    symbol: connector_name.clone(),
                    snippet: format!("table.include.list: {}", t),
                    via: None,
                });

                if let Some(prefix) = topic_prefix {
                    let cdc_topic = format!("{}.{}", prefix, t);
                    out.hits.push(Hit {
                        role: Role::Cdc,
                        kind: ContractKind::Topic,
                        anchor: cdc_topic.clone(),
                        raw_anchor: cdc_topic,
                        lang: Lang::Json,
                        file: sf.display_path.clone(),
                        line,
                        symbol: connector_name.clone(),
                        snippet: format!("topic.prefix ({}) + table ({})", prefix, t),
                        via: Some("Debezium CDC topic".to_string()),
                    });
                }
            }
        }
    }

    // Kafka Connect sink/source `topics`
    if let Some(topics_str) = cfg_obj.get("topics").and_then(|v| v.as_str()) {
        let line = find_json_key_line(content, "topics").unwrap_or(1);
        for raw_t in topics_str.split(',') {
            let t = raw_t.trim();
            if t.is_empty() {
                continue;
            }
            out.hits.push(Hit {
                role: Role::Consume,
                kind: ContractKind::Topic,
                anchor: t.to_string(),
                raw_anchor: t.to_string(),
                lang: Lang::Json,
                file: sf.display_path.clone(),
                line,
                symbol: connector_name.clone(),
                snippet: format!("topics: {}", t),
                via: None,
            });
        }
    }

    if let Some(topics_regex) = cfg_obj.get("topics.regex").and_then(|v| v.as_str()) {
        let line = find_json_key_line(content, "topics.regex").unwrap_or(1);
        out.unresolved.push(UnresolvedHit {
            role_hint: Role::Consume,
            kind: ContractKind::Topic,
            partial_anchor: Some(topics_regex.to_string()),
            lang: Lang::Json,
            file: sf.display_path.clone(),
            line,
            reason: format!("regex topic subscription `{}`", topics_regex),
            snippet: format!("topics.regex: {}", topics_regex),
        });
    }
}

fn find_json_key_line(content: &str, key: &str) -> Option<usize> {
    let needle = format!("\"{}\"", key);
    content
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains(&needle))
        .map(|(i, _)| i + 1)
}

// ============================================================================
// Config Files Extractor (YAML, Docker Compose, Properties, .env, Dockerfile, TOML)
// ============================================================================

fn extract_config_file(
    sf: &SourceFile,
    content: &str,
    _indirection: &IndirectionIndex,
    out: &mut FileExtractions,
) {
    static RE_PH: OnceLock<Regex> = OnceLock::new();
    let re_ph = RE_PH.get_or_init(|| Regex::new(r"\$\{([^}]+)\}").unwrap());

    // Build a file-local IndirectionIndex to reuse exact line-numbered config extraction!
    let mut local_idx = IndirectionIndex::default();
    local_idx.index_file(sf, content);

    let mut entries: Vec<_> = local_idx
        .config_by_key
        .into_values()
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.line);

    for entry in entries {
        let display_val = mask_secret_value(&entry.key, &entry.value);
        out.hits.push(Hit {
            role: Role::ConfigDef,
            kind: ContractKind::Env,
            anchor: entry.key.clone(),
            raw_anchor: entry.key.clone(),
            lang: sf.lang,
            file: sf.display_path.clone(),
            line: entry.line,
            symbol: None,
            snippet: clean_snippet(&format!("{} = {}", entry.key, display_val)),
            via: None,
        });

        // Also detect `${ENV_VAR}` references inside config values as `[CONFIG_READ]`
        for caps in re_ph.captures_iter(&entry.value) {
            let inner = caps.get(1).unwrap().as_str().trim();
            let ref_key = inner
                .split(':')
                .next()
                .unwrap_or(inner)
                .trim();
            if !ref_key.is_empty() && ref_key != entry.key {
                out.hits.push(Hit {
                    role: Role::ConfigRead,
                    kind: ContractKind::Env,
                    anchor: ref_key.to_string(),
                    raw_anchor: format!("${{{}}}", inner),
                    lang: sf.lang,
                    file: sf.display_path.clone(),
                    line: entry.line,
                    symbol: None,
                    snippet: clean_snippet(&format!("{} = {}", entry.key, display_val)),
                    via: None,
                });
            }
        }
    }
}
