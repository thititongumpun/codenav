//! Java & Kotlin

use super::*;

/// One annotation, or the rest of a source line after its annotations.
struct Item<'a> {
    text: &'a str,
    start: usize,
    line: usize,
}

struct Class {
    name: String,
    prefixes: Vec<ClassPrefix>,
    /// Declares calls to another service (Feign, MicroProfile REST client, HTTP interface).
    is_client: bool,
    depth: usize,
}

/// Route prefix as `(value, raw, via)`.
type ClassPrefix = (String, String, Option<String>);

/// Split the file so that every leading annotation is one item, whatever lines it shares or spans.
fn items<'a>(ex: &Extractor<'a>) -> Vec<Item<'a>> {
    let mask = ex.lx.mask.as_bytes();
    let code: &'a str = &ex.lx.code;
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < code.len() {
        let eol = code[pos..].find('\n').map_or(code.len(), |p| pos + p);
        while pos < eol && mask[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= eol {
            pos = eol + 1;
            continue;
        }
        let ann = (mask[pos] == b'@').then(|| re!(r"^@[A-Za-z_][\w.:]*").find(&code[pos..eol])).flatten();
        let end = match ann {
            Some(m) if m.as_str() != "@interface" => {
                let mut end = pos + m.end();
                let gap = code[end..eol].len() - code[end..eol].trim_start().len();
                if mask.get(end + gap) == Some(&b'(') {
                    end = ex.arg_spans(end + gap + 1).1 + 1;
                }
                end.min(code.len())
            }
            _ => eol,
        };
        out.push(Item {
            text: code[pos..end].trim_end(),
            start: pos,
            line: ex.lx.line_of(pos),
        });
        pos = end;
    }
    out
}

/// `@a.b.Name(...)`, `@field:Name` -> `Name`
fn annotation_name(text: &str) -> &str {
    let name = text.strip_prefix('@').unwrap_or("");
    leaf(
        name.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':')))
            .next()
            .unwrap_or(""),
    )
}

fn annotation_args(text: &str) -> Vec<String> {
    match (text.find('('), text.rfind(')')) {
        (Some(open), Some(close)) if close > open => split_commas(&text[open + 1..close]),
        _ => Vec::new(),
    }
}

/// Values of the first named argument present, else the positional one: `("/a")`, `(path = {"/a", "/b"})`, `(Routes.BASE)`.
fn annotation_values(args: &[String], names: &[&str]) -> Vec<String> {
    if let Some(v) = names.iter().find_map(|n| named_arg(args, n)) {
        return split_array_or_single(v);
    }
    match args.first().map(|a| a.trim()) {
        Some(a) if !re!(r"^[A-Za-z_]\w*\s*=[^=]").is_match(a) => split_array_or_single(a),
        _ => Vec::new(),
    }
}

