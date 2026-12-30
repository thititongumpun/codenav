//! Where routers are mounted: per-file facts, resolved once into one table for the whole tree.
//!
//! Every mount is an edge `child router -> parent router`. The child may live in another file; the
//! resolver follows the parent's own imports to it, and gives up when more than one module fits.

use crate::engine::is_test_path;
use crate::expr::{matching_brace, object_prop, re, split_commas, strip_outer_call_args};
use crate::indirection::{
    is_module_at, join_module, module_stem, parent_dir, resolve_js_module, same_lang_family,
    IndirectionIndex, ALIAS,
};
use crate::lex::Lexed;
use crate::model::Lang;
use crate::walker::{par_map, read_text_file, NeedleMatcher, SourceFile};
use aho_corasick::AhoCorasick;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

/// `parent.use("/path", child)`, in the terms of the file that says so.
#[derive(Debug, Clone)]
pub struct Mount {
    /// Expression that names the child router. `name()` is a function that receives the router.
    pub child: String,
    pub parent: String,
    pub path: String,
    pub line: usize,
    /// Flask: the registration's prefix replaces the blueprint's own.
    pub replaces_own: bool,
    /// Constants the path came from.
    pub via: Option<String>,
}

/// Everything one file says about routers.
#[derive(Debug, Default)]
pub struct Mounts {
    /// Router -> the prefix it is created with
    pub own: HashMap<String, String>,
    pub list: Vec<Mount>,
    /// Go functions that return a router, `Routes`, or take one as parameter 0, `Handler.Register#0`
    pub functions: Vec<String>,
    pub nest: NestFacts,
    /// `basePath` of a `next.config.js`, and its `file:line`
    pub next_base: Option<(String, String)>,
    children: HashSet<String>,
    /// Names declared more than once -> `(declared at, end of the block)`; `usize::MAX` ends a module-level one
    repeated: HashMap<String, Vec<(usize, usize)>>,
}

#[derive(Debug, Default)]
pub struct NestFacts {
    pub creates_app: bool,
    /// `setGlobalPrefix(...)`
    pub prefix: Option<GlobalPrefix>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlobalPrefix {
    pub path: String,
    pub exclude: Vec<String>,
    /// `file:line`
    pub site: String,
}

impl Mounts {
    pub fn add(&mut self, m: Mount) {
        if m.child != m.parent {
            self.children.insert(m.child.clone());
            self.list.push(m);
        }
    }

    /// Routers the file creates: `(name, offset, own prefix)` in source order.
    pub fn declare(
        &mut self,
        found: Vec<(String, usize, String)>,
        block_end: impl Fn(usize) -> usize,
    ) {
        for (name, at, _) in &found {
            if found.iter().filter(|f| f.0 == *name).count() > 1 {
                self.repeated
                    .entry(name.clone())
                    .or_default()
                    .push((*at, block_end(*at)));
            }
        }
        for (name, at, own) in found {
            let node = self.node(&name, at);
            self.own.insert(node, own);
            self.own.entry(name).or_default();
        }
    }

    /// Name in the mount table of the router called `name` at `at`. Two functions may each have their own
    /// `router`; the plain name is the one other files can import.
    pub fn node(&self, name: &str, at: usize) -> String {
        let Some(blocks) = self.repeated.get(name) else {
            return name.to_string();
        };
        let here = blocks.iter().rposition(|b| b.0 <= at && at < b.1);
        match here.filter(|i| Some(*i) != blocks.iter().rposition(|b| b.1 == usize::MAX)) {
            Some(i) => format!("{}@{}", name, blocks[i].0),
            None => name.to_string(),
        }
    }

    /// Like `node`, for a router that gets routes: `name#` when the file does not create it, so it may be imported.
    pub fn receiver(&self, name: &str, at: usize) -> String {
        if self.own.contains_key(name) {
            self.node(name, at)
        } else {
            format!("{}#", name)
        }
    }

    /// True when the file creates or mounts a router of that name.
    pub fn knows(&self, name: &str) -> bool {
        self.own.contains_key(name) || self.children.contains(name)
    }

    pub fn own(&self, name: &str) -> &str {
        self.own.get(name).map_or("", |s| s.as_str())
    }
}

/// The full prefix of a router, and the mounts in other files that contribute to it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prefix {
    pub path: String,
    /// The part of `path` that other files add.
    outside: String,
    /// `file:line` of those mounts, nearest first.
    sites: Vec<String>,
    consts: Vec<String>,
    /// Go, while mounts are collected: the router in the mount table that `path` starts at.
    pub node: String,
}

impl From<String> for Prefix {
    fn from(path: String) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }
}

impl Prefix {
    pub fn at(node: String) -> Self {
        Self {
            node,
            ..Self::default()
        }
    }

    pub fn then(&self, path: &str) -> Self {
        Self {
            path: join_prefix(&self.path, path),
            ..self.clone()
        }
    }

    /// `mount /api/lamps (api.py:4, main.py:9)`
    pub fn via(&self) -> Option<String> {
        (!self.sites.is_empty()).then(|| {
            let path = crate::normalize::join_route_paths("", self.outside.trim_end_matches('/'));
            let mount = format!("mount {} ({})", path, self.sites.join(", "));
            std::iter::once(&mount)
                .chain(&self.consts)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        })
    }
}

pub fn join_prefix(a: &str, b: &str) -> String {
    match (a.trim_end_matches('/'), b.trim_start_matches('/')) {
        (a, "") => a.to_string(),
        ("", _) => b.to_string(),
        (a, b) => format!("{}/{}", a, b),
    }
}

