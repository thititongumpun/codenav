mod classfile;
mod loader;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::classfile::{format_access_flags, method_arity, simple_class_name, Annotation};
use crate::loader::{load_workspace, LoadedClass, WorkspaceIndex};

#[derive(Parser)]
#[command(
    name = "cw",
    version,
    about = "classwise: zero-JVM pure-Rust bytecode navigator for .class and .jar files"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Find exact compiler-verified callers of a method across bytecode
    Callers {
        /// Target method as ClassName.methodName (simple, dotted FQN, or slashed internal name)
        target: String,
        /// Optional JVM descriptor (e.g. `(Ljava/lang/String;J)V`), param prefix, or integer arity
        #[arg(long)]
        desc: Option<String>,
        /// Root directory to scan for .class and .jar files
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// Find all concrete classes implementing an interface (including transitive hierarchy)
    Impl {
        /// Interface name (simple, dotted FQN, or slashed internal name)
        interface: String,
        /// Root directory to scan for .class and .jar files
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// Print exact class and method signatures and annotations
    Sig {
        /// Class name (simple, dotted FQN, or slashed internal name)
        class: String,
        /// Root directory to scan for .class and .jar files
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// List all classes, methods, and fields carrying an annotation with constant-folded values
    Annotations {
        /// Annotation name (e.g. Table, @Table, javax.persistence.Table)
        annotation: String,
        /// Root directory to scan for .class and .jar files
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
}

fn normalize_class_query(q: &str) -> String {
    q.trim().trim_start_matches('@').replace('.', "/")
}

fn class_matches(internal_name: &str, query: &str) -> bool {
    let q = normalize_class_query(query);
    if q.contains('/') {
        internal_name == q
    } else {
        simple_class_name(internal_name) == q
    }
}

fn annotation_matches(ann: &Annotation, query: &str) -> bool {
    let q = query.trim().trim_start_matches('@').replace('/', ".");
    if q.contains('.') {
        ann.type_name == q
    } else {
        ann.simple_name() == q
    }
}

fn desc_matches(actual_desc: &str, filter: Option<&str>) -> bool {
    let f = match filter {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => return true,
    };
    if let Ok(arity) = f.parse::<usize>() {
        return method_arity(actual_desc) == arity;
    }
    if f.ends_with(')') {
        actual_desc.starts_with(f)
    } else {
        actual_desc == f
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
    stale: bool,
}

#[derive(Serialize)]
struct CallersOutput {
    target: String,
    desc_filter: Option<String>,
    scan_ms: u64,
    classes_loaded: usize,
    stale_classes: usize,
    callers: Vec<CallerHit>,
}

fn find_callers(idx: &WorkspaceIndex, target: &str, desc: Option<&str>) -> Result<CallersOutput, String> {
    let (class_q, method_q) = target
        .rsplit_once('.')
        .ok_or_else(|| format!("expected `ClassName.methodName`, got `{target}`"))?;

    let mut callers = Vec::new();
    let mut stale_classes = 0usize;

    for lc in &idx.classes {
        if lc.stale {
            stale_classes += 1;
        }
        let sf = lc.source_path.clone().or_else(|| lc.class.source_file.clone());
        for m in &lc.class.methods {
            for call in &m.calls {
                if class_matches(&call.owner, class_q)
                    && call.name == method_q
                    && desc_matches(&call.descriptor, desc)
                {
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
                        stale: lc.stale,
                    });
                }
            }
        }
    }

    callers.sort_by(|a, b| {
        a.caller_class
            .cmp(&b.caller_class)
            .then_with(|| a.caller_method.cmp(&b.caller_method))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.pc.cmp(&b.pc))
    });

    Ok(CallersOutput {
        target: target.to_string(),
        desc_filter: desc.map(ToString::to_string),
        scan_ms: idx.scan_ms,
        classes_loaded: idx.classes.len(),
        stale_classes,
        callers,
    })
}

#[derive(Serialize)]
struct ImplHit {
    class_name: String,
    super_class: Option<String>,
    annotations: Vec<String>,
    location: String,
    source_path: Option<String>,
    stale: bool,
}

#[derive(Serialize)]
struct ImplOutput {
    interface: String,
    scan_ms: u64,
    classes_loaded: usize,
    implementations: Vec<ImplHit>,
}

fn implements_transitive(
    lc: &LoadedClass,
    iface_query: &str,
    by_name: &HashMap<&str, &LoadedClass>,
    memo: &mut HashMap<String, bool>,
    visiting: &mut HashSet<String>,
) -> bool {
    let key = lc.class.this_class.clone();
    if let Some(&cached) = memo.get(&key) {
        return cached;
    }
    if !visiting.insert(key.clone()) {
        return false;
    }

    let mut found = lc.class.interfaces.iter().any(|i| class_matches(i, iface_query));
    if !found {
        for i in &lc.class.interfaces {
            if let Some(super_if) = by_name.get(i.as_str()) {
                if implements_transitive(super_if, iface_query, by_name, memo, visiting) {
                    found = true;
                    break;
                }
            }
        }
    }
    if !found {
        if let Some(sc) = &lc.class.super_class {
            if let Some(super_lc) = by_name.get(sc.as_str()) {
                if implements_transitive(super_lc, iface_query, by_name, memo, visiting) {
                    found = true;
                }
            }
        }
    }

    visiting.remove(&key);
    memo.insert(key, found);
    found
}

fn find_impls(idx: &WorkspaceIndex, iface_query: &str) -> ImplOutput {
    let by_name: HashMap<&str, &LoadedClass> = idx
        .classes
        .iter()
        .map(|lc| (lc.class.this_class.as_str(), lc))
        .collect();
    let mut memo = HashMap::new();
    let mut visiting = HashSet::new();
    let mut implementations = Vec::new();

    for lc in &idx.classes {
        if lc.class.is_interface() || lc.class.is_abstract() {
            continue;
        }
        if implements_transitive(lc, iface_query, &by_name, &mut memo, &mut visiting) {
            implementations.push(ImplHit {
                class_name: lc.class.dotted_name(),
                super_class: lc.class.super_class.as_ref().map(|s| s.replace('/', ".")),
                annotations: lc.class.annotations.iter().map(ToString::to_string).collect(),
                location: lc.location.clone(),
                source_path: lc.source_path.clone(),
                stale: lc.stale,
            });
        }
    }

    ImplOutput {
        interface: iface_query.to_string(),
        scan_ms: idx.scan_ms,
        classes_loaded: idx.classes.len(),
        implementations,
    }
}

#[derive(Serialize)]
struct MethodSig {
    flags: String,
    name: String,
    descriptor: String,
    annotations: Vec<String>,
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
    stale: bool,
    annotations: Vec<String>,
    fields: Vec<FieldSig>,
    methods: Vec<MethodSig>,
}

#[derive(Serialize)]
struct SigOutput {
    query: String,
    scan_ms: u64,
    classes: Vec<ClassSig>,
}

fn find_sigs(idx: &WorkspaceIndex, query: &str) -> SigOutput {
    let classes = idx
        .classes
        .iter()
        .filter(|lc| class_matches(&lc.class.this_class, query))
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
            stale: lc.stale,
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
                    flags: format_access_flags(m.access_flags),
                    name: m.name.clone(),
                    descriptor: m.descriptor.clone(),
                    annotations: m.annotations.iter().map(ToString::to_string).collect(),
                })
                .collect(),
        })
        .collect();

    SigOutput {
        query: query.to_string(),
        scan_ms: idx.scan_ms,
        classes,
    }
}