pub fn extract(ex: &mut Extractor) {
    let items = items(ex);
    let texts: Vec<&str> = items.iter().map(|i| i.text).collect();
    let kotlin = ex.sf.lang == Lang::Kotlin;
    let is_annotation = |i: usize| {
        texts
            .get(i)
            .is_some_and(|t| t.starts_with('@') && !t.starts_with("@interface"))
    };
    let re_class = re!(r"\b(?:class|interface|object|record)\s+([A-Za-z_]\w*)");

    // `WebClient a = WebClient.builder().baseUrl("...")`: each client keeps its own base
    let mut bases: HashMap<&str, String> = HashMap::new();
    let mut only_base: Vec<String> = Vec::new();
    for m in re!(r"\.baseUrl\s*\(").find_iter(&ex.lx.code) {
        let (args, _) = ex.args(m.end());
        if let Some(arg) = args.first() {
            let (value, _) = ex.prefix_path(arg);
            let var = ex
                .chain_base(m.start())
                .and_then(|(_, at)| ex.assigned_name(at));
            bases.extend(var.map(|v| (v, value.clone())));
            only_base.push(value);
        }
    }
    only_base.sort();
    only_base.dedup();
    if only_base.len() > 1 {
        only_base = vec![SEVERAL_BASES.to_string()]; // which one a variable of unknown origin has is not known
    }

    let webflux_routes =
        ex.lx.code.contains("RouterFunction") || ex.lx.code.contains("RequestPredicates");
    let mut classes: Vec<Class> = Vec::new();
    let mut ktor: Vec<(String, usize)> = Vec::new();
    let mut pending_prefixes: Vec<ClassPrefix> = Vec::new();
    let mut pending_client = false;
    let mut parens = 0; // open ones at the start of the item
    let mut pending_value: Option<LocalVar> = None;

    for (i, item) in items.iter().enumerate() {
        let (text, line) = (item.text, item.line);

        if is_annotation(i) {
            let name = annotation_name(text);
            let args = annotation_args(text);
            // Generated code may have thousands in a row.
            let next = (i + 1..i + 64).find(|&n| !is_annotation(n)).unwrap_or(i + 64);
            let on_class = texts.get(next).is_some_and(|t| re_class.is_match(t));
            // Retrofit and JAX-RS: `@Path("id") id: Int` on its own line binds a parameter
            if parens > 0 && matches!(name, "Path" | "Query") {
                continue;
            }
            let first = i - (0..i).rev().take(64).take_while(|&j| is_annotation(j)).count();
            ex.verbs = match name {
                "RequestMapping" | "HttpExchange" => named_arg(&args, "method").map_or(Vec::new(), verbs_of),
                // JAX-RS: `@GET` stands beside `@Path`
                "Path" => texts[first..next.min(texts.len())].iter().flat_map(|t| verbs_of(annotation_name(t))).collect(),
                _ => verbs_of(name.trim_end_matches("Mapping").trim_end_matches("Exchange")),
            };
            match name {
                "Value" => {
                    if let Some(placeholder) = value_annotation(ex, text, line, text) {
                        pending_value = Some(
                            match ex.ix.resolve_placeholder(&placeholder, &ex.sf.display_path) {
                                Some((value, via)) => LocalVar::Exact {
                                    value,
                                    via: Some(via),
                                },
                                None => LocalVar::Opaque,
                            },
                        );
                    }
                }
                "ConfigurationProperties" => {
                    let prefix = annotation_values(&args, &["prefix", "value"]);
                    if let Some(key) = prefix.first().map(|v| v.trim_matches('"')) {
                        ex.hit(Role::ConfigRead, ContractKind::Env, key, line, text)
                            .via = Some(format!("binds {}.*", key));
                    }
                }
                // JPA, Spring Data, and Room's `@Entity(tableName = "lamps")`
                "Table" | "Entity" => {
                    let key = if name == "Table" { "name" } else { "tableName" };
                    let resolved = |n| named_arg(&args, n).map(|v| ex.resolve(v, false));
                    match (resolved(key), resolved("schema")) {
                        (Some(ResolvedExpr::Exact { value, .. }), schema) => {
                            let full = match schema {
                                Some(ResolvedExpr::Exact { value: s, .. }) => {
                                    format!("{}.{}", s, value)
                                }
                                _ => value,
                            };
                            let table = normalize_table(&full);
                            ex.hit(Role::TableDef, ContractKind::Table, &table, line, text)
                                .raw_anchor = full;
                        }
                        (Some(ResolvedExpr::Dynamic { reason, .. }), _) => ex.unresolved(
                            Role::TableDef,
                            ContractKind::Table,
                            None,
                            line,
                            reason,
                            text,
                        ),
                        (None, _) => {}
                    }
                }
                // Spring Data MongoDB; the one for Elasticsearch has `indexName`
                "Document" => {
                    let Some(name) = annotation_values(&args, &["collection", "value"]).into_iter().next() else {
                        continue;
                    };
                    match ex.resolve(&name, false) {
                        ResolvedExpr::Exact { value, .. } if !value.contains("#{") => {
                            let table = normalize_table(&value);
                            ex.hit(Role::TableDef, ContractKind::Table, &table, line, text).raw_anchor = value;
                        }
                        _ => {
                            let reason = format!("unresolved collection name `{}`", name);
                            ex.unresolved(Role::TableDef, ContractKind::Table, None, line, reason, text);
                        }
                    }
                }
                "FeignClient" | "RegisterRestClient" | "HttpExchange" | "Client" => {
                    let is_exchange_method = name == "HttpExchange" && !on_class;
                    if is_exchange_method {
                        mapping(ex, &args, text, line, Role::Call, classes.last(), None);
                        continue;
                    }
                    let resolve = |e: &str| match ex.resolve(e, true) {
                        ResolvedExpr::Exact { value, raw, via } => Some((value, raw, via)),
                        ResolvedExpr::Dynamic { .. } => None,
                    };
                    let path = match name {
                        "FeignClient" => named_arg(&args, "path").and_then(resolve),
                        "RegisterRestClient" => None,
                        _ => annotation_values(&args, &["url", "value"])
                            .first()
                            .and_then(|a| resolve(a)),
                    }
                    .filter(|(v, _, _)| v.starts_with('/') || is_absolute_url(v));
                    let url = named_arg(&args, "url")
                        .and_then(resolve)
                        .filter(|(v, _, _)| is_absolute_url(v));
                    pending_client = true;
                    let combined = match (url, path) {
                        (Some((u, _, via)), Some((p, raw, _))) => {
                            Some((join_route_paths(&u, &p), raw, via))
                        }
                        (u, p) => u.or(p),
                    };
                    if let Some(p) = combined {
                        pending_prefixes = vec![p];
                    }
                }
                "RequestMapping" | "GetMapping" | "PostMapping" | "PutMapping"
                | "DeleteMapping" | "PatchMapping" | "Path" | "Controller" | "Get" | "Post"
                | "Put" | "Delete" | "Patch"
                    if on_class =>
                {
                    let mut found = Vec::new();
                    for a in annotation_values(&args, &["path", "value"]) {
                        let (value, via) = ex.prefix_path(&a);
                        // Spring's `@Controller("beanName")` is not a path
                        if name != "Controller" || value.starts_with('/') {
                            let raw = a.trim_matches('"').to_string();
                            found.push((value, raw, via));
                        }
                    }
                    if !found.is_empty() {
                        pending_prefixes = found;
                    }
                }
                "RequestMapping" | "GetMapping" | "PostMapping" | "PutMapping"
                | "DeleteMapping" | "PatchMapping" | "Path" | "Get" | "Post" | "Put" | "Delete"
                | "Patch" => {
                    let class = classes.last();
                    let role = if class.is_some_and(|c| c.is_client) {
                        Role::Call
                    } else {
                        Role::Serve
                    };
                    let sym = find_next_method_name(&texts, i + 1, ex.sf.lang);
                    mapping(ex, &args, text, line, role, class, sym);
                }
                "GetExchange" | "PostExchange" | "PutExchange" | "DeleteExchange"
                | "PatchExchange" => {
                    mapping(ex, &args, text, line, Role::Call, classes.last(), None);
                }
                verb if HTTP_VERBS.contains(&verb) => {
                    let class = classes.last();
                    let has_path = texts[first..next]
                        .iter()
                        .any(|t| annotation_name(t) == "Path");
                    if !args.is_empty() {
                        mapping(ex, &args, text, line, Role::Call, class, None);
                    // Retrofit `@GET("lamps")`
                    } else if !has_path && class.is_some_and(|c| !c.prefixes.is_empty()) {
                        let role = if class.is_some_and(|c| c.is_client) {
                            Role::Call
                        } else {
                            Role::Serve
                        };
                        let sym = find_next_method_name(&texts, i + 1, ex.sf.lang);
                        mapping(ex, &args, text, line, role, class, sym);
                    }
                }
                "KafkaListener" | "RabbitListener" | "JmsListener" | "SqsListener" => {
                    let sym = find_next_method_name(&texts, i + 1, ex.sf.lang);
                    let mut topics = annotation_values(
                        &args,
                        &["topics", "queues", "destination", "value", "queueNames"],
                    );
                    for caps in re!(r#"(?:@?\bQueue\s*\(\s*(?:value\s*=\s*|name\s*=\s*)?|@?\bTopicPartition\s*\(\s*topic\s*=\s*)("[^"]+")"#).captures_iter(text) {
                        topics.push(caps[1].to_string());
                    }
                    if let Some(p) = named_arg(&args, "topicPattern") {
                        let pattern = p.trim_matches('"').to_string();
                        let reason = format!("regex topic subscription `{}`", pattern);
                        ex.unresolved(
                            Role::Consume,
                            ContractKind::Topic,
                            Some(pattern),
                            line,
                            reason,
                            text,
                        );
                    }
                    for topic in topics {
                        let before = ex.out.hits.len();
                        ex.topic(&topic, Role::Consume, line, text);
                        for h in &mut ex.out.hits[before..] {
                            h.symbol = sym.clone();
                        }
                    }
                }
                "Query" => query_annotation(ex, item, &args),
                _ => {}
            }
            continue;
        }

        ex.verbs.clear();
        let end = item.start + text.len();
        // `Lamps(@Value("${lamp.size}") int size)`: an annotation that does not start its line
        let values = has(text, &["Value"]).then(|| re!(r"@(?:[\w.]+[.:])?Value\s*\(").find_iter(text));
        for m in values.into_iter().flatten() {
            if !ex.lx.in_string(item.start + m.start()) {
                value_annotation(ex, &text[m.start()..], line, text);
            }
        }
        for c in ex.lx.mask[item.start..end].bytes() {
            match c {
                b'(' => parens += 1,
                b')' => parens -= 1,
                // a declaration or statement ended: whatever was left open is broken source
                b';' | b'}' => parens = 0,
                _ => {}
            }
        }
        let after = ex.close_leading(item.start, end);
        let depth = ex.vars.depth();
        while classes
            .last()
            .is_some_and(|c| c.depth >= depth && ex.lx.mask[item.start..after].contains('}'))
        {
            classes.pop();
        }
        while ktor.last().is_some_and(|(_, d)| *d >= depth) {
            ktor.pop();
        }

        if let Some(caps) =
            has(text, &["String", "val", "var"]).then(|| {
                re!(r"\b(?:String|val|var)\s+([A-Za-z_]\w*)(?:\s*:\s*String\??)?\s*(?:=\s*(.+))?").captures(text)
            }).flatten()
        {
            match pending_value.take() {
                Some(v) => ex.vars.declare(&caps[1], v),
                None => {
                    let is_field = classes.last().is_some_and(|c| c.depth + 1 == depth);
                    if let Some(rhs) = caps.get(2) {
                        let rhs = ex.rhs(item.start + rhs.start());
                        if is_field && ex.is_reassigned(&caps[1], &["", "this."]) {
                            ex.vars.declare(&caps[1], LocalVar::Opaque);
                        } else {
                            ex.bind(&caps[1], rhs, true);
                        }
                    } else if text.ends_with(';') {
                        ex.vars.declare(&caps[1], LocalVar::Opaque); // set in a constructor
                    }
                }
            }
        } else if !text.contains('=') {
            // no assignment of any kind
        } else if let Some(caps) =
            re!(r"^(?:this\.)?([A-Za-z_]\w*)\s*=([^=].*|$)").captures(text)
        {
            let rhs = ex.rhs(item.start + caps.get(2).unwrap().start());
            ex.bind(&caps[1], rhs, false);
        } else {
            ex.other_assignment(text, item.start);
        }

        if let Some(caps) = has(text, &["class", "interface", "object", "record"])
            .then(|| re_class.captures(text))
            .flatten()
            .filter(|c| !ex.lx.in_string(item.start + c.get(0).unwrap().start()))
        {
            while classes.last().is_some_and(|c| c.depth >= depth) {
                classes.pop();
            }
            classes.push(Class {
                name: caps[1].to_string(),
                prefixes: std::mem::take(&mut pending_prefixes),
                is_client: std::mem::take(&mut pending_client),
                depth,
            });
            supertypes(
                ex,
                item.start + caps.get(0).unwrap().start(),
                &caps[1],
                line,
            );
        }

        let closing = ex.open_blocks(after, end);
        if kotlin {
            ktor_routes(ex, item, depth, &mut ktor);
        }
        constant(ex, item, classes.last());
        let in_lambda = ex.open_lambdas(item.start, end);
        statement(ex, item, &bases, &only_base, webflux_routes);
        ex.close_blocks(in_lambda.into());
        ex.close_blocks(closing);
        while classes
            .last()
            .is_some_and(|c| closing > 0 && c.depth >= ex.vars.depth())
        {
            classes.pop();
        }
    }
}

