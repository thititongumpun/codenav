//! Class-name matching and supertype walks over the loaded classes.

use std::collections::{HashMap, HashSet};

use crate::classfile::simple_class_name;
use crate::loader::{split_release, LoadedClass};

const OBJECT_METHODS: &[(&str, &str)] = &[
    ("clone", "()Ljava/lang/Object;"),
    ("equals", "(Ljava/lang/Object;)Z"),
    ("finalize", "()V"),
    ("getClass", "()Ljava/lang/Class;"),
    ("hashCode", "()I"),
    ("notify", "()V"),
    ("notifyAll", "()V"),
    ("toString", "()Ljava/lang/String;"),
    ("wait", "()V"),
    ("wait", "(J)V"),
    ("wait", "(JI)V"),
];

pub fn is_object_method(name: &str) -> bool {
    OBJECT_METHODS.iter().any(|(n, _)| *n == name)
}

pub struct ClassQuery {
    dotted: String,
    nested: String,
}

impl ClassQuery {
    pub fn new(query: &str) -> Self {
        let dotted = query.trim().trim_start_matches('@').replace('/', ".");
        let nested = dotted.replace('$', ".");
        Self { dotted, nested }
    }

    /// The name as a whole, not only its innermost part: `Config` but not `Outer$Config`.
    pub fn is_exact(&self, name: &str) -> bool {
        let dotted = name.replace('/', ".");
        [dotted.as_str(), simple_class_name(&dotted)]
            .iter()
            .any(|n| *n == self.dotted || n.replace('$', ".") == self.nested)
    }

    /// Accepts `p.Outer$Inner`, `p.Outer.Inner`, `Outer.Inner` and `Inner`.
    /// A package, when given, must be complete.
    pub fn matches(&self, name: &str) -> bool {
        let last = self.nested.rsplit('.').next().unwrap_or_default();
        if !name.ends_with(last) {
            return false;
        }
        let dotted = name.replace('/', ".");
        let simple = simple_class_name(&dotted);
        if dotted == self.dotted || simple == self.dotted {
            return true;
        }
        let nesting = simple.replace('$', ".");
        dotted.replace('$', ".") == self.nested
            || nesting
                .strip_suffix(&self.nested)
                .is_some_and(|outer| outer.is_empty() || outer.ends_with('.'))
    }
}

/// Which type a call resolves to, relative to the queried class.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Target,
    Other,
    /// The walk needs a type that is not loaded.
    Unknown,
}

#[derive(Default)]
pub struct Supertypes<'a> {
    pub names: HashSet<&'a str>,
    pub loaded: Vec<&'a LoadedClass>,
    pub interfaces: Vec<&'a str>,
    pub unloaded: Vec<&'a str>,
}

pub struct Hierarchy<'a> {
    by_name: HashMap<&'a str, Vec<&'a LoadedClass>>,
    /// The same by name and origin, for trees that hold many copies of one library.
    by_origin: HashMap<(&'a str, usize), Vec<&'a LoadedClass>>,
    origins: HashMap<*const LoadedClass, usize>,
}

/// The jar or class folder a class was loaded from.
fn origin(lc: &LoadedClass) -> String {
    let (location, _) = split_release(&lc.location);
    match location.strip_suffix(&format!("{}.class", lc.class.this_class)) {
        Some(prefix) => prefix.to_string(),
        None => location,
    }
}

pub fn declares(lc: &LoadedClass, name: &str, desc: &str) -> bool {
    lc.class
        .methods
        .iter()
        .any(|m| m.name == name && m.descriptor == desc)
}

impl<'a> Hierarchy<'a> {
    pub fn new(classes: &'a [LoadedClass]) -> Self {
        let mut by_name: HashMap<&str, Vec<&LoadedClass>> = HashMap::new();
        for lc in classes {
            by_name.entry(&lc.class.this_class).or_default().push(lc);
        }
        let mut ids: HashMap<String, usize> = HashMap::new();
        let mut origins = HashMap::new();
        let mut by_origin: HashMap<_, Vec<_>> = HashMap::new();
        for lc in classes {
            let next = ids.len();
            let id = *ids.entry(origin(lc)).or_insert(next);
            origins.insert(lc as *const LoadedClass, id);
            by_origin.entry((lc.class.this_class.as_str(), id)).or_default().push(lc);
        }
        Self { by_name, by_origin, origins }
    }