#[derive(Serialize)]
struct AnnotationHit {
    target_kind: String,
    class_name: String,
    member: Option<String>,
    annotation: String,
    values: Vec<(String, String)>,
    location: String,
    stale: bool,
}

#[derive(Serialize)]
struct AnnotationsOutput {
    query: String,
    scan_ms: u64,
    classes_loaded: usize,
    hits: Vec<AnnotationHit>,
}

fn find_annotations(idx: &WorkspaceIndex, query: &str) -> AnnotationsOutput {
    let mut hits = Vec::new();

    for lc in &idx.classes {
        let cname = lc.class.dotted_name();
        for ann in &lc.class.annotations {
            if annotation_matches(ann, query) {
                hits.push(AnnotationHit {
                    target_kind: "class".to_string(),
                    class_name: cname.clone(),
                    member: None,
                    annotation: ann.to_string(),
                    values: ann
                        .values
                        .iter()
                        .map(|(k, v)| (k.clone(), v.to_string()))
                        .collect(),
                    location: lc.location.clone(),
                    stale: lc.stale,
                });
            }
        }
        for f in &lc.class.fields {
            for ann in &f.annotations {
                if annotation_matches(ann, query) {
                    hits.push(AnnotationHit {
                        target_kind: "field".to_string(),
                        class_name: cname.clone(),
                        member: Some(format!("{} : {}", f.name, f.descriptor)),
                        annotation: ann.to_string(),
                        values: ann
                            .values
                            .iter()
                            .map(|(k, v)| (k.clone(), v.to_string()))
                            .collect(),
                        location: lc.location.clone(),
                        stale: lc.stale,
                    });
                }
            }
        }
        for m in &lc.class.methods {
            for ann in &m.annotations {
                if annotation_matches(ann, query) {
                    hits.push(AnnotationHit {
                        target_kind: "method".to_string(),
                        class_name: cname.clone(),
                        member: Some(format!("{}{}", m.name, m.descriptor)),
                        annotation: ann.to_string(),
                        values: ann
                            .values
                            .iter()
                            .map(|(k, v)| (k.clone(), v.to_string()))
                            .collect(),
                        location: lc.location.clone(),
                        stale: lc.stale,
                    });
                }
            }
        }
    }

    AnnotationsOutput {
        query: query.to_string(),
        scan_ms: idx.scan_ms,
        classes_loaded: idx.classes.len(),
        hits,
    }
}

