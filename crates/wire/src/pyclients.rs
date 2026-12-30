//! Python classes whose methods send a request to the path they are given, and the functions that make them:
//! `class LampApi: def post(self, path): requests.post(self.base + path)`.

use crate::expr::{
    named_arg, parse_template, re, split_commas, split_type_names, strip_outer_call_args, Piece, Style,
};
use crate::extract::{fill_route_holes, head};
use crate::indirection::{is_module_at, join_module, module_stem, IndirectionIndex};
use crate::lex::Lexed;
use crate::model::Lang;
use crate::sql::HOLE;
use crate::walker::{read_text_file, SourceFile};
use std::collections::{HashMap, HashSet};

/// A class of the repo as `(file, name)`.
pub type PyClass = (String, String);

/// A method that sends one of its parameters as the path of a request.
#[derive(Debug, Clone)]
pub struct PathMethod {
    name: String,
    /// Without `self`
    params: Vec<String>,
    path: String,
    /// `"POST"` with its quotes, or the parameter that holds it
    verb: String,
    /// What the method puts before the path
    before: Vec<Piece>,
    /// The text of `before`, with a `HOLE` for what is not known
    pub base: String,
}

impl PathMethod {
    fn arg<'a>(&self, args: &'a [String], name: &str) -> Option<&'a str> {
        let at = self.params.iter().position(|p| p == name)?;
        let is_named = |a: &str| re!(r"^\s*(?:\w+\s*=[^=]|\*)").is_match(a);
        named_arg(args, name).or_else(|| {
            let positional = args.get(at)?;
            (!args[..=at].iter().any(|a| is_named(a))).then(|| positional.trim())
        })
    }

    /// The path of the request that a call with `args` makes.
    pub fn path_arg<'a>(&self, args: &'a [String]) -> Option<&'a str> {
        self.arg(args, &self.path)
    }

    /// The expression of its verb, `None` when the call does not say it.
    pub fn verb_arg<'a>(&'a self, args: &'a [String]) -> Option<&'a str> {
        match self.params.contains(&self.verb) {
            true => self.arg(args, &self.verb),
            false => Some(&self.verb),
        }
    }
}

/// `(class, bases, methods that send a request)`
type PyDeclared = (String, Vec<String>, Vec<PathMethod>);

#[derive(Debug, Default)]
struct PyFile {
    classes: Vec<PyDeclared>,
    /// `(function, class it returns)`
    factories: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub struct PyClients {
    files: HashMap<String, PyFile>,
    /// Client classes and the functions that make them
    names: HashSet<String>,
    /// Name of a file without its extension -> the files
    stems: HashMap<String, Vec<String>>,
}

impl PyClients {
    pub fn merge(&mut self, other: Self) {
        self.files.extend(other.files);
    }

    /// Reads the classes of a file that sends requests itself.
    pub fn index_file(&mut self, file: &str, content: &str) {
        let is_import = |m: regex::Match| {
            let line = &content[content[..m.start()].rfind('\n').map_or(0, |p| p + 1)..];
            let line = line.trim_start_matches([' ', '\t']);
            line.starts_with("import ") || line.starts_with("from ")
        };
        let mut found = re!(r"requests|httpx|aiohttp|urlopen\(").find_iter(content);
        if !found.any(|m| m.as_str() == "urlopen(" || is_import(m)) {
            return;
        }
        let mut found = declarations(content);
        // Most files only name the library: reading strings and brackets is slow, so look for a client or a call first.
        let sends = re!(r"(?:Client|Session|urlopen)\b|\b(?:requests|httpx|aiohttp|_?session)\.\w+\s*\(");
        if !found.classes.is_empty() && sends.is_match(content) {
            find_methods(&mut found, content);
        }
        if found.classes.iter().any(|c| !c.2.is_empty()) {
            self.files.insert(file.to_string(), found);
        }
    }