/// One way a router is reached; its own prefix still has to be added.
#[derive(Debug, Clone, PartialEq)]
struct Way {
    prefix: Prefix,
    replaces_own: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Node {
    /// File, or package directory for Go
    unit: String,
    router: String,
}

/// Functions of one Go package can live in any of its files.
fn unit_of(path: &str, lang: Lang) -> String {
    if lang == Lang::Go {
        format!("go:{}", parent_dir(path))
    } else {
        path.to_string()
    }
}

#[derive(Debug, Default)]
pub struct MountTable {
    /// Unit -> router -> every way it is mounted
    ways: HashMap<String, HashMap<String, Vec<Way>>>,
    nest_apps: Vec<NestApp>,
    /// Directory of each `next.config.js` -> its `basePath` and where that is written; empty when none has one
    next_apps: HashMap<String, Option<(String, String)>>,
    /// Directories that hold a `package.json`
    packages: Vec<String>,
}

#[derive(Debug)]
struct NestApp {
    root: String,
    package: String,
    prefixes: Vec<GlobalPrefix>,
}

/// Cheap test for files that may contain a mount.
pub fn has_mounts(content: &str, lang: Lang) -> bool {
    static AC: OnceLock<[AhoCorasick; 4]> = OnceLock::new();
    let ac = AC.get_or_init(|| {
        [
            &["include_router", "register_blueprint", "include(", ".urls"][..],
            &[
                ".use(",
                ".route(",
                ".mount(",
                ".register(",
                "basePath",
                ".group(",
                "setGlobalPrefix",
                "NestFactory",
            ][..],
            &[
                "gin-gonic/gin",
                "labstack/echo",
                "go-chi/chi",
                "gorilla/mux",
                "gofiber/fiber",
            ][..],
            &[
                ".nest(",
                ".nest_service(",
                ".merge(",
                "web::scope",
                ".mount(",
            ][..],
        ]
        .map(|words| AhoCorasick::new(words).unwrap())
    });
    let i = match lang {
        Lang::Python => 0,
        Lang::TypeScript | Lang::JavaScript => 1,
        Lang::Go => 2,
        Lang::Rust => 3,
        _ => return false,
    };
    ac[i].is_match(content)
}

impl MountTable {
    /// `candidates` are the display paths of files that passed `has_mounts`.
    pub fn build(
        files: &[SourceFile],
        candidates: &HashSet<String>,
        receivers: &[(String, String)],
        ix: &IndirectionIndex,
    ) -> Self {
        let sources: Vec<SourceFile> = files
            .iter()
            .filter(|f| candidates.contains(&f.display_path))
            .cloned()
            .collect();
        let facts: Vec<(String, Lang, Mounts)> = par_map(&sources, |sf| {
            let content = read_text_file(&sf.abs_path)?;
            Some((
                sf.display_path.clone(),
                sf.lang,
                crate::extract::mounts_of(sf, &content, ix),
            ))
        });
        let mut table = Self::default();
        table.add_nest_apps(files, &facts);
        table.add_next_apps(files, &facts);
        if receivers.is_empty() && facts.iter().all(|(_, _, m)| m.list.is_empty()) {
            return table;
        }

        let resolver = Resolver::new(files, &facts, ix);
        let imported = |file: &str, lang: Lang, name: &str| {
            let is_followed = matches!(lang, Lang::Python | Lang::TypeScript | Lang::JavaScript);
            let node = is_followed.then(|| resolver.target(file, lang, name, 0))??;
            (node.unit != file).then_some(node)
        };
        // Routes on a router of another file, and that router
        let aliases: Vec<(&str, &str, Node)> = receivers
            .iter()
            .filter_map(|(file, name)| {
                let lang = resolver.by_path.get(file.as_str())?.lang;
                Some((file.as_str(), name.as_str(), imported(file, lang, name)?))
            })
            .collect();
        let mut elsewhere: HashSet<String> = aliases.iter().map(|a| a.2.unit.clone()).collect();
        let mut graph = Graph::default();
        for (file, lang, m) in &facts {
            let unit = unit_of(file, *lang);
            graph.own.extend(m.own.iter().map(|(name, own)| {
                (
                    Node {
                        unit: unit.clone(),
                        router: name.clone(),
                    },
                    own.as_str(),
                )
            }));
            for mount in &m.list {
                let Some(child) = resolver.target(file, *lang, &mount.child, 0) else {
                    continue;
                };
                // A test app may mount the same router anywhere.
                if is_test_path(file) && !is_test_path(&child.unit) {
                    continue;
                }
                let parent = imported(file, *lang, &mount.parent).unwrap_or_else(|| Node {
                    unit: unit.clone(),
                    router: mount.parent.clone(),
                });
                if parent.unit != unit {
                    elsewhere.insert(parent.unit.clone());
                }
                let site = (child.unit != unit || *lang == Lang::Go)
                    .then(|| format!("{}:{}", file, mount.line));
                if child != parent {
                    graph.edges.entry(child).or_default().push(Edge {
                        parent,
                        site,
                        mount,
                    });
                }
            }
        }
        // Files that only create the router: their mounts are none, but its own prefix counts.
        elsewhere.retain(|f| !candidates.contains(f));
        let sources: Vec<SourceFile> = elsewhere
            .iter()
            .filter_map(|f| resolver.by_path.get(f.as_str()))
            .map(|f| (*f).clone())
            .collect();
        let more: Vec<(String, Lang, Mounts)> = par_map(&sources, |sf| {
            let content = read_text_file(&sf.abs_path)?;
            Some((
                sf.display_path.clone(),
                sf.lang,
                crate::extract::mounts_of(sf, &content, ix),
            ))
        });
        for (file, _, m) in &more {
            graph.own.extend(m.own.iter().map(|(name, own)| {
                (
                    Node {
                        unit: file.clone(),
                        router: name.clone(),
                    },
                    own.as_str(),
                )
            }));
        }
        for (file, name, node) in &aliases {
            if graph.edges.contains_key(node) || graph.own.get(node).is_some_and(|o| !o.is_empty()) {
                let full = graph.full(node, &mut vec![node.clone()], &mut 1000);
                let ways = full.into_iter().map(|prefix| Way {
                    prefix,
                    replaces_own: true,
                });
                table
                    .ways
                    .entry(file.to_string())
                    .or_default()
                    .insert(format!("{}#", name), ways.collect());
            }
        }
        for node in graph.edges.keys() {
            let mut budget = 1000;
            let mut ways: Vec<Way> = Vec::new();
            for w in graph.ways(node, &mut vec![node.clone()], &mut budget) {
                if !ways
                    .iter()
                    .any(|x| x.prefix.path == w.prefix.path && x.replaces_own == w.replaces_own)
                {
                    ways.push(w);
                }
            }
            if !ways.is_empty() {
                table
                    .ways
                    .entry(node.unit.clone())
                    .or_default()
                    .insert(node.router.clone(), ways);
            }
        }
        table
    }