fn print_callers(out: &CallersOutput) {
    println!(
        "# Callers of `{}`{} ({} hit(s), {} classes, {}ms)",
        out.target,
        out.desc_filter
            .as_deref()
            .map(|d| format!(" desc={d}"))
            .unwrap_or_default(),
        out.callers.len(),
        out.classes_loaded,
        out.scan_ms
    );
    for c in &out.callers {
        let loc = match (&c.source_file, c.line) {
            (Some(sf), Some(ln)) => format!("{sf}:{ln}"),
            (Some(sf), None) => format!("{sf}:?"),
            (None, Some(ln)) => format!("{}:{ln}", c.location),
            (None, None) => c.location.clone(),
        };
        let stale_tag = if c.stale { " [STALE]" } else { "" };
        println!(
            "- `{loc}`{stale_tag} `{}.{}{}` -> `{}` `{}.{}{}` (pc={})",
            c.caller_class,
            c.caller_method,
            c.caller_desc,
            c.invoke_kind,
            c.target_owner,
            c.target_method,
            c.target_desc,
            c.pc
        );
    }
    if out.callers.is_empty() {
        println!("No bytecode callers found.");
    }
}

fn print_impls(out: &ImplOutput) {
    println!(
        "# Implementations of `{}` ({} class(es), {} loaded, {}ms)",
        out.interface,
        out.implementations.len(),
        out.classes_loaded,
        out.scan_ms
    );
    for h in &out.implementations {
        let stale_tag = if h.stale { " [STALE]" } else { "" };
        let anns = if h.annotations.is_empty() {
            String::new()
        } else {
            format!(" {}", h.annotations.join(" "))
        };
        println!("- `{}`{anns}{stale_tag} ({})", h.class_name, h.location);
    }
    if out.implementations.is_empty() {
        println!("No concrete implementations found.");
    }
}

fn print_sigs(out: &SigOutput) {
    if out.classes.is_empty() {
        println!("Class `{}` not found ({}ms).", out.query, out.scan_ms);
        return;
    }
    for c in &out.classes {
        let stale_tag = if c.stale { " [STALE]" } else { "" };
        for ann in &c.annotations {
            println!("{ann}");
        }
        let mut header = format!(
            "{} `{}`",
            if c.flags.is_empty() { "class" } else { &c.flags },
            c.class_name
        );
        if let Some(sc) = &c.super_class {
            if sc != "java.lang.Object" {
                header.push_str(&format!(" extends {sc}"));
            }
        }
        if !c.interfaces.is_empty() {
            header.push_str(&format!(" implements {}", c.interfaces.join(", ")));
        }
        println!("{header}{stale_tag} ({})", c.location);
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
            println!("  {ann_prefix}{flags}{}{}", m.name, m.descriptor);
        }
    }
}

