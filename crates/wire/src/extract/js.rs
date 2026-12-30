//! TypeScript & JavaScript

use super::*;
use crate::expr::object_prop;
use crate::mounts::GlobalPrefix;

const VERBS: &str = "GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS";

/// Routers, HTTP clients, and Drizzle schemas declared anywhere in the file.
#[derive(Default)]
struct Decls {
    mounts: Mounts,
    clients: Vec<Client>,
    schemas: HashMap<String, String>,
    /// Functions that may be Fastify plugins; only filled when the file registers or is a plugin.
    functions: Vec<Function>,
}

/// `(app, opts) => {...}`: inside the body the first parameter is the router the function is registered on.
struct Function {
    start: usize,
    body: (usize, usize),
    /// Name in the mount table, `lamps()`; an anonymous function is named after its offset.
    node: String,
    router: String,
}

impl Decls {
    /// Plugin function at `at` whose router parameter is `receiver`, as named in the mount table.
    fn plugin(&self, receiver: &str, at: usize) -> Option<&str> {
        let inside = self
            .functions
            .iter()
            .filter(|f| f.router == receiver && f.body.0 <= at && at < f.body.1);
        inside.max_by_key(|f| f.body.0).map(|f| f.node.as_str())
    }
}

pub fn mounts(ex: &Extractor) -> Mounts {
    let mut mounts = declarations(ex).mounts;
    mounts.next_base = next_base(ex);
    mounts
}

/// `basePath: "/harbor"` of a `next.config.js`
fn next_base(ex: &Extractor) -> Option<(String, String)> {
    if !crate::mounts::is_next_config(&ex.sf.display_path) {
        return None;
    }
    re!(r"\bbasePath\s*([:=])\s*").captures_iter(&ex.lx.mask).find_map(|c| {
        let at = c.get(0).unwrap();
        let value = match &c[1] {
            ":" => ex.args(at.end()).0.into_iter().next()?,
            _ => ex.rhs(at.end()).trim().trim_end_matches(';').to_string(),
        };
        let (path, _) = ex.known_path(&value).filter(|(p, _)| p.starts_with('/'))?;
        Some((path, format!("{}:{}", ex.sf.display_path, ex.lx.line_of(at.start()))))
    })
}

pub fn extract(ex: &mut Extractor) {
    file_routes(ex);
    implements(ex);
    env_destructuring(ex);
    let decls = declarations(ex);
    let mut nest_prefixes = vec![String::new()];

    for idx in 0..ex.lines.len() {
        let text = ex.lines[idx].trim();
        if text.is_empty() {
            continue;
        }
        let start =
            ex.lx.line_start(idx) + (ex.lines[idx].len() - ex.lines[idx].trim_start().len());
        let end = start + text.len();
        let after = ex.close_leading(start, end);
        bindings(ex, idx, start);
        let closing = ex.open_blocks(after, end);
        let in_lambda = ex.open_lambdas(start, end);
        if text.contains(['(', '<', '.']) {
            nest(ex, idx, start, &mut nest_prefixes);
            routes_and_clients(ex, idx, start, &decls);
            fetch_calls(ex, idx, start, &decls.clients);
            tables(ex, idx, start, &decls);
        }
        messaging(ex, idx, start);
        env_reads(ex, idx);
        ex.close_blocks(in_lambda.into());
        ex.close_blocks(closing);
    }
}

fn bindings(ex: &mut Extractor, idx: usize, start: usize) {
    let text = ex.lines[idx].trim();
    let assigns = text.contains('=');
    if let Some(caps) = assigns.then(|| re!(r"^(?:export\s+)?((?:const|let|var|private|public|protected|static|readonly)\s+)*([A-Za-z_$][\w$]*)\s*(?::[^=;(]+)?=([^=>]|$)").captures(text)).flatten() {
        let rhs = ex.rhs(start + caps.get(3).unwrap().start());
        // Functions that change a module variable or a field run in any order.
        let changed = match caps.get(1).map(|m| m.as_str().trim()) {
            Some("const") => false,
            Some("let" | "var") => ex.vars.depth() == 0 && ex.is_reassigned(&caps[2], &[""]),
            None if ex.vars.get(&caps[2]).is_some() => false,
            _ => ex.vars.depth() > 0 && ex.is_reassigned(&caps[2], &["this."]),
        };
        if changed {
            ex.vars.declare(&caps[2], LocalVar::Opaque);
        } else {
            ex.bind(&caps[2], rhs, caps.get(1).is_some());
        }
    } else if !assigns {
        if let Some(caps) = has(text, &["let", "var"])
            .then(|| re!(r"^(?:let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?;?$").captures(text))
            .flatten()
        {
            ex.vars.declare(&caps[1], LocalVar::Opaque);
        }
    } else if let Some(caps) = re!(r"^(?:const|let|var)\s+(\{[^}]*\})\s*=").captures(text) {
        for name in param_names(&caps[1], ex.sf.lang) {
            ex.vars.declare(&name, LocalVar::Opaque);
        }
    } else {
        ex.other_assignment(text, start);
    }
}

// --- servers ---------------------------------------------------------------