    /// Adds what is known of a file that imports from one of these; `false` when it has no class or function for us.
    fn add_importer(&mut self, file: &str, content: &str) -> bool {
        let mut found = declarations(content);
        self.keep_clients(&mut found);
        let is_used = !found.classes.is_empty() || !found.factories.is_empty();
        if is_used {
            self.add_names(file, &found);
            self.files.insert(file.to_string(), found);
        }
        is_used
    }

    /// The classes of a file that send requests, and their subclasses.
    fn clients_in(&self, found: &PyFile) -> HashSet<String> {
        let mut own: HashSet<String> = HashSet::new();
        for (class, bases, methods) in &found.classes {
            let is_client = |b: &String| own.contains(b) || self.names.contains(b);
            if !methods.is_empty() || bases.iter().any(is_client) {
                own.insert(class.clone());
            }
        }
        own
    }

    /// Keeps the classes that send requests, their subclasses and what makes them.
    fn keep_clients(&self, found: &mut PyFile) {
        let own = self.clients_in(found);
        found.classes.retain(|c| own.contains(&c.0));
        found.factories.retain(|(_, class)| own.contains(class) || self.names.contains(class));
    }

    fn add_names(&mut self, file: &str, found: &PyFile) {
        self.names.extend(found.classes.iter().map(|c| c.0.clone()));
        self.names.extend(found.factories.iter().map(|f| f.0.clone()));
        let stem = module_stem(file).rsplit('/').next().unwrap_or("").to_string();
        self.stems.entry(stem).or_default().push(file.to_string());
    }

    /// Is `(name, module)` of an import a class, a function or a file of ours?
    fn has_import(&self, (name, module): &(String, String)) -> bool {
        let is_module = |files: &Vec<String>| files.iter().any(|f| is_module_at(f, &join_module(module, name)));
        self.names.contains(name) || self.stems.get(name).is_some_and(is_module)
    }
}

impl IndirectionIndex {
    /// Links the client classes of all files, once every file is read.
    pub fn resolve_py_clients(&mut self, files: &[SourceFile]) {
        let mut py = std::mem::take(&mut self.py);
        if py.files.is_empty() {
            return;
        }
        // The base of a class may be in any other file: the order in which they are read must not matter.
        loop {
            let known = py.names.len();
            let names: Vec<String> = py.files.values().flat_map(|found| py.clients_in(found)).collect();
            py.names.extend(names);
            if py.names.len() == known {
                break;
            }
        }
        let mut own = std::mem::take(&mut py.files);
        own.values_mut().for_each(|found| py.keep_clients(found));
        own.iter().for_each(|(file, found)| py.add_names(file, found));
        py.files = own;
        // A factory or a subclass may be in a file of its own, and be imported from there.
        let mut unread: Vec<&SourceFile> = files.iter().filter(|f| f.lang == Lang::Python).collect();
        for _ in 0..3 {
            let (importers, others): (Vec<_>, Vec<_>) = unread.into_iter().partition(|f| {
                let imports = self.imports_of(&f.display_path);
                !py.files.contains_key(&f.display_path)
                    && imports.is_some_and(|i| i.values().any(|import| py.has_import(import)))
            });
            unread = others;
            let mut is_new = false;
            for f in importers {
                let content = read_text_file(&f.abs_path);
                is_new |= content.is_some_and(|content| py.add_importer(&f.display_path, &content));
            }
            if !is_new {
                break;
            }
        }
        for (file, found) in &mut py.files {
            for method in found.classes.iter_mut().flat_map(|c| &mut c.2) {
                let text = self.text_of(&method.before, file, Lang::Python, |_| false).0;
                let text = re!(r"\x01+").replace_all(&text, HOLE.to_string()).into_owned();
                // `https://{host}/api`: the host is not known, the path is
                method.base = match text.starts_with(HOLE) {
                    true => text,
                    false => fill_route_holes(&text, Style::Literal),
                };
            }
        }
        self.py = py;
    }

    /// May `file` use a client class at all?
    pub fn uses_py_clients(&self, file: &str) -> bool {
        !self.py.files.is_empty()
            && (self.py.files.contains_key(file)
                || self.imports_of(file).is_some_and(|i| i.values().any(|import| self.py.has_import(import))))
    }