fn print_annotations(out: &AnnotationsOutput) {
    println!(
        "# Annotations matching `{}` ({} hit(s), {} classes, {}ms)",
        out.query,
        out.hits.len(),
        out.classes_loaded,
        out.scan_ms
    );
    for h in &out.hits {
        let stale_tag = if h.stale { " [STALE]" } else { "" };
        match &h.member {
            Some(m) => println!(
                "- [{}] `{}.{}` -> `{}`{stale_tag} ({})",
                h.target_kind, h.class_name, m, h.annotation, h.location
            ),
            None => println!(
                "- [{}] `{}` -> `{}`{stale_tag} ({})",
                h.target_kind, h.class_name, h.annotation, h.location
            ),
        }
    }
    if out.hits.is_empty() {
        println!("No matching annotations found.");
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    match cli.command {
        Command::Callers {
            target,
            desc,
            root,
            json,
        } => {
            let idx = load_workspace(&root)?;
            let out = find_callers(&idx, &target, desc.as_deref())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                print_callers(&out);
            }
            Ok(())
        }
        Command::Impl {
            interface,
            root,
            json,
        } => {
            let idx = load_workspace(&root)?;
            let out = find_impls(&idx, &interface);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                print_impls(&out);
            }
            Ok(())
        }
        Command::Sig { class, root, json } => {
            let idx = load_workspace(&root)?;
            let out = find_sigs(&idx, &class);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                print_sigs(&out);
            }
            Ok(())
        }
        Command::Annotations {
            annotation,
            root,
            json,
        } => {
            let idx = load_workspace(&root)?;
            let out = find_annotations(&idx, &annotation);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
                );
            } else {
                print_annotations(&out);
            }
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("cw: error: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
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

    fn write_and_compile(root: &PathBuf, files: &[(&str, &str)]) {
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

        let idx = load_workspace(&root).unwrap();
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

        // 5. Signatures include exact JVM descriptors
        let sig = find_sigs(&idx, "PostgresOrderRepository");
        assert_eq!(sig.classes.len(), 1);
        assert!(sig.classes[0]
            .methods
            .iter()
            .any(|m| m.name == "save" && m.descriptor == "(Ljava/lang/String;JLjava/lang/String;)V"));
        assert!(sig.classes[0]
            .methods
            .iter()
            .any(|m| m.name == "save" && m.descriptor == "(Ljava/lang/String;)V"));

        // 6. Annotations with constant-folded values (class + method arrays)
        let table_anns = find_annotations(&idx, "Table");
        assert_eq!(table_anns.hits.len(), 1);
        assert!(table_anns.hits[0].annotation.contains("name=\"orders\""));

        let kafka_anns = find_annotations(&idx, "@KafkaListener");
        assert_eq!(kafka_anns.hits.len(), 1);
        assert!(kafka_anns.hits[0].annotation.contains("orders.refunded.v1"));
        assert!(kafka_anns.hits[0].annotation.contains("orders.returned.v1"));
        assert_eq!(kafka_anns.hits[0].target_kind, "method");

        // 7. Not stale right after compile
        assert!(!sig.classes[0].stale);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_stale_class_when_source_is_newer() {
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

        let idx = load_workspace(&root).unwrap();
        let sig = find_sigs(&idx, "Widget");
        assert_eq!(sig.classes.len(), 1);
        assert!(sig.classes[0].stale, "expected Widget.class to be flagged stale");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_classes_from_jar_archive() {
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

        let idx = load_workspace(&root).unwrap();
        assert_eq!(idx.jar_files_scanned, 1);
        let sig = find_sigs(&idx, "com.example.JarHello");
        assert_eq!(sig.classes.len(), 1);
        assert!(sig.classes[0].location.contains("hello.jar!/"));
        assert!(sig.classes[0]
            .methods
            .iter()
            .any(|m| m.name == "ping" && m.descriptor == "(I)V"));

        let _ = fs::remove_dir_all(&root);
    }
}
