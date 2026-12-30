mod classfile;
mod hierarchy;
mod loader;

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde::Serialize;

use crate::classfile::{
    format_access_flags, method_arity, simple_class_name, Annotation, AnnotationValue, InvokeCall,
    InvokeKind, ParseMode, ACC_BRIDGE,
};
use crate::hierarchy::{declares, is_object_method, may_extend, ClassQuery, Hierarchy, Lookup};
use crate::loader::{load_workspace, split_release, LoadedClass, Staleness, WorkspaceIndex};

#[derive(Parser)]
#[command(
    name = "cw",
    version,
    about = "classwise: zero-JVM pure-Rust bytecode navigator for .class and .jar files",
    long_about = "classwise: zero-JVM pure-Rust bytecode navigator for .class and .jar files.\n\nReads compiled .class, .jar and .war files directly (RuntimeVisibleAnnotations, parameter annotations and direct invokevirtual/invokespecial/invokestatic/invokeinterface calls; invokedynamic lambdas and method references are only named in a note). Skips *-sources.jar, *-javadoc.jar, and gradle-wrapper.jar by default. Jars nested in other archives are not read; the output says when some were found."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct CommonArgs {
    /// Root directory to scan for .class and .jar files
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Emit structured JSON output
    #[arg(long)]
    json: bool,
    /// Maximum text output size in bytes before truncation
    #[arg(long = "budget-bytes", default_value_t = 4096)]
    budget_bytes: usize,
    /// Disable byte-budget truncation
    #[arg(long)]
    full: bool,
    /// Skip scanning .jar archives
    #[arg(long = "no-jars")]
    no_jars: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Find exact compiler-verified callers of a method across bytecode
    Callers {
        /// Target method as ClassName.methodName (simple, dotted FQN, or slashed internal name; Outer.Inner.method and Class#method work too)
        target: String,
        /// Optional JVM descriptor (e.g. `(Ljava/lang/String;J)V`), param prefix, or integer arity
        #[arg(long)]
        desc: Option<String>,
        #[command(flatten)]
        common: CommonArgs,
    },
    /// Find all concrete classes implementing an interface (including transitive hierarchy)
    Impl {
        /// Interface name (simple, dotted FQN, or slashed internal name)
        interface: String,
        #[command(flatten)]
        common: CommonArgs,
    },
    /// Print exact class, field, and method signatures and annotations
    Sig {
        /// Class name (simple, dotted FQN, or slashed internal name)
        class: String,
        #[command(flatten)]
        common: CommonArgs,
    },
    /// List all classes, methods, parameters, and fields carrying an annotation with constant-folded values
    Annotations {
        /// Annotation name (e.g. Table, @Table, javax.persistence.Table)
        annotation: String,
        #[command(flatten)]
        common: CommonArgs,
    },
}

enum RunError {
    BadRoot(String),
    Other(String),
    Io(io::Error),
}

impl From<String> for RunError {
    fn from(s: String) -> Self {
        RunError::Other(s)
    }
}

impl From<io::Error> for RunError {
    fn from(e: io::Error) -> Self {
        RunError::Io(e)
    }
}

/// Up to three names, then a count, so a note stays short.
fn name_list<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let names: BTreeSet<&str> = names.into_iter().collect();
    short_list(&names.into_iter().collect::<Vec<_>>())
}

fn short_list(names: &[&str]) -> String {
    let mut out = names
        .iter()
        .take(3)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > 3 {
        out.push_str(&format!(", +{} more", names.len() - 3));
    }
    out
}

fn class_list<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let dotted: Vec<String> = names.into_iter().map(|n| n.replace('/', ".")).collect();
    name_list(dotted.iter().map(String::as_str))
}

/// Never freed: the process ends after the output, and freeing every class takes longer than
/// reading the parameter annotations.
fn load(common: &CommonArgs, mode: ParseMode<'_>) -> Result<ManuallyDrop<WorkspaceIndex>, String> {
    load_workspace(&common.root, !common.no_jars, mode).map(ManuallyDrop::new)
}

fn scan_notes(idx: &WorkspaceIndex) -> Vec<String> {
    let kinds: BTreeSet<&str> = idx.not_scanned.iter().map(|(kind, _)| *kind).collect();
    // Unread symlinks, nested jars and broken files are another reason than a missing build.
    let empty = nothing_read(idx).then(|| {
        let hint = if idx.jars_left_out {
            "; --no-jars left archives out"
        } else if kinds.iter().all(|k| k.starts_with("node_modules")) {
            "; not built yet?"
        } else {
            ""
        };
        format!("no .class files were read under --root{hint}")
    });
    let not_scanned = kinds
        .into_iter()
        .map(|kind| {
            let paths = idx.not_scanned.iter().filter(|(k, _)| *k == kind);
            format!(
                "not scanned: {} {kind} ({})",
                paths.clone().count(),
                name_list(paths.map(|(_, path)| path.as_str()))
            )
        });
    empty.into_iter().chain(not_scanned).collect()
}

fn nothing_read(idx: &WorkspaceIndex) -> bool {
    idx.classes.is_empty() && idx.parse_errors == 0
}

fn find_targets<'a>(idx: &'a WorkspaceIndex, query: &ClassQuery) -> Vec<&'a LoadedClass> {
    idx.classes
        .iter()
        .filter(|lc| query.matches(&lc.class.this_class))
        .collect()
}

/// None when no class was read at all: `scan_notes` says so, and the name is not the problem.
fn unknown_class_note(idx: &WorkspaceIndex, query: &str) -> Option<String> {
    (!nothing_read(idx))
        .then(|| format!("`{query}` is not in the loaded classes; check the name or --root"))
}

/// Classes whose own name is the query come before nested classes of that name.
fn ambiguity_note(query: &str, targets: &[&LoadedClass]) -> Option<String> {
    let class_query = ClassQuery::new(query);
    let names: BTreeSet<(bool, String)> = targets
        .iter()
        .map(|t| (!class_query.is_exact(&t.class.this_class), t.class.dotted_name()))
        .collect();
    (names.len() > 1).then(|| {
        let in_order: Vec<&str> = names.iter().map(|(_, n)| n.as_str()).collect();
        format!("`{query}` matches {} classes: {}", names.len(), short_list(&in_order))
    })
}

