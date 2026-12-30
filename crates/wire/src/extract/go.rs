//! Go

use super::*;
use std::cell::OnceCell;
use std::collections::HashSet;

const PRODUCER_STRUCT: &str =
    r"\b(?:kafka\.Message|[\w.]*(?:Producer|Writer|Publisher)(?:Message|Config|Options)?)\{";
const CONSUMER_STRUCT: &str =
    r"\b[\w.]*(?:Consumer|ConsumerGroup|Reader|Subscriber)(?:Config|Options)?\{";

/// A router type; `http.Handler` only counts as a result.
const ROUTER_TYPE: &str = r"(?:gin\.(?:RouterGroup|Engine|IRouter|IRoutes)|echo\.(?:Group|Echo)|chi\.(?:Router|Mux)|fiber\.(?:Router|App)|mux\.Router)\b";
const NEW_ROUTER: &str =
    r"^\s*(?:gin\.(?:Default|New)|echo\.New|chi\.New(?:Router|Mux)|mux\.NewRouter|fiber\.New)\s*\(";

/// A function that takes or returns a router. In the mount table its name stands for the router it returns,
/// and `name#0` for the one it gets as its first parameter.
struct Func {
    /// Offsets of the signature, the `{` and the `}`
    sig: usize,
    open: usize,
    end: usize,
    /// `Routes`, `Handler.Register`
    name: String,
    /// Receiver variable and type
    receiver: Option<(String, String)>,
    /// Position and name of the router parameters
    params: Vec<(usize, String)>,
    returns: bool,
    /// Variables that hold a new router but are not returned, while another one is
    separate: Vec<String>,
}

impl Func {
    fn param(&self, i: usize) -> String {
        format!("{}#{}", self.name, i)
    }

    /// What a router of unknown origin in this function most likely belongs to
    fn node(&self) -> String {
        match self.params.as_slice() {
            [(i, _)] if !self.returns => self.param(*i),
            _ => self.name.clone(),
        }
    }
}

/// What the whole file says, looked up once.
struct Facts {
    /// `net/http` treats a trailing slash as a subtree; gorilla/mux does not
    subtree_slash: bool,
    /// Names declared with a router type: `r` in `type Server struct { r *gin.Engine }`
    routers: HashSet<String>,
    has_handlers: OnceCell<bool>,
}

impl Facts {
    fn new(ex: &Extractor) -> Self {
        let mut routers = HashSet::new();
        if crate::mounts::has_mounts(&ex.lx.code, Lang::Go) {
            let declared = re!(format!(r"((?:\w+[ \t]*,[ \t]*)*\w+)[ \t]+\*?{}", ROUTER_TYPE));
            for caps in declared.captures_iter(&ex.lx.mask) {
                routers.extend(caps[1].split(',').map(|n| n.trim().to_string()));
            }
        }
        Self {
            subtree_slash: !ex.lx.code.contains("gorilla/mux"),
            routers,
            has_handlers: OnceCell::new(),
        }
    }
}

pub fn extract(ex: &mut Extractor) {
    walk(ex, None);
}

pub fn mounts(ex: &mut Extractor) -> Mounts {
    let mut found = Mounts::default();
    walk(ex, Some(&mut found));
    found
}

fn functions(ex: &Extractor) -> Vec<Func> {
    let mask: &str = &ex.lx.mask;
    let mut out = Vec::new();
    if !crate::mounts::has_mounts(&ex.lx.code, Lang::Go) {
        return out;
    }
    for caps in
        re!(r"(?m)^func\s+(?:\(\s*(?:(\w+)\s+)?\*?(\w+)[^)]*\)\s*)?(\w+)\s*(?:\[[^\]]*\]\s*)?\(")
            .captures_iter(mask)
    {
        let whole = caps.get(0).unwrap();
        let (_, close) = ex.arg_spans(whole.end());
        let Some(open) = mask[close..].find('{').map(|p| close + p) else {
            continue;
        };
        let mut params = Vec::new();
        let (list, _) = ex.args(whole.end());
        for (i, p) in list.iter().enumerate() {
            // `pub, admin *gin.RouterGroup`: the type stands behind the last name
            let typed = list[i..].iter().find(|p| p.contains(char::is_whitespace));
            if typed.is_some_and(|t| re!(format!(r"(?-u)^\w+\s+\*?{}", ROUTER_TYPE)).is_match(t)) {
                params.push((i, p.split_whitespace().next().unwrap_or("").to_string()));
            }
        }
        let receiver = caps.get(2).map(|t| {
            (
                caps.get(1)
                    .map_or(String::new(), |m| m.as_str().to_string()),
                t.as_str().to_string(),
            )
        });
        let end = ex.arg_spans(open + 1).1;
        let returns = re!(format!(r"\bhttp\.Handler\b|{}", ROUTER_TYPE)).is_match(&mask[close..open]);
        let mut separate: Vec<String> = Vec::new();
        if returns {
            let made = re!(format!(r"(?m-u)^\s*(?:var\s+)?(\w+)\s*:?={}", NEW_ROUTER.trim_start_matches('^')));
            separate.extend(made.captures_iter(&mask[open..end]).map(|c| c[1].to_string()));
            let is_returned = |name: &String| {
                re!(r"\breturn\b([^\n]*)").captures_iter(&mask[open..end]).any(|c| {
                    re!(r"(?-u)\w+").find_iter(c.get(1).unwrap().as_str()).any(|w| w.as_str() == name)
                })
            };
            let all = separate.len();
            separate.retain(|name| !is_returned(name));
            if separate.len() == all {
                separate.clear(); // `h := cors(r); return h`
            }
        }
        out.push(Func {
            sig: whole.start(),
            open,
            end,
            name: receiver
                .as_ref()
                .map_or(caps[3].to_string(), |(_, t)| format!("{}.{}", t, &caps[3])),
            receiver,
            params,
            returns,
            separate,
        });
    }
    out
}