    /// Loaded classes called `name`. When several copies exist, the one next to `near` wins;
    /// without such a copy the class path is unknown, so all of them count.
    pub fn find(&self, name: &str, near: &LoadedClass) -> Vec<&'a LoadedClass> {
        let home = self.origins.get(&(near as *const LoadedClass));
        home.and_then(|id| self.by_origin.get(&(name, *id)))
            .or_else(|| self.by_name.get(name))
            .cloned()
            .unwrap_or_default()
    }

    /// Whether a call that reached `parent` can end there. A loaded type that neither declares
    /// nor inherits the method is passed by: `B.m(int)` does not answer `a.m()`.
    fn provides(&self, parent: &str, child: &LoadedClass, (name, desc): (&str, &str)) -> bool {
        let defs = self.find(parent, child);
        defs.is_empty()
            || defs.iter().any(|def| {
                let up = self.supertypes(def);
                declares(def, name, desc)
                    || !up.unloaded.is_empty()
                    || up.loaded.iter().any(|t| declares(t, name, desc))
            })
    }

    pub fn supertypes(&self, lc: &'a LoadedClass) -> Supertypes<'a> {
        let mut out = Supertypes::default();
        let mut stack = vec![lc];
        while let Some(c) = stack.pop() {
            for name in &c.class.interfaces {
                out.interfaces.push(name);
            }
            for name in c.class.super_class.iter().chain(&c.class.interfaces) {
                if !out.names.insert(name) {
                    continue;
                }
                let defs = self.find(name, c);
                // These two implement nothing, so not having them loses nothing.
                if defs.is_empty() && !matches!(name.as_str(), "java/lang/Object" | "java/lang/Record") {
                    out.unloaded.push(name);
                }
                out.loaded.extend(&defs);
                stack.extend(defs);
            }
        }
        out
    }

    pub fn implements(&self, lc: &'a LoadedClass, query: &ClassQuery) -> bool {
        self.supertypes(lc).interfaces.iter().any(|i| query.matches(i))
    }

    /// Method resolution (JVMS 5.4.3.3): superclasses first, then superinterfaces.
    /// javac records the receiver's static type as `owner`, not the declaring class.
    pub fn lookup(
        &self,
        owner: &'a str,
        caller: &'a LoadedClass,
        (name, desc): (&str, &str),
        query: &ClassQuery,
        target_is_app_class: bool,
    ) -> Lookup {
        if query.matches(owner) {
            return Lookup::Target;
        }
        // Constructors are not inherited; arrays have no loadable class.
        if name.starts_with('<') || owner.starts_with('[') {
            return Lookup::Other;
        }
        let unresolved = |types: &[&str]| {
            if types.iter().any(|t| may_extend(t, target_is_app_class)) {
                Lookup::Unknown
            } else {
                Lookup::Other
            }
        };

        let mut chain = self.find(owner, caller);
        if chain.is_empty() {
            return unresolved(&[owner]);
        }
        let mut unloaded: Vec<&str> = Vec::new();
        let mut seen = HashSet::new();
        let mut declared = false;
        let mut next = 0;
        while let Some(&c) = chain.get(next) {
            next += 1;
            if declares(c, name, desc) {
                declared = true;
                continue;
            }
            let Some(parent) = c.class.super_class.as_deref() else {
                continue;
            };
            if query.matches(parent) && self.provides(parent, c, (name, desc)) {
                return Lookup::Target;
            }
            if !seen.insert(parent) {
                continue;
            }
            let defs = self.find(parent, c);
            if defs.is_empty() && parent != "java/lang/Object" {
                unloaded.push(parent);
            }
            chain.extend(defs);
        }
        if declared || (unloaded.is_empty() && OBJECT_METHODS.contains(&(name, desc))) {
            return Lookup::Other;
        }

        let superclass_unloaded = !unloaded.is_empty();
        let mut reached = false;
        let mut declaring = Vec::new();
        let mut stack = chain;
        while let Some(c) = stack.pop() {
            for parent in c.class.interfaces.iter().map(String::as_str) {
                if query.matches(parent) && self.provides(parent, c, (name, desc)) {
                    reached = true;
                } else if seen.insert(parent) {
                    let defs = self.find(parent, c);
                    if defs.is_empty() {
                        unloaded.push(parent);
                    }
                    for def in defs {
                        if declares(def, name, desc) {
                            declaring.push(def);
                        } else {
                            stack.push(def);
                        }
                    }
                }
            }
        }
        // A default in a sub-interface of the target is more specific and wins.
        if reached && !declaring.iter().any(|d| self.implements(d, query)) {
            return if superclass_unloaded {
                Lookup::Unknown
            } else {
                Lookup::Target
            };
        }
        unresolved(&unloaded)
    }
}

/// A JDK type never extends an application class; any other unloaded type might.
pub fn may_extend(unloaded: &str, target_is_app_class: bool) -> bool {
    !(target_is_app_class && unloaded.starts_with("java/"))
}