    /// The class that `name`, written in `file`, is or makes: `LampApi`, `make_api`, `clients.LampApi`.
    pub fn py_class(&self, file: &str, name: &str) -> Option<PyClass> {
        self.py_class_within(file, name, 5)
    }

    fn py_class_within(&self, file: &str, name: &str, depth: usize) -> Option<PyClass> {
        if depth == 0 {
            return None;
        }
        if let Some(own) = self.py.files.get(file).filter(|_| !name.contains('.')) {
            if own.classes.iter().any(|c| c.0 == name) {
                return Some((file.to_string(), name.to_string()));
            }
            if let Some((_, class)) = own.factories.iter().find(|f| f.0 == name) {
                return self.py_class_within(file, class, depth - 1);
            }
        }
        let (owner, member) = name.split_once('.').map_or((name, None), |(o, m)| (o, Some(m)));
        let (real, module) = self.imports_of(file)?.get(owner)?;
        // `from pkg import clients` then `clients.LampApi`
        let (module, real) = match member {
            Some(m) => (join_module(module, real), m),
            None => (module.clone(), real.as_str()),
        };
        if !self.py.names.contains(real) {
            return None;
        }
        let in_module = |f: &&String| f.as_str() != file && is_module_at(f, &module);
        let stem = module.strip_suffix('/').unwrap_or(&module).rsplit('/').next().unwrap_or("");
        let mut found = self
            .py
            .stems
            .get(stem)
            .into_iter()
            .flatten()
            .filter(in_module)
            .filter_map(|f| self.py_class_within(f, real, depth - 1));
        let first = found.next()?;
        found.all(|c| c == first).then_some(first)
    }

    /// The method `name` of `class`, or of a class it extends, when it sends a request to its path.
    pub fn py_method(&self, class: &PyClass, name: &str) -> Option<&PathMethod> {
        let mut at = vec![class.clone()];
        for _ in 0..8 {
            let class = at.pop()?;
            let (_, _, methods) = self.py_declared(&class)?;
            if let Some(m) = methods.iter().find(|m| m.name == name) {
                return Some(m);
            }
            at.extend(self.py_bases(&class).into_iter().rev());
        }
        None
    }

    fn py_declared(&self, (file, name): &PyClass) -> Option<&PyDeclared> {
        self.py.files.get(file)?.classes.iter().find(|c| c.0 == *name)
    }

    /// The client classes that `class` extends.
    pub fn py_bases(&self, class: &PyClass) -> Vec<PyClass> {
        let bases = self.py_declared(class).map_or(&[][..], |c| &c.1);
        bases.iter().filter_map(|b| self.py_class(&class.0, b)).collect()
    }
}

/// Module-level classes with their bases, and functions that return an instance of a class.
fn declarations(content: &str) -> PyFile {
    let mut found = PyFile::default();
    let mut function: Option<&str> = None;
    for line in content.lines() {
        let is_inside = line.starts_with([' ', '\t']);
        if !is_inside {
            let def = line.strip_prefix("async ").unwrap_or(line).strip_prefix("def ");
            if let Some(def) = def {
                function = def.split('(').next().map(str::trim);
            } else if let Some(class) = line.strip_prefix("class ") {
                function = None;
                let name = class.split(['(', ':']).next().unwrap_or("").trim();
                let bases = class.split_once('(').map_or("", |(_, b)| strip_outer_call_args(b));
                found.classes.push((name.to_string(), split_type_names(bases), Vec::new()));
            }
        }
        let Some(name) = function else { continue };
        let class = if let Some(value) = line.trim_start().strip_prefix("return ").filter(|_| is_inside) {
            value.split_once('(').map(|(class, args)| (class, args.trim_end()))
        } else if !is_inside {
            let result = line.split_once("->").and_then(|(_, r)| r.trim_end().strip_suffix(':'));
            result.map(|r| (r.trim().trim_matches(['"', '\'']), ""))
        } else {
            None
        };
        let Some((class, args)) = class else { continue };
        let class = class.rsplit('.').next().unwrap_or("");
        if class.starts_with(|c: char| c.is_ascii_uppercase())
            && class.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && strip_outer_call_args(args).len() + 1 >= args.len() // not `LampApi().get("/a")`
        {
            found.factories.push((name.to_string(), class.to_string()));
            function = None;
        }
    }
    found
}

/// A method while its file is read.
struct Def<'a> {
    class: usize,
    name: &'a str,
    params: Vec<String>,
    lx: &'a Lexed,
    /// Where its statements are
    body: std::ops::Range<usize>,
    /// `(receiver, method, arguments)` of the calls in it, with the base URL of a receiver that is an HTTP client
    calls: Vec<(&'a str, &'a str, Vec<String>, Option<String>)>,
}