/// Next.js App Router, Next.js Pages API, and SvelteKit routes come from the file path.
fn file_routes(ex: &mut Extractor) {
    let path = format!(
        "/{}",
        ex.sf
            .display_path
            .replace('\\', "/")
            .trim_start_matches('/')
    );
    let Some((stem, "ts" | "tsx" | "js" | "jsx" | "mjs" | "mts")) = path.rsplit_once('.') else {
        return;
    };
    let after =
        |marker: &str, keep: usize| stem.find(marker).map(|i| &stem[i + marker.len() - keep..]);
    let app = after("/app/api/", 5)
        .or_else(|| after("/src/app/", 1))
        .or_else(|| after("/app/", 1));
    let (route, is_pages) = if let Some(r) = app.and_then(|r| r.strip_suffix("/route")) {
        (r, false)
    } else if let Some(r) = after("/pages/api/", 5) {
        (r.strip_suffix("/index").unwrap_or(r), true)
    } else if let Some(r) = after("/routes/", 1).and_then(|r| r.strip_suffix("/+server")) {
        (r, false)
    } else {
        return;
    };
    // `(group)` folders and `@slot` folders are not part of the URL
    let segments: Vec<&str> = route
        .split('/')
        .filter(|s| !s.is_empty() && !s.starts_with('(') && !s.starts_with('@'))
        .collect();
    let mut route = format!("/{}", segments.join("/"));
    let framework = if stem.ends_with("/+server") {
        "SvelteKit file route".to_string()
    } else if let Some((base, site)) = ex.ix.mounts.next_base(ex.sf) {
        route = join_route_paths(base, &route);
        format!("{}{} ({})", crate::engine::NEXT_BASE, base, site)
    } else {
        "Next.js file route".to_string()
    };

    static RE_EXPORT: OnceLock<Regex> = OnceLock::new();
    let export = RE_EXPORT.get_or_init(|| {
        Regex::new(&format!(
            r"\bexport\s+(?:async\s+)?(?:function|const|let|var)\s+({v})\b|\bexport\s+(?:const\s+)?\{{[^}}]*\b({v})\b[^}}]*\}}|\bexport\s+(default)\b",
            v = VERBS
        ))
        .unwrap()
    });
    for idx in 0..ex.lines.len() {
        let line = ex.lines[idx];
        let Some(caps) = export.captures(line) else {
            continue;
        };
        if caps.get(3).is_some() != is_pages {
            continue;
        }
        let h = ex.hit(
            Role::Serve,
            ContractKind::Route,
            &normalize_route(&route),
            idx + 1,
            line,
        );
        h.raw_anchor = route.clone();
        h.symbol = caps.get(1).or(caps.get(2)).map(|m| m.as_str().to_string());
        // `export { a as GET, b as POST }`
        h.verbs = re!(r"\w+").find_iter(&caps[0]).flat_map(|w| verbs_of(w.as_str())).collect();
        h.via = Some(framework.clone());
    }
}

