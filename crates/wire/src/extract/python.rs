//! Python

use super::*;

pub fn extract(ex: &mut Extractor) {
    let mounts = mounts(ex);
    let clients = clients(ex);
    let urls = UrlConf::new(ex);
    let serves =
        re!(r"^@([\w.]+)\.(get|post|put|delete|patch|head|options|route|api_route|websocket)\s*\(");
    let mut parens = 0i32;
    let mut settings: Option<(usize, String)> = None; // (class indent, env prefix) inside `class X(BaseSettings)`

    for idx in 0..ex.lines.len() {
        let raw = ex.lines[idx];
        let start = ex.lx.line_start(idx);
        let mask_line = &ex.lx.mask[start..start + raw.len()];
        let continues = parens > 0;
        parens = mask_line.bytes().fold(parens, |d, c| match c {
            b'(' | b'[' | b'{' => d + 1,
            b')' | b']' | b'}' => (d - 1).max(0),
            _ => d,
        });
        let text = raw.trim();
        let line = idx + 1;
        // Docstrings and other multi-line literals are not code.
        if text.is_empty() || ex.lx.in_string(start) && mask_line.trim().is_empty() {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let at = start + indent;

        if !continues {
            while ex.vars.marker().is_some_and(|m| indent <= m) {
                ex.vars.pop();
            }
            if let Some(m) = re!(r"^(?:async\s+)?def\s+\w+\s*\(").find(text) {
                let (params, _) = ex.args(at + m.end());
                let names = param_names(&params.join(","), Lang::Python);
                ex.vars.push(indent, names);
            } else if text.starts_with("class ") {
                ex.vars.push(indent, Vec::new());
            } else {
                open_block(ex, at, logical_line_end(ex, at, start + raw.len()), indent);
            }
            if let Some(caps) = re!(r"^([A-Za-z_]\w*)\s*(?::[^=]+)?=([^=].*)$").captures(text) {
                // Take the whole right side when it spans lines inside brackets.
                let eq = at + caps.get(2).unwrap().start();
                let end = if parens > 0 {
                    ex.lx.mask[eq..]
                        .find(['(', '[', '{'])
                        .map_or(at + text.len(), |p| ex.arg_spans(eq + p + 1).1 + 1)
                } else {
                    at + text.len()
                };
                let rhs = ex.lx.code[eq..end.min(ex.lx.code.len())].to_string();
                ex.bind(&caps[1], &rhs, true);
            } else if let Some(caps) =
                re!(r"^\(?\s*(\*?[A-Za-z_]\w*(?:\s*,\s*\*?[A-Za-z_]\w*)*)\s*,?\s*\)?\s*=([^=].*)$")
                    .captures(text)
                    .filter(|c| c[0].contains(','))
            {
                // `thumb, scene = "/a", "/b"`: read every value before any name changes
                let names: Vec<&str> = caps[1].split(',').map(str::trim).collect();
                let from = at + caps.get(2).unwrap().start();
                let rhs = &ex.lx.code[from..logical_line_end(ex, from, start + raw.len())];
                let rhs = rhs.trim();
                let rhs = rhs
                    .strip_prefix('(')
                    .filter(|r| crate::expr::strip_outer_call_args(r).len() + 1 == r.len())
                    .map_or(rhs, |r| &r[..r.len() - 1]);
                let values = split_commas(rhs);
                let one_to_one = names.len() == values.len()
                    && !caps[1].contains('*')
                    && !values.iter().any(|v| v.trim_start().starts_with('*'));
                let bound: Vec<LocalVar> = names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        if one_to_one {
                            ex.value_of(name, &values[i])
                        } else {
                            LocalVar::Opaque
                        }
                    })
                    .collect();
                for (name, value) in names.iter().zip(bound) {
                    ex.vars.declare(name.trim_start_matches('*'), value);
                }
            } else {
                ex.other_assignment(text, at);
            }
            // `[send(x) for x in xs]`: `x` is only bound in this statement; no indentation is deeper than its marker
            let statement = &ex.lx.mask[at..logical_line_end(ex, at, start + raw.len())];
            let bound: Vec<String> = re!(r"[^\s:]\s+for\s+([\w\s,()]+?)\s+in\b")
                .captures_iter(statement)
                .flat_map(|c| param_names(&c[1], Lang::Python))
                .collect();
            if !bound.is_empty() {
                ex.vars.push(usize::MAX, bound);
            }
            if settings.as_ref().is_some_and(|(i, _)| indent <= *i) {
                settings = None;
            }
        }
        if let Some((class_indent, prefix)) = &settings {
            let field = re!(r"^([A-Za-z_]\w*)\s*:")
                .captures(text)
                .filter(|c| !continues && indent == class_indent + 4 && &c[1] != "model_config");
            if let Some(caps) = field {
                let alias = re!(r#"\b(?:validation_alias|alias|env)\s*=\s*['"]([^'"]+)['"]"#)
                    .captures(text);
                let key = alias.map_or(
                    format!("{}{}", prefix, &caps[1]).to_ascii_uppercase(),
                    |a| a[1].to_string(),
                );
                ex.env_read(&key, line);
            }
        }

        // FastAPI / Flask / Starlette decorators: whatever the object is called, it is a server
        if let Some(caps) = serves.captures(text) {
            let object = leaf(&caps[1]);
            let (args, close) = ex.args(at + caps.get(0).unwrap().end());
            let path = named_arg(&args, "path")
                .or(named_arg(&args, "rule"))
                .or(args.first().map(|a| a.as_str()));
            if let Some(path) = path.filter(|_| !matches!(object, "mock" | "mocker")) {
                let snippet = ex.snippet(idx, close);
                let sym = find_next_method_name(&ex.lines, ex.lx.line_of(close), Lang::Python);
                let router = mounts.receiver(object, at);
                for prefix in ex.prefixes(&router, mounts.own(&router)) {
                    let shown = if prefix.path.is_empty() {
                        snippet.clone()
                    } else {
                        format!("prefix=\"{}\" + {}", prefix.path, snippet)
                    };
                    ex.serve(path, &[prefix], line, &shown, sym.clone());
                }
            }
        }
        if !text.starts_with('@') {
            route_tables(ex, idx, at, &mounts, &urls);
            http_calls(ex, idx, at, &clients);
            messaging(ex, idx, at);
        }

        if let Some(caps) = re!(r"^topics\s*=\s*\[([^\]]+)\]").captures(text) {
            ex.dynamic_topic_list(&caps[1], line, text);
        }

        if let Some(caps) = re!(r#"__tablename__\s*=\s*['"]([^'"]+)['"]"#).captures(text) {
            let table = match class_schema(&ex.lines, idx) {
                Some(schema) => format!("{}.{}", schema, &caps[1]),
                None => caps[1].to_string(),
            };
            ex.table_def(&table, line);
        }
        // Django `db_table`, Alembic, SQLAlchemy Core
        if let Some(caps) = re!(r#"^db_table\s*=\s*['"]([^'"]+)['"]|\bop\.create_table\s*\(\s*['"]([^'"]+)['"]|\bTable\s*\(\s*['"]([^'"]+)['"]\s*,\s*\w*meta"#).captures(&join_open_call(ex, idx, text)) {
            let table = caps.iter().skip(1).flatten().next().map_or(String::new(), |m| m.as_str().to_string());
            ex.table_def(&table, line);
        }

        let env = re!(
            r#"\b(?:environ(?:\.get)?\s*[\[(]|getenv\s*\()\s*['"]([^'"]+)['"]\s*(\]\s*=(?:[^=]|$))?|\b(?:env(?:\.\w+)?|config)\s*\(\s*['"]([A-Z][A-Z0-9_]+)['"]"#
        );
        let opens = re!(r"(?i)env\w*(?:\.get)?\s*\($").is_match(text);
        let call = if opens { join_open_call(ex, idx, text) } else { text.into() };
        // `os.environ["X"] = "1"` sets it
        for caps in env.captures_iter(&call).filter(|c| c.get(2).is_none()) {
            let key = caps.get(1).or(caps.get(3)).map_or("", |m| m.as_str());
            ex.env_read(key, line);
        }
        ex.env_helpers(&call, line);

        if let Some(caps) = re!(r"^class\s+([A-Za-z_]\w*)\s*\(").captures(text) {
            let (bases, _) = ex.args(at + caps.get(0).unwrap().end());
            if bases.iter().any(|b| leaf(b) == "BaseSettings") {
                let env_prefix = ex.lines[idx + 1..]
                    .iter()
                    .take_while(|l| !l.starts_with("class "))
                    .find_map(|l| {
                        re!(r#"\benv_prefix['"]?\s*[=:]\s*['"]([^'"]*)['"]"#)
                            .captures(l)
                            .map(|c| c[1].to_string())
                    });
                settings = Some((indent, env_prefix.unwrap_or_default()));
            }
            for base in crate::expr::split_type_names(&bases.join(",")) {
                // Builtins and exceptions are plain inheritance, not a contract.
                let is_plain = base.starts_with(|c: char| c.is_ascii_lowercase())
                    || ["Error", "Exception", "Warning", "TestCase"]
                        .iter()
                        .any(|s| base.ends_with(s));
                if !is_plain {
                    ex.di_impl(&base, &caps[1], line);
                }
            }
        }
    }
}

/// `text`, plus the next line when a call's first argument starts there.
fn join_open_call<'a>(ex: &Extractor<'a>, idx: usize, text: &'a str) -> std::borrow::Cow<'a, str> {
    match ex.lines.get(idx + 1) {
        Some(next) if text.ends_with('(') => format!("{}{}", text, next.trim()).into(),
        _ => text.into(),
    }
}

/// `__table_args__ = {"schema": "ops"}` of the class that contains line `idx`.
fn class_schema(lines: &[&str], idx: usize) -> Option<String> {
    let is_class = |l: &str| l.trim_start().starts_with("class ");
    let from = lines[..idx].iter().rposition(|l| is_class(l)).unwrap_or(0);
    let to = lines[idx..]
        .iter()
        .position(|l| is_class(l))
        .map_or(lines.len(), |p| idx + p);
    let body = lines[from..to].join("\n");
    let args = &body[body.find("__table_args__")?..];
    re!(r#"^__table_args__[^=]*=[^=]*?['"]schema['"]\s*:\s*['"](\w+)['"]"#)
        .captures(args)
        .map(|c| c[1].to_string())
}

/// `if x:`, `for a, b in c:`, `with f() as g:`: what the block binds is visible after it, but not certain.
fn open_block(ex: &mut Extractor, at: usize, end: usize, indent: usize) {
    let header = ex.lx.mask[at..end].trim_end();
    let keyword = re!(r"^(?:async\s+)?(?:if|elif|else|for|while|try|except|finally|with|match|case)\b");
    if !header.ends_with(':') || !keyword.is_match(header) {
        return;
    }
    let mut names = Vec::new();
    if let Some(c) = re!(r"^(?:async\s+)?for\s+([\w\s,()*]+?)\s+in\b").captures(header) {
        names = param_names(&c[1], Lang::Python);
    }
    for c in re!(r"\bas\s+\(?(\w+)").captures_iter(header) {
        names.push(c[1].to_string());
    }
    ex.vars.push_soft(indent, names);
}

/// End of the statement whose right side starts at `from`: the line's end, or the close of a bracket left open on it.
fn logical_line_end(ex: &Extractor, from: usize, line_end: usize) -> usize {
    let mask = &ex.lx.mask;
    let mut at = from;
    while let Some(open) = mask[at..line_end].find(['(', '[', '{']).map(|p| at + p + 1) {
        at = (ex.arg_spans(open).1 + 1).min(mask.len());
        if at >= line_end {
            return at;
        }
    }
    line_end
}


/// End of the indented block around `at`; `usize::MAX` at module level.
fn block_end(ex: &Extractor, at: usize) -> usize {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let idx = ex.lx.line_of(at) - 1;
    let own = indent(ex.lines[idx]);
    let is_out = |i: &usize| {
        !ex.lines[*i].trim().is_empty()
            && indent(ex.lines[*i]) < own
            && !ex.lx.in_string(ex.lx.line_start(*i))
    };
    (idx + 1..ex.lines.len())
        .find(is_out)
        .map_or(usize::MAX, |i| ex.lx.line_start(i))
}

/// Routers with their prefixes and the places they are mounted, wherever they appear in the file.
pub fn mounts(ex: &Extractor) -> Mounts {
    let mut mounts = Mounts::default();
    let code: &str = &ex.lx.code;
    let mut routers = Vec::new();
    for caps in re!(r"(?m)^[ \t]*(?:self\.)?([A-Za-z_]\w*)\s*(?::[^=\n]+)?=\s*(?:\w+\.)?(APIRouter|Blueprint)\s*\(").captures_iter(code) {
        let (args, _) = ex.args(caps.get(0).unwrap().end());
        let key = if &caps[2] == "Blueprint" { "url_prefix" } else { "prefix" };
        let own = named_arg(&args, key).map_or(String::new(), |p| ex.prefix_path(p).0);
        routers.push((caps[1].to_string(), caps.get(1).unwrap().start(), own));
    }
    mounts.declare(routers, |at| block_end(ex, at));
    for caps in
        re!(r"\b([A-Za-z_]\w*)\.(include_router|register_blueprint)\s*\(").captures_iter(code)
    {
        let at = caps.get(0).unwrap().start();
        if ex.lx.in_string(at) {
            continue; // an example in a docstring
        }
        let (args, _) = ex.args(caps.get(0).unwrap().end());
        let is_flask = &caps[2] == "register_blueprint";
        let child = named_arg(&args, if is_flask { "blueprint" } else { "router" })
            .or(args.first().map(|a| a.as_str()));
        let prefix = named_arg(&args, "prefix").or(named_arg(&args, "url_prefix"));
        let (path, via) = prefix.map_or(Default::default(), |p| ex.prefix_path(p));
        if let Some(child) = child {
            let node = |name: &str| {
                let node = mounts.node(name, at);
                if node != name {
                    return node;
                }
                ex.ix.import_at(&ex.sf.display_path, name, at, |i| block_end(ex, i))
            };
            let (child, parent) = (node(child), node(&caps[1]));
            mounts.add(Mount {
                child,
                parent,
                path,
                line: ex.lx.line_of(at),
                replaces_own: is_flask && prefix.is_some(),
                via,
            });
        }
    }
    UrlConf::new(ex).add_includes(ex, &mut mounts);
    mounts
}

/// HTTP client variables.
fn clients(ex: &Extractor) -> Vec<Client> {
    let mut clients = Vec::new();
    let code: &str = &ex.lx.code;
    let client = re!(
        r"\b(?:httpx\.(?:Async)?Client|requests\.Session|aiohttp\.ClientSession|TestClient|AsyncClient)\s*\("
    );
    for m in client.find_iter(code) {
        let (args, close) = ex.args(m.end());
        let bound = re!(r"^\)\s*as\s+([A-Za-z_]\w*)")
            .captures(&code[close..])
            .map(|c| c[1].to_string());
        if let Some(name) = bound.or_else(|| ex.assigned_name(m.start()).map(str::to_string)) {
            clients.push(Client {
                name,
                span: (ex.lx.line_start(ex.lx.line_of(m.start()) - 1), block_end(ex, m.start())),
                base: named_arg(&args, "base_url").map_or(String::new(), |b| ex.prefix_path(b).0),
            });
        }
    }
    clients
}

/// Django URL lists: `urlpatterns`, other module-level lists, and `include([...])` written in place.
#[derive(Default)]
struct UrlConf {
    /// `(offset, list name)` of module-level assignments
    lists: Vec<(usize, String)>,
    /// `(start, end, path)` of in-place lists
    inline: Vec<(usize, usize, String)>,
}

const URL_CALL: &str = r"(\.?)\b(path|re_path|url)\s*\(";

impl UrlConf {
    fn new(ex: &Extractor) -> Self {
        let mut conf = Self::default();
        let code: &str = &ex.lx.code;
        if !code.contains("urlpatterns") && !code.contains("include(") {
            return conf;
        }
        for caps in re!(r"(?m)^([A-Za-z_]\w*)\s*(?::[^=\n]+)?\+?=[^=]").captures_iter(&ex.lx.mask) {
            conf.lists
                .push((caps.get(0).unwrap().start(), caps[1].to_string()));
        }
        for (_, path, target) in Self::includes(ex) {
            if ex.lx.code[target.0..target.1].starts_with('[') {
                conf.inline.push((target.0, target.1, path));
            }
        }
        conf
    }

    /// `(offset, path, span of the first include() argument)` of every `path("x/", include(...))`
    fn includes(ex: &Extractor) -> Vec<(usize, String, (usize, usize))> {
        let mut out = Vec::new();
        for caps in re!(URL_CALL).captures_iter(&ex.lx.code) {
            let whole = caps.get(0).unwrap();
            let (spans, _) = ex.arg_spans(whole.end());
            let (Some(&(ps, pe)), Some(&(is, ie))) = (spans.first(), spans.get(1)) else {
                continue;
            };
            let Some(open) = re!(r"^\s*include\s*\(\s*\(?\s*").find(&ex.lx.code[is..ie]) else {
                continue;
            };
            if let Some(&(s, e)) = ex.arg_spans(is + open.end()).0.first() {
                let value = match ex.resolve(&ex.lx.code[ps..pe], false) {
                    ResolvedExpr::Exact { value, .. } => value,
                    ResolvedExpr::Dynamic { .. } => ex.prefix_path(&ex.lx.code[ps..pe]).0,
                };
                out.push((whole.start(), url_path(&caps[2], &value), (s, e)));
            }
        }
        out
    }

    fn list_at(&self, at: usize) -> &str {
        let n = self.lists.partition_point(|(start, _)| *start <= at);
        self.lists[..n]
            .last()
            .map_or("urlpatterns", |(_, name)| name.as_str())
    }

    fn inline_at(&self, at: usize) -> String {
        self.inline
            .iter()
            .filter(|(s, e, _)| *s <= at && at < *e)
            .fold(String::new(), |p, (_, _, path)| join_prefix(&p, path))
    }

    fn add_includes(&self, ex: &Extractor, mounts: &mut Mounts) {
        // `router.urls` of a DRF router in this file, else a module
        let child = |expr: &str| {
            let router = expr.strip_suffix(".urls").filter(|r| {
                re!(r"(?m)^(\w+)\s*=\s*[\w.]*Router\s*\(")
                    .captures_iter(&ex.lx.code)
                    .any(|c| &c[1] == *r)
            });
            router.unwrap_or(expr).replace('\'', "\"")
        };
        let mut add = |at: usize, expr: &str, path: String| {
            mounts.add(Mount {
                child: child(expr.trim()),
                parent: self.list_at(at).to_string(),
                path,
                line: ex.lx.line_of(at),
                replaces_own: false,
                via: None,
            });
        };
        for (at, path, (s, e)) in Self::includes(ex) {
            if !ex.lx.code[s..e].starts_with('[') {
                add(
                    at,
                    &ex.lx.code[s..e],
                    join_prefix(&self.inline_at(at), &path),
                );
            }
        }
        for caps in re!(r"(?m)^urlpatterns\s*\+?=[^\n]*?\b(\w+\.urls)\b").captures_iter(&ex.lx.code)
        {
            let m = caps.get(1).unwrap();
            if !ex.lx.in_string(m.start()) && !caps[0].contains("include") {
                add(m.start(), m.as_str(), String::new());
            }
        }
    }
}

fn url_path(function: &str, pattern: &str) -> String {
    if function == "path" {
        pattern.to_string()
    } else {
        regex_route(pattern)
    }
}

/// Django, DRF, Starlette, Flask, aiohttp: routes registered by a call instead of a decorator.
fn route_tables(ex: &mut Extractor, idx: usize, at: usize, mounts: &Mounts, urls: &UrlConf) {
    let text = ex.lines[idx].trim();
    if !text.contains('(') {
        return;
    }
    for caps in re!(URL_CALL).captures_iter(text) {
        let call = at + caps.get(0).unwrap().start();
        let (args, close) = ex.args(at + caps.get(0).unwrap().end());
        let is_def = text.starts_with("def ") || !caps[1].is_empty();
        let Some(pattern) = args
            .first()
            .filter(|a| !is_def && args.len() > 1 && a.contains(['"', '\'']))
        else {
            continue;
        };
        // `include(...)` mounts another file's handlers
        if args[1].starts_with("include(") {
            continue;
        }
        let value = match ex.resolve(pattern, false) {
            ResolvedExpr::Exact { value, .. } => value,
            ResolvedExpr::Dynamic { .. } => ex.prefix_path(pattern).0,
        };
        {
            let route = join_prefix(&urls.inline_at(call), &url_path(&caps[2], &value));
            let snippet = ex.snippet(idx, close);
            for prefix in ex.prefixes(urls.list_at(call), "") {
                let full = join_prefix(&prefix.path, &route);
                if ex.unknown_prefix(Role::Serve, &full, idx + 1, &snippet) {
                    continue;
                }
                if !full.is_empty() {
                    let h = ex.hit(
                        Role::Serve,
                        ContractKind::Route,
                        &normalize_route(&full),
                        idx + 1,
                        &snippet,
                    );
                    h.raw_anchor = value.clone();
                    h.via = prefix.via();
                }
            }
        }
    }
    for caps in re!(r"\b(\w+)\.register\s*\(").captures_iter(text) {
        let (args, _) = ex.args(at + caps.get(0).unwrap().end());
        if args.len() > 1 && args[1].ends_with("ViewSet") {
            if let ResolvedExpr::Exact { value, .. } = ex.resolve(&args[0], false) {
                // DRF serves the collection and one item
                for prefix in ex.prefixes(&mounts.receiver(&caps[1], at), "") {
                    for route in [value.clone(), format!("{}/{{pk}}", value)] {
                        let full = join_prefix(&prefix.path, &route);
                        if ex.unknown_prefix(Role::Serve, &full, idx + 1, text) {
                            continue;
                        }
                        let h = ex.hit(
                            Role::Serve,
                            ContractKind::Route,
                            &normalize_route(&full),
                            idx + 1,
                            text,
                        );
                        h.raw_anchor = value.clone();
                        h.via = prefix.via();
                    }
                }
            }
        }
    }
    for caps in re!(r"(?:\b(\w+)\.)?\b(Route|WebSocketRoute|add_api_route|add_url_rule|add_route|add_get|add_post|add_put|add_delete|add_patch)\s*\(|\b(web)\.(?:get|post|put|delete|patch|view)\s*\(").captures_iter(text) {
        let (args, close) = ex.args(at + caps.get(0).unwrap().end());
        let path = named_arg(&args, "path").or(named_arg(&args, "rule")).or(args.first().map(|a| a.as_str()));
        let Some(path) = path.filter(|p| args.len() > 1 && p.trim_start_matches(['r', 'f']).starts_with(['"', '\''])) else {
            continue;
        };
        let router = caps.get(1).map_or("", |r| r.as_str());
        let prefixes = ex.prefixes(&mounts.receiver(router, at), mounts.own(router));
        let snippet = ex.snippet(idx, close);
        ex.serve(path, &prefixes, idx + 1, &snippet, None);
    }
}

/// `^lamps/(?P<id>[0-9]+)/$` -> `lamps/*/`
fn regex_route(pattern: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in pattern
        .trim_start_matches('^')
        .trim_end_matches('$')
        .chars()
    {
        match c {
            '(' => {
                if depth == 0 {
                    out.push('*');
                }
                depth += 1;
            }
            ')' => depth -= 1,
            '\\' | '?' => {}
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn http_calls(ex: &mut Extractor, idx: usize, at: usize, clients: &[Client]) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    // `Request("http://...", data=b)`; a later `urlopen(req)` is the same call
    for m in re!(r"\b(?:urllib\.request\.|urllib2\.)Request\s*\(").find_iter(text) {
        let (args, close) = ex.args(at + m.end());
        if let Some(url) = named_arg(&args, "url").or(args.first().map(|a| a.as_str())) {
            let snippet = ex.snippet(idx, close);
            ex.http_call(url, line, &snippet, None);
        }
    }
    for caps in
        re!(r"\b([A-Za-z_][\w.]*)\.(get|post|put|delete|patch|head|request|stream|urlopen)\s*\(")
            .captures_iter(text)
    {
        let (args, close) = ex.args(at + caps.get(0).unwrap().end());
        let receiver = leaf(&caps[1]);
        let lower = receiver.to_ascii_lowercase();
        let positional = if matches!(&caps[2], "request" | "stream") {
            1
        } else {
            0
        };
        let Some(url) = named_arg(&args, "url").or(args.get(positional).map(|a| a.as_str())) else {
            continue;
        };
        let snippet = ex.snippet(idx, close);
        let base = client_base(clients, receiver, at);
        // An SQLAlchemy `session.get(Lamp, id)` is no request
        let speaks_http = || re!(r"\b(?:requests|httpx|aiohttp|TestClient|AsyncClient|test_client)\b").is_match(&ex.lx.code);
        let is_known = base.is_some()
            || matches!(receiver, "requests" | "httpx" | "client" | "http_client" | "aiohttp")
            || receiver == "session" && speaks_http();
        if &caps[2] == "urlopen" && re!(r"^\w+$").is_match(url) {
            continue; // a `Request` or an URL that is reported where it is made
        } else if is_known {
            ex.http_call(url, line, &snippet, base.as_deref());
        } else if ["client", "session", "http", "urllib.request"].iter().any(|s| lower.ends_with(s))
            || &caps[2] == "urlopen"
            // `seen.get("https://...")` may be a dict
            || matches!(&caps[2], "post" | "put" | "patch") && !is_non_route_receiver(receiver) && is_absolute_url(url.trim_start_matches(['f', '"', '\'']))
        {
            ex.http_call_if_url(url, line, &snippet);
        }
    }
}

fn messaging(ex: &mut Extractor, idx: usize, at: usize) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    if !text.contains('(') {
        return;
    }
    for m in re!(r"\b\w*producer\.(?:send|produce|send_and_wait)\s*\(").find_iter(text) {
        let (args, _) = ex.args(at + m.end());
        if let Some(topic) = named_arg(&args, "topic").or(args.first().map(|a| a.as_str())) {
            ex.topic(topic, Role::Produce, line, text);
        }
    }
    if let Some(m) = re!(r"\b(?:KafkaConsumer|AIOKafkaConsumer)\s*\(").find(text) {
        let (args, _) = ex.args(at + m.end());
        for topic in args
            .iter()
            .take_while(|a| !re!(r"^\w+\s*=|^\*").is_match(a))
        {
            ex.topic(topic, Role::Consume, line, text);
        }
    }
    // `consumer.subscribe([...])`, `Consumer({...}).subscribe([...])`
    if let Some(m) = re!(r"\bsubscribe\s*\(")
        .find(text)
        .filter(|_| !text.starts_with("def ") && !text.starts_with("async def "))
    {
        let receiver = text[..m.start()].to_ascii_lowercase();
        let (args, _) = ex.args(at + m.end());
        let Some(arg) = args.first() else { return };
        let is_messaging = ["consumer", "kafka", "mqtt", "pubsub"]
            .iter()
            .any(|k| receiver.contains(k));
        // `store.subscribe("change", cb)` is an event listener, not a topic
        let named_topic = args.len() == 1
            && arg.trim_matches(['"', '\'']).contains(['.', '-', '_', '/'])
            && arg.starts_with(['"', '\'']);
        if arg.starts_with('[') {
            for item in split_array_or_single(arg) {
                ex.topic(&item, Role::Consume, line, text);
            }
        } else if is_messaging || named_topic {
            ex.topic(arg, Role::Consume, line, text);
        }
    }
    // RabbitMQ (pika)
    for caps in re!(r"\.(basic_publish|basic_consume)\s*\(").captures_iter(text) {
        let (args, _) = ex.args(at + caps.get(0).unwrap().end());
        let (key, position, role) = if &caps[1] == "basic_publish" {
            ("routing_key", 1, Role::Produce)
        } else {
            ("queue", 0, Role::Consume)
        };
        let positional = args
            .get(position)
            .map(|a| a.as_str())
            .filter(|a| !a.contains('='));
        if let Some(q) = named_arg(&args, key).or(positional) {
            ex.topic(q, role, line, text);
        }
    }
}