/// A multi-release jar holds several builds of one class. When more than one build gives the
/// same hit, keep the newest build's.
fn keep_newest_release<T>(hits: &mut Vec<T>, location: fn(&T) -> &str, identity: fn(&T) -> String) {
    if !hits.iter().any(|h| split_release(location(h)).1 > 0) {
        return;
    }
    let keys: Vec<_> = hits
        .iter()
        .map(|h| {
            let (base, release) = split_release(location(h));
            ((base, identity(h)), release)
        })
        .collect();
    let mut newest = HashMap::new();
    for (key, release) in &keys {
        let best = newest.entry(key).or_insert(*release);
        *best = (*best).max(*release);
    }
    let mut keys_in_order = keys.iter();
    hits.retain(|_| {
        keys_in_order
            .next()
            .is_some_and(|(key, release)| newest[key] == *release)
    });
}

/// `Class.method` or the Javadoc form `Class#method`.
fn split_target(target: &str) -> Result<(&str, &str), String> {
    target
        .rsplit_once('#')
        .or_else(|| target.rsplit_once('.'))
        .ok_or_else(|| format!("expected `ClassName.methodName`, got `{target}`"))
}

fn desc_matches(actual_desc: &str, filter: Option<&str>) -> bool {
    let f = match filter {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => return true,
    };
    if let Ok(arity) = f.parse::<usize>() {
        return method_arity(actual_desc) == arity;
    }
    if f.contains(')') && !f.ends_with(')') {
        actual_desc == f
    } else {
        actual_desc.starts_with(f)
    }
}

#[derive(Serialize)]
struct CallerHit {
    caller_class: String,
    caller_method: String,
    caller_desc: String,
    invoke_kind: String,
    target_owner: String,
    target_method: String,
    target_desc: String,
    source_file: Option<String>,
    line: Option<u16>,
    pc: usize,
    location: String,
    staleness: Staleness,
}

#[derive(Serialize)]
struct CallersOutput {
    target: String,
    desc_filter: Option<String>,
    scan_ms: u64,
    classes_loaded: usize,
    jar_files_scanned: usize,
    parse_errors: usize,
    stale_classes: usize,
    unknown_classes: usize,
    notes: Vec<String>,
    callers: Vec<CallerHit>,
}

fn find_callers(idx: &WorkspaceIndex, target: &str, desc: Option<&str>) -> Result<CallersOutput, String> {
    let (class_q, method_q) = split_target(target)?;
    let query = ClassQuery::new(class_q);
    let hierarchy = Hierarchy::new(&idx.classes);
    let targets = find_targets(idx, &query);
    let target_is_app_class = targets
        .iter()
        .any(|t| !t.class.this_class.starts_with("java/"));

    let target_supertypes: Vec<_> = targets
        .iter()
        .map(|t| (*t, hierarchy.supertypes(t)))
        .collect();
    // A virtual call on a supertype runs the target's method, its own or one inherited from a
    // class, when the object is a target.
    let may_dispatch = |call: &InvokeCall| {
        matches!(call.kind, InvokeKind::InvokeVirtual | InvokeKind::InvokeInterface)
            && target_supertypes.iter().any(|(t, up)| {
                let runs = |lc: &LoadedClass| declares(lc, &call.name, &call.descriptor);
                up.names.contains(call.owner.as_str())
                    && (runs(t)
                        || up.loaded.iter().any(|c| {
                            !c.class.is_interface() && c.class.this_class != call.owner && runs(c)
                        }))
            })
    };
    // Calls on a subtype that has its own version of the method.
    let target_arities: BTreeSet<usize> = targets
        .iter()
        .flat_map(|t| t.class.methods.iter().filter(|m| m.name == method_q))
        .map(|m| method_arity(&m.descriptor))
        .collect();
    let mut is_subtype: HashMap<&str, bool> = HashMap::new();

    let mut unresolved: Vec<&str> = Vec::new();
    let mut via_supertype: Vec<&str> = Vec::new();
    let mut other_descs: Vec<&str> = Vec::new();
    let mut overrides: Vec<&str> = Vec::new();
    let mut method_refs: Vec<&str> = Vec::new();
    let mut callers = Vec::new();
    let mut stale_classes = 0usize;
    let mut unknown_classes = 0usize;

    for lc in &idx.classes {
        match lc.staleness {
            Staleness::Stale => stale_classes += 1,
            Staleness::Unknown => unknown_classes += 1,
            Staleness::Fresh => {}
        }
        let sf = lc.source_path.clone().or_else(|| lc.class.source_file.clone());
        for (owner, name, descriptor) in &lc.class.method_refs {
            let method = (name.as_str(), descriptor.as_str());
            if desc_matches(descriptor, desc)
                && hierarchy.lookup(owner, lc, method, &query, target_is_app_class) == Lookup::Target
            {
                method_refs.push(&lc.class.this_class);
            }
        }
        for m in &lc.class.methods {
            for call in &m.calls {
                if call.name != method_q {
                    continue;
                }
                let desc_ok = desc_matches(&call.descriptor, desc);
                let method = (call.name.as_str(), call.descriptor.as_str());
                let lookup =
                    hierarchy.lookup(&call.owner, lc, method, &query, target_is_app_class);
                if lookup != Lookup::Target && desc_ok && may_dispatch(call) {
                    via_supertype.push(&call.owner);
                } else if lookup == Lookup::Unknown && desc_ok {
                    unresolved.push(&call.owner);
                } else if lookup == Lookup::Target && !desc_ok {
                    other_descs.push(&call.descriptor);
                } else if lookup == Lookup::Other
                    && desc_ok
                    && target_arities.contains(&method_arity(&call.descriptor))
                    && *is_subtype.entry(&call.owner).or_insert_with(|| {
                        hierarchy.find(&call.owner, lc).iter().any(|owner| {
                            hierarchy.supertypes(owner).names.iter().any(|n| query.matches(n))
                        })
                    })
                {
                    overrides.push(&call.owner);
                } else if lookup == Lookup::Target {
                    callers.push(CallerHit {
                        caller_class: lc.class.dotted_name(),
                        caller_method: m.name.clone(),
                        caller_desc: m.descriptor.clone(),
                        invoke_kind: call.kind.as_str().to_string(),
                        target_owner: call.owner.replace('/', "."),
                        target_method: call.name.clone(),
                        target_desc: call.descriptor.clone(),
                        source_file: sf.clone(),
                        line: call.line,
                        pc: call.pc,
                        location: lc.location.clone(),
                        staleness: lc.staleness,
                    });
                }
            }
        }
    }

    let only_nested = |c: &CallerHit| {
        query.matches(&c.target_owner) && !query.is_exact(&c.target_owner)
    };
    callers.sort_by(|a, b| {
        only_nested(a)
            .cmp(&only_nested(b))
            .then_with(|| a.caller_class.cmp(&b.caller_class))
            .then_with(|| a.caller_method.cmp(&b.caller_method))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.pc.cmp(&b.pc))
    });
    keep_newest_release(
        &mut callers,
        |c| &c.location,
        |c| {
            [
                &c.caller_method,
                &c.caller_desc,
                &c.invoke_kind,
                &c.target_owner,
                &c.target_method,
                &c.target_desc,
            ]
            .map(String::as_str)
            .join(" ")
        },
    );

    let mut notes = scan_notes(idx);
    notes.extend(ambiguity_note(class_q, &targets));
    if callers.is_empty() && !other_descs.is_empty() {
        notes.push(format!(
            "{} call(s) have a different descriptor: {}",
            other_descs.len(),
            name_list(other_descs)
        ));
    } else if callers.is_empty() && targets.is_empty() {
        notes.extend(unknown_class_note(idx, class_q));
    } else if callers.is_empty() {
        notes.extend(undeclared_method_note(&hierarchy, &targets, method_q));
    }
    if !via_supertype.is_empty() {
        notes.push(format!(
            "{} `{method_q}` call(s) on its supertypes may dispatch to it at run time: {}",
            via_supertype.len(),
            class_list(via_supertype)
        ));
    }
    if !overrides.is_empty() {
        notes.push(format!(
            "{} `{method_q}` call(s) go straight to subtypes that have their own version: {}",
            overrides.len(),
            class_list(overrides)
        ));
    }
    if !method_refs.is_empty() {
        notes.push(format!(
            "{} class(es) also use it as a method reference (`::{method_q}`): {}",
            method_refs.len(),
            class_list(method_refs)
        ));
    }
    if !unresolved.is_empty() {
        notes.push(format!(
            "{} more `{method_q}` call(s) go through types whose hierarchy is not fully loaded and may reach it: {}",
            unresolved.len(),
            class_list(unresolved)
        ));
    }

    Ok(CallersOutput {
        target: target.to_string(),
        desc_filter: desc.map(ToString::to_string),
        scan_ms: idx.scan_ms,
        classes_loaded: idx.classes.len(),
        jar_files_scanned: idx.jar_files_scanned,
        parse_errors: idx.parse_errors,
        stale_classes,
        unknown_classes,
        notes,
        callers,
    })
}