fn declarations(ex: &Extractor) -> Decls {
    let mut d = Decls::default();
    let code: &str = &ex.lx.code;
    let literal = |e: &str| ex.known_path(e).map(|(value, _)| value);
    d.functions = functions(ex);
    let prefix_call = re!(r"^\s*\.(?:basePath|prefix)\s*\(");

    let router = re!(
        r"\b(?:[\w$]+\.)?(?:express|Router|Hono|OpenAPIHono|fastify|Fastify|KoaRouter|Koa|Elysia|polka)\s*(?:<[^()]*>)?\s*\("
    );
    let mut routers = Vec::new();
    for m in router.find_iter(code) {
        let Some(name) = created_as(ex, m.start()) else {
            continue;
        };
        let (args, close) = ex.args(m.end());
        let mut own = args
            .first()
            .and_then(|a| object_prop(a, "prefix"))
            .map_or(String::new(), |p| ex.prefix_path(&p).0);
        let after = (close + 1).min(code.len());
        if let Some(p) = prefix_call.find(&code[after..]) {
            let (a, _) = ex.args(after + p.end());
            own = a.first().map_or(own, |a| ex.prefix_path(a).0);
        }
        routers.push((name.to_string(), m.start(), own));
    }
    d.mounts.declare(routers, |at| ex.block_end(at));
    for caps in
        re!(r"(?:([A-Za-z_$][\w$]*)|\))\s*\.(use|route|mount|register|basePath|prefix|group)\s*\(")
            .captures_iter(code)
    {
        let whole = caps.get(0).unwrap();
        if ex.lx.in_string(whole.start()) {
            continue;
        }
        let (args, _) = ex.args(whole.end());
        let method = &caps[2];
        let parent = match caps.get(1) {
            Some(m) => m.as_str(),
            // `app.route("/a", a).route("/b", b)`, `const app = new Hono().route("/a", a)`
            None => match ex.chain_base(caps.get(2).unwrap().start() - 1) {
                Some((name, _)) if d.mounts.own.contains_key(name) => name,
                Some((_, at)) => match created_as(ex, at).filter(|n| d.mounts.own.contains_key(*n))
                {
                    Some(name) => name,
                    // `new Elysia().group("/v1", ...)`
                    None if method == "group" => "",
                    None => continue,
                },
                None => continue,
            },
        };
        // `Vue.use(VueAxios, axios)`: what a package exports is no router of this project.
        let is_package = |name: &str| {
            let import = ex.ix.imports_of(&ex.sf.display_path).and_then(|i| i.get(name));
            import.is_some_and(|(_, module)| !module.contains('/')) && !d.mounts.own.contains_key(name)
        };
        if is_package(parent) && !args.first().is_some_and(|a| a.starts_with(['"', '\'', '`'])) {
            continue;
        }
        let node = |name: &str| {
            let node = d.mounts.node(name, whole.start());
            if node != name {
                return node;
            }
            ex.ix.import_at(&ex.sf.display_path, name, whole.start(), |i| ex.block_end(i))
        };
        let mount = |child: &str, (path, via): (String, Option<String>)| Mount {
            child: node(child),
            parent: d
                .plugin(parent, whole.start())
                .map_or_else(|| node(parent), str::to_string),
            path,
            line: ex.lx.line_of(whole.start()),
            replaces_own: false,
            via,
        };
        let mut found: Vec<Mount> = Vec::new();
        match method {
            "prefix" | "basePath" => {
                let is_router = d.mounts.own.contains_key(parent);
                let Some(path) = args
                    .first()
                    .filter(|a| is_router || a.starts_with(['"', '\'', '`']))
                    .map(|a| ex.prefix_path(a))
                else {
                    continue;
                };
                if method == "prefix" {
                    let parent = d.mounts.node(parent, whole.start());
                    d.mounts.own.insert(parent, path.0);
                } else if let Some(child) = ex.assigned_name(whole.start()) {
                    found.push(mount(child, path));
                }
            }
            "register" => {
                // `fastify.register(plugin, { prefix: "/x" })`
                let Some(plugin) = args.first() else { continue };
                let path = match args.get(1) {
                    None => Some(Default::default()),
                    Some(options) if options.starts_with('{') => {
                        match object_prop(options, "prefix") {
                            Some(p) => Some(ex.prefix_path(&p)),
                            None => Some(Default::default()),
                        }
                    }
                    Some(_) => None,
                };
                let Some(path) = path else { continue };
                if let Some(name) = child_router(plugin) {
                    found.push(mount(&format!("{}()", name), path));
                } else if let Some(f) = d
                    .functions
                    .iter()
                    .filter(|f| whole.end() <= f.start && f.start < whole.end() + plugin.len())
                    .min_by_key(|f| f.start)
                {
                    found.push(mount(&f.node, path));
                }
            }
            // `app.group("/v1", (app) => app.use(lamps))`
            "group" => {
                let callback = whole.end() + args.first().map_or(0, |a| a.len());
                let end = ex.arg_spans(whole.end()).1;
                let f = d.functions.iter().filter(|f| callback < f.start && f.start < end).min_by_key(|f| f.start);
                if let (Some(path), Some(f)) = (args.first().filter(|a| a.starts_with(['"', '\'', '`'])), f) {
                    found.push(mount(&f.node, ex.prefix_path(path)));
                }
            }
            _ => {
                let Some((paths, children)) = mount_paths(ex, &args) else {
                    continue;
                };
                // `app.use("/x", [auth, lamps])`
                let children: Vec<String> = children
                    .iter()
                    .flat_map(|a| if a.starts_with('[') { split_array_or_single(a) } else { vec![a.clone()] })
                    .collect();
                for child in children.iter().filter_map(|a| child_router(a)).filter(|c| !is_package(c)) {
                    found.extend(paths.iter().map(|p| mount(child, p.clone())));
                }
            }
        }
        for m in found {
            d.mounts.add(m);
        }
    }
    nest_app(ex, &mut d.mounts);
    for (at, name, base) in new_clients(ex.lx) {
        let end = ex.block_end(at);
        d.clients.push(Client {
            // A module-level client is also used in functions written above it
            span: (if end == usize::MAX { 0 } else { at }, end),
            name,
            base: base.map_or(String::new(), |b| ex.prefix_path(&b).0),
        });
    }
    for m in re!(r"\b(?:pg|mysql)Schema\s*\(").find_iter(code) {
        let (args, _) = ex.args(m.end());
        if let (Some(var), Some(name)) = (
            ex.assigned_name(m.start()),
            args.first().and_then(|a| literal(a)),
        ) {
            d.schemas.insert(var.to_string(), name);
        }
    }
    d
}

/// Name of the value created at `at`; `export default new Hono()` has none of its own.
fn created_as<'a>(ex: &Extractor<'a>, at: usize) -> Option<&'a str> {
    // `const router = module.exports = express.Router()`
    let chain = re!(r"([A-Za-z_$][\w$]*)\s*=\s*module\.exports\s*=\s*(?:new\s+)?$");
    let line = ex.lx.code[..at].rfind('\n').map_or(0, |p| p + 1);
    if let Some(m) = chain.captures(&ex.lx.code[line..at]).and_then(|c| c.get(1)) {
        return Some(&ex.lx.code[line + m.start()..line + m.end()]);
    }
    ex.assigned_name(at).or_else(|| is_default_export(&ex.lx.mask, at).then_some("default"))
}

fn is_default_export(mask: &str, at: usize) -> bool {
    let head = mask[..at].trim_end();
    let head = head.strip_suffix("new").unwrap_or(head).trim_end();
    re!(r"\bexport\s+default$|\bmodule\.exports\s*=$")
        .is_match(&head[head.rfind('\n').map_or(0, |p| p + 1)..])
}

/// `(offset, variable, base URL expression)` of every HTTP client a file creates.
/// `axios.defaults.baseURL = X` gives the client `axios`.
pub(crate) fn new_clients(lx: &Lexed) -> Vec<(usize, String, Option<String>)> {
    let mut out = Vec::new();
    let mask = lx.mask.as_str();
    for m in re!(r"\b(?:axios|ky|got|ofetch|\$fetch)\.(?:create|extend)\s*(?:<[^()]*>)?\(")
        .find_iter(mask)
    {
        let line = mask[..m.start()].rfind('\n').map_or(0, |p| p + 1);
        let assigned = re!(r"([A-Za-z_$][\w$]*)\s*(?::[^=;\n]*)?=\s*$");
        let name = match assigned.captures(&mask[line..m.start()]) {
            Some(c) if &c[1] != "exports" => c[1].to_string(),
            _ if is_default_export(mask, m.start()) => "default".to_string(),
            _ => continue,
        };
        let options = strip_outer_call_args(&lx.code[m.end()..]);
        let base = ["baseURL", "prefixUrl", "baseUrl"]
            .iter()
            .find_map(|k| object_prop(options, k));
        out.push((m.start(), name, base));
    }
    for m in re!(r"\baxios\.defaults\.baseURL\s*=").find_iter(mask) {
        let value = lx.rhs(m.end()).trim().trim_end_matches(';').to_string();
        out.push((m.start(), "axios".to_string(), Some(value)));
    }
    out
}