impl<'a> Def<'a> {
    /// The first value that the local variable `name` gets.
    fn local(&self, name: &str) -> Option<&'a str> {
        let code = &self.lx.code[..self.body.end];
        let mut lines = line_offsets(code, self.body.start).skip(1);
        lines.find_map(|(from, line)| {
            let rest = line.trim_start().strip_prefix(name)?;
            let to = re!(r"^[ \t]*(?::[^=\n]+)?=").find(rest).filter(|m| !rest[m.end()..].starts_with('='))?;
            Some(self.lx.rhs(from + line.len() - rest.len() + to.end()).trim())
        })
    }
}

fn find_methods(found: &mut PyFile, content: &str) {
    let lx = Lexed::new(content, Lang::Python);
    let code = lx.code.as_str();
    let is_code = |at: usize| !lx.in_string(at);
    // Half-written source: a bracket that never closes is not searched to the end of the file.
    const MAX_ARGS: usize = 8000;
    let args_of = |text: &str| split_commas(strip_outer_call_args(head(text, MAX_ARGS)));

    // HTTP clients: `(offset, name, base URL)`
    let mut clients: Vec<(usize, &str, String)> = Vec::new();
    let made = re!(r"\b(?:httpx\.(?:Async)?Client|requests\.Session|aiohttp\.ClientSession|AsyncClient|ClientSession)\b");
    for m in made.find_iter(code).filter(|m| is_code(m.start())) {
        let line = &code[code[..m.start()].rfind('\n').map_or(0, |p| p + 1)..m.start()];
        let (mut base, mut name) = (String::new(), None);
        if code[m.end()..].starts_with('(') {
            let args = head(&code[m.end() + 1..], MAX_ARGS);
            base = named_arg(&args_of(args), "base_url").unwrap_or("").to_string();
            let rest = &args[strip_outer_call_args(args).len()..];
            name = re!(r"^\)\s*as\s+(\w+)").captures(rest).and_then(|c| c.get(1));
        }
        // `self.http = http or httpx.Client()`, `http: httpx.Client`
        let before = re!(r#"(\w+)\s*(?::[^=]+)?=[^=]*$|(\w+)\s*:\s*['"]?(?:Optional\[)?$"#).captures(line);
        let name = name.or_else(|| before.and_then(|c| c.get(1).or(c.get(2))));
        clients.extend(name.map(|n| (m.start(), n.as_str(), base)));
    }

    let mut defs = Vec::new();
    let mut at = 0;
    for (i, (name, _, _)) in found.classes.iter().enumerate() {
        let Some(p) = code[at..].find(&format!("class {}", name)) else { break };
        let start = at + p;
        let outside = |&(from, line): &(usize, &str)| {
            from > start && line.starts_with(|c: char| !c.is_whitespace() && c != ')') && is_code(from)
        };
        let lines = || line_offsets(code, start);
        let end = lines().find(outside).map_or(code.len(), |(from, _)| from);
        at = end;
        let in_scope = |c: &&(usize, &str, String)| {
            start <= c.0 && c.0 < end || {
                let line = code[..c.0].rfind('\n').map_or(0, |p| p + 1);
                !code[line..].starts_with([' ', '\t'])
            }
        };
        let mut indent = None;
        let is_def = |&(_, line): &(usize, &str)| line.trim_start().starts_with(['d', 'a']);
        for (at, line) in line_offsets(&code[..end], start).filter(is_def) {
            let Some(caps) = re!(r"^([ \t]+)(?:async[ \t]+)?def[ \t]+(\w+)[ \t]*\(").captures(line) else { continue };
            let (whole, own) = (caps.get(0).unwrap(), caps[1].len());
            if *indent.get_or_insert(own) != own || !is_code(at) {
                continue; // a function inside a method
            }
            let open = at + whole.end();
            let list = strip_outer_call_args(head(&code[open..end], MAX_ARGS));
            if !list.contains(',') && matches!(list.trim(), "" | "self" | "cls") {
                continue; // no path to send
            }
            let body = open + list.len(); // its offset
            let is_out = |&(from, line): &(usize, &str)| {
                from > body && !line.trim().is_empty() && line.len() - line.trim_start().len() <= own && is_code(from)
            };
            let body_end = line_offsets(code, body).find(is_out).map_or(end, |(from, _)| from).min(end);
            let body = body.min(body_end)..body_end;
            let text = &code[body.clone()];
            let mut params: Vec<String> = split_commas(list)
                .iter()
                .map(|p| p.split([':', '=']).next().unwrap_or("").trim().to_string())
                .filter(|p| p != "/" && p != "*")
                .collect();
            if params.first().is_some_and(|p| p == "self" || p == "cls") {
                params.remove(0);
            }
            if params.is_empty() {
                continue;
            }
            let mut calls = Vec::new();
            for c in re!(r"\b([A-Za-z_][\w.]*|super\(\))\.(\w+)\s*\(").captures_iter(text) {
                let (receiver, method) = (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str());
                let object = receiver.strip_prefix("self.").unwrap_or(receiver);
                let client = clients.iter().filter(|c| c.1 == object).find(in_scope);
                let is_library = matches!(receiver, "requests" | "httpx" | "aiohttp")
                    || matches!(object, "session" | "_session")
                    || receiver == "urllib.request" && method == "urlopen";
                let base = client.map(|c| c.2.clone()).or(is_library.then(String::new));
                if base.is_none() && !matches!(receiver, "self" | "cls" | "super()") {
                    continue;
                }
                let args = args_of(&text[c.get(0).unwrap().end()..]);
                calls.push((receiver, method, args, base));
            }
            if calls.is_empty() {
                continue;
            }
            defs.push(Def { class: i, name: caps.get(2).unwrap().as_str(), params, lx: &lx, body, calls });
        }
    }

    // A method may hand its path to another one, so go on while something new is found.
    for _ in 0..4 {
        let mut new = Vec::new();
        for def in &defs {
            if !found.classes[def.class].2.iter().any(|m| m.name == def.name) {
                new.extend(path_method(def, found).map(|m| (def.class, m)));
            }
        }
        if new.is_empty() {
            break;
        }
        for (class, method) in new {
            found.classes[class].2.push(method);
        }
    }
}

/// `(offset, line)` of the line around `from` and the ones after it
fn line_offsets(code: &str, from: usize) -> impl Iterator<Item = (usize, &str)> {
    let mut at = code[..from].rfind('\n').map_or(0, |p| p + 1);
    code[at..].split_inclusive('\n').map(move |line| {
        at += line.len();
        (at - line.len(), line)
    })
}

fn path_method(def: &Def, found: &PyFile) -> Option<PathMethod> {
    def.calls.iter().find_map(|(receiver, method, args, base)| {
        let (url, verb, mut before) = if let Some(base) = base {
            let is_open = matches!(*method, "request" | "stream");
            if !is_open && !matches!(*method, "get" | "post" | "put" | "delete" | "patch" | "head" | "options" | "urlopen") {
                return None;
            }
            let url = named_arg(args, "url").or(args.get(usize::from(is_open)).map(|a| a.trim()))?;
            let verb = match is_open {
                true => named_arg(args, "method").or(args.first().map(|a| a.trim()))?.to_string(),
                false => format!("\"{}\"", method),
            };
            (url, verb, if base.is_empty() { Vec::new() } else { pieces_of(base) })
        } else if matches!(*receiver, "self" | "cls" | "super()") {
            let inner = own_method(found, def.class, method, 5)?;
            let verb = inner.verb_arg(args).unwrap_or("").to_string();
            (inner.path_arg(args)?, verb, inner.before.clone())
        } else {
            return None;
        };
        let (between, path) = split_at_param(url, def, 4)?;
        before.extend(between);
        // `{base}/lamps/{lamp_id}` takes an id, not a path
        if !is_path_name(&path) && matches!(before.last(), Some(Piece::Lit(l)) if l.ends_with('/')) {
            return None;
        }
        Some(PathMethod {
            name: def.name.to_string(),
            params: def.params.clone(),
            path,
            verb,
            before,
            base: String::new(),
        })
    })
}

/// A method of the class at `class` or of a base in the same file.
fn own_method<'a>(found: &'a PyFile, class: usize, name: &str, depth: usize) -> Option<&'a PathMethod> {
    let (_, bases, methods) = &found.classes[class];
    methods.iter().find(|m| m.name == name).or_else(|| {
        let of = |b: &String| found.classes.iter().position(|c| c.0 == *b);
        let mut bases = bases.iter().filter_map(of).filter(|_| depth > 0);
        bases.find_map(|b| own_method(found, b, name, depth - 1))
    })
}