/// Says so when no target class has the method, which usually means a misspelled name.
fn undeclared_method_note<'a>(
    hierarchy: &Hierarchy<'a>,
    targets: &[&'a LoadedClass],
    method: &str,
) -> Option<String> {
    let declares = |lc: &LoadedClass| lc.class.methods.iter().any(|m| m.name == method);
    let supertypes: Vec<_> = targets.iter().map(|t| hierarchy.supertypes(t)).collect();
    if is_object_method(method)
        || targets.iter().any(|t| declares(t))
        || supertypes.iter().any(|s| s.loaded.iter().any(|lc| declares(lc)))
    {
        return None;
    }
    let classes = class_list(targets.iter().map(|t| t.class.this_class.as_str()));
    let unloaded: Vec<&str> = supertypes.iter().flat_map(|s| s.unloaded.clone()).collect();
    Some(if unloaded.is_empty() {
        format!("{classes} has no method `{method}`; check the name")
    } else {
        format!(
            "{classes} does not declare `{method}`; it may come from a supertype that is not loaded: {}",
            class_list(unloaded)
        )
    })
}

#[derive(Serialize)]
struct ImplHit {
    class_name: String,
    super_class: Option<String>,
    annotations: Vec<String>,
    location: String,
    source_path: Option<String>,
    staleness: Staleness,
}

#[derive(Serialize)]
struct ImplOutput {
    interface: String,
    scan_ms: u64,
    classes_loaded: usize,
    jar_files_scanned: usize,
    parse_errors: usize,
    notes: Vec<String>,
    implementations: Vec<ImplHit>,
}

fn find_impls(idx: &WorkspaceIndex, iface_query: &str) -> ImplOutput {
    let query = ClassQuery::new(iface_query);
    let hierarchy = Hierarchy::new(&idx.classes);
    let targets = find_targets(idx, &query);
    let target_is_app_class = targets
        .iter()
        .any(|t| !t.class.this_class.starts_with("java/"));
    let mut implementations: Vec<ImplHit> = Vec::new();
    let mut nested_only: HashMap<String, bool> = HashMap::new();
    let mut undecided = 0usize;
    let mut unloaded: Vec<&str> = Vec::new();
    let mut named = false;
    let mut lambdas: Vec<&str> = Vec::new();
    let mut is_lambda_target: HashMap<&str, bool> = HashMap::new();

    for lc in &idx.classes {
        for t in &lc.class.lambda_types {
            let hit = *is_lambda_target.entry(t).or_insert_with(|| {
                query.matches(t) || hierarchy.find(t, lc).iter().any(|c| hierarchy.implements(c, &query))
            });
            if hit {
                lambdas.push(&lc.class.this_class);
                named = true;
            }
        }
        let supertypes = hierarchy.supertypes(lc);
        let implements = supertypes.interfaces.iter().any(|i| query.matches(i));
        named |= implements;
        if lc.class.is_interface() || lc.class.is_abstract() {
            continue;
        }
        if implements {
            let exact = supertypes.interfaces.iter().any(|i| query.is_exact(i));
            nested_only.insert(lc.location.clone(), !exact);
            implementations.push(ImplHit {
                class_name: lc.class.dotted_name(),
                super_class: lc.class.super_class.as_ref().map(|s| s.replace('/', ".")),
                annotations: lc.class.annotations.iter().map(ToString::to_string).collect(),
                location: lc.location.clone(),
                source_path: lc.source_path.clone(),
                staleness: lc.staleness,
            });
            continue;
        }
        let before = unloaded.len();
        unloaded.extend(
            supertypes
                .unloaded
                .iter()
                .filter(|t| may_extend(t, target_is_app_class)),
        );
        undecided += usize::from(unloaded.len() > before);
    }
    keep_newest_release(&mut implementations, |h| &h.location, |_| String::new());
    implementations.sort_by_key(|h| nested_only[&h.location]);

    let mut notes = scan_notes(idx);
    notes.extend(ambiguity_note(iface_query, &targets));
    let is_class = !targets.is_empty() && !targets.iter().any(|t| t.class.is_interface());
    if targets.is_empty() && !named {
        notes.extend(unknown_class_note(idx, iface_query));
    } else if is_class {
        notes.push(format!(
            "`{iface_query}` is a class, not an interface; subclasses are not listed"
        ));
    }
    if !lambdas.is_empty() {
        notes.push(format!(
            "{} class(es) also implement it with a lambda or method reference: {}",
            lambdas.len(),
            class_list(lambdas)
        ));
    }
    // `named`: an interface of that name exists beside the class, outside the root.
    if undecided > 0 && (!is_class || named) {
        notes.push(format!(
            "{undecided} more concrete class(es) may implement it: their supertypes are not loaded ({})",
            class_list(unloaded)
        ));
    }

    ImplOutput {
        interface: iface_query.to_string(),
        scan_ms: idx.scan_ms,
        classes_loaded: idx.classes.len(),
        jar_files_scanned: idx.jar_files_scanned,
        parse_errors: idx.parse_errors,
        notes,
        implementations,
    }
}