/// `import request from "@/utils/request"`: a module of this project, not a package.
fn is_own_module(ex: &Extractor, name: &str) -> bool {
    ex.ix
        .imports_of(&ex.sf.display_path)
        .and_then(|i| i.get(name))
        .is_some_and(|(_, module)| module.starts_with('/') || module.starts_with(crate::indirection::ALIAS))
}

/// Base URL of the client `name` at `at`, made in this file or imported.
fn base_url(ex: &Extractor, clients: &[Client], name: &str, at: usize) -> Option<String> {
    let in_scope = |c: &Client| c.name == name && c.span.0 <= at && at < c.span.1;
    // Another function's own `c` says nothing about the imported `c`
    let own = if is_own_module(ex, name) && !clients.iter().any(in_scope) {
        None
    } else {
        client_base(clients, name, at)
    };
    own.or_else(|| ex.ix.imported_client(&ex.sf.display_path, name))
}

type Path = (String, Option<String>);

/// Paths and the remaining arguments of `use(path?, ...handlers)`.
fn mount_paths<'a>(ex: &Extractor, args: &'a [String]) -> Option<(Vec<Path>, &'a [String])> {
    let (first, rest) = args.split_first()?;
    let no_path = || Some((vec![Path::default()], args));
    if first.starts_with(['"', '\'', '`']) {
        return Some((vec![ex.prefix_path(first)], rest));
    }
    if first.starts_with('[') {
        let items = split_array_or_single(first);
        if !items.iter().any(|i| i.starts_with(['"', '\'', '`'])) {
            return no_path(); // a list of handlers
        }
        return Some((items.iter().map(|i| ex.prefix_path(i)).collect(), rest));
    }
    if rest.is_empty() || !re!(r"^[\w$.]+$").is_match(first) {
        return if first.starts_with('/') {
            None
        } else {
            no_path()
        };
    }
    // `for (const p of prefixes) app.use(p, lamps)`
    let is_loop_name = || {
        re!(r"\bfor\s*\(\s*(?:const|let|var)\s+([^()=;]*?)\s+of\b")
            .captures_iter(&ex.lx.mask)
            .any(|c| re!(r"[\w$]+").find_iter(&c[1]).any(|w| w.as_str() == first))
    };
    match ex.known_path(first) {
        Some(path) if path.0.starts_with('/') => Some((vec![path], rest)),
        _ if is_loop_name() => Some((vec![(HOLE.to_string(), None)], rest)),
        // `use(cfg.apiPrefix, lamps)` against `use(auth, lamps)`
        _ if re!(r"(?i)(?:prefix|path|base|url|version)$|\benv\.|(?-i:^(?:\w+\.)*[A-Z][A-Z0-9_]+$)")
            .is_match(first) =>
        {
            Some((vec![ex.prefix_path(first)], rest))
        }
        _ => no_path(),
    }
}