    fn ways_of(&self, sf: &SourceFile) -> Option<&HashMap<String, Vec<Way>>> {
        if self.ways.is_empty() {
            return None;
        }
        self.ways.get(&unit_of(&sf.display_path, sf.lang))
    }

    /// Every full prefix of a router; just its own when no mount of it is known.
    pub fn prefixes(&self, sf: &SourceFile, router: &str, own: &str) -> Vec<Prefix> {
        let ways = self.ways_of(sf);
        match ways.and_then(|w| w.get(router).or_else(|| w.get(router.strip_suffix('#')?))) {
            None => vec![own.to_string().into()],
            Some(ways) => ways
                .iter()
                .map(|w| {
                    if w.replaces_own {
                        w.prefix.clone()
                    } else {
                        w.prefix.then(own)
                    }
                })
                .collect(),
        }
    }

    pub fn is_mounted(&self, sf: &SourceFile, router: &str) -> bool {
        self.ways_of(sf).is_some_and(|w| w.contains_key(router))
    }

    /// True when some function of the file is mounted as a plugin.
    pub fn has_functions(&self, sf: &SourceFile) -> bool {
        self.ways_of(sf)
            .is_some_and(|w| w.keys().any(|k| k.ends_with("()")))
    }

    /// True when a prefix from outside the file's own text contains one of the needles.
    pub fn prefix_matches(&self, sf: &SourceFile, needles: &NeedleMatcher) -> bool {
        self.ways_of(sf).is_some_and(|w| {
            w.values()
                .flatten()
                .any(|w| needles.is_match(&w.prefix.path))
        }) || self
            .global_prefix(sf)
            .is_some_and(|g| needles.is_match(&g.path))
            || (sf.display_path.contains("/route.") || sf.display_path.contains("pages/api/"))
                && self.next_base(sf).is_some_and(|(path, _)| needles.is_match(path))
    }

    /// `basePath` of the Next.js app around `sf`, and where it is written.
    pub fn next_base(&self, sf: &SourceFile) -> Option<&(String, String)> {
        let around = self.next_apps.iter().filter(|(dir, _)| is_under(&sf.display_path, dir));
        around.max_by_key(|(dir, _)| dir.len())?.1.as_ref()
    }

    fn add_next_apps(&mut self, files: &[SourceFile], facts: &[(String, Lang, Mounts)]) {
        let bases: HashMap<&str, &(String, String)> = facts
            .iter()
            .filter_map(|(file, _, m)| Some((file.as_str(), m.next_base.as_ref()?)))
            .collect();
        if bases.is_empty() {
            return;
        }
        for file in files.iter().map(|f| f.display_path.as_str()).filter(|f| is_next_config(f)) {
            self.next_apps.insert(parent_dir(file).to_string(), bases.get(file).map(|b| (*b).clone()));
        }
    }

    /// NestJS `setGlobalPrefix` of the app that `sf` belongs to.
    pub fn global_prefix(&self, sf: &SourceFile) -> Option<&GlobalPrefix> {
        if self.nest_apps.is_empty() || !matches!(sf.lang, Lang::TypeScript | Lang::JavaScript) {
            return None;
        }
        let file = sf.display_path.as_str();
        let package = nearest_dir(&self.packages, file);
        let apps: Vec<&NestApp> = self
            .nest_apps
            .iter()
            .filter(|a| a.package == package)
            .collect();
        let around = apps
            .iter()
            .filter(|a| is_under(file, &a.root))
            .max_by_key(|a| a.root.len());
        let src = join_path(&package, "src");
        let app = match (around, apps.as_slice()) {
            (Some(app), _) => app,
            // `libs/x` of the only app, or `src/lamps` beside `src/bootstrap/main.ts`; `apps/other` is another app
            (None, [app])
                if file.split('/').any(|d| d == "libs")
                    || is_under(file, &src) && is_under(&app.root, &src) =>
            {
                app
            }
            _ => return None,
        };
        let first = app.prefixes.first()?;
        app.prefixes
            .iter()
            .all(|p| p.path == first.path)
            .then_some(first)
    }