/// Reads the file line by line; with `found`, records mounts as well.
fn walk(ex: &mut Extractor, mut found: Option<&mut Mounts>) {
    let funcs = functions(ex);
    if let Some(m) = found.as_deref_mut() {
        m.functions = funcs
            .iter()
            .flat_map(|f| {
                let returned = f.returns.then(|| f.name.clone());
                returned.into_iter().chain(f.params.iter().map(|(i, _)| f.param(*i)))
            })
            .collect();
    }
    let code: &str = &ex.lx.code;
    let has_messaging = re!(r"(?i)kafka|sarama|\bnats\b|pubsub").is_match(code);
    let has_nats = re!(r"\bnats\b").is_match(code);
    let facts = Facts::new(ex);
    for caps in
        re!(r#"\bTableName\s*\(\s*\)\s*string\s*\{\s*return\s*"([^"]+)""#).captures_iter(code)
    {
        let line = ex.lx.line_of(caps.get(0).unwrap().start());
        ex.table_def(&caps[1], line);
    }

    let mut roles: Vec<(Role, usize)> = Vec::new(); // (role, block depth outside the struct literal)
    for idx in 0..ex.lines.len() {
        let text = ex.lines[idx].trim();
        if text.is_empty() {
            continue;
        }
        let start =
            ex.lx.line_start(idx) + (ex.lines[idx].len() - ex.lines[idx].trim_start().len());
        let end = start + text.len();
        let after = ex.close_leading(start, end);
        let depth = ex.vars.depth();
        roles.retain(|(_, d)| *d < depth);

        let func = funcs.iter().rfind(|f| f.sig <= start && start < f.end);
        let assigned = bindings(ex, idx, start, func);
        let line_role = if !text.contains('{') {
            None
        } else if re!(PRODUCER_STRUCT).is_match(text) {
            Some(Role::Produce)
        } else if re!(CONSUMER_STRUCT).is_match(text) {
            Some(Role::Consume)
        } else {
            None
        };
        roles.extend(line_role.map(|r| (r, depth)));

        // chi: `r.Route("/lamps", func(r chi.Router) {` binds the parameter to a sub-router
        let nested = has(text, &[".Route", ".Group"]).then(|| re!(r#"(?:\b(\w+)|\))\.(?:Route|Group)\s*\(\s*(?:("[^"]*"|[^(),"]+)\s*,\s*)?func\s*\(\s*(\w+)\s+[\w.*]+\s*\)\s*\{"#).captures(text)).flatten().map(|caps| {
            let path = caps.get(2).map_or(String::new(), |m| ex.prefix_path(m.as_str()).0);
            let (router, _, added) = match caps.get(1) {
                Some(m) => Some((m.as_str(), 0, String::new())),
                None => router_before(ex, start + caps.get(0).unwrap().start() + 1),
            }
            .unwrap_or_default();
            (caps[3].to_string(), then(prefixes_of(ex, router), &join_prefix(&added, &path)))
        });
        // `r.Get("/x", func(w http.ResponseWriter, r *http.Request) {`: the receiver is the outer `r`
        let registers = text.contains('(') && !text.starts_with("func ");
        let mut handled = if registers {
            routes(ex, idx, start, &facts)
        } else {
            Vec::new()
        };
        if let (true, Some(m), Some(f)) = (registers, found.as_deref_mut(), func) {
            mount_calls(ex, idx, start, f, m);
        }
        let closing = ex.open_blocks(after, end);
        if let Some((param, prefix)) = nested {
            ex.vars.declare(&param, LocalVar::Router(prefix));
        }
        if let Some(f) = func.filter(|f| start <= f.open && f.open < end) {
            for (i, p) in &f.params {
                let at = rooted(ex, f.param(*i));
                ex.vars.declare(p, LocalVar::Router(at));
            }
        }

        if text.contains('(') {
            if !registers {
                handled = routes(ex, idx, start, &facts);
            }
            let called = http_calls(ex, idx, start, &handled);
            if !called {
                sprintf_urls(ex, idx, start, assigned.as_deref());
            }
        }
        topics(
            ex,
            idx,
            start,
            line_role.or(roles.last().map(|(r, _)| *r)),
            has_messaging,
            has_nats,
        );

        let env = has(text, &["Getenv", "LookupEnv", ".Get", "env:", "envconfig:"]).then(|| re!(r#"\b(?:os\.Getenv|os\.LookupEnv|viper\.Get\w*|v\.Get(?:String|Int|Bool|Duration|StringSlice|Float64))\s*\(\s*"([^"]+)"|\b(?:env|envconfig):"([A-Za-z_]\w*)"#).captures_iter(text));
        for caps in env.into_iter().flatten() {
            let key = caps.get(1).or(caps.get(2)).map_or("", |m| m.as_str());
            ex.env_read(key, idx + 1);
        }
        ex.env_helpers(text, idx + 1);
        ex.close_blocks(closing);
    }
}

fn prefixes_of(ex: &Extractor, router: &str) -> Vec<Prefix> {
    match ex.vars.get(router) {
        Some(LocalVar::Router(p)) => p.clone(),
        _ => vec![Prefix::default()],
    }
}

/// The prefixes of a router that stands in the mount table.
fn rooted(ex: &Extractor, node: String) -> Vec<Prefix> {
    let mut at = ex.prefixes(&node, "");
    for p in &mut at {
        p.node = node.clone();
    }
    at
}

/// The router that `api`, `&r.RouterGroup`, `r.With(auth)`, `api.PathPrefix("/x").Subrouter()` stands for,
/// and the constants its path came from.
fn router_of(ex: &Extractor, expr: &str) -> Option<(Vec<Prefix>, Option<String>)> {
    let expr = expr.trim().trim_start_matches('&');
    let base = re!(r"(?-u)^(?:\w+\.)*?(\w+)(?:\.RouterGroup)?(?:$|\.(?:Group|Party|PathPrefix|With|Use)\s*\()").captures(expr)?;
    let mut at = prefixes_of(ex, &base[1]);
    let mut is_router = matches!(ex.vars.get(&base[1]), Some(LocalVar::Router(_)));
    let mut via = None;
    let mut rest = &expr[base.get(1).unwrap().end()..];
    rest = rest.strip_prefix(".RouterGroup").unwrap_or(rest);
    while let Some(c) = re!(r"(?-u)^\s*\.(?:(Group|Party|PathPrefix)|With|Use|Subrouter)\s*\(").captures(rest) {
        let args = crate::expr::strip_outer_call_args(&rest[c[0].len()..]);
        if c.get(1).is_some() {
            let (path, from) = ex.prefix_path(split_commas(args).first()?);
            at = then(at, &path);
            via = from.or(via);
            is_router = true;
        }
        rest = rest.get(c[0].len() + args.len() + 1..)?;
    }
    is_router.then_some((at, via))
}

fn then(prefixes: Vec<Prefix>, path: &str) -> Vec<Prefix> {
    prefixes.iter().map(|p| p.then(path)).collect()
}

/// The router before the `.` at `dot`, its offset, and the prefix that the calls between them add:
/// `s.r.With(auth).Group("/x").GET(` -> `r`, `/x`. `None` when the chain starts with something else.
fn router_before<'a>(ex: &Extractor<'a>, dot: usize) -> Option<(&'a str, usize, String)> {
    let lx = ex.lx;
    let (base, mut at) = ex.chain_base(dot)?;
    let known = matches!(ex.vars.get(base), Some(LocalVar::Router(_)));
    let mut router = known.then_some((base, at));
    let mut prefix = String::new();
    while let Some(c) = re!(r"(\w*)\s*\.\s*(\w+)\s*\(").captures(&lx.mask[at..dot]) {
        let name = c.get(1).unwrap();
        let name = (at + name.start(), at + name.end());
        router = router.or(Some((&lx.code[name.0..name.1], name.0)));
        let (args, close) = ex.args(at + c.get(0).unwrap().end());
        match (&c[2], args.first()) {
            // chi: `r.Group(func(r chi.Router) {...})` adds no path
            ("Group" | "PathPrefix" | "Party", Some(path)) if !path.starts_with("func") => {
                prefix = join_prefix(&prefix, &ex.prefix_path(path).0);
            }
            ("With" | "Use" | "Group" | "Subrouter" | "Methods" | "Host" | "Schemes", _) => {}
            // Registering a route returns the same router
            ("GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "Get" | "Post" | "Put" | "Delete" | "Patch", _) => break,
            _ if known => {}
            _ => return None,
        }
        at = close.min(dot);
    }
    router
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, at)| (name, at, prefix))
}

/// `r.Mount("/x", lamps.Routes())`, `r.Route("/x", lamps.Routes)`, `lamps.Register(r.Group("/x"), svc)`
fn mount_calls(ex: &Extractor, idx: usize, start: usize, f: &Func, found: &mut Mounts) {
    let text = ex.lines[idx].trim();
    let mut add = |child: Option<String>, prefixes: Vec<Prefix>, via: Option<String>| {
        for p in prefixes {
            if let Some(child) = child.clone() {
                found.add(Mount {
                    child,
                    parent: p.node,
                    path: p.path,
                    line: idx + 1,
                    replaces_own: false,
                    via: via.clone(),
                });
            }
        }
    };
    for caps in re!(r"((?:\w+\.)*\w+)\s*\(").captures_iter(text) {
        let whole = caps.get(0).unwrap();
        let (args, _) = ex.args(start + whole.end());
        let (owner, method) = caps[1].rsplit_once('.').unwrap_or(("", &caps[1]));
        // `lamps.NewHandler(svc).Register(r)`, `r.With(auth).Mount("/x", h)`: the callee starts before this match
        let chained = whole.start() > 0 && text.as_bytes()[whole.start() - 1] == b'.';
        let chain = (owner.is_empty() && chained).then(|| router_before(ex, start + whole.start() - 1));
        let (router, _, added) = chain.flatten().unwrap_or((leaf(owner), 0, String::new()));
        let on = match ex.vars.get(router) {
            Some(LocalVar::Router(p)) => Some(p.clone()),
            _ if router.is_empty() => None,
            _ => Some(vec![Prefix::at(f.node())]),
        };
        if let (true, Some(on)) = (matches!(method, "Mount" | "Route" | "Group"), on) {
            let (path, child) = match (method, args.as_slice()) {
                ("Group", [child]) if !child.starts_with(['"', '`']) => {
                    (Some(Default::default()), child)
                }
                ("Mount" | "Route", [path, child, ..]) => (Some(ex.prefix_path(path)), child),
                _ => continue,
            };
            let child = if method == "Mount" {
                called_function(ex, f, child, start)
            } else {
                Some(child.clone()).filter(|c| !c.starts_with("func"))
            };
            if let (Some((path, via)), Some(child)) = (path, child) {
                let child = callee(ex, f, &child, start);
                // `r.Route("/x", lamps.Routes)` hands over the new router
                let child = if method == "Mount" { child } else { child.map(|c| c + "#0") };
                add(child, then(on, &join_prefix(&added, &path)), via);
            }
            continue;
        }
        if matches!(ex.vars.get(router), Some(LocalVar::Router(_))) {
            continue;
        }
        for (i, arg) in args.iter().enumerate() {
            // A router from elsewhere, `s.engine`: its routes keep the plain path beside those of other mounts.
            let elsewhere = || {
                re!(r"(?-u)^&?(?:\w+\.)*\w*(?i:router|engine|group|echo|mux|app)$")
                    .is_match(arg)
                    .then_some(())
                    .filter(|_| !ex.sf.display_path.ends_with("_test.go"))
                    .map(|_| (vec![Prefix::default()], None))
            };
            if let Some((prefixes, via)) = router_of(ex, arg).or_else(elsewhere) {
                let expr = if chained {
                    &text[text[..whole.start()].rfind("= ").map_or(0, |p| p + 2)
                        ..caps.get(1).unwrap().end()]
                } else {
                    &caps[1]
                };
                let child = callee(ex, f, expr, start).map(|c| format!("{}#{}", c, i));
                add(child, prefixes, via);
            }
        }
    }
}

/// The function whose result `expr` is: a call, or a variable that holds one.
fn called_function(ex: &Extractor, f: &Func, expr: &str, at: usize) -> Option<String> {
    if let Some(function) = crate::mounts::strip_last_call(expr) {
        return Some(function.to_string());
    }
    let name = re!(r"^\w+$").find(expr)?.as_str();
    let assigned = Regex::new(&format!(r"\b{}\s*:?=\s*([^\n]+)", name)).ok()?;
    let value = assigned
        .captures_iter(&ex.lx.code[f.open..at])
        .last()?
        .get(1)?
        .as_str();
    crate::mounts::strip_last_call(value).map(str::to_string)
}

/// `package:Func` or `package:Type.Method` for the mount table; the package is empty for this one.
fn callee(ex: &Extractor, f: &Func, expr: &str, at: usize) -> Option<String> {
    let e = expr.trim().trim_start_matches(['&', '(']);
    if re!(r"^\w+$").is_match(e) {
        return Some(format!(":{}", e));
    }
    // `lamps.NewHandler(svc).Routes`, `lamps.Handler{}.Routes`
    if let Some(c) = re!(r"^(?:(\w+)\.)?(?:New(\w*)\(.*\)|(\w+)\{.*\}\)?)\.(\w+)$").captures(e) {
        let ty = c.get(2).or(c.get(3)).map_or("", |m| m.as_str());
        return Some(format!(
            "{}:{}.{}",
            c.get(1).map_or("", |m| m.as_str()),
            ty,
            &c[4]
        ));
    }
    let c = re!(r"^(?:\w+\.)*?(\w+)\.(\w+)$").captures(e)?;
    let (owner, method) = (&c[1], &c[2]);
    let is_path = e.matches('.').count() > 1;
    if let Some((_, ty)) = f.receiver.as_ref().filter(|(v, _)| v == owner && !is_path) {
        return Some(format!(":{}.{}", ty, method));
    }
    // A variable, parameter or struct field of this file, else a package
    let made = Regex::new(&format!(
        r"\b{}\s*(?:,\s*\w+\s*)?:?=\s*&?(?:(\w+)\.)?(?:New(\w*)\(|(\w+)\{{)",
        owner
    ))
    .ok()?;
    let declared = Regex::new(&format!(r"\b{}\s+\*?(?:(\w+)\.)?([A-Z]\w*)\b", owner)).ok()?;
    let ty = made
        .captures_iter(&ex.lx.code[f.open.min(at)..at])
        .last()
        .or_else(|| declared.captures(&ex.lx.mask[f.sig..f.open]))
        .or_else(|| {
            if is_path {
                declared.captures(&ex.lx.mask)
            } else {
                None
            }
        });
    match ty {
        Some(c) => {
            let name = c.iter().skip(2).flatten().next().map_or("", |m| m.as_str());
            Some(format!(
                "{}:{}.{}",
                c.get(1).map_or("", |m| m.as_str()),
                name,
                method
            ))
        }
        None if !is_path => Some(format!("{}:{}", owner, method)),
        None => None,
    }
}

/// Track strings, URLs, and router groups; returns the assigned name.
fn bindings(ex: &mut Extractor, idx: usize, start: usize, func: Option<&Func>) -> Option<String> {
    let text = ex.lines[idx].trim();
    if !text.contains('=') {
        return None;
    }
    let several = has(text, &[","])
        .then(|| re!(r"^(?:if\s+|for\s+)?(\w+(?:\s*,\s*\w+)+)\s*:=").captures(text));
    if let Some(caps) = several.flatten() {
        for name in caps[1].split(',') {
            ex.vars.declare(name.trim(), LocalVar::Opaque);
        }
        return None;
    }
    let Some(caps) =
        re!(r"^(const\s+|var\s+)?([A-Za-z_]\w*)(?:\s+string)?\s*(:?=)([^=].*)?$").captures(text)
    else {
        ex.other_assignment(text, start);
        return None;
    };
    let from = caps.get(3).unwrap().end();
    let declares = caps.get(1).is_some() || &caps[3] == ":=";
    let group = re!(r"^\s*(?:\w+\.)*(\w+)\.(?:Group|PathPrefix|Party)\s*\(")
        .captures(&text[from..])
        .and_then(|g| {
            let (args, _) = ex.args(start + from + g.get(0).unwrap().end());
            let path = match ex.resolve(args.first()?, false) {
                ResolvedExpr::Exact { value, .. } => value,
                ResolvedExpr::Dynamic { .. } => ex.prefix_path(args.first()?).0,
            };
            // `r.Group("/a").Group("/b")`
            let end = start + from + ex.rhs(start + from).trim_end().len();
            let path = router_before(ex, end).map_or(path, |r| r.2);
            Some(then(prefixes_of(ex, &g[1]), &path))
        });
    let group = group.or_else(|| Some(router_of(ex, &text[from..])?.0));
    let group = group.or_else(|| {
        let f = func.filter(|_| re!(NEW_ROUTER).is_match(&text[from..]))?;
        // `r.Mount("/admin", admin)` further down
        let mounted = Regex::new(&format!(
            r#"\b(\w+)\.Mount\(\s*"([^"]*)"\s*,\s*{}\s*\)"#,
            &caps[2]
        ))
        .ok()?;
        match mounted.captures(&ex.lx.code[start..f.end]) {
            Some(m) => Some(then(prefixes_of(ex, &m[1]), &m[2])),
            None if f.returns && f.params.is_empty() && !f.separate.contains(&caps[2].to_string()) => {
                Some(rooted(ex, f.name.clone()))
            }
            None => Some(vec![Prefix::default()]),
        }
    });
    match group {
        Some(prefix) if declares => ex.vars.declare(&caps[2], LocalVar::Router(prefix)),
        Some(prefix) => ex.vars.assign(&caps[2], LocalVar::Router(prefix)),
        None => {
            let rhs = ex.rhs(start + from);
            ex.bind(&caps[2], rhs, declares);
        }
    }
    Some(caps[2].to_string())
}

/// Route registrations; returns the offsets of the calls it took.
fn routes(ex: &mut Extractor, idx: usize, start: usize, facts: &Facts) -> Vec<usize> {
    let text = ex.lines[idx].trim();
    let mut handled = Vec::new();
    // gorilla/mux: `r.Methods("GET").Path("/lamps/{id}").HandlerFunc(h)`
    if !facts.subtree_slash && text.contains(".Handler") {
        for m in re!(r"\.Path\s*\(").find_iter(text) {
            let (args, _) = ex.args(start + m.end());
            if let (Some(path), Some(router)) = (args.first(), ex.receiver(start + m.start())) {
                let added = router_before(ex, start + m.start()).map_or(String::new(), |r| r.2);
                let prefixes = then(prefixes_of(ex, router), &added);
                let methods = re!(r"\.Methods\s*\(([^()]*)\)").captures(text);
                ex.verbs = methods.map_or(Vec::new(), |c| verbs_of(&format!("[{}]", &c[1])));
                ex.serve(path, &prefixes, idx + 1, text, None);
            }
        }
    }
    let call = re!(
        r"(?:\b([A-Za-z_]\w*)|\))\.(HandleFunc|Handle|GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS|Any|Get|Post|Put|Delete|Patch)\s*\("
    );
    for caps in call.captures_iter(text) {
        let method = &caps[2];
        let at = caps.get(0).unwrap().start();
        let (mut args, close) = ex.args(start + caps.get(0).unwrap().end());
        // gin: `r.Handle(http.MethodGet, "/lamps", list)`
        ex.verbs = if method == "Handle" && args.len() > 2 {
            verbs_of(&args.remove(0))
        } else {
            verbs_of(method)
        };
        // gorilla/mux: `r.HandleFunc("/lamps", list).Methods("GET")`
        if let Some(c) = re!(r"^\)\s*\.\s*Methods\s*\(([^()]*)\)").captures(ex.lx.code.get(close..).unwrap_or("")) {
            ex.verbs = verbs_of(&format!("[{}]", &c[1]));
        }
        // `r.With(auth).Get("/lamps", list)`
        let (receiver, name_at, added) = match caps.get(1) {
            Some(m) => (m.as_str(), start + m.start(), String::new()),
            None => match router_before(ex, start + caps.get(2).unwrap().start() - 1) {
                Some(found) => found,
                None => continue,
            },
        };
        let is_mux = matches!(method, "HandleFunc" | "Handle");
        let is_title = !is_mux && method != "Any" && method.bytes().any(|b| b.is_ascii_lowercase());
        let is_router = match ex.vars.get(receiver) {
            Some(LocalVar::Router(_)) => true,
            // `s.r`, whatever the local `r` is
            Some(_) if !ex.lx.mask[..name_at].ends_with('.') => false,
            _ => facts.routers.contains(receiver),
        };
        let lower = receiver.to_ascii_lowercase();
        let is_getter = is_non_route_receiver(receiver) && lower != "api";
        let is_client = ["http", "client", "svc", "service", "sdk"]
            .iter()
            .any(|s| lower.ends_with(s));
        let has_handler = args.last().is_some_and(|a| re!(r"(?i)^func\b|handler|controller|^[a-z]\w*\.\w+$").is_match(a));
        let Some(path) = args.first() else { continue };
        if !path.starts_with(['"', '`']) {
            // A constant, or a path that must at least show up as unresolved
            let names_a_router = is_router
                || !is_mux && !is_title && method != "Any" && has_handler && !is_getter && !is_client
                || is_mux && (lower == "http" || lower.contains("mux") || lower.contains("router"));
            let is_known = is_mux && matches!(ex.resolve(path, true), ResolvedExpr::Exact { value, .. } if value.starts_with('/'));
            if args.len() > 1 && (names_a_router || is_known) {
                let prefixes = then(prefixes_of(ex, receiver), &added);
                ex.serve(path, &prefixes, idx + 1, text, None);
                handled.push(at);
            }
            continue;
        }
        if !is_mux && !is_router {
            // `x.Post("/lamps", body)` sends something; a router takes a handler there
            let sends_body = args.get(1).is_some_and(|a| {
                re!(r"^(?:nil$|\w*(?:[bB]ody|[pP]ayload|[rR]eq)$|strings\.|bytes\.|json\.|map\[|\[\]byte|&|io\.)").is_match(a)
            });
            // `r.Get("/lamps", list)` in a file that speaks of handlers
            let names_handler = *facts.has_handlers.get_or_init(|| re!(r"\bhttp\.(?:Handler|ResponseWriter)|\bNew(?:Router|Mux)\b").is_match(&ex.lx.code))
                && args.last().is_some_and(|a| re!(r"^[A-Za-z_]\w*$").is_match(a));
            // `kvs.Put("/registry/pods", v)`: a store has paths too
            #[allow(clippy::nonminimal_bool)] // one reason a line reads better
            let is_plain_store = is_title
                && !sends_body
                && !re!(r"^(?:r|e|g|v\d+|app|srv|server|engine|\w*(?:router|group|mux|api|routes))$").is_match(&lower)
                && !has_handler
                && !names_handler;
            if is_plain_store && !is_client {
                continue;
            }
            if is_getter || is_client || is_title && sends_body {
                let reads = matches!(method, "Get" | "Delete"); // `m.Get("/a", &out)`
                if (is_client || sends_body && !reads) && args.len() > 1 && !matches!(receiver, "http") {
                    handled.push(at);
                    ex.http_call_if_url(path, idx + 1, text);
                }
                continue;
            }
        }
        if is_title && args.len() < 2 {
            continue;
        }
        let mut path = path.replace("{$}", "");
        let quote = path.pop().unwrap_or('"');
        let is_subtree = is_mux
            && facts.subtree_slash
            && path.ends_with('/')
            && path
                .trim_matches(['"', '`'])
                .contains(|c: char| c.is_alphanumeric())
            && !args[0].contains("{$}");
        if is_subtree {
            path.push_str("**");
        }
        path.push(quote);
        let before = ex.out.hits.len();
        let prefixes = then(prefixes_of(ex, receiver), &added);
        ex.serve(&path, &prefixes, idx + 1, text, None);
        if ex.out.hits.len() > before {
            handled.push(at);
            if is_subtree {
                for hit in &mut ex.out.hits[before..] {
                    hit.raw_anchor.truncate(hit.raw_anchor.len() - 2);
                }
            }
        }
    }
    ex.verbs.clear();
    handled
}

fn http_calls(ex: &mut Extractor, idx: usize, start: usize, handled: &[usize]) -> bool {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    let mut called = false;
    let is_url_literal =
        |a: &str| is_absolute_url(a.trim_matches(['"', '`'])) && a.starts_with(['"', '`']);
    let is_url_concat = |a: &str| {
        a.contains('+')
            && parse_template(a, Lang::Go).is_some_and(|t| {
                t.style == Style::Concat
                    && t.pieces
                        .iter()
                        .any(|p| matches!(p, Piece::Lit(l) if l.contains('/')))
            })
    };
    for caps in re!(r"(?:\b([A-Za-z_]\w*)\.|\)\.|^)(Get|Post|Head|PostForm|Do|Put|Delete|Patch)\s*\(")
        .captures_iter(text)
    {
        let method = &caps[2];
        let whole = caps.get(0).unwrap();
        // `client.R().Get(url)`, `client.⏎Get(url)`
        let receiver = match caps.get(1) {
            Some(m) => m.as_str(),
            None => {
                let before = ex.lx.mask[..start + caps.get(2).unwrap().start()].trim_end();
                let Some(name) = before.strip_suffix('.').and_then(|b| ex.receiver(b.len())) else {
                    continue;
                };
                name
            }
        };
        let lower = receiver.to_ascii_lowercase();
        if is_non_route_receiver(receiver)
            && !matches!(lower.as_str(), "client" | "httpclient" | "api")
        {
            continue;
        }
        if handled.contains(&whole.start()) {
            called = true;
            continue;
        }
        let (args, _) = ex.args(start + whole.end());
        ex.verbs = verbs_of(method.trim_end_matches("Form"));
        if method == "Do" {
            if !text.contains("http.NewRequest") {
                for a in args
                    .iter()
                    .filter(|a| is_url_literal(a) || is_url_concat(a))
                {
                    called = true;
                    ex.http_call(a, line, text, None);
                }
            }
            continue;
        }
        let Some(url) = args
            .first()
            .filter(|a| !matches!(a.as_str(), "ctx") && !a.starts_with("context."))
        else {
            continue;
        };
        let common = matches!(method, "Get" | "Post" | "Head" | "PostForm");
        if common && (method == "PostForm" || lower.contains("http") || lower.contains("client"))
            || is_url_literal(url)
            || is_url_concat(url)
            || url.starts_with("fmt.Sprintf(")
        {
            called = true;
            ex.http_call(url, line, text, None);
        }
    }
    for caps in re!(r"\bhttp\.NewRequest(WithContext)?\s*\(").captures_iter(text) {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        let position = if caps.get(1).is_some() { 2 } else { 1 };
        if let Some(url) = args.get(position) {
            called = true;
            ex.verbs = verbs_of(&args[position - 1]);
            ex.http_call(url, line, text, None);
        }
    }
    ex.verbs.clear();
    called
}

/// URLs built with `fmt.Sprintf("%s/api/v1/orders/%s", baseURL, id)` outside a call.
fn sprintf_urls(ex: &mut Extractor, idx: usize, start: usize, assigned: Option<&str>) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    for m in re!(r"\bfmt\.Sprintf\s*\(").find_iter(text) {
        let (args, close) = ex.args(start + m.end());
        let Some(fmt) = args
            .first()
            .filter(|a| a.starts_with(['"', '`']))
            .map(|a| a.trim_matches(['"', '`']))
        else {
            continue;
        };
        let names_a_url = assigned.is_some_and(|v| {
            let v = v.to_ascii_lowercase();
            v.contains("url") || v.contains("endpoint") || v.contains("uri")
        });
        let is_url = is_absolute_url(fmt)
            || detect_dynamic_prefix_route(fmt)
                .is_some_and(|(_, suffix)| is_qualified_api_route(&suffix) || names_a_url);
        if !is_url || is_go_sprintf_file_path(fmt) {
            continue;
        }
        let call = &ex.lx.code[start + m.start()..(close + 1).min(ex.lx.code.len())];
        // The URL is only built here
        ex.http_call_impl(call, line, text, None, false, false);
    }
}