#[derive(Serialize)]
struct MethodSig {
    flags: String,
    name: String,
    descriptor: String,
    annotations: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    param_annotations: Vec<ParamSig>,
}

#[derive(Serialize)]
struct ParamSig {
    /// 1-based place in the descriptor, when the class file tells it
    param: Option<usize>,
    annotations: Vec<String>,
}

/// `param 2/3`, or `param` when the place is not known.
fn param_label(param: Option<usize>, descriptor: &str) -> String {
    match param {
        Some(n) => format!("param {n}/{}", method_arity(descriptor)),
        None => "param".to_string(),
    }
}

#[derive(Serialize)]
struct FieldSig {
    flags: String,
    name: String,
    descriptor: String,
    annotations: Vec<String>,
}

#[derive(Serialize)]
struct ClassSig {
    class_name: String,
    flags: String,
    super_class: Option<String>,
    interfaces: Vec<String>,
    source_file: Option<String>,
    source_path: Option<String>,
    location: String,
    staleness: Staleness,
    annotations: Vec<String>,
    fields: Vec<FieldSig>,
    methods: Vec<MethodSig>,
}

#[derive(Serialize)]
struct SigOutput {
    query: String,
    scan_ms: u64,
    jar_files_scanned: usize,
    parse_errors: usize,
    notes: Vec<String>,
    classes: Vec<ClassSig>,
}