/// The setting read by the `@Value("${key:default}")` at the start of `annotation`; returns its placeholder.
fn value_annotation(ex: &mut Extractor, annotation: &str, line: usize, snippet: &str) -> Option<String> {
    let caps = re!(r#"^@[\w.:]*\s*\(\s*(?:value\s*=\s*)?"\\?\$\{([^}]+)\}"#).captures(annotation)?;
    let inner = caps[1].trim();
    let key = inner.split(':').next().unwrap_or("").trim();
    let placeholder = format!("${{{}}}", inner);
    let h = ex.hit(Role::ConfigRead, ContractKind::Env, key, line, snippet);
    h.raw_anchor = placeholder.clone();
    Some(placeholder)
}

/// Method-level route annotation, joined with the class prefix.
fn mapping(
    ex: &mut Extractor,
    args: &[String],
    text: &str,
    line: usize,
    role: Role,
    class: Option<&Class>,
    sym: Option<String>,
) {
    let none = [ClassPrefix::default()];
    let prefixes = class
        .map(|c| c.prefixes.as_slice())
        .filter(|p| !p.is_empty())
        .unwrap_or(&none);
    let paths = annotation_values(args, &["path", "value", "url", "uri"]);
    if paths.is_empty() && prefixes[0].0.is_empty() {
        return;
    }
    let paths = if paths.is_empty() {
        vec!["\"\"".to_string()]
    } else {
        paths
    };
    for path in paths {
        match ex.resolve(&path, true) {
            ResolvedExpr::Exact { value, raw, via } => {
                for (cls_val, cls_raw, cls_via) in prefixes {
                    let joined = join_route_paths(cls_val, &value);
                    if ex.unknown_prefix(role, &joined, line, text) {
                        continue;
                    }
                    let vias: Vec<String> = cls_via.iter().chain(&via).cloned().collect();
                    let h = ex.hit(
                        role,
                        ContractKind::Route,
                        &normalize_route(&joined),
                        line,
                        text,
                    );
                    if !cls_raw.is_empty() {
                        h.snippet = format!("@RequestMapping(\"{}\") + {}", cls_raw, h.snippet);
                    }
                    h.raw_anchor = join_route_paths(cls_val, &raw);
                    h.symbol = sym.clone();
                    h.via = (!vias.is_empty()).then(|| vias.join("; "));
                    h.host = if role == Role::Call {
                        url_host(&joined)
                    } else {
                        None
                    };
                }
            }
            ResolvedExpr::Dynamic {
                partial_route,
                reason,
            } => {
                ex.unresolved(role, ContractKind::Route, partial_route, line, reason, text);
            }
        }
    }
}

/// `@Query("...")`: native SQL goes through the shared literal scan; JPQL names entities, not tables.
fn query_annotation(ex: &mut Extractor, item: &Item, args: &[String]) {
    // Room, Spring Data JDBC and R2DBC only know SQL
    let is_sql = re!(r"\bandroidx\.room\b|\borg\.springframework\.data\.(?:jdbc|r2dbc)\b|\bio\.micronaut\.data\.jdbc\b|@Dao\b").is_match(&ex.lx.code);
    if is_sql || named_arg(args, "nativeQuery").is_some_and(|v| v.starts_with("true")) {
        return;
    }
    ex.not_sql.push((item.start, item.start + item.text.len()));
    // `c.parts` is a path from an entity; a plain `lamps` may be a table of a framework unknown here.
    let is_jpql = |ex: &Extractor, name: &str| {
        ex.ix.entity_tables.contains_key(name)
            || name.starts_with(|c: char| c.is_ascii_uppercase())
            || !name.contains('.')
    };
    let group: Vec<Lit> = ex
        .lx
        .lits
        .iter()
        .filter(|l| l.start >= item.start && l.end <= item.start + item.text.len())
        .copied()
        .collect();
    if group.is_empty() {
        return;
    }
    let text = SqlText::build(ex, &group);
    for mut r in sql::table_refs(&text.text) {
        if !is_jpql(ex, &r.name) {
            continue;
        }
        r.name = r.name.replace(HOLE, "*");
        let line = ex.lx.line_of(text.source_offset(r.start));
        let snippet = ex.line_text(line);
        match ex.ix.entity_tables.get(&r.name).map(|t| t.as_slice()) {
            Some([table]) if !table.is_empty() => {
                let via = Some(format!("entity {}", r.name));
                let h = ex.hit(
                    r.role,
                    ContractKind::Table,
                    &normalize_table(table),
                    line,
                    snippet,
                );
                h.raw_anchor = r.name;
                h.via = via;
            }
            _ => ex.unresolved(
                r.role,
                ContractKind::Table,
                Some(r.name.to_ascii_lowercase()),
                line,
                format!("JPQL entity `{}` without a known @Table", r.name),
                snippet,
            ),
        }
    }
}

/// `implements A<B, C>, D` (Java) or `: Base(x), Iface` (Kotlin), over as many lines as the header takes.
fn supertypes(ex: &mut Extractor, start: usize, class: &str, line: usize) {
    let mask = &ex.lx.mask;
    let mut depth = 0;
    let mut colon = None;
    // A header that never ends is broken source; do not read the whole file for every class.
    let mut end = head(&mask[start..], 20_000).len() + start;
    for (i, c) in mask[start..end].char_indices().map(|(i, c)| (start + i, c)) {
        match c {
            '(' | '<' | '[' => depth += 1,
            '>' if mask[..i].ends_with('-') => {} // `clock: () -> Long`
            ')' | '>' | ']' => depth -= 1,
            ':' if depth == 0 && colon.is_none() => colon = Some(i + 1),
            '{' | ';' | '=' if depth == 0 => {
                end = i;
                break;
            }
            '\n' if depth == 0 => {
                let next = mask[i..].trim_start();
                let continues = next.starts_with([':', ',', '{'])
                    || next.starts_with("implements")
                    || next.starts_with("extends");
                if !continues
                    && !mask[..i].trim_end().ends_with([',', ':'])
                    && !mask[..i].trim_end().ends_with("implements")
                {
                    end = i;
                    break;
                }
            }
            _ => {}
        }
    }
    let header = &ex.lx.code[start..end];
    let list = if ex.sf.lang == Lang::Kotlin {
        colon.map(|c| {
            ex.lx.code[c..end]
                .split(" where ")
                .next()
                .unwrap_or("")
                .to_string()
        })
    } else {
        re!(r"\bimplements\s").find(header).map(|m| {
            header[m.end()..]
                .split(" permits ")
                .next()
                .unwrap_or("")
                .to_string()
        })
    };
    for name in crate::expr::split_type_names(&list.unwrap_or_default()) {
        ex.di_impl(&name, class, line);
    }
}

/// Ktor server routing: `route("/api") { get("/{id}") { ... } }`
fn ktor_routes(ex: &mut Extractor, item: &Item, depth: usize, prefixes: &mut Vec<(String, usize)>) {
    let (text, line) = (item.text, item.line);
    if let Some(caps) = re!(r#"\broute\s*\(\s*("[^"]+"|[\w.]+)\s*\)\s*(\{)?"#).captures(text) {
        // `route(Paths.LAMPS) {`; elsewhere `route(x)` may be anything
        let is_ktor = caps.get(2).is_some() && ex.lx.code.contains("io.ktor");
        if caps[1].starts_with('"') || is_ktor {
            prefixes.push((ex.prefix_path(&caps[1]).0, depth));
        }
    }
    // `route("/lamps") { get { ... } }`
    let bare = re!(r"^(get|post|put|delete|patch)(?:<[^{}()]*>)?\s*\{").captures(text);
    if let Some(caps) = bare.filter(|_| !prefixes.is_empty()) {
        ex.verbs = verbs_of(&caps[1]);
        let prefix = prefixes.iter().fold(String::new(), |acc, (p, _)| join_prefix(&acc, p));
        ex.serve("\"\"", &[prefix.into()], line, text, None);
    }
    if let Some(caps) =
        re!(r#"(\.?)\b(get|post|put|delete|patch)\s*\(\s*"([^"]+)"\s*\)"#).captures(text)
    {
        if caps[1].is_empty() {
            let prefix = prefixes
                .iter()
                .fold(String::new(), |acc, (p, _)| join_prefix(&acc, p));
            let sub = &caps[3];
            ex.verbs = verbs_of(&caps[2]);
            if is_valid_server_route_arg(sub, !prefix.is_empty()) {
                ex.serve(&format!("\"{}\"", sub), &[prefix.into()], line, text, None);
            }
        }
    }
}

/// `public static final String X = "value"` / `const val X = "value"`
fn constant(ex: &mut Extractor, item: &Item, class: Option<&Class>) {
    let (text, line) = (item.text, item.line);
    let java = has(text, &["static"]).then(|| {
        re!(r"\b(?:static\s+final|final\s+static)\s+String\s+([A-Za-z_]\w*)\s*=").captures(text)
    });
    let kotlin = || re!(r"\bconst\s+val\s+([A-Za-z_]\w*)(?:\s*:\s*String)?\s*=").captures(text);
    let is_kotlin = ex.sf.lang == Lang::Kotlin && has(text, &["const"]);
    let Some(caps) = java.flatten().or_else(|| is_kotlin.then(kotlin).flatten()) else {
        return;
    };
    let rhs = ex.rhs(item.start + caps[0].len() + caps.get(0).unwrap().start());
    let rhs = rhs.trim().trim_end_matches(';');
    if parse_template(rhs, ex.sf.lang).is_none() {
        return;
    }
    let value = match ex.resolve(rhs, false) {
        ResolvedExpr::Exact { value, .. } => value,
        ResolvedExpr::Dynamic { .. } => match ex.resolve(rhs, true) {
            ResolvedExpr::Exact { value, .. } => value, // `/api/*/lamps`
            ResolvedExpr::Dynamic { .. } => return,
        },
    };
    if !looks_like_contract_const_value(&value.replace('*', "x")) {
        return;
    }
    let anchor = class.map_or(caps[1].to_string(), |c| format!("{}.{}", c.name, &caps[1]));
    let shown = mask_secret_value(&anchor, &value);
    let h = ex.hit(Role::ConfigDef, ContractKind::Env, &anchor, line, text);
    h.raw_anchor = shown.clone();
    h.symbol = class.map(|c| c.name.clone());
    h.via = Some(format!("defines {}", shown));
}

fn statement(
    ex: &mut Extractor,
    item: &Item,
    bases: &HashMap<&str, String>,
    only_base: &[String],
    webflux_routes: bool,
) {
    let (text, line, start) = (item.text, item.line, item.start);
    if !text.contains('(') && !text.ends_with("UriComponentsBuilder") {
        return;
    }

    let env = has(text, &["getenv", "Property"]).then(|| {
        re!(r#"(?:System\.getenv|(?:env|environment)\.get(?:Required)?Property)\s*\(\s*"([^"]+)""#)
            .captures_iter(text)
    });
    for caps in env.into_iter().flatten() {
        ex.env_read(&caps[1], line);
    }

    // Kafka / Rabbit producers: `send(...)`, `convertAndSend(...)`, `new ProducerRecord<>(...)`
    let sends = has(text, &["send", "Send", "ProducerRecord"]).then(|| {
        re!(r"(?:([A-Za-z_]\w*)\.)?\b(send|convertAndSend)\s*\(|\bProducerRecord(?:<[^>]*>)?\s*\(")
            .captures_iter(text)
    });
    for caps in sends.into_iter().flatten() {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        let Some(arg) = args.first().filter(|a| !a.contains("ProducerRecord")) else {
            continue;
        };
        producer_send(
            ex,
            caps.get(2).is_none(),
            caps.get(1).map(|m| m.as_str()),
            arg,
            line,
            text,
        );
    }
    // Spring AMQP: `new Queue(NAME, true)`, in Kotlin without `new`; `java.util.Queue` has no constructor
    let queues = has(text, &["Queue"]).then(|| {
        re!(r"(?:\bnew|\breturn|=)\s+Queue\s*\(|\bQueueBuilder\s*\.\s*(?:durable|nonDurable)\s*\(").find_iter(text)
    });
    for m in queues.into_iter().flatten() {
        let (args, _) = ex.args(start + m.end());
        let Some(name) = args.first() else { continue };
        let is_known = || matches!(ex.resolve(name, false), ResolvedExpr::Exact { .. });
        if ex.lx.code.contains("springframework.amqp") || !ex.ix.declared_types.contains("Queue") && is_known() {
            ex.topic(name, Role::Declare, line, text);
        }
    }
    // no letter but `R` folds to `r`; the `s` in `subscribe` also stands for U+017F
    let subscribes = has(text, &["r.", "R."])
        .then(|| re!(r"(?i)\b\w*consumer\.subscribe\s*\(").find_iter(text));
    for m in subscribes.into_iter().flatten() {
        let (args, _) = ex.args(start + m.end());
        let Some(arg) = args.first() else { continue };
        let list = re!(r"^(?:List\.of|Arrays\.asList|Collections\.singletonList|Collections\.singleton|Set\.of|listOf|setOf)\s*\(").find(arg);
        let topics = match list {
            Some(l) => split_commas(strip_outer_call_args(&arg[l.end()..])),
            None => vec![arg.clone()],
        };
        for t in topics {
            ex.topic(&t, Role::Consume, line, text);
        }
    }

    // RestTemplate / WebClient / HttpClient / OkHttp / Ktor client / WebFlux functional routes
    let calls = has(text, &["ForObject", "ForEntity", ".exchange", ".put", ".delete"]).then(|| {
        re!(r"(?:\b[A-Za-z_]\w*|^)\.(getForObject|getForEntity|postForObject|postForEntity|patchForObject|exchange|put|delete)\s*\(").captures_iter(text)
    });
    for caps in calls.into_iter().flatten() {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        // A `UriComponentsBuilder` is reported below, wherever it stands
        let Some(url) = args.first().filter(|a| uri_builder_sum(a).is_none()) else { continue };
        let dot = start + caps.get(1).unwrap().start() - 1;
        let recv = ex.receiver_before(dot).unwrap_or("").to_ascii_lowercase();
        ex.verbs = match &caps[1] {
            "exchange" => args.get(1).map_or(Vec::new(), |m| verbs_of(m)),
            name => verbs_of(name.split("For").next().unwrap_or("")),
        };
        if caps[1].contains("For") || recv.contains("resttemplate") {
            ex.http_call(url, line, text, None);
        } else if &caps[1] == "exchange" && is_absolute_url(url.trim_matches('"')) {
            ex.http_call_if_url(url, line, text);
        }
    }
    let uris = has(text, &[".uri"]).then(|| re!(r"\.uri\s*\(").find_iter(text));
    for m in uris.into_iter().flatten() {
        let (args, _) = ex.args(start + m.end());
        let Some(url) = args.first() else { continue };
        // WebClient: `client.get().uri("/lamps")`
        let before = ex.lx.mask[..start + m.start()].trim_end();
        let before = before.strip_suffix(')').map_or("", |b| b.trim_end());
        let verb = before.strip_suffix('(').and_then(|b| b.rsplit(|c: char| !c.is_ascii_alphanumeric()).next());
        ex.verbs = verb.map_or(Vec::new(), verbs_of);
        let base = ex
            .chain_base(start + m.start())
            .and_then(|(v, _)| bases.get(v))
            .or(match only_base {
                [one] => Some(one),
                _ => None,
            });
        match re!(r"\.path\s*\(").find(url).filter(|_| url.contains("->")) {
            Some(p) => {
                let path = split_commas(strip_outer_call_args(&url[p.end()..]));
                ex.http_call(
                    path.first().map_or("", |s| s),
                    line,
                    text,
                    base.map(|s| s.as_str()),
                );
            }
            None => ex.http_call(url, line, text, base.map(|s| s.as_str())),
        }
    }
    ex.verbs.clear();
    let builders = has(text, &["UriComponentsBuilder"])
        .then(|| re!(r"\bUriComponentsBuilder\b").find_iter(text));
    for m in builders.into_iter().flatten() {
        let url = ex.rhs(start + m.start());
        // `fromUriString(redirect).build()` alone only parses a URL
        match uri_builder_sum(url) {
            Some(sum) if sum.contains(" + ") => ex.http_call(url, line, text, None),
            Some(_) => ex.http_call_if_url(url, line, text),
            None => {}
        }
    }
    let urls = has(text, &["URI.create", ".url", "URL", "Http"]).then(|| {
        re!(r"\bURI\.create\s*\(|\.url\s*\(|\bnew\s+(?:URL|Http(?:Get|Post|Put|Delete|Patch|Head))\s*\(").find_iter(text)
    });
    for m in urls.into_iter().flatten() {
        let (args, _) = ex.args(start + m.end());
        if let Some(url) = args.first() {
            let name = m.as_str().trim_end_matches('(').trim_end();
            ex.verbs = verbs_of(name.rsplit("Http").next().unwrap_or("")); // `new HttpGet(url)`
            ex.http_call_if_url(url, line, text);
        }
    }
    if ex.sf.lang == Lang::Kotlin {
        for caps in
            re!(r"(?:\b[A-Za-z_]\w*|^)\.(get|post|put|delete|patch|request)(?:<[^()]*>)?\s*\(")
                .captures_iter(text)
        {
            let (args, _) = ex.args(start + caps.get(0).unwrap().end());
            let Some(url) = args.first().filter(|a| a.starts_with('"')) else {
                continue;
            };
            let dot = start + caps.get(1).unwrap().start() - 1;
            let recv = ex.receiver_before(dot).unwrap_or("").to_ascii_lowercase();
            ex.verbs = verbs_of(&caps[1]);
            if matches!(recv.as_str(), "client" | "httpclient" | "http") && url.contains('/') {
                ex.http_call(url, line, text, None);
            } else if recv.ends_with("client") || recv.ends_with("http") {
                ex.http_call_if_url(url, line, text);
            }
        }
    }
    if webflux_routes {
        for m in re!(r"\b(?:GET|POST|PUT|DELETE|PATCH)\s*\(").find_iter(text) {
            let (args, _) = ex.args(start + m.end());
            if let Some(path) = args.first() {
                ex.verbs = verbs_of(m.as_str().trim_end_matches('(').trim_end());
                ex.serve(path, &[Prefix::default()], line, text, None);
            }
        }
    }
    ex.verbs.clear();
}

fn producer_send(
    ex: &mut Extractor,
    is_record: bool,
    receiver: Option<&str>,
    arg: &str,
    line: usize,
    text: &str,
) {
    let recv = receiver.unwrap_or("").to_ascii_lowercase();
    let is_other_transport = matches!(
        recv.as_str(),
        "client"
            | "rest"
            | "response"
            | "resp"
            | "res"
            | "ws"
            | "websocket"
            | "socket"
            | "smtp"
            | "sms"
            | "notification"
            | "push"
            | "slack"
            | "writer"
            | "output"
            | "channel"
    ) || recv.contains("mail")
        || recv.contains("http");
    if is_other_transport {
        return;
    }
    let is_explicit = is_record
        || [
            "kafka",
            "producer",
            "template",
            "rabbit",
            "amqp",
            "publisher",
            "streambridge",
        ]
        .iter()
        .any(|k| recv.contains(k));
    match ex.resolve(arg, false) {
        ResolvedExpr::Exact { value, raw, via } => {
            // Without a messaging receiver, the value itself must look like a topic name.
            if !is_explicit
                && (value.starts_with('/')
                    || via.is_none() && !looks_like_contract_const_value(&value))
            {
                return;
            }
            let h = ex.hit(Role::Produce, ContractKind::Topic, &value, line, text);
            h.raw_anchor = raw;
            h.via = via;
        }
        ResolvedExpr::Dynamic {
            partial_route,
            reason,
        } => {
            if is_explicit {
                ex.unresolved(
                    Role::Produce,
                    ContractKind::Topic,
                    partial_route,
                    line,
                    reason,
                    text,
                );
            }
        }
    }
}