    fn add_nest_apps(&mut self, files: &[SourceFile], facts: &[(String, Lang, Mounts)]) {
        let nest: Vec<(&str, &NestFacts)> = facts
            .iter()
            .filter(|(file, _, m)| {
                (m.nest.creates_app || m.nest.prefix.is_some()) && !is_test_path(file)
            })
            .map(|(file, _, m)| (file.as_str(), &m.nest))
            .collect();
        if nest.is_empty() {
            return;
        }
        self.packages = files
            .iter()
            .filter_map(|f| f.display_path.strip_suffix("package.json"))
            .map(|d| d.trim_end_matches('/').to_string())
            .collect();
        for creates_app in [true, false] {
            for (file, facts) in nest.iter().filter(|(_, f)| f.creates_app == creates_app) {
                let dir = parent_dir(file);
                let root = if dir == "src" {
                    ""
                } else {
                    dir.strip_suffix("/src").unwrap_or(dir)
                };
                let package = nearest_dir(&self.packages, file);
                // `app.setup.ts` belongs to the app whose `main.ts` is around it.
                let same = |a: &NestApp| {
                    if creates_app {
                        a.root == root
                    } else {
                        a.package == package && is_under(file, &a.root)
                    }
                };
                let at = (0..self.nest_apps.len())
                    .filter(|&i| same(&self.nest_apps[i]))
                    .max_by_key(|&i| self.nest_apps[i].root.len());
                let at = at.unwrap_or_else(|| {
                    self.nest_apps.push(NestApp {
                        root: root.to_string(),
                        package,
                        prefixes: Vec::new(),
                    });
                    self.nest_apps.len() - 1
                });
                self.nest_apps[at].prefixes.extend(facts.prefix.clone());
            }
        }
    }
}

pub fn is_next_config(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.strip_prefix("next.config.").is_some_and(|ext| !ext.contains('.'))
}

fn is_under(file: &str, dir: &str) -> bool {
    dir.is_empty()
        || file
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Deepest of `dirs` that contains `file`, or the root.
fn nearest_dir(dirs: &[String], file: &str) -> String {
    dirs.iter()
        .filter(|d| is_under(file, d))
        .max_by_key(|d| d.len())
        .cloned()
        .unwrap_or_default()
}

struct Edge<'a> {
    parent: Node,
    /// `file:line`, when the child is in another file
    site: Option<String>,
    mount: &'a Mount,
}

#[derive(Default)]
struct Graph<'a> {
    own: HashMap<Node, &'a str>,
    edges: HashMap<Node, Vec<Edge<'a>>>,
}

impl Graph<'_> {
    /// Every full prefix of `node`, its own included.
    fn full(&self, node: &Node, stack: &mut Vec<Node>, budget: &mut usize) -> Vec<Prefix> {
        let own = self.own.get(node).copied().unwrap_or("");
        if !self.edges.contains_key(node) {
            return vec![own.to_string().into()];
        }
        let ways = self.ways(node, stack, budget).into_iter();
        ways.map(|w| if w.replaces_own { w.prefix } else { w.prefix.then(own) }).collect()
    }

    /// Every path from a root router to `node`. `stack` breaks cycles, `budget` bounds the work.
    fn ways(&self, node: &Node, stack: &mut Vec<Node>, budget: &mut usize) -> Vec<Way> {
        let mut out = Vec::new();
        for e in self.edges.get(node).into_iter().flatten() {
            if *budget == 0 || stack.contains(&e.parent) {
                continue;
            }
            *budget -= 1;
            stack.push(e.parent.clone());
            let parents = self.full(&e.parent, stack, budget);
            stack.pop();
            for p in parents {
                let mut prefix = p.then(&e.mount.path);
                if let Some(site) = &e.site {
                    if !e.mount.path.is_empty()
                        || prefix.sites.is_empty() && !prefix.path.is_empty()
                    {
                        prefix.sites.insert(0, site.clone());
                    }
                    prefix.outside = prefix.path.clone();
                }
                prefix.consts.extend(e.mount.via.clone());
                out.push(Way {
                    prefix,
                    replaces_own: e.mount.replaces_own,
                });
            }
        }
        out
    }
}

/// Finds the router that an expression in one file stands for.
struct Resolver<'a> {
    ix: &'a IndirectionIndex,
    by_path: HashMap<&'a str, &'a SourceFile>,
    /// Last segment of the module path -> files
    by_name: HashMap<&'a str, Vec<&'a SourceFile>>,
    go_functions: HashMap<String, Vec<&'a str>>,
    exports: RefCell<HashMap<String, Rc<Exports>>>,
    /// `(file, name)` this search has already looked for: barrels import each other
    searched: RefCell<HashSet<(String, String)>>,
    uses: RefCell<HashMap<String, Rc<RustItems>>>,
}

/// JS/TS: exported name -> expression in the same module; `export * from` specifiers.
#[derive(Default)]
struct Exports {
    names: HashMap<String, String>,
    stars: Vec<String>,
}

#[derive(Default)]
struct RustItems {
    uses: HashMap<String, Vec<String>>,
    /// `router`, and `lamps::router` for `mod lamps { fn router() }`
    functions: HashSet<String>,
}

const MAX_HOPS: usize = 8;

impl<'a> Resolver<'a> {
    fn new(
        files: &'a [SourceFile],
        facts: &'a [(String, Lang, Mounts)],
        ix: &'a IndirectionIndex,
    ) -> Self {
        let mut by_name: HashMap<&str, Vec<&SourceFile>> = HashMap::new();
        for f in files
            .iter()
            .filter(|f| matches!(f.lang, Lang::Python | Lang::TypeScript | Lang::JavaScript))
        {
            by_name
                .entry(last_segment(module_stem(&f.display_path)))
                .or_default()
                .push(f);
        }
        let mut go_functions: HashMap<String, Vec<&str>> = HashMap::new();
        for (file, _, m) in facts.iter().filter(|(_, lang, _)| *lang == Lang::Go) {
            go_functions
                .entry(parent_dir(file).to_string())
                .or_default()
                .extend(m.functions.iter().map(|f| f.as_str()));
        }
        Self {
            ix,
            by_path: files.iter().map(|f| (f.display_path.as_str(), f)).collect(),
            by_name,
            go_functions,
            exports: RefCell::default(),
            searched: RefCell::default(),
            uses: RefCell::default(),
        }
    }