/// `lamps`, `routes.lamps`, `lamps.routes()`, `require("./lamps").router`: something that may be a router.
fn child_router(arg: &str) -> Option<&str> {
    let arg = arg.strip_prefix("await ").unwrap_or(arg).trim();
    let arg = arg
        .strip_suffix(".routes()")
        .or_else(|| arg.strip_suffix(".middleware()"))
        .unwrap_or(arg);
    re!(r#"^(?:(?:require|import)\s*\(\s*['"`][^'"`]+['"`]\s*\)(?:\.[\w$]+)?|[A-Za-z_$][\w$]*(?:\.[\w$]+)?)$"#).is_match(arg).then_some(arg)
}

/// Functions with a first parameter, for files that take part in `register(plugin)`.
fn functions(ex: &Extractor) -> Vec<Function> {
    let mask: &str = &ex.lx.mask;
    let mut out = Vec::new();
    if !mask.contains(".register(") && !mask.contains(".group(") && !ex.ix.mounts.has_functions(ex.sf) {
        return out;
    }
    for caps in re!(r"\bfunction\b\s*([\w$]*)\s*\(|\(([^()]*)\)\s*(?::[^=(){};]*)?=>|([\w$]+)\s*=>")
        .captures_iter(mask)
    {
        let whole = caps.get(0).unwrap();
        let is_arrow = whole.as_str().ends_with("=>");
        let (params, from) = if is_arrow {
            (
                caps.get(2)
                    .or(caps.get(3))
                    .map_or("", |m| m.as_str())
                    .to_string(),
                whole.end(),
            )
        } else {
            let (args, close) = ex.args(whole.end());
            let Some(open) = mask[close..].find('{') else {
                continue;
            };
            (args.join(","), close + open)
        };
        let Some(router) = re!(r"^\s*([A-Za-z_$][\w$]*)").captures(&params) else {
            continue;
        };
        let brace = from + mask[from..].len() - mask[from..].trim_start().len();
        let (from, end) = match mask.as_bytes().get(brace) {
            Some(b'{') => (brace + 1, ex.arg_spans(brace + 1).1),
            _ => (from, ex.arg_spans(from).0.first().map_or(from, |s| s.1)),
        };
        let head = mask[..whole.start()].trim_end();
        let head = head.strip_suffix("async").unwrap_or(head).trim_end();
        let line = &head[head.rfind('\n').map_or(0, |i| i + 1)..];
        let name = caps.get(1).map_or("", |m| m.as_str());
        let node = if !name.is_empty() {
            name.to_string()
        } else if re!(r"\bmodule\.exports\s*=$|\bexport\s+default$").is_match(line) {
            "default".to_string()
        } else if let Some(c) =
            re!(r"(?:\b(?:const|let|var)\s+|\bexports\.)([\w$]+)\s*(?::[^=]*)?=$").captures(line)
        {
            c[1].to_string()
        } else {
            format!("@{}", whole.start())
        };
        out.push(Function {
            start: whole.start(),
            body: (from, end),
            node: format!("{}()", node),
            router: router[1].to_string(),
        });
    }
    out
}

/// `NestFactory.create(...)` and `app.setGlobalPrefix("api", { exclude: ["health"] })`
fn nest_app(ex: &Extractor, mounts: &mut Mounts) {
    let code: &str = &ex.lx.code;
    mounts.nest.creates_app = re!(r"\bNestFactory\.create\s*[<(]").is_match(code);
    let Some(m) = re!(r"\.setGlobalPrefix\s*\(").find(code) else {
        return;
    };
    let (args, _) = ex.args(m.end());
    // Nest's own `this.config.setGlobalPrefix(prefix)` is no application
    if ex.lx.mask[..m.start()].ends_with("this.config") {
        return;
    }
    let exclude = match args.get(1).and_then(|o| object_prop(o, "exclude")) {
        None => Some(Vec::new()),
        Some(list) => split_array_or_single(&list)
            .iter()
            .map(|e| {
                if e.starts_with('{') {
                    object_prop(e, "path")
                } else {
                    Some(e.clone())
                }
            })
            .map(|e| ex.known_path(&e?).map(|(p, _)| normalize_route(&p)))
            .collect::<Option<Vec<String>>>(),
    };
    // An unknown list of exceptions makes the prefix of every route unknown.
    let path = match (args.first(), &exclude) {
        (Some(a), Some(_)) => ex.prefix_path(a).0,
        _ => HOLE.to_string(),
    };
    mounts.nest.prefix = Some(GlobalPrefix {
        path: join_route_paths("", &path),
        exclude: exclude.unwrap_or_default(),
        site: format!("{}:{}", ex.sf.display_path, ex.lx.line_of(m.start())),
    });
}

/// NestJS `@Controller(...)` and its `@Get(...)` methods.
fn nest(ex: &mut Extractor, idx: usize, start: usize, prefixes: &mut Vec<String>) {
    let text = ex.lines[idx].trim();
    let Some(caps) =
        re!(r"^@(Controller|Get|Post|Put|Delete|Patch|Head|Options|All|Sse)\s*\(").captures(text)
    else {
        return;
    };
    let (args, close) = ex.args(start + caps.get(0).unwrap().end());
    let path = args.first().and_then(|a| {
        if a.starts_with('{') {
            object_prop(a, "path")
        } else {
            Some(a.clone())
        }
    });
    let mut paths = path.map_or(Vec::new(), |p| split_array_or_single(&p));
    if paths.is_empty() {
        paths.push("\"\"".to_string());
    }
    if &caps[1] == "Controller" {
        prefixes.clear();
        for p in paths {
            match ex.resolve(&p, false) {
                ResolvedExpr::Exact { value, .. } => prefixes.push(value),
                ResolvedExpr::Dynamic { .. } => prefixes.push(ex.prefix_path(&p).0),
            }
        }
        return;
    }
    ex.verbs = verbs_of(&caps[1]);
    let snippet = ex.snippet(idx, close);
    let sym = find_next_method_name(&ex.lines, ex.lx.line_of(close), ex.sf.lang);
    for path in paths {
        match ex.resolve(&path, false) {
            ResolvedExpr::Exact { value, .. } => {
                let global = ex.ix.mounts.global_prefix(ex.sf);
                for prefix in prefixes.iter() {
                    let mut full = join_route_paths(prefix, &value);
                    let global = global.filter(|g| !g.exclude.contains(&normalize_route(&full)));
                    if let Some(g) = global {
                        full = join_route_paths(&g.path, &full);
                    }
                    if ex.unknown_prefix(Role::Serve, &full, idx + 1, &snippet) {
                        continue;
                    }
                    let shown = if prefix.is_empty() {
                        snippet.clone()
                    } else {
                        format!("@Controller(\"{}\") + {}", prefix, snippet)
                    };
                    let h = ex.hit(
                        Role::Serve,
                        ContractKind::Route,
                        &normalize_route(&full),
                        idx + 1,
                        "",
                    );
                    h.snippet = shown;
                    h.raw_anchor = full;
                    h.symbol = sym.clone();
                    h.via = global.map(|g| format!("global prefix {} ({})", g.path, g.site));
                }
            }
            ResolvedExpr::Dynamic {
                partial_route,
                reason,
            } => {
                ex.unresolved(
                    Role::Serve,
                    ContractKind::Route,
                    partial_route,
                    idx + 1,
                    reason,
                    &snippet,
                );
            }
        }
    }
    ex.verbs.clear();
}

enum Side {
    Server,
    Client,
    /// Named like a client, but may also be a cache or SDK: report only what is clearly a URL.
    MaybeClient,
    Neither,
}

/// Which side `receiver.verb(args)` is on, when the file does not declare the receiver.
fn side_of(ex: &Extractor, receiver: &str, verb: &str, args: &[String]) -> Side {
    if matches!(receiver, "$" | "jQuery" | "jquery") {
        return Side::Client;
    }
    let name = receiver.trim_start_matches(['$', '_']).to_ascii_lowercase();
    let has_handler = args
        .get(1..)
        .is_some_and(|rest| rest.iter().any(|a| is_function_literal(a)));
    let url = args
        .first()
        .map_or("", |a| a.trim_start_matches(['"', '\'', '`']));
    let is_server_name = ["fastify", "express", "server", "router", "app"].iter().any(|s| name.contains(s))
        || name == "instance" && ex.lx.code.contains("astify");
    // `axiosInstance.post(url, filter)`
    if name.contains("axios") {
        return Side::Client;
    }
    if (name.ends_with("api") || name.ends_with("instance")) && has_handler {
        return Side::Server;
    }
    if matches!(
        name.as_str(),
        "api" | "client" | "http" | "httpclient" | "ky" | "got" | "superagent" | "needle"
    ) {
        return Side::Client;
    }
    if is_non_route_receiver(&name) {
        return Side::Neither;
    }
    // `request.post("/lamps", data)` through the project's own wrapper around axios or fetch
    let is_wrapper = match name.as_str() {
        "request" | "service" | "fetcher" => is_own_module(ex, receiver) || name == "request",
        _ => name.ends_with("instance") && !is_server_name,
    };
    if is_wrapper && !has_handler && !url.contains("/:") {
        return Side::MaybeClient;
    }
    let is_body = |a: &String| {
        a.starts_with('{') && !a.contains("handler")
            || re!(r"^(?:\w*(?:Data|Body|Payload|Dto|Json)|data|body|payload|dto|json|form)$")
                .is_match(a)
    };
    if ["client", "http", "axios", "api", "service", "svc", "sdk"].iter().any(|s| name.ends_with(s))
        // `seen.get("https://...")` may be a Map
        || is_absolute_url(url) && !matches!(verb, "get" | "delete")
        || args.len() == 2 && is_body(&args[1])
    {
        return Side::MaybeClient;
    }
    if args.len() > 1 {
        Side::Server
    } else {
        Side::Neither
    }
}

fn routes_and_clients(ex: &mut Extractor, idx: usize, start: usize, decls: &Decls) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    let call = re!(
        r"(?:([A-Za-z_$][\w$]*)|\)|^)\.(get|post|put|delete|patch|all|head|options|route|request|ajax|getJSON)\b"
    );
    for caps in call.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        let verb = &caps[2];
        let Some(open) = ex.call_open(start + whole.end()) else {
            continue;
        };
        let (args, close) = ex.args(open);
        let Some(url) = args.first() else { continue };
        ex.verbs = match verb {
            "getJSON" => verbs_of("GET"),
            "route" if !url.starts_with('{') => ex.chained_verbs(close + 1),
            "route" => method_option(url).unwrap_or_default(),
            "request" | "ajax" => method_option(url).unwrap_or_else(|| verbs_of("GET")),
            _ => verbs_of(verb),
        };
        let snippet = ex.snippet(idx, close);
        let dot = start + caps.get(2).unwrap().start() - 1;
        let receiver = match caps.get(1).map(|m| m.as_str()).or_else(|| ex.receiver_before(dot)) {
            Some(name) => name,
            None => {
                // `new Hono().get("/a", h).get("/b", h)`, `request(app).get("/a")`
                match ex.chain_base(dot) {
                    // `router.route("/lamps").post(auth("admin"), add)` has its path in `route`
                    Some((_, at)) if !url.starts_with(['"', '\'', '`', '[']) && ex.lx.mask[at..dot].contains(".route") => continue,
                    Some((name, _)) if decls.mounts.knows(name) => name,
                    Some(("request" | "supertest", _)) => {
                        ex.http_call_if_url(url, line, &snippet);
                        continue;
                    }
                    Some((_, at)) => match created_as(ex, at).filter(|n| decls.mounts.knows(n)) {
                        Some(name) => name,
                        None => continue,
                    },
                    None => continue,
                }
            }
        };
        let at = start + whole.start();
        let plugin = decls
            .plugin(receiver, at)
            .filter(|p| ex.ix.mounts.is_mounted(ex.sf, p));
        let router = plugin.map_or_else(|| decls.mounts.receiver(receiver, at), str::to_string);
        let prefixes = |ex: &Extractor| ex.prefixes(&router, decls.mounts.own(&router));
        if verb == "route" {
            // `fastify.route({ method, url })`, `router.route("/x").get(h)`
            let path = if url.starts_with('{') {
                object_prop(url, "url").or_else(|| object_prop(url, "path"))
            } else {
                Some(url.clone()).filter(|u| args.len() == 1 && u.starts_with(['"', '\'', '`']))
            };
            if let Some(path) = path {
                let at = prefixes(ex);
                ex.serve(&path, &at, line, &snippet, None);
            }
            continue;
        }
        let base = base_url(ex, &decls.clients, receiver, at);
        if matches!(verb, "request" | "ajax") {
            let is_client = base.is_some() || matches!(side_of(ex, receiver, verb, &args), Side::Client);
            if let Some(url) = object_prop(url, "url").filter(|_| is_client) {
                ex.http_call(&url, line, &snippet, base.as_deref());
            }
            continue;
        }
        let is_client = base.is_some() && !decls.mounts.own.contains_key(receiver);
        let knows = !is_client && (decls.mounts.knows(receiver) || ex.ix.mounts.is_mounted(ex.sf, &format!("{}#", receiver)));
        let is_text = url.starts_with(['"', '\'', '`']);
        let side = if knows && args.len() > 1 {
            Side::Server
        } else if base.is_some() {
            Side::Client
        } else {
            side_of(ex, receiver, verb, &args)
        };
        match side {
            // Node: `http.get({ host, port, path: "/lamps" }, done)`
            Side::Client if url.starts_with('{') => {
                let host = object_prop(url, "hostname").or_else(|| object_prop(url, "host"));
                if let Some(path) = object_prop(url, "url").or_else(|| object_prop(url, "path")) {
                    let url = host.map_or(path.clone(), |h| format!("\"http://\" + {} + {}", h, path));
                    ex.http_call(&url, line, &snippet, base.as_deref());
                }
            }
            Side::Client => ex.http_call(url, line, &snippet, base.as_deref()),
            Side::MaybeClient if url.contains('/') => ex.http_call(url, line, &snippet, None),
            Side::Server if knows && args.len() > 1 || is_text && (knows || url.contains('/')) => {
                let at = prefixes(ex);
                // `app.get(["/a", "/b"], h)`; `app.get(PATH, h)` is known or unresolved
                for path in if url.starts_with('[') {
                    split_array_or_single(url)
                } else {
                    vec![url.clone()]
                } {
                    ex.serve(&path, &at, line, &snippet, None);
                }
            }
            _ => {}
        }
    }
    ex.verbs.clear();
}