fn is_path_name(parameter: &str) -> bool {
    re!(r"(?i)(?:^|_)(?:(?:sub|rel|api)?path|path_?name|url|uri|endpoint|route|resource|href)$").is_match(parameter)
}

fn pieces_of(expr: &str) -> Vec<Piece> {
    parse_template(expr, Lang::Python).map_or_else(|| vec![Piece::Expr(expr.trim().to_string())], |t| t.pieces)
}

/// What stands before the parameter at the end of the URL `expr`, and the name of that parameter.
fn split_at_param(expr: &str, def: &Def, depth: usize) -> Option<(Vec<Piece>, String)> {
    let expr = expr.trim();
    if depth == 0 {
        return None;
    }
    if let Some(c) = re!(r"^(\w+)(?:\.(?:[lr]?strip|removeprefix)\([^()]*\))*$").captures(expr) {
        if def.params.iter().any(|p| *p == c[1]) {
            return Some((Vec::new(), c[1].to_string()));
        }
        return split_at_param(def.local(&c[1])?, def, depth - 1);
    }
    // `urljoin(self.base, path)`, `self._url(path)`
    if let Some(c) = re!(r"(?i)^[\w.]*(join|url|uri|path|endpoint)\w*\(").captures(expr) {
        let args = strip_outer_call_args(&expr[c[0].len()..]);
        if c[0].len() + args.len() + 1 != expr.len() {
            return None;
        }
        let args = split_commas(args);
        let (_, name) = args.iter().find_map(|a| split_at_param(a, def, depth - 1))?;
        let mut before = vec![Piece::Expr(expr.to_string())];
        // `url_quote(lamp_id)`
        if !is_path_name(&name) {
            return None;
        }
        if c[0].ends_with("urljoin(") {
            before = pieces_of(args.first()?);
            before.push(Piece::Lit("/".to_string()));
        }
        return Some((before, name));
    }
    let Some(template) = parse_template(expr, Lang::Python) else {
        // `path if path.startswith("http") else self.base + path`
        return split_at_param(expr.rsplit_once(" else ")?.1, def, depth - 1);
    };
    let pieces = template.pieces;
    let (at, (between, name)) = pieces.iter().enumerate().find_map(|(i, p)| match p {
        Piece::Expr(e) => Some((i, split_at_param(e, def, depth - 1)?)),
        _ => None,
    })?;
    let after = pieces.get(at + 1);
    let ends = match after {
        None => true,
        Some(Piece::Lit(l)) => l.starts_with('?') || l == "/" && pieces.len() == at + 2,
        Some(_) => false,
    };
    let mut before = pieces[..at].to_vec();
    before.extend(between);
    ends.then_some((before, name))
}