    fn target(&self, file: &str, lang: Lang, expr: &str, hops: usize) -> Option<Node> {
        if hops > MAX_HOPS {
            return None;
        }
        self.searched.borrow_mut().clear();
        match lang {
            // Named by its offset: only this file can mean it. A quoted `import("@scope/x")` is not one.
            _ if re!(r"^\w*(?:\$\w*)*@\d+(?:\(\))?$").is_match(expr) => Some(Node {
                unit: file.to_string(),
                router: expr.to_string(),
            }),
            Lang::Python => self.python(file, expr, hops),
            Lang::TypeScript | Lang::JavaScript => match expr.strip_suffix("()") {
                Some(plugin) => self.js(file, plugin, hops).map(|n| Node {
                    router: format!("{}()", n.router),
                    ..n
                }),
                None => self.js(file, expr, hops),
            },
            Lang::Rust => self.rust(
                file,
                &expr.split("::").map(str::to_string).collect::<Vec<_>>(),
                hops,
            ),
            Lang::Go => self.go(file, expr),
            _ => None,
        }
    }

    /// Source with comments blanked.
    fn code(&self, file: &str) -> Option<String> {
        let sf = self.by_path.get(file)?;
        Some(Lexed::new(&read_text_file(&sf.abs_path)?, sf.lang).code)
    }