/// `fetch(url)`, `axios({ url })`, `ky(url)`, `useSWR(url, f)` ...
fn fetch_calls(ex: &mut Extractor, idx: usize, start: usize, clients: &[Client]) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    // `new EventSource(url)`, `navigator.sendBeacon(url, x)`, `xhr.open("GET", url)`
    let opens = has(text, &["EventSource", "WebSocket", "sendBeacon", ".open"]).then(|| {
        re!(r#"(\bnew\s+(?:EventSource|WebSocket)|\bsendBeacon|\.open)\s*\("#).captures_iter(text)
    });
    for caps in opens.into_iter().flatten() {
        let (args, close) = ex.args(start + caps.get(0).unwrap().end());
        let url = if &caps[1] == ".open" {
            let is_verb = |a: &String| re!(r#"^["'](?i:GET|POST|PUT|DELETE|PATCH|HEAD)["']$"#).is_match(a);
            args.first().filter(|a| is_verb(a)).and(args.get(1))
        } else {
            args.first()
        };
        if let Some(url) = url {
            let snippet = ex.snippet(idx, close);
            ex.verbs = match &caps[1] {
                ".open" => verbs_of(&args[0]),
                "sendBeacon" => verbs_of("POST"),
                _ => verbs_of("GET"),
            };
            ex.http_call_if_url(url, line, &snippet);
        }
    }
    let calls = has(text, &["fetch", "Fetch", "useSWR", "axios", "ky", "got"]).then(|| {
        re!(r"(?:([\w$]+)\.|(^|[^\w$.]))(fetch|\$fetch|ofetch|useFetch|useSWR|axios|ky|got)\s*(?:\(|<|$)").captures_iter(text)
    });
    for caps in calls.into_iter().flatten() {
        let name = &caps[3];
        let owner = caps.get(1).map(|m| m.as_str());
        if owner.is_some() && name != "fetch" {
            continue;
        }
        let Some(open) = ex.call_open(start + caps.get(3).unwrap().end()) else {
            continue;
        };
        let (args, close) = ex.args(open);
        let Some(arg) = args.first() else { continue };
        // `async fetch(req: Request) {` declares a method; `function fetch(` a function
        let before = text[..caps.get(3).unwrap().start()].trim();
        let after = ex.lx.mask[(close + 1).min(ex.lx.mask.len())..].trim_start();
        let declares = before.ends_with("function") || matches!(before, "" | "async" | "public" | "public async") && after.starts_with(['{', ':']);
        if declares {
            continue;
        }
        let url = if arg.starts_with('{') {
            let Some(u) = object_prop(arg, "url") else { continue };
            u
        } else {
            arg.clone()
        };
        let snippet = ex.snippet(idx, close);
        let is_global_fetch = name == "fetch" && matches!(owner, None | Some("window" | "globalThis" | "self"));
        // Without a method it is GET; a bare name may hold a whole `Request`
        let is_get = (is_global_fetch || matches!(name, "$fetch" | "ofetch" | "axios" | "ky" | "got"))
            && url.contains(['"', '\'', '`']);
        let options = if arg.starts_with('{') { Some(arg) } else { args.get(1) };
        ex.verbs = match options.and_then(|o| method_option(o)) {
            Some(verbs) => verbs,
            None if is_get => verbs_of("GET"),
            None => Vec::new(),
        };
        if is_global_fetch || url.contains(['/', '"', '\'', '`']) {
            let base = base_url(ex, clients, name, start);
            ex.http_call(&url, line, &snippet, base.as_deref());
        } else {
            ex.http_call_if_url(&url, line, &snippet);
        }
    }
    ex.verbs.clear();
}

// --- messaging, tables, env, DI ----------------------------------------------

fn messaging(ex: &mut Extractor, idx: usize, start: usize) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    let mut subscribed = false;
    let calls = has(text, &["roducer.", "onsumer.", ".sendToQueue", ".consume"]).then(|| {
        re!(r"\b\w*(?:[pP]roducer\.(send)|[cC]onsumer\.(subscribe))\s*\(|\.(sendToQueue)\s*\(|\b\w*[cC]h(?:annel)?\.(consume)\s*\(").captures_iter(text)
    });
    for caps in calls.into_iter().flatten() {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        let Some(arg) = args.first() else { continue };
        if caps.get(1).is_some() {
            if let Some(t) = object_prop(arg, "topic") {
                ex.topic(&t, Role::Produce, line, text);
            }
        } else if caps.get(2).is_some() {
            subscribed = true;
            if let Some(t) = object_prop(arg, "topics").or_else(|| object_prop(arg, "topic")) {
                for item in split_array_or_single(&t) {
                    ex.topic(&item, Role::Consume, line, text);
                }
            }
        } else if caps.get(3).is_some() {
            ex.topic(arg, Role::Produce, line, text);
        } else {
            ex.topic(arg, Role::Consume, line, text);
        }
    }
    if !subscribed && text.contains("topics") {
        if let Some(caps) = re!(r"\btopics\s*[:=]\s*\[([^\]]+)\]").captures(text) {
            ex.dynamic_topic_list(&caps[1], line, text);
        }
    }
}