fn find_sigs(idx: &WorkspaceIndex, query: &str) -> SigOutput {
    let class_query = ClassQuery::new(query);
    let mut targets = find_targets(idx, &class_query);
    targets.sort_by_key(|t| !class_query.is_exact(&t.class.this_class));
    let mut notes = scan_notes(idx);
    notes.extend(ambiguity_note(query, &targets));
    let mut classes: Vec<ClassSig> = targets
        .into_iter()
        .map(|lc| ClassSig {
            class_name: lc.class.dotted_name(),
            flags: format_access_flags(lc.class.access_flags),
            super_class: lc.class.super_class.as_ref().map(|s| s.replace('/', ".")),
            interfaces: lc
                .class
                .interfaces
                .iter()
                .map(|i| i.replace('/', "."))
                .collect(),
            source_file: lc.class.source_file.clone(),
            source_path: lc.source_path.clone(),
            location: lc.location.clone(),
            staleness: lc.staleness,
            annotations: lc.class.annotations.iter().map(ToString::to_string).collect(),
            fields: lc
                .class
                .fields
                .iter()
                .map(|f| FieldSig {
                    flags: format_access_flags(f.access_flags),
                    name: f.name.clone(),
                    descriptor: f.descriptor.clone(),
                    annotations: f.annotations.iter().map(ToString::to_string).collect(),
                })
                .collect(),
            methods: lc
                .class
                .methods
                .iter()
                .map(|m| MethodSig {
                    flags: if m.access_flags & ACC_BRIDGE != 0 {
                        format!("{} bridge", format_access_flags(m.access_flags))
                    } else {
                        format_access_flags(m.access_flags)
                    },
                    name: m.name.clone(),
                    descriptor: m.descriptor.clone(),
                    annotations: m.annotations.iter().map(ToString::to_string).collect(),
                    param_annotations: m
                        .param_annotations
                        .iter()
                        .map(|p| ParamSig {
                            param: p.position(&m.descriptor),
                            annotations: p.annotations.iter().map(ToString::to_string).collect(),
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    // Builds of one class in a multi-release jar collapse only when they have the same shape.
    keep_newest_release(
        &mut classes,
        |c| &c.location,
        |c| {
            let shape = (&c.flags, &c.super_class, &c.interfaces, &c.annotations, &c.fields, &c.methods);
            serde_json::to_string(&shape).unwrap_or_default()
        },
    );

    SigOutput {
        query: query.to_string(),
        scan_ms: idx.scan_ms,
        jar_files_scanned: idx.jar_files_scanned,
        parse_errors: idx.parse_errors,
        notes,
        classes,
    }
}

#[derive(Serialize)]
struct AnnotationHit {
    target_kind: String,
    class_name: String,
    member: Option<String>,
    /// 1-based place in the descriptor of an annotated parameter, when the class file tells it
    param: Option<usize>,
    annotation: String,
    values: Vec<(String, String)>,
    /// The annotation this one is written inside, e.g. the container javac adds for repeats.
    container: Option<String>,
    location: String,
    staleness: Staleness,
}

#[derive(Serialize)]
struct AnnotationsOutput {
    query: String,
    scan_ms: u64,
    classes_loaded: usize,
    jar_files_scanned: usize,
    parse_errors: usize,
    notes: Vec<String>,
    hits: Vec<AnnotationHit>,
}

fn nested_annotations(value: &AnnotationValue) -> Vec<&Annotation> {
    match value {
        AnnotationValue::Annotation(ann) => vec![ann],
        AnnotationValue::Array(items) => items.iter().flat_map(nested_annotations).collect(),
        _ => Vec::new(),
    }
}

/// Every annotation on one element with the annotation it is nested in, if any.
fn with_nested(annotations: &[Annotation]) -> Vec<(&Annotation, Option<&Annotation>)> {
    let mut all: Vec<_> = annotations.iter().map(|a| (a, None)).collect();
    let mut next = 0;
    while let Some(&(ann, _)) = all.get(next) {
        next += 1;
        let nested = ann.values.iter().flat_map(|(_, v)| nested_annotations(v));
        all.extend(nested.map(|a| (a, Some(ann))));
    }
    all
}

fn find_annotations(idx: &WorkspaceIndex, query: &str) -> AnnotationsOutput {
    let class_query = ClassQuery::new(query);
    let mut hits = Vec::new();

    for lc in &idx.classes {
        let fields = lc.class.fields.iter().filter(|f| !f.annotations.is_empty()).map(|f| {
            let member = format!("{} : {}", f.name, f.descriptor);
            ("field", Some(member), None, &f.annotations)
        });
        let methods = lc.class.methods.iter().filter(|m| !m.annotations.is_empty()).map(|m| {
            let member = format!("{}{}", m.name, m.descriptor);
            ("method", Some(member), None, &m.annotations)
        });
        let params = lc.class.methods.iter().flat_map(|m| {
            m.param_annotations.iter().map(move |p| {
                let member = format!("{}{}", m.name, m.descriptor);
                ("param", Some(member), p.position(&m.descriptor), &p.annotations)
            })
        });
        let elements = std::iter::once(("class", None, None, &lc.class.annotations))
            .chain(fields)
            .chain(methods)
            .chain(params);
        for (target_kind, member, param, annotations) in elements {
            for (ann, container) in with_nested(annotations) {
                if !class_query.matches(&ann.type_name) {
                    continue;
                }
                hits.push(AnnotationHit {
                    target_kind: target_kind.to_string(),
                    class_name: lc.class.dotted_name(),
                    member: member.clone(),
                    param,
                    annotation: ann.to_string(),
                    values: ann.shown_values().into_iter().collect(),
                    container: container.map(|c| c.type_name.clone()),
                    location: lc.location.clone(),
                    staleness: lc.staleness,
                });
            }
        }
    }
    keep_newest_release(
        &mut hits,
        |h| &h.location,
        |h| format!("{} {:?} {:?} {}", h.target_kind, h.param, h.member, h.annotation),
    );

    let mut notes = scan_notes(idx);
    if hits.is_empty() && find_targets(idx, &class_query).is_empty() {
        notes.extend(unknown_class_note(idx, query));
    }

    AnnotationsOutput {
        query: query.to_string(),
        scan_ms: idx.scan_ms,
        classes_loaded: idx.classes.len(),
        jar_files_scanned: idx.jar_files_scanned,
        parse_errors: idx.parse_errors,
        notes,
        hits,
    }
}

fn format_scan_suffix(jar_files_scanned: usize, parse_errors: usize) -> String {
    let mut extra = String::new();
    if jar_files_scanned > 0 {
        extra.push_str(&format!(", {jar_files_scanned} jars"));
    }
    if parse_errors > 0 {
        extra.push_str(&format!(", {parse_errors} parse error(s)"));
    }
    extra
}

/// Notes sit above the items because truncation drops the tail.
fn add_notes(header: &mut String, notes: &[String]) {
    for note in notes {
        header.push_str("\nnote: ");
        header.push_str(note);
    }
}

/// A plain "none" is only printed when nothing was left out.
fn empty_message<'a>(plain: &'a str, notes: &[String]) -> &'a str {
    if notes.is_empty() {
        plain
    } else {
        "Nothing found in the loaded classes; see the note(s) above."
    }
}

fn truncate_utf8_at_char_boundary(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

fn assemble_budgeted(
    header: &str,
    lines: &[String],
    empty_msg: &str,
    budget_bytes: usize,
    full: bool,
) -> String {
    if lines.is_empty() {
        let mut out = format!("{header}\n{empty_msg}\n");
        if !full && out.len() > budget_bytes {
            truncate_utf8_at_char_boundary(&mut out, budget_bytes);
        }
        return out;
    }

    let mut full_out = format!("{header}\n");
    for line in lines {
        full_out.push_str(line);
        full_out.push('\n');
    }
    if full || full_out.len() <= budget_bytes {
        return full_out;
    }

    // Reserve room for truncation footer and keep as many complete lines as fit.
    let footer_estimate = 96usize;
    let body_limit = budget_bytes.saturating_sub(footer_estimate);
    let mut out = format!("{header}\n");
    let mut shown = 0usize;
    for line in lines {
        if out.len() + line.len() + 1 > body_limit && shown > 0 {
            break;
        }
        out.push_str(line);
        out.push('\n');
        shown += 1;
    }
    let footer = format!(
        "... truncated ({shown}/{} items; {budget_bytes}B budget, pass --full)\n",
        lines.len()
    );
    if out.len() + footer.len() <= budget_bytes {
        out.push_str(&footer);
    } else {
        truncate_utf8_at_char_boundary(&mut out, budget_bytes.saturating_sub(footer.len() + 1));
        out.push('\n');
        out.push_str(&footer);
        truncate_utf8_at_char_boundary(&mut out, budget_bytes);
    }
    out
}

fn format_callers(out: &CallersOutput, budget_bytes: usize, full: bool) -> String {
    let mut header = format!(
        "# Callers of `{}`{} ({} hit(s), {} classes, {}ms{})",
        out.target,
        out.desc_filter
            .as_deref()
            .map(|d| format!(" desc={d}"))
            .unwrap_or_default(),
        out.callers.len(),
        out.classes_loaded,
        out.scan_ms,
        format_scan_suffix(out.jar_files_scanned, out.parse_errors),
    );
    add_notes(&mut header, &out.notes);
    let lines: Vec<String> = out
        .callers
        .iter()
        .map(|c| {
            let loc = match (&c.source_file, c.line) {
                (Some(sf), Some(ln)) => format!("{sf}:{ln}"),
                (Some(sf), None) => format!("{sf}:?"),
                (None, Some(ln)) => format!("{}:{ln}", c.location),
                (None, None) => c.location.clone(),
            };
            let stale_tag = if c.staleness == Staleness::Stale {
                " [STALE]"
            } else {
                ""
            };
            format!(
                "- `{loc}`{stale_tag} `{}.{}{}` -> `{}` `{}.{}{}` (pc={})",
                c.caller_class,
                c.caller_method,
                c.caller_desc,
                c.invoke_kind,
                c.target_owner,
                c.target_method,
                c.target_desc,
                c.pc
            )
        })
        .collect();
    let empty = empty_message("No bytecode callers found.", &out.notes);
    assemble_budgeted(&header, &lines, empty, budget_bytes, full)
}

fn format_impls(out: &ImplOutput, budget_bytes: usize, full: bool) -> String {
    let mut header = format!(
        "# Implementations of `{}` ({} class(es), {} loaded, {}ms{})",
        out.interface,
        out.implementations.len(),
        out.classes_loaded,
        out.scan_ms,
        format_scan_suffix(out.jar_files_scanned, out.parse_errors),
    );
    add_notes(&mut header, &out.notes);
    let lines: Vec<String> = out
        .implementations
        .iter()
        .map(|h| {
            let stale_tag = if h.staleness == Staleness::Stale {
                " [STALE]"
            } else {
                ""
            };
            let anns = if h.annotations.is_empty() {
                String::new()
            } else {
                format!(" {}", h.annotations.join(" "))
            };
            format!("- `{}`{anns}{stale_tag} ({})", h.class_name, h.location)
        })
        .collect();
    assemble_budgeted(
        &header,
        &lines,
        empty_message("No concrete implementations found.", &out.notes),
        budget_bytes,
        full,
    )
}

fn format_sigs(out: &SigOutput, budget_bytes: usize, full: bool) -> String {
    let extra = format_scan_suffix(out.jar_files_scanned, out.parse_errors);
    if out.classes.is_empty() {
        let mut text = format!("Class `{}` not found ({}ms{extra}).", out.query, out.scan_ms);
        add_notes(&mut text, &out.notes);
        text.push('\n');
        if !full {
            truncate_utf8_at_char_boundary(&mut text, budget_bytes);
        }
        return text;
    }
    let mut header = format!("# sig `{}` ({}ms{extra})", out.query, out.scan_ms);
    add_notes(&mut header, &out.notes);

    let mut lines = Vec::new();
    for c in &out.classes {
        let stale_tag = if c.staleness == Staleness::Stale {
            " [STALE]"
        } else {
            ""
        };
        for ann in &c.annotations {
            lines.push(ann.clone());
        }
        let mut class_line = format!(
            "{} `{}`",
            if c.flags.is_empty() { "class" } else { &c.flags },
            c.class_name
        );
        if let Some(sc) = &c.super_class {
            if sc != "java.lang.Object" {
                class_line.push_str(&format!(" extends {sc}"));
            }
        }
        if !c.interfaces.is_empty() {
            class_line.push_str(&format!(" implements {}", c.interfaces.join(", ")));
        }
        lines.push(format!("{class_line}{stale_tag} ({})", c.location));
        for f in &c.fields {
            let ann_prefix = if f.annotations.is_empty() {
                String::new()
            } else {
                format!("{} ", f.annotations.join(" "))
            };
            let flags = if f.flags.is_empty() {
                String::new()
            } else {
                format!("{} ", f.flags)
            };
            lines.push(format!("  {ann_prefix}{flags}{} : {}", f.name, f.descriptor));
        }
        for m in &c.methods {
            let ann_prefix = if m.annotations.is_empty() {
                String::new()
            } else {
                format!("{} ", m.annotations.join(" "))
            };
            let flags = if m.flags.is_empty() {
                String::new()
            } else {
                format!("{} ", m.flags)
            };
            let mut line = format!("  {ann_prefix}{flags}{}{}", m.name, m.descriptor);
            for p in &m.param_annotations {
                let label = param_label(p.param, &m.descriptor);
                line.push_str(&format!(" [{label}: {}]", p.annotations.join(" ")));
            }
            lines.push(line);
        }
    }

    let mut full_out = String::new();
    if !extra.is_empty() || !out.notes.is_empty() {
        full_out.push_str(&format!("{header}\n"));
    }
    for line in &lines {
        full_out.push_str(line);
        full_out.push('\n');
    }
    if full || full_out.len() <= budget_bytes {
        return full_out;
    }

    assemble_budgeted(&header, &lines, "", budget_bytes, false)
}

fn format_annotations(out: &AnnotationsOutput, budget_bytes: usize, full: bool) -> String {
    let mut header = format!(
        "# Annotations matching `{}` ({} hit(s), {} classes, {}ms{})",
        out.query,
        out.hits.len(),
        out.classes_loaded,
        out.scan_ms,
        format_scan_suffix(out.jar_files_scanned, out.parse_errors),
    );
    add_notes(&mut header, &out.notes);
    let lines: Vec<String> = out
        .hits
        .iter()
        .map(|h| {
            let stale_tag = if h.staleness == Staleness::Stale {
                " [STALE]"
            } else {
                ""
            };
            let inside = match &h.container {
                Some(c) => format!(" in @{}", simple_class_name(c)),
                None => String::new(),
            };
            let kind = match (&h.member, h.target_kind.as_str()) {
                (Some(m), "param") => param_label(h.param, m),
                (_, kind) => kind.to_string(),
            };
            match &h.member {
                Some(m) => format!(
                    "- [{kind}] `{}.{}` -> `{}`{inside}{stale_tag} ({})",
                    h.class_name, m, h.annotation, h.location
                ),
                None => format!(
                    "- [{kind}] `{}` -> `{}`{inside}{stale_tag} ({})",
                    h.class_name, h.annotation, h.location
                ),
            }
        })
        .collect();
    assemble_budgeted(
        &header,
        &lines,
        empty_message(
            "No matching annotations found. Only runtime-retained annotations on classes, fields and methods, and annotations on method parameters, are read.",
            &out.notes,
        ),
        budget_bytes,
        full,
    )
}

fn write_stdout(content: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(content.as_bytes())?;
    out.flush()
}

fn validate_root(root: &Path) -> Result<(), RunError> {
    if !root.exists() {
        return Err(RunError::BadRoot(format!(
            "root path does not exist: {}",
            root.display()
        )));
    }
    Ok(())
}

fn run() -> Result<(), RunError> {
    let cli = Cli::parse();
    match cli.command {
        Command::Callers {
            target,
            desc,
            common,
        } => {
            validate_root(&common.root)?;
            let (_, method_q) = split_target(&target)?;
            let idx = load(&common, ParseMode::Callers { method_name: method_q })?;
            let out = find_callers(&idx, &target, desc.as_deref())?;
            let rendered = if common.json {
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                )
            } else {
                format_callers(&out, common.budget_bytes, common.full)
            };
            write_stdout(&rendered)?;
            Ok(())
        }
        Command::Impl { interface, common } => {
            validate_root(&common.root)?;
            let idx = load(&common, ParseMode::Impl)?;
            let out = find_impls(&idx, &interface);
            let rendered = if common.json {
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                )
            } else {
                format_impls(&out, common.budget_bytes, common.full)
            };
            write_stdout(&rendered)?;
            Ok(())
        }
        Command::Sig { class, common } => {
            validate_root(&common.root)?;
            let idx = load(&common, ParseMode::MetadataOnly)?;
            let out = find_sigs(&idx, &class);
            let rendered = if common.json {
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                )
            } else {
                format_sigs(&out, common.budget_bytes, common.full)
            };
            write_stdout(&rendered)?;
            Ok(())
        }
        Command::Annotations { annotation, common } => {
            validate_root(&common.root)?;
            let idx = load(&common, ParseMode::MetadataOnly)?;
            let out = find_annotations(&idx, &annotation);
            let rendered = if common.json {
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                )
            } else {
                format_annotations(&out, common.budget_bytes, common.full)
            };
            write_stdout(&rendered)?;
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    redact::quiet_panics();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(RunError::Io(e)) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(RunError::BadRoot(msg)) => {
            let _ = writeln!(io::stderr(), "cw: error: {msg}");
            ExitCode::from(2)
        }
        Err(RunError::Other(msg)) => {
            let _ = writeln!(io::stderr(), "cw: error: {msg}");
            ExitCode::FAILURE
        }
        Err(RunError::Io(e)) => {
            let _ = writeln!(io::stderr(), "cw: error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::should_skip_jar;
    use std::fs;
    use std::path::Path;
    use std::process::Command as SysCommand;
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("cw-test-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_and_compile(root: &Path, files: &[(&str, &str)]) {
        let mut java_paths = Vec::new();
        for (rel, content) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, content).unwrap();
            java_paths.push(p);
        }
        let out_dir = root.join("classes");
        fs::create_dir_all(&out_dir).unwrap();
        let status = SysCommand::new("javac")
            .arg("-g")
            .arg("-d")
            .arg(&out_dir)
            .args(&java_paths)
            .status()
            .expect("javac must be available to compile test fixture");
        assert!(status.success(), "javac failed on test fixture");
    }

    #[test]
    fn missing_root_returns_bad_root_error() {
        let missing = std::env::temp_dir().join("cw-definitely-does-not-exist-xyz-999999");
        assert!(matches!(validate_root(&missing), Err(RunError::BadRoot(_))));
    }

    #[test]
    fn skips_sources_javadoc_and_gradle_wrapper_jars() {
        assert!(should_skip_jar(Path::new("libs/foo-sources.jar")));
        assert!(should_skip_jar(Path::new("libs/foo-javadoc.jar")));
        assert!(should_skip_jar(Path::new("gradle/wrapper/gradle-wrapper.jar")));
        assert!(!should_skip_jar(Path::new("libs/app.jar")));
    }

    #[test]
    fn parses_overloads_annotations_impls_and_callers_from_real_bytecode() {
        let root = make_temp_dir("full");
        write_and_compile(
            &root,
            &[
                (
                    "src/com/example/Service.java",
                    r#"package com.example;
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.TYPE)
public @interface Service { String value() default ""; }
"#,
                ),
                (
                    "src/com/example/Table.java",
                    r#"package com.example;
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.TYPE)
public @interface Table { String name(); }
"#,
                ),
                (
                    "src/com/example/KafkaListener.java",
                    r#"package com.example;
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.METHOD)
public @interface KafkaListener { String[] topics(); }
"#,
                ),
                (
                    "src/com/example/OrderRepository.java",
                    r#"package com.example;
public interface OrderRepository {
    void save(String id, long amount, String currency);
}
"#,
                ),
                (
                    "src/com/example/AbstractOrderRepository.java",
                    r#"package com.example;
public abstract class AbstractOrderRepository implements OrderRepository {}
"#,
                ),
                (
                    "src/com/example/PostgresOrderRepository.java",
                    r#"package com.example;
@Service("pg-orders")
@Table(name = "orders")
public class PostgresOrderRepository extends AbstractOrderRepository {
    private String tableName = "orders";
    @Override
    public void save(String id, long amount, String currency) {}
    public void save(String id) {}
}
"#,
                ),
                (
                    "src/com/example/OtherService.java",
                    r#"package com.example;
public class OtherService {
    public void save(String id) {}
}
"#,
                ),
                (
                    "src/com/example/OrderController.java",
                    r#"package com.example;
public class OrderController {
    private final PostgresOrderRepository repo = new PostgresOrderRepository();
    private final OtherService other = new OtherService();
    private final OrderRepository iface = repo;

    @KafkaListener(topics = {"orders.refunded.v1", "orders.returned.v1"})
    public void handle(String id) {
        repo.save(id, 42L, "USD");
        repo.save(id);
        other.save(id);
        iface.save(id, 99L, "THB");
    }
}
"#,
                ),
            ],
        );

        let idx = load_workspace(&root, true, ParseMode::Callers { method_name: "save" }).unwrap();
        assert_eq!(idx.parse_errors, 0);
        assert!(idx.classes.len() >= 8);

        // 1. Exact overload caller matching by descriptor
        let callers_3 = find_callers(
            &idx,
            "PostgresOrderRepository.save",
            Some("(Ljava/lang/String;JLjava/lang/String;)V"),
        )
        .unwrap();
        assert_eq!(callers_3.callers.len(), 1);
        assert_eq!(callers_3.callers[0].line, Some(9));
        assert_eq!(callers_3.callers[0].invoke_kind, "invokevirtual");

        // 2. Exact overload caller matching by arity
        let callers_1 = find_callers(&idx, "PostgresOrderRepository.save", Some("1")).unwrap();
        assert_eq!(callers_1.callers.len(), 1);
        assert_eq!(callers_1.callers[0].line, Some(10));

        // 3. Interface call is distinct from concrete class call
        let iface_callers = find_callers(&idx, "OrderRepository.save", None).unwrap();
        assert_eq!(iface_callers.callers.len(), 1);
        assert_eq!(iface_callers.callers[0].line, Some(12));
        assert_eq!(iface_callers.callers[0].invoke_kind, "invokeinterface");

        // 4. Transitive concrete implementations skip abstract base class
        let impls = find_impls(&idx, "OrderRepository");
        assert_eq!(impls.implementations.len(), 1);
        assert_eq!(
            impls.implementations[0].class_name,
            "com.example.PostgresOrderRepository"
        );
        assert!(impls.implementations[0]
            .annotations
            .iter()
            .any(|a| a.contains("pg-orders")));

        // 5. Signatures include both fields and methods with exact JVM descriptors
        let sig = find_sigs(&idx, "PostgresOrderRepository");
        assert_eq!(sig.classes.len(), 1);
        assert!(sig.classes[0]
            .fields
            .iter()
            .any(|f| f.name == "tableName" && f.descriptor == "Ljava/lang/String;"));
        assert!(sig.classes[0]
            .methods
            .iter()
            .any(|m| m.name == "save" && m.descriptor == "(Ljava/lang/String;JLjava/lang/String;)V"));
        assert!(sig.classes[0]
            .methods
            .iter()
            .any(|m| m.name == "save" && m.descriptor == "(Ljava/lang/String;)V"));
        let sig_text = format_sigs(&sig, 4096, false);
        assert!(
            sig_text.contains("tableName : Ljava/lang/String;"),
            "cw sig output missing field:\n{sig_text}"
        );
        assert!(
            sig_text.contains("save(Ljava/lang/String;JLjava/lang/String;)V"),
            "cw sig output missing method:\n{sig_text}"
        );

        // 6. Annotations with constant-folded values (class + method arrays)
        let table_anns = find_annotations(&idx, "Table");
        assert_eq!(table_anns.hits.len(), 1);
        assert!(table_anns.hits[0].annotation.contains("name=\"orders\""));

        let kafka_anns = find_annotations(&idx, "@KafkaListener");
        assert_eq!(kafka_anns.hits.len(), 1);
        assert!(kafka_anns.hits[0].annotation.contains("orders.refunded.v1"));
        assert!(kafka_anns.hits[0].annotation.contains("orders.returned.v1"));
        assert_eq!(kafka_anns.hits[0].target_kind, "method");

        // 7. Fresh right after compile
        assert_eq!(sig.classes[0].staleness, Staleness::Fresh);

        // 8. ParseMode::MetadataOnly skips bytecode calls while keeping impls, annotations, sigs
        let meta_idx = load_workspace(&root, true, ParseMode::MetadataOnly).unwrap();
        assert_eq!(meta_idx.parse_errors, 0);
        for lc in &meta_idx.classes {
            for m in &lc.class.methods {
                assert!(
                    m.calls.is_empty(),
                    "MetadataOnly should skip Code parsing in {}.{}",
                    lc.class.this_class,
                    m.name
                );
            }
        }
        assert_eq!(find_impls(&meta_idx, "OrderRepository").implementations.len(), 1);
        assert_eq!(find_annotations(&meta_idx, "Table").hits.len(), 1);
        assert_eq!(find_sigs(&meta_idx, "PostgresOrderRepository").classes.len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_stale_and_unknown_class_staleness() {
        let root = make_temp_dir("stale");
        write_and_compile(
            &root,
            &[(
                "src/com/example/Widget.java",
                "package com.example;\npublic class Widget { public void run() {} }\n",
            )],
        );

        // Sleep briefly to ensure filesystem mtime advances past .class mtime
        thread::sleep(Duration::from_millis(25));
        let src_path = root.join("src/com/example/Widget.java");
        fs::write(
            &src_path,
            "package com.example;\npublic class Widget { public void run() {} public void extra() {} }\n",
        )
        .unwrap();

        let idx = load_workspace(&root, true, ParseMode::MetadataOnly).unwrap();
        let sig = find_sigs(&idx, "Widget");
        assert_eq!(sig.classes.len(), 1);
        assert_eq!(
            sig.classes[0].staleness,
            Staleness::Stale,
            "expected Widget.class to be flagged stale"
        );

        // Delete source file -> staleness must be Unknown (not falsely Fresh)
        fs::remove_file(&src_path).unwrap();
        let idx_unknown = load_workspace(&root, true, ParseMode::MetadataOnly).unwrap();
        let sig_unknown = find_sigs(&idx_unknown, "Widget");
        assert_eq!(sig_unknown.classes.len(), 1);
        assert_eq!(sig_unknown.classes[0].staleness, Staleness::Unknown);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_classes_from_jar_archive_and_respects_no_jars() {
        let root = make_temp_dir("jar");
        write_and_compile(
            &root,
            &[(
                "src/com/example/JarHello.java",
                "package com.example;\npublic class JarHello { public static void ping(int x) {} }\n",
            )],
        );

        let jar_path = root.join("libs/hello.jar");
        fs::create_dir_all(jar_path.parent().unwrap()).unwrap();
        let status = SysCommand::new("jar")
            .arg("cf")
            .arg(&jar_path)
            .arg("-C")
            .arg(root.join("classes"))
            .arg(".")
            .status()
            .expect("jar tool available");
        assert!(status.success());

        // Remove loose .class files so only the JAR remains
        fs::remove_dir_all(root.join("classes")).unwrap();

        let idx = load_workspace(&root, true, ParseMode::MetadataOnly).unwrap();
        assert_eq!(idx.jar_files_scanned, 1);
        let sig = find_sigs(&idx, "com.example.JarHello");
        assert_eq!(sig.classes.len(), 1);
        assert!(sig.classes[0].location.contains("hello.jar!/"));
        assert_eq!(sig.classes[0].staleness, Staleness::Unknown);
        assert!(sig.classes[0]
            .methods
            .iter()
            .any(|m| m.name == "ping" && m.descriptor == "(I)V"));

        let no_jar_idx = load_workspace(&root, false, ParseMode::MetadataOnly).unwrap();
        assert_eq!(no_jar_idx.jar_files_scanned, 0);
        assert!(no_jar_idx.classes.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn budget_truncates_output_and_full_bypasses_cap() {
        let lines: Vec<String> = (0..100)
            .map(|i| format!("- item_{i:03} com.example.Service.handle(Ljava/lang/String;)V"))
            .collect();
        let truncated = assemble_budgeted("# header", &lines, "none", 300, false);
        assert!(truncated.len() <= 300, "len was {}", truncated.len());
        assert!(truncated.contains("truncated"));

        let full = assemble_budgeted("# header", &lines, "none", 300, true);
        assert!(full.contains("item_099"));
        assert!(!full.contains("truncated"));
    }
}