    /// The one file `module` means when `from` imports it. Candidates that fit equally well give `None`.
    fn module(&self, from: &str, module: &str, lang: Lang) -> Option<&'a SourceFile> {
        let (is_alias, module) = module
            .strip_prefix(ALIAS)
            .map_or((false, module), |m| (true, m));
        let path = module.strip_suffix('/').unwrap_or(module);
        let mut found: Vec<&SourceFile> = self.by_name.get(last_segment(path))?.to_vec();
        found.retain(|f| same_lang_family(f.lang, lang) && is_module_at(&f.display_path, module));
        let module = path;
        if !module.starts_with('/') {
            // `express` is a package, not `src/express.ts`
            if lang != Lang::Python && !is_alias && !module.contains('/') {
                return None;
            }
            // Absolute imports start at some directory above the importer: the nearest one wins.
            let root = |f: &SourceFile| module_stem(&f.display_path).len() - module.len();
            let above =
                |f: &SourceFile| is_under(from, f.display_path[..root(f)].trim_end_matches('/'));
            if let Some(nearest) = found.iter().filter(|f| above(f)).map(|f| root(f)).max() {
                found.retain(|f| above(f) && root(f) == nearest);
            }
        }
        // `lamps.ts` before `lamps/index.ts`, and the importer's language before a compiled copy
        let is_index = |f: &SourceFile| {
            !f.display_path
                .rsplit_once('.')
                .is_some_and(|(s, _)| s == module_stem(&f.display_path))
        };
        for prefer in [
            |f: &SourceFile, _: Lang, index: bool| !index || f.lang == Lang::Python,
            |f: &SourceFile, l: Lang, _: bool| f.lang == l,
        ] {
            if found.len() > 1 && found.iter().any(|f| prefer(f, lang, is_index(f))) {
                found.retain(|f| prefer(f, lang, is_index(f)));
            }
        }
        match found.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }

    // --- Python ------------------------------------------------------------

    /// `router`, `lamps.router`, `pkg.lamps.router`; `"lamps.urls"` or a module itself for Django.
    fn python(&self, file: &str, expr: &str, hops: usize) -> Option<Node> {
        let urls = |f: &SourceFile| Node {
            unit: f.display_path.clone(),
            router: "urlpatterns".to_string(),
        };
        if let Some(dotted) = expr.strip_prefix('"') {
            return self
                .module(
                    file,
                    &dotted.trim_end_matches('"').replace('.', "/"),
                    Lang::Python,
                )
                .map(urls);
        }
        if !re!(r"^\w+(?:#\d+)?(?:\.\w+)*$").is_match(expr) || hops > MAX_HOPS {
            return None;
        }
        let segs: Vec<&str> = expr.split('.').collect();
        let import = self.ix.imports_of(file).and_then(|imports| {
            (1..=segs.len())
                .rev()
                .find_map(|n| Some((imports.get(&segs[..n].join("."))?, &segs[n..])))
        });
        let Some(((name, module), rest)) = import else {
            return (segs.len() == 1).then(|| Node {
                unit: file.to_string(),
                router: expr.to_string(),
            });
        };
        // `pkg/lamps/router` is the name `router` in `pkg/lamps.py`, unless it is a module itself.
        let full = rest
            .iter()
            .fold(join_module(module, name), |m, s| join_module(&m, s));
        let (holder, symbol) = full.rsplit_once('/')?;
        let holder = self
            .module(file, holder, Lang::Python)
            .map(|f| f.display_path.as_str());
        if let Some(h) = holder.filter(|h| {
            self.ix
                .imports_of(h)
                .is_some_and(|i| i.contains_key(symbol))
        }) {
            return self.python(h, symbol, hops + 1); // re-exported by `__init__.py`
        }
        if let Some(f) = self.module(file, &full, Lang::Python) {
            return Some(urls(f));
        }
        // `include(router.urls)` of an imported DRF router
        if let (None, Some(router)) = (holder, expr.strip_suffix(".urls")) {
            return self.python(file, router, hops + 1);
        }
        holder.map(|h| Node {
            unit: h.to_string(),
            router: symbol.to_string(),
        })
    }

    // --- JavaScript and TypeScript -----------------------------------------

    /// `lamps`, `routes.lamps`, `require("./lamps")`, `require("./lamps").router`
    fn js(&self, file: &str, expr: &str, hops: usize) -> Option<Node> {
        if hops > MAX_HOPS {
            return None;
        }
        let lang = self.by_path.get(file)?.lang;
        if let Some(c) =
            re!(r#"^(?:require|import)\s*\(\s*['"`]([^'"`]+)['"`]\s*\)(?:\.([\w$]+))?$"#)
                .captures(expr)
        {
            let target = self.module(file, &resolve_js_module(file, &c[1]), lang)?;
            return self.js_export(
                &target.display_path,
                c.get(2).map_or("default", |m| m.as_str()),
                hops,
            );
        }
        if !re!(r"^[A-Za-z_$][\w$]*(?:#\d+)?(?:\.[\w$]+)?$").is_match(expr) {
            return None;
        }
        let (first, rest) = expr
            .split_once('.')
            .map_or((expr, None), |(f, r)| (f, Some(r)));
        let Some((name, module)) = self.ix.imports_of(file).and_then(|i| i.get(first)) else {
            return rest.is_none().then(|| Node {
                unit: file.to_string(),
                router: expr.to_string(),
            });
        };
        let target = self.module(file, module, lang)?.display_path.as_str();
        match (name.as_str(), rest) {
            ("*" | "default", rest) => self.js_export(target, rest.unwrap_or("default"), hops),
            (name, None) => self.js_export(target, name, hops),
            (name, Some(rest)) => self.js_export(target, &format!("{}.{}", name, rest), hops),
        }
    }

    /// `name` may be `lamps.router`: a member of an exported module
    fn js_export(&self, file: &str, name: &str, hops: usize) -> Option<Node> {
        if hops > MAX_HOPS || !self.searched.borrow_mut().insert((file.to_string(), name.to_string())) {
            return None;
        }
        let cached = self.exports.borrow().get(file).cloned();
        let exports = cached.unwrap_or_else(|| {
            let e = Rc::new(
                self.code(file)
                    .map_or_else(Exports::default, |c| js_exports(&c)),
            );
            self.exports
                .borrow_mut()
                .insert(file.to_string(), e.clone());
            e
        });
        let (first, member) = name.split_once('.').map_or((name, None), |(f, m)| (f, Some(m)));
        if let Some(value) = exports.names.get(first) {
            if let Some(m) = member {
                return self.js(file, &format!("{}.{}", value.trim_end_matches(".*"), m), hops + 1);
            }
            if value == "default" {
                return Some(Node {
                    unit: file.to_string(),
                    router: value.clone(),
                }); // anonymous function
            }
            return self.js(file, value, hops + 1);
        }
        let lang = self.by_path.get(file)?.lang;
        let mut found = exports
            .stars
            .iter()
            .filter(|_| name != "default")
            .filter_map(|spec| {
                let target = self.module(file, &resolve_js_module(file, spec), lang)?;
                self.js_export(&target.display_path, name, hops + 1)
            });
        let first = found.next()?;
        found.all(|n| n == first).then_some(first)
    }

    // --- Rust ----------------------------------------------------------------

    /// `router`, `lamps::router`, `crate::routes::lamps::router`, `super::router`
    fn rust(&self, file: &str, segs: &[String], hops: usize) -> Option<Node> {
        if hops > MAX_HOPS {
            return None;
        }
        let items = self.rust_items(file)?;
        let (first, rest) = segs.split_first()?;
        if let Some(path) = items.uses.get(first) {
            if path.is_empty() {
                return None;
            }
            let full: Vec<String> = path.iter().chain(rest).cloned().collect();
            if full != segs {
                return self.rust(file, &full, hops + 1);
            }
        }
        let (dir, name) = file.rsplit_once('/').unwrap_or(("", file));
        let here = if matches!(name, "mod.rs" | "main.rs" | "lib.rs") {
            dir.to_string()
        } else {
            file.trim_end_matches(".rs").to_string()
        };
        let mut path = segs;
        let mut module = here.clone();
        match first.as_str() {
            "crate" => {
                let mut root = dir;
                while !["main.rs", "lib.rs"]
                    .iter()
                    .any(|n| self.by_path.contains_key(join_path(root, n).as_str()))
                {
                    if root.is_empty() {
                        return None;
                    }
                    root = parent_dir(root);
                }
                module = root.to_string();
                path = rest;
            }
            "self" => path = rest,
            "super" => {
                while path.first().is_some_and(|s| s == "super") {
                    module = parent_dir(&module).to_string();
                    path = &path[1..];
                }
            }
            _ => {}
        }
        let (function, modules) = path.split_last()?;
        let node = |unit: &str| {
            Some(Node {
                unit: unit.to_string(),
                router: function.clone(),
            })
        };
        if modules.is_empty() && module == here && first != "crate" {
            // A local variable or function
            return node(file);
        }
        let here_is_root = module == here;
        let target = modules.iter().fold(module, |m, s| join_path(&m, s));
        let files: Vec<String> = [
            format!("{}.rs", target),
            join_path(&target, "mod.rs"),
            join_path(&target, "lib.rs"),
            join_path(&target, "main.rs"),
        ]
        .into_iter()
        .filter(|f| self.by_path.contains_key(f.as_str()))
        .collect();
        for f in &files {
            let items = self.rust_items(f)?;
            if items.functions.contains(function) {
                return node(f);
            }
            if items.uses.contains_key(function) {
                return self.rust(f, std::slice::from_ref(function), hops + 1);
            }
        }
        // `mod lamps { fn router() }` in this file
        let inline = path.join("::");
        (files.is_empty() && here_is_root && items.functions.contains(&inline)).then(|| Node {
            unit: file.to_string(),
            router: inline,
        })
    }

    fn rust_items(&self, file: &str) -> Option<Rc<RustItems>> {
        if let Some(items) = self.uses.borrow().get(file) {
            return Some(items.clone());
        }
        let sf = self.by_path.get(file)?;
        let code = Lexed::new(&read_text_file(&sf.abs_path)?, sf.lang).mask;
        let mut items = RustItems::default();
        for c in re!(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);").captures_iter(&code) {
            expand_use(&[], &c[1], &mut items.uses);
        }
        let modules = inline_modules(&code);
        items.functions = re!(r"\bfn\s+(\w+)")
            .captures_iter(&code)
            .map(|c| format!("{}{}", module_at(&modules, c.get(0).unwrap().start()), &c[1]))
            .collect();
        let items = Rc::new(items);
        self.uses
            .borrow_mut()
            .insert(file.to_string(), items.clone());
        Some(items)
    }

    // --- Go --------------------------------------------------------------------

    /// `package:Func` or `package:Type.Method`; the package is empty for the caller's own.
    fn go(&self, file: &str, expr: &str) -> Option<Node> {
        let (package, function) = expr.split_once(':')?;
        let dir = if package.is_empty() {
            parent_dir(file).to_string()
        } else {
            self.go_package(file, package)?
        };
        let known = self.go_functions.get(&dir)?;
        let method = function.split_once('.').map(|(_, m)| format!(".{}", m));
        let mut found: Vec<&str> = known.iter().copied().filter(|f| *f == function).collect();
        if let (true, Some(m)) = (found.is_empty(), method) {
            // The variable's type is only a guess from its constructor's name.
            found = known.iter().copied().filter(|f| f.ends_with(&m)).collect();
        }
        found.sort_unstable();
        found.dedup();
        match found.as_slice() {
            [one] => Some(Node {
                unit: format!("go:{}", dir),
                router: one.to_string(),
            }),
            _ => None,
        }
    }

    /// Display directory of an imported package.
    fn go_package(&self, file: &str, package: &str) -> Option<String> {
        let code = self.code(file)?;
        let import = re!(r#"(?m)^\s*(?:import\s+)?(?:([\w.]+)\s+)?"([^"\s]+)"\s*;?\s*$"#)
            .captures_iter(&code)
            .find_map(|c| {
                let path = c.get(2).unwrap().as_str();
                let mut names = path.rsplit('/');
                let last = names
                    .next()
                    .filter(|n| !re!(r"^v\d+$").is_match(n))
                    .or_else(|| names.next());
                (c.get(1).map(|m| m.as_str()).or(last) == Some(package)).then(|| path.to_string())
            })?;

        let abs = self.by_path.get(file)?.abs_path.as_path();
        let module = abs
            .ancestors()
            .skip(1)
            .find_map(|dir| Some((dir, std::fs::read_to_string(dir.join("go.mod")).ok()?)));
        if let Some((module_dir, go_mod)) = module {
            let name = go_mod
                .lines()
                .find_map(|l| l.trim().strip_prefix("module "))?
                .trim()
                .trim_matches('"')
                .to_string();
            let inner = import
                .strip_prefix(&name)
                .filter(|r| r.is_empty() || r.starts_with('/'))?;
            let root = abs.ancestors().nth(Path::new(file).components().count())?;
            let dir = module_dir.join(inner.trim_start_matches('/'));
            return Some(
                dir.strip_prefix(root)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
        // No go.mod in reach: the package directory that shares the longest tail with the import path
        let shared = |dir: &str| {
            dir.rsplit('/')
                .zip(import.rsplit('/'))
                .take_while(|(a, b)| a == b)
                .count()
        };
        let best = self
            .go_functions
            .keys()
            .map(|d| shared(d))
            .max()
            .filter(|n| *n > 0)?;
        let mut dirs = self.go_functions.keys().filter(|d| shared(d) == best);
        let first = dirs.next()?;
        dirs.next().is_none().then(|| first.clone())
    }
}

/// `mod lamps { ... }` of a Rust file: offsets of its braces and its path, `lamps::`; outer ones first.
pub fn inline_modules(mask: &str) -> Vec<(usize, usize, String)> {
    let mut out: Vec<(usize, usize, String)> = Vec::new();
    for c in re!(r"\bmod\s+(\w+)\s*\{").captures_iter(mask) {
        let open = c.get(0).unwrap().end() - 1;
        let path = format!("{}{}::", module_at(&out, open), &c[1]);
        let end = matching_brace(&mask[open..]).map_or(mask.len(), |e| open + e);
        out.push((open, end, path));
    }
    out
}

/// Path of the inline module around `at`; empty for the file itself.
pub fn module_at(modules: &[(usize, usize, String)], at: usize) -> &str {
    let around = modules.iter().rfind(|m| m.0 <= at && at < m.1);
    around.map_or("", |m| m.2.as_str())
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", dir, name)
    }
}

fn js_exports(code: &str) -> Exports {
    let mut e = Exports::default();
    let mut add = |name: &str, value: String| {
        e.names.entry(name.to_string()).or_insert(value);
    };
    for c in re!(r"\bexport\s+(?:async\s+)?(?:const|let|var|function|class)\s+([\w$]+)")
        .captures_iter(code)
    {
        add(&c[1], c[1].to_string());
    }
    for c in re!(r#"\bexport\s*\{([^}]*)\}(?:\s*from\s*['"]([^'"]+)['"])?"#).captures_iter(code) {
        for item in c[1].split(',').map(str::trim).filter(|i| !i.is_empty()) {
            let (local, exported) = item.split_once(" as ").unwrap_or((item, item));
            let local = local.trim();
            add(
                exported.trim(),
                c.get(2).map_or(local.to_string(), |m| {
                    format!("require(\"{}\").{}", m.as_str(), local)
                }),
            );
        }
    }
    for c in re!(r"\b(?:module\.)?exports\.([\w$]+)\s*=\s*([^=;\n][^;\n]*)").captures_iter(code) {
        add(&c[1], export_value(&c[2]));
    }
    for m in re!(r"\bexport\s+default\b|\bmodule\.exports\s*=|\bexport\s*=").find_iter(code) {
        let value = code[m.end()..].trim_start();
        if value.starts_with('=') {
            continue;
        }
        if value.starts_with('{') {
            let object = &value[..matching_brace(value).map_or(value.len(), |e| e + 1)];
            for prop in split_commas(object[1..].trim_end_matches('}')) {
                let name = prop
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches(['"', '\'']);
                if let Some(v) =
                    object_prop(object, name).filter(|_| re!(r"^[\w$]+$").is_match(name))
                {
                    add(name, export_value(&v));
                }
            }
        } else {
            // `const router = module.exports = express.Router()`
            let named = re!(r"(?:^|\s)([\w$]+)\s*=\s*$")
                .captures(code[..m.start()].rsplit('\n').next().unwrap_or(""))
                .filter(|c| &c[1] != "exports");
            let value = value.split([';', '\n']).next().unwrap_or("");
            add("default", named.map_or_else(|| export_value(value), |c| c[1].to_string()));
        }
    }
    for c in re!(r#"\bexport\s*\*\s*as\s+([\w$]+)\s+from\s*['"]([^'"]+)['"]"#).captures_iter(code) {
        add(&c[1], format!("require(\"{}\").*", &c[2]));
    }
    e.stars = re!(r#"\bexport\s*\*\s*from\s*['"]([^'"]+)['"]"#)
        .captures_iter(code)
        .map(|c| c[1].to_string())
        .collect();
    e
}

/// An anonymous function is called `default`, whatever it is exported as.
fn export_value(expr: &str) -> String {
    let expr = expr.trim();
    if let Some(c) = re!(r"^(?:async\s+)?(?:function|class)\b\s*([\w$]*)").captures(expr) {
        return if c[1].is_empty() {
            "default".to_string()
        } else {
            c[1].to_string()
        };
    }
    let call = re!(r"^(?:new\s+)?([\w$.]+)\s*\(").captures(expr);
    // `export default new Hono().get(...)` has no name either
    if re!(r"^(?:async\s*)?(?:\(|[\w$]+\s*=>)").is_match(expr)
        || call.is_some_and(|c| !matches!(&c[1], "require" | "import") && !c[1].ends_with(".routes"))
    {
        return "default".to_string();
    }
    re!(r"\.(?:routes|middleware)\(\)$")
        .replace(expr, "")
        .to_string()
}

/// `a::{b, c::d as e}` -> `b: [a, b]`, `e: [a, c, d]`
fn expand_use(base: &[String], tree: &str, out: &mut HashMap<String, Vec<String>>) {
    let tree = tree.trim();
    let (head, group) = tree.split_once('{').map_or((tree, None), |(h, g)| {
        (h, Some(g.trim_end().trim_end_matches('}')))
    });
    let (head, alias) = head
        .split_once(" as ")
        .map_or((head, None), |(h, a)| (h, Some(a.trim())));
    let mut path = base.to_vec();
    path.extend(
        head.split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    );
    match group {
        // Close the braces this level took away from nested groups.
        Some(g) => {
            let missing = g
                .matches('{')
                .count()
                .saturating_sub(g.matches('}').count());
            for item in split_commas(&format!("{}{}", g, "}".repeat(missing))) {
                expand_use(&path, &item, out);
            }
        }
        None => {
            if path.last().is_some_and(|l| l == "self") {
                path.pop();
            }
            if let Some(name) = alias.map(str::to_string).or_else(|| path.last().cloned()) {
                // Two scopes may import different things under one name: no path then.
                let known = out.entry(name).or_insert_with(|| path.clone());
                if *known != path {
                    known.clear();
                }
            }
        }
    }
}

/// `lamps.Routes()` -> `lamps.Routes`: drop the arguments of the last call.
pub fn strip_last_call(expr: &str) -> Option<&str> {
    let e = expr.trim();
    e.char_indices()
        .filter(|(_, c)| *c == '(')
        .map(|(i, _)| i)
        .find(|&i| strip_outer_call_args(&e[i + 1..]).len() + i + 2 == e.len())
        .map(|i| &e[..i])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_use_trees_and_js_exports() {
        let mut uses = HashMap::new();
        expand_use(
            &[],
            "crate::routes::{lamps, docks::{self, router as open}, kites::*}",
            &mut uses,
        );
        assert_eq!(uses["lamps"], ["crate", "routes", "lamps"]);
        assert_eq!(uses["docks"], ["crate", "routes", "docks"]);
        assert_eq!(uses["open"], ["crate", "routes", "docks", "router"]);

        let e = js_exports("module.exports = { lamps: require('./a'), kites };\nexports.docks = async (f) => {};\n");
        assert_eq!(e.names["lamps"], "require('./a')");
        assert_eq!(
            (e.names["kites"].as_str(), e.names["docks"].as_str()),
            ("kites", "default")
        );
        assert_eq!(
            strip_last_call("pkg.New(a(b)).Routes(c)"),
            Some("pkg.New(a(b)).Routes")
        );
        assert_eq!(strip_last_call("lamps.Routes"), None);
    }
}