fn topics(
    ex: &mut Extractor,
    idx: usize,
    start: usize,
    role: Option<Role>,
    has_messaging: bool,
    has_nats: bool,
) {
    let text = ex.lines[idx].trim();
    let line = idx + 1;
    // Items of `[]string{"a", "b"}`, or the expression itself
    let items = |arg: &str| match (arg.find('{'), arg.rfind('}')) {
        (Some(o), Some(c)) if c > o && arg.starts_with("[]") => split_array_or_single(&arg[o..=c]),
        _ => vec![arg.to_string()],
    };
    let looks_like_topic = |ex: &Extractor, arg: &str| match ex.resolve(arg, false) {
        ResolvedExpr::Exact { value, .. } => looks_like_contract_const_value(&value),
        ResolvedExpr::Dynamic { .. } => false,
    };
    let fields = has(text, &["Topic"])
        .then(|| re!(r"\b(Topic|Topics|GroupTopics)\s*:\s*").captures_iter(text));
    for caps in fields.into_iter().flatten() {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        let Some(arg) = args.first() else { continue };
        if &caps[1] == "Topic" {
            let is_literal = arg.starts_with(['"', '`']) || arg.starts_with("fmt.Sprintf(");
            // `Lesson{Topic: "fractions"}`: a bare field needs a messaging file and a topic-like value
            if role.is_some()
                || is_literal
                    && has_messaging
                    && (looks_like_topic(ex, arg) || arg.starts_with("fmt."))
            {
                ex.topic(arg, role.unwrap_or(Role::Consume), line, text);
            }
        } else if arg.starts_with("[]string") {
            for item in items(arg) {
                if role.is_some() || has_messaging || looks_like_topic(ex, &item) {
                    ex.topic(&item, role.unwrap_or(Role::Consume), line, text);
                }
            }
        }
    }
    let calls = has(text, &[".Subscribe", ".Consume", ".QueueSubscribe", ".Publish"]).then(|| {
        re!(r"\.(SubscribeTopics|ConsumePartition|Consume|Subscribe|QueueSubscribe|Publish)\s*\(")
            .captures_iter(text)
    });
    for caps in calls.into_iter().flatten() {
        let (args, _) = ex.args(start + caps.get(0).unwrap().end());
        let (position, role) = match &caps[1] {
            "SubscribeTopics" => (0, Role::Consume),
            "ConsumePartition" if has_messaging => (0, Role::Consume),
            "Consume" if args.get(1).is_some_and(|a| a.starts_with("[]string{")) => {
                (1, Role::Consume)
            }
            "Subscribe" | "QueueSubscribe" if has_nats => (0, Role::Consume),
            "Publish" if has_nats => (0, Role::Produce),
            _ => continue,
        };
        if let Some(arg) = args.get(position) {
            for item in items(arg) {
                ex.topic(&item, role, line, text);
            }
        }
    }
}