/// TypeORM, Drizzle, Knex, Sequelize
fn tables(ex: &mut Extractor, idx: usize, start: usize, decls: &Decls) {
    let text = ex.lines[idx].trim();
    if !has(text, &["@Entity", "Table", ".table"]) {
        return;
    }
    for caps in
        re!(r"(@Entity|\b(?:pg|mysql|sqlite)Table|\.createTable|\b([A-Za-z_$][\w$]*)\.table)\s*\(")
            .captures_iter(text)
    {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        let Some(arg) = args.first() else { continue };
        let schema = caps.get(2).map(|m| decls.schemas.get(m.as_str()));
        if schema == Some(None) {
            continue;
        }
        let name = if arg.starts_with('{') && &caps[1] == "@Entity" {
            object_prop(arg, "name")
        } else {
            Some(arg.clone())
        };
        let quoted = |s: String| {
            s.starts_with(['"', '\''])
                .then(|| s.trim_matches(['"', '\'']).to_string())
        };
        let Some(name) = name.and_then(quoted) else {
            continue;
        };
        let schema = schema.flatten().cloned().or_else(|| {
            let from =
                |a: Option<&String>| a.and_then(|a| object_prop(a, "schema")).and_then(quoted);
            if &caps[1] == "@Entity" {
                from(args.first()).or_else(|| from(args.get(1)))
            } else {
                None
            }
        });
        let full = schema.map_or(name.clone(), |s| format!("{}.{}", s, name));
        ex.table_def(&full, idx + 1);
    }
}

