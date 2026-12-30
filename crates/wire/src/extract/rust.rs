//! Rust

use super::*;
use crate::mounts::{inline_modules, module_at};

/// A prefix that applies to every route registered inside `start..end`: `.nest("/x", ...)`, `web::scope("/x")...`.
struct Span {
    start: usize,
    end: usize,
    prefix: String,
}

pub fn extract(ex: &mut Extractor) {
    let lx = ex.lx;
    let (_, spans, owners) = router_tree(ex);
    let modules = inline_modules(&lx.mask);
    let prefixes = |ex: &Extractor, at: usize| {
        let inner = spans
            .iter()
            .filter(|s| s.start <= at && at < s.end)
            .fold(String::new(), |p, s| join_prefix(&p, &s.prefix));
        let outer = ex
            .ix
            .mounts
            .prefixes(ex.sf, owner_of(&owners, at).unwrap_or(""), "");
        outer.iter().map(|o| o.then(&inner)).collect::<Vec<_>>()
    };

    for caps in re!(r"\btable!\s*\{\s*(?:(?:#\[[^\]]*\]|use\s[^;]*;)\s*)*(\w+(?:\.\w+)?)")
        .captures_iter(&lx.code)
    {
        ex.table_def(&caps[1], lx.line_of(caps.get(0).unwrap().start()));
    }
    for caps in re!(r#"#\[(?:arg|clap)\([^\]]*?\benv\s*=\s*"([^"]+)""#).captures_iter(&lx.code) {
        ex.env_read(&caps[1], lx.line_of(caps.get(1).unwrap().start()));
    }
    // `#[arg(long, env)] lamp_url: String` reads LAMP_URL
    for caps in re!(r"#\[(?:arg|clap)\((?:[^\]=]*,)?\s*env\s*(?:,[^\]]*)?\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(\w+)\s*:")
        .captures_iter(&lx.mask)
    {
        let field = caps.get(1).unwrap();
        ex.env_read(&field.as_str().to_ascii_uppercase(), lx.line_of(field.start()));
    }
    for caps in re!(r"\bimpl\b([^{};]*?)\sfor\s+&?(?:'\w+\s+)?(?:mut\s+|dyn\s+)?([\w:]+)")
        .captures_iter(&lx.mask)
    {
        let line = lx.line_of(caps.get(0).unwrap().start());
        let trait_name = strip_generics(caps[1].trim()).trim_start_matches('!');
        let name = leaf(trait_name.split(['<', '(']).next().unwrap_or("").trim());
        if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            ex.di_impl(name, leaf(&caps[2]), line);
        }
    }

    for idx in 0..ex.lines.len() {
        let text = ex.lines[idx].trim();
        if text.is_empty() {
            continue;
        }
        let line = idx + 1;
        let start = lx.line_start(idx) + (ex.lines[idx].len() - ex.lines[idx].trim_start().len());
        let end = start + text.len();
        let after = ex.close_leading(start, end);
        let assigned = has(text, &["="])
            .then(|| re!(r"^(let\s+(?:mut\s+)?)?([a-z_]\w*)\s*(?::[^=]+)?=([^=>].*)?$").captures(text));
        if let Some(caps) = assigned.flatten() {
            let from = caps.get(3).map_or(text.len(), |m| m.start());
            let rhs = ex.rhs(start + from);
            ex.bind(&caps[2], rhs, caps.get(1).is_some());
        } else {
            ex.other_assignment(text, start);
        }
        let closing = ex.open_blocks(after, end);

        // Actix / Rocket `#[get("/x")]`
        if let Some(caps) =
            re!(r#"^#\[\s*(?:\w+::)*(get|post|put|delete|patch|head|options)\s*\(\s*("[^"]*")"#)
                .captures(text)
        {
            let sym = find_next_method_name(&ex.lines, idx + 1, Lang::Rust);
            let handler = format!("{}{}", module_at(&modules, start), sym.as_deref().unwrap_or(""));
            let at = ex.prefixes(&handler, "");
            ex.verbs = verbs_of(&caps[1]);
            ex.serve(&caps[2], &at, line, text, sym);
        }
        if text.contains('(') {
            // Axum / Actix routers
            let routes = has(text, &[".route", "web::resource"])
                .then(|| re!(r"(\.route|\bweb::resource)\s*\(").captures_iter(text));
            for caps in routes.into_iter().flatten() {
                let whole = caps.get(0).unwrap();
                let (args, close) = ex.args(start + whole.end());
                // `web::resource("/x").route(web::get())` has no path of its own
                if let Some(path) = args
                    .first()
                    .filter(|_| &caps[1] != ".route" || args.len() > 1)
                {
                    let snippet = ex.snippet(idx, close);
                    let at = prefixes(ex, start + whole.start());
                    // `get(list).post(add)`
                    let handler = ex.arg_spans(start + whole.end()).0.get(1).map(|s| s.0);
                    ex.verbs = handler.map_or(Vec::new(), |at| ex.chained_verbs(at));
                    ex.serve(path, &at, line, &snippet, None);
                }
            }
            ex.verbs.clear();
            http_calls(ex, idx, start);
            // rdkafka
            let records = has(text, &["Record"])
                .then(|| re!(r"\b(?:FutureRecord|BaseRecord)(?:::<[^()]*>)?::to\s*\(").find_iter(text));
            for m in records.into_iter().flatten() {
                let (args, _) = ex.args(start + m.end());
                if let Some(t) = args.first() {
                    ex.topic(t, Role::Produce, line, text);
                }
            }
            let subscribes = has(text, &[".subscribe"]).then(|| re!(r"\.subscribe\s*\(").find_iter(text));
            for m in subscribes.into_iter().flatten() {
                let (args, _) = ex.args(start + m.end());
                if let Some(list) = args
                    .first()
                    .map(|a| a.trim_start_matches('&'))
                    .filter(|a| a.starts_with('['))
                {
                    for item in split_array_or_single(list) {
                        ex.topic(&item, Role::Consume, line, text);
                    }
                }
            }
            let env = has(text, &["env"]).then(|| {
                re!(r#"\b(?:env::var(?:_os)?|dotenvy::var|env!|option_env!)\s*\(\s*"([^"]+)""#)
                    .captures_iter(text)
            });
            for caps in env.into_iter().flatten() {
                ex.env_read(&caps[1], line);
                // Cargo sets these for a build script and `env!`
                if re!(r"^(?:OUT_DIR|TARGET|HOST|PROFILE|OPT_LEVEL|NUM_JOBS|DEBUG|RUSTC|RUSTDOC|DEP_\w+)$").is_match(&caps[1])
                    && (caps[0].starts_with("env!") || ex.sf.display_path.ends_with("build.rs"))
                {
                    ex.is_built_in();
                }
            }
            ex.env_helpers(text, line);
        }
        // SeaORM `table_name = "x"`, Diesel `#[diesel(table_name = x)]`
        let table = has(text, &["table_name"])
            .then(|| re!(r#"\btable_name\s*=\s*(?:"([^"]+)"|([\w:]+))"#).captures(text));
        if let Some(caps) = table.flatten() {
            match caps.get(1) {
                Some(name) => {
                    let schema = re!(r#"\bschema_name\s*=\s*"([^"]+)""#)
                        .captures(text)
                        .map(|c| format!("{}.", &c[1]));
                    ex.table_def(
                        &format!("{}{}", schema.unwrap_or_default(), name.as_str()),
                        line,
                    );
                }
                None if text.contains("diesel(") => {
                    ex.hit(
                        Role::Query,
                        ContractKind::Table,
                        &normalize_table(leaf(&caps[2])),
                        line,
                        text,
                    );
                }
                None => {}
            }
        }
        ex.close_blocks(closing);
    }
}

/// `<T: A<B>> Trait<T>` -> `Trait<T>`
fn strip_generics(s: &str) -> &str {
    if !s.starts_with('<') {
        return s;
    }
    let mut depth = 0;
    for (i, c) in s.char_indices() {
        match c {
            '<' => depth += 1,
            '>' if !s[..i].ends_with('-') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return s[i + 1..].trim();
        }
    }
    s
}

/// What a router expression at some offset belongs to: `(start, end, variable or function)`, innermost last.
type Owners = Vec<(usize, usize, String)>;

fn owner_of(owners: &Owners, at: usize) -> Option<&str> {
    owners
        .iter()
        .rfind(|(s, e, _)| *s <= at && at < *e)
        .map(|(_, _, n)| n.as_str())
}

pub fn mounts(ex: &Extractor) -> Mounts {
    router_tree(ex).0
}

fn router_tree(ex: &Extractor) -> (Mounts, Vec<Span>, Owners) {
    let code: &str = &ex.lx.code;
    let mut mounts = Mounts::default();
    let mut spans: Vec<Span> = Vec::new();
    let mut functions: Vec<(usize, usize, String, Option<String>)> = Vec::new(); // (start, end, path in the file, returned variable)
    let mut returned: Vec<(usize, String)> = Vec::new(); // `fn v1() -> Router { lamps::router() }`: (offset, `lamps::router`)
    if !re!(r"\bRouter\b|\bweb::|\.mount\s*\(").is_match(code) {
        return (mounts, spans, Vec::new());
    }
    let modules = inline_modules(&ex.lx.mask);
    for caps in re!(r"\bfn\s+(\w+)").captures_iter(&ex.lx.mask) {
        let from = caps.get(0).unwrap().end();
        let Some(open) = ex.lx.mask[from..]
            .find(['{', ';'])
            .map(|p| from + p)
            .filter(|p| ex.lx.mask.as_bytes()[*p] == b'{')
        else {
            continue;
        };
        let (_, close) = ex.arg_spans(open + 1);
        let tail = re!(r"(?:^\{|[;}])\s*(\w+)(?:\.\w+\([^;{}]*\))*\s*$")
            .captures(&ex.lx.mask[open..close]);
        functions.push((
            open,
            close,
            format!("{}{}", module_at(&modules, open), &caps[1]),
            tail.map(|c| c[1].to_string()),
        ));
        let call = re!(r"(?:^\{|[;}])\s*((?:\w+::)*[a-z_]\w*)\([^;{}]*\)\s*$").captures(&ex.lx.mask[open..close]);
        if let Some(c) = call.filter(|_| re!(r"\bRouter\b").is_match(&ex.lx.mask[from..open])) {
            returned.extend(router_name(&c[1]).map(|n| (open + c.get(1).unwrap().start(), n.to_string())));
        }
    }
    // Path of a function as the file's own module sees it
    let absolute = |name: &str, at: usize| {
        let module = module_at(&modules, at);
        let first = name.split("::").next().unwrap_or("");
        let is_inside = |m: &str| m.strip_prefix(module).is_some_and(|m| m.split("::").next() == Some(first));
        match name.strip_prefix("super::").or_else(|| name.strip_prefix("self::")) {
            _ if module.is_empty() => name.to_string(),
            Some(rest) if first == "self" => format!("{}{}", module, rest),
            Some(rest) => {
                let outer = module.trim_end_matches("::").rsplit_once("::");
                format!("{}{}{}", outer.map_or("", |o| o.0), outer.map_or("", |_| "::"), rest)
            }
            None if functions.iter().any(|f| is_inside(&f.2)) => format!("{}{}", module, name),
            None => name.to_string(),
        }
    };
    let enclosing = |at: usize| functions.iter().rfind(|f| f.0 <= at && at < f.1);
    let mut owners: Owners = Vec::new();
    // (function, name, start and end of the value) of every new router; `app = app.route(...)` is still the same one
    let mut variables: Vec<(usize, String, usize, usize)> = Vec::new();
    let mut kept: Vec<(usize, String)> = Vec::new();
    for caps in
        re!(r"(?m)^\s*(?:let\s+(?:mut\s+)?)?(\w+)\s*(?::[^=\n]+)?=([^=>])").captures_iter(&ex.lx.mask)
    {
        let from = caps.get(2).unwrap().start();
        let (name, value) = (&caps[1], ex.rhs(from));
        owners.push((from, from + value.len(), name.to_string()));
        // `app.route(...)`, `with_docs(app)`, but not `Router::new().nest("/x", app)`
        let masked = &ex.lx.mask[from..from + value.len()];
        let has_name = |text: &str| re!(r"\w+").find_iter(text).any(|w| w.as_str() == name);
        let is_child = || {
            let mut calls = re!(r"\.(?:nest|nest_service|merge)\s*\(([^()]*)").captures_iter(masked);
            calls.any(|c| has_name(&c[1]))
        };
        let goes_on = masked.trim_start().strip_prefix(name).is_some_and(|v| v.trim_start().starts_with('.'))
            || has_name(masked) && !is_child();
        if let Some(f) = enclosing(from) {
            // `if x { Router::new().nest("/x", app) } else { app }`
            if !goes_on && re!(r"\{\s*(\w+)\s*\}").captures_iter(masked).any(|c| &c[1] == name) {
                kept.push((from + 1, name.to_string()));
            }
            if !goes_on || !variables.iter().any(|v| v.0 == f.0 && v.1 == *name) {
                variables.push((f.0, name.to_string(), from, from + value.len()));
            }
        }
    }
    // A variable belongs to its function; in `let r = Router::new()...; r` it stands for the function.
    // In `let r = Router::new().nest("/x", r)` the inner `r` is an earlier variable.
    let node = |name: &str, at: usize| {
        let Some(f) = enclosing(at) else {
            return name.to_string();
        };
        let all: Vec<_> = variables.iter().filter(|v| v.0 == f.0 && v.1 == name).collect();
        let here = all.iter().rfind(|v| v.2 == at || v.3 <= at).or(all.first()).map(|v| v.2);
        match here {
            None => absolute(name, at),
            Some(v) if Some(v) != all.last().map(|v| v.2) => format!("{}@{}", name, v),
            Some(_) if f.3.as_deref() == Some(name) => f.2.clone(),
            Some(_) => format!("{}@{}", name, f.0),
        }
    };
    for o in &mut owners {
        o.2 = node(&o.2, o.0);
    }
    owners.extend(functions.iter().map(|f| (f.0, f.1, f.2.clone())));
    owners.sort();


    // Spans first, so that a mount inside a nested router sees the prefixes around it.
    let mut children: Vec<(usize, String, String, Option<String>)> = Vec::new(); // (offset, child router, path, constants)
    for caps in re!(r"\.(nest|nest_service|merge)\s*\(").captures_iter(code) {
        let whole = caps.get(0).unwrap();
        if ex.lx.in_string(whole.start()) {
            continue;
        }
        let (args, _) = ex.args(whole.end());
        let (arg_offsets, _) = ex.arg_spans(whole.end());
        let last = args.len().wrapping_sub(1);
        let (Some(child), Some(&(from, to))) = (args.get(last), arg_offsets.get(last)) else {
            continue;
        };
        let (path, via) = if &caps[1] == "merge" {
            Default::default()
        } else {
            ex.prefix_path(&args[0])
        };
        let named = router_name(child).map(|n| {
            if n == child {
                node(n, whole.start())
            } else {
                absolute(n, whole.start())
            }
        });
        if let Some(name) = &named {
            children.push((whole.start(), name.clone(), path.clone(), via));
        }
        if named.is_none_or(|_| child.contains(".route(")) {
            spans.push(Span {
                start: from,
                end: to,
                prefix: path,
            });
        }
    }
    children.extend(kept.iter().map(|(at, v)| (*at, node(v, *at), String::new(), None)));
    children.extend(returned.iter().map(|(at, f)| (*at, absolute(f, *at), String::new(), None)));
    // A unit test may mount the routers of its file anywhere.
    let tests: Vec<(usize, usize, &str)> = modules
        .iter()
        .filter(|m| re!(r"#\[\s*cfg\s*\(\s*(?:all\s*\(\s*)?test\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub\s+)?mod\s+\w+\s*\{$").is_match(ex.lx.mask[..=m.0].rsplit(['{', '}', ';']).nth(1).map_or("", |head| &ex.lx.mask[m.0 - head.len()..=m.0])))
        .map(|m| (m.0, m.1, m.2.as_str()))
        .collect();
    let is_test_mount = |at: usize, child: &str| {
        !child.contains('@') && tests.iter().any(|t| t.0 <= at && at < t.1 && !child.starts_with(t.2))
    };
    // `let lamps = lamps::router(state);`
    for (from, to, name) in &owners {
        let value = code[*from..*to].trim_end_matches(';').trim();
        if let Some(f) = router_name(value).filter(|_| children.iter().any(|c| c.1 == *name)) {
            let child = if f == value {
                node(f, *from)
            } else {
                absolute(f, *from)
            };
            if is_test_mount(*from, &child) {
                continue;
            }
            mounts.add(Mount {
                child,
                parent: name.clone(),
                path: String::new(),
                line: ex.lx.line_of(*from),
                replaces_own: false,
                via: None,
            });
        }
    }
    for m in re!(r"\bweb::scope\s*\(").find_iter(code) {
        let (args, close) = ex.args(m.end());
        let prefix = args.first().map_or(String::new(), |a| ex.prefix_path(a).0);
        // The chain ends where the surrounding call or statement does.
        let after = (close + 1).min(ex.lx.code.len());
        let end = after + ex.rhs(after).len();
        let end = ex
            .arg_spans(after)
            .0
            .first()
            .map_or(end, |&(_, e)| e.min(end));
        for service in re!(r"\.service\(\s*((?:\w+::)*\w+)\s*\)").captures_iter(&code[close..end]) {
            children.push((
                m.start(),
                node(&service[1], m.start()),
                prefix.clone(),
                None,
            ));
        }
        spans.push(Span {
            start: m.end(),
            end,
            prefix,
        });
    }
    for (at, caps) in re!(r"\.mount\s*\(")
        .find_iter(code)
        .map(|m| (m.start(), ex.args(m.end()).0))
        .filter(|(_, a)| a.len() == 2)
    {
        if let Some(list) = caps[1].strip_prefix("routes!") {
            for handler in split_array_or_single(list) {
                let (path, via) = ex.prefix_path(&caps[0]);
                mounts.add(Mount {
                    child: absolute(&handler, at),
                    parent: String::new(),
                    path,
                    line: ex.lx.line_of(at),
                    replaces_own: false,
                    via,
                });
            }
        }
    }
    spans.sort_by_key(|s| s.start);
    for (at, child, path, via) in children {
        if is_test_mount(at, &child) {
            continue;
        }
        let around = spans
            .iter()
            .filter(|s| s.start <= at && at < s.end)
            .fold(String::new(), |p, s| join_prefix(&p, &s.prefix));
        let parent = owner_of(&owners, at).unwrap_or("").to_string();
        mounts.add(Mount {
            child,
            parent,
            path: join_prefix(&around, &path),
            line: ex.lx.line_of(at),
            replaces_own: false,
            via,
        });
    }
    (mounts, spans, owners)
}

/// `lamps`, `lamps()` and `routes::lamps::router(state).layer(x)`, but not `Router::new()...`
fn router_name(expr: &str) -> Option<&str> {
    let name = re!(r"^((?:\w+::)*[a-z_]\w*)(?:\(|$)")
        .captures(expr)?
        .get(1)?
        .as_str();
    (!matches!(leaf(name), "new" | "default")).then_some(name)
}

fn http_calls(ex: &mut Extractor, idx: usize, start: usize) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    for caps in re!(r"\breqwest::(?:blocking::)?(get)\s*\(|(\w+|\))?\.(get|post|put|delete|patch|head|request)\s*(?:::<[^()]*>)?\(").captures_iter(text) {
        let whole = caps.get(0).unwrap();
        let (args, close) = ex.args(start + whole.end());
        let position = if caps.get(3).is_some_and(|m| m.as_str() == "request") { 1 } else { 0 };
        let Some(url) = args.get(position) else { continue };
        ex.verbs = verbs_of(if position == 1 { &args[0] } else { caps.get(1).or(caps.get(3)).map_or("", |m| m.as_str()) });
        let snippet = ex.snippet(idx, close);
        if caps.get(1).is_some() {
            ex.http_call(url, line, &snippet, None);
            continue;
        }
        let receiver = match caps.get(2).map(|m| m.as_str()) {
            None | Some(")") => ex.receiver(start + caps.get(3).unwrap().start() - 1).unwrap_or(""),
            Some(name) => name,
        };
        let lower = receiver.to_ascii_lowercase();
        if matches!(receiver, "client" | "http_client" | "reqwest") {
            ex.http_call(url, line, &snippet, None);
        } else if lower.ends_with("client") || lower.ends_with("http") {
            ex.http_call_if_url(url, line, &snippet);
        }
    }
    ex.verbs.clear();
}