fn env_reads(ex: &mut Extractor, idx: usize) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    let named = has(text, &["tableName"])
        .then(|| re!(r#"\btableName\s*:\s*['"]([^'"]+)['"]"#).captures(text));
    if let Some(caps) = named.flatten() {
        ex.table_def(&caps[1], line);
    }
    if !text.contains("env") && !text.contains(".get") {
        return;
    }
    let read = re!(
        r#"\b(?:process|import\.meta|Bun)\.env(?:\??\.([A-Za-z_]\w*)|(?:\?\.)?\[\s*['"]([^'"]+)['"]\s*\])|\bDeno\.env\.get\(\s*['"]([^'"]+)['"]|\b[cC]onfig(?:Service)?\.get(?:OrThrow)?(?:<[^()]*>)?\(\s*['"]([A-Z][A-Z0-9_]+)['"]"#
    );
    for caps in read.captures_iter(text) {
        let key = caps
            .iter()
            .skip(1)
            .flatten()
            .next()
            .map_or("", |m| m.as_str());
        // `process.env.X = "1"` sets it
        if re!(r"^\s*=(?:[^=>]|$)").is_match(&text[caps.get(0).unwrap().end()..]) {
            continue;
        }
        ex.env_read(key, line);
        // Vite sets these itself
        if caps[0].starts_with("import.meta") && matches!(key, "DEV" | "PROD" | "MODE" | "BASE_URL" | "SSR") {
            ex.is_built_in();
        }
    }
    ex.env_helpers(text, line);
}

/// `const { A, B: b } = process.env`, over any number of lines
fn env_destructuring(ex: &mut Extractor) {
    let lx = ex.lx;
    for caps in re!(r"\{([^{}]*)\}\s*=\s*(?:process|import\.meta|Bun)\.env\s*(?:[;,)\n]|$)").captures_iter(&lx.mask) {
        let list = caps.get(1).unwrap();
        for m in re!(r"(?:^|,)\s*([A-Za-z_]\w*)").captures_iter(list.as_str()) {
            let key = m.get(1).unwrap();
            ex.env_read(key.as_str(), lx.line_of(list.start() + key.start()));
        }
    }
}

fn implements(ex: &mut Extractor) {
    let lx = ex.lx;
    for caps in
        re!(r"\bclass\s+([A-Za-z_$][\w$]*)[^{;]*?\bimplements\s+([^{]+)\{").captures_iter(&lx.mask)
    {
        let whole = caps.get(0).unwrap();
        for name in crate::expr::split_type_names(&caps[2]) {
            ex.di_impl(&name, &caps[1], lx.line_of(whole.start()));
        }
    }
}
