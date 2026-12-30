use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn missing_root_exits_with_code_2() {
    let missing = std::env::temp_dir().join("cw-definitely-does-not-exist-xyz-999999");
    let output = Command::new(env!("CARGO_BIN_EXE_cw"))
        .args(["sig", "Foo", "--root"])
        .arg(&missing)
        .output()
        .expect("cw binary must execute");

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not exist"),
        "expected missing root error in stderr, got: {stderr}"
    );
}

#[test]
fn help_mentions_bytecode_and_invokedynamic_limitation() {
    let output = Command::new(env!("CARGO_BIN_EXE_cw"))
        .arg("--help")
        .output()
        .expect("cw binary must execute");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(".class"));
    assert!(stdout.contains("RuntimeVisibleAnnotations"));
    assert!(stdout.contains("invokedynamic"));
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("cw-cli-{label}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `sources` under `src/` and compiles them into `out/`.
fn compile(dir: &Path, sources: &[(&str, &str)]) {
    let mut javac = Command::new("javac");
    javac.args(["-g", "-d"]).arg(dir.join("out"));
    for (rel, text) in sources {
        let path = dir.join("src").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        javac.arg(path);
    }
    assert!(javac.status().expect("javac must be available").success());
}

fn jar(file: &Path, content_dir: &Path) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let status = Command::new("jar")
        .arg("cf")
        .arg(file)
        .arg("-C")
        .arg(content_dir)
        .arg(".")
        .status()
        .expect("jar must be available");
    assert!(status.success());
}

fn cw(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_cw"))
        .args(args)
        .arg("--root")
        .arg(root)
        .output()
        .expect("cw binary must execute");
    assert!(output.status.success(), "cw {args:?} failed");
    String::from_utf8(output.stdout).unwrap()
}

fn cw_json(root: &Path, args: &[&str]) -> serde_json::Value {
    let mut all = args.to_vec();
    all.push("--json");
    serde_json::from_str(&cw(root, &all)).unwrap()
}

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

#[test]
fn callers_through_subclasses_reach_the_declaring_type() {
    let dir = temp_dir("inherited");
    compile(
        &dir,
        &[
            ("p/Base.java", "package p; public class Base { public void save(String s){} public static void util(){} }"),
            ("p/Child.java", "package p; public class Child extends Base {}"),
            ("p/Override.java", "package p; public class Override extends Base { public void save(String s){} }"),
            ("p/Greeter.java", "package p; public interface Greeter { default void hi(){} }"),
            ("p/Loud.java", "package p; public interface Loud extends Greeter { default void hi(){} }"),
            ("p/GreeterImpl.java", "package p; public class GreeterImpl implements Greeter {}"),
            ("p/Both.java", "package p; public class Both implements Greeter, Loud {}"),
            ("p/Use.java", "package p; public class Use {\n void viaChild(){ new Child().save(\"x\"); }\n void viaOverride(){ new Override().save(\"x\"); }\n void viaStatic(){ Child.util(); }\n void viaDefault(){ new GreeterImpl().hi(); }\n void viaBoth(){ new Both().hi(); }\n}"),
        ],
    );

    let save = cw(&dir, &["callers", "Base.save"]);
    assert!(save.contains("(1 hit(s)"), "{save}");
    assert!(save.contains("p.Use.viaChild()V") && save.contains("p.Child.save("), "{save}");
    assert!(cw(&dir, &["callers", "Base.util"]).contains("p.Use.viaStatic()V"));
    // Both.hi() resolves to Loud.hi, the more specific default.
    let hi = cw(&dir, &["callers", "Greeter.hi"]);
    assert!(hi.contains("viaDefault") && !hi.contains("viaBoth"), "{hi}");
    assert!(cw(&dir, &["callers", "Loud.hi"]).contains("viaBoth"));
    assert!(cw(&dir, &["callers", "Child.save"]).contains("(1 hit(s)"));
    // Constructors are not inherited.
    let init = cw(&dir, &["callers", "Base.<init>"]);
    assert!(!init.contains("p.Use."), "{init}");
    // The call on Override runs Override's own method: no hit, but worth a note.
    assert_eq!(count(&save, "note:"), 1, "{save}");
    assert!(save.contains("own version: p.Override"), "{save}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unloaded_supertypes_are_reported_instead_of_a_plain_none() {
    let dir = temp_dir("unloaded");
    compile(
        &dir,
        &[
            ("p/Feed.java", "package p; public class Feed extends java.io.InputStream { public int read(){ return -1; } }"),
            ("p/Orders.java", "package p; public interface Orders {}"),
            ("p/SqlOrders.java", "package p; public class SqlOrders extends Exception implements Orders {}"),
            ("p/Use.java", "package p; public class Use { void run() throws Exception { new Feed().close(); } }"),
        ],
    );

    let closeable = cw(&dir, &["impl", "Closeable"]);
    assert!(closeable.contains("note:") && closeable.contains("java.io.InputStream"), "{closeable}");
    assert!(!closeable.contains("No concrete implementations found."), "{closeable}");
    let json = cw_json(&dir, &["impl", "Closeable"]);
    assert!(json["notes"].to_string().contains("java.io.InputStream"));

    // A JDK supertype cannot implement an interface that is compiled in the root.
    let orders = cw(&dir, &["impl", "Orders"]);
    assert!(orders.contains("p.SqlOrders") && !orders.contains("note:"), "{orders}");

    let close = cw(&dir, &["callers", "Closeable.close"]);
    assert!(close.contains("note:") && close.contains("p.Feed"), "{close}");
    // Feed directly extends InputStream, so this one is certain.
    assert!(cw(&dir, &["callers", "InputStream.close"]).contains("p.Use.run()V"));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn nested_classes_match_java_spelling() {
    let dir = temp_dir("nested");
    compile(
        &dir,
        &[
            ("p/Outer.java", "package p; public class Outer {\n public interface Visitor { void visit(); }\n public static class Builder { public void build(){} }\n static class V implements Visitor { public void visit(){} }\n}"),
            ("p/Use.java", "package p; public class Use { void run(){ new Outer.Builder().build(); } }"),
        ],
    );

    for target in [
        "Outer.Builder.build",
        "p.Outer.Builder.build",
        "p/Outer$Builder.build",
        "Outer$Builder.build",
        "Builder.build",
        "p.Outer$Builder#build",
        "Outer.Builder#build",
    ] {
        let out = cw(&dir, &["callers", target]);
        assert!(out.contains("p.Use.run()V"), "{target}: {out}");
    }
    for name in ["Outer.Visitor", "p.Outer.Visitor", "Visitor", "p.Outer$Visitor"] {
        let out = cw(&dir, &["impl", name]);
        assert!(out.contains("p.Outer$V`"), "{name}: {out}");
    }
    assert!(cw(&dir, &["sig", "Outer.Builder"]).contains("build()V"));
    // The outer class alone still means only the outer class.
    assert_eq!(cw_json(&dir, &["sig", "p.Outer"])["classes"].as_array().unwrap().len(), 1);
    assert!(cw(&dir, &["sig", "x.Outer.Builder"]).contains("not found"));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_names_are_not_answered_with_none() {
    let dir = temp_dir("unknown");
    compile(
        &dir,
        &[
            ("p/Base.java", "package p; public class Base { public void save(){} void unused(){} }"),
            ("p/Lonely.java", "package p; public interface Lonely {}"),
            ("p/Use.java", "package p; public class Use { void run(){ new Base().save(); } }"),
        ],
    );

    let class = cw(&dir, &["callers", "Nope.save"]);
    assert!(class.contains("`Nope` is not in the loaded classes"), "{class}");
    assert!(!class.contains("No bytecode callers found."), "{class}");
    let method = cw(&dir, &["callers", "Base.savee"]);
    assert!(method.contains("p.Base has no method `savee`"), "{method}");
    let iface = cw(&dir, &["impl", "Nope"]);
    assert!(iface.contains("`Nope` is not in the loaded classes"), "{iface}");
    let not_iface = cw(&dir, &["impl", "Base"]);
    assert!(not_iface.contains("not an interface"), "{not_iface}");

    // Real names with no hits keep the plain answer.
    let unused = cw(&dir, &["callers", "Base.unused"]);
    assert!(unused.contains("No bytecode callers found.") && !unused.contains("note:"), "{unused}");
    let lonely = cw(&dir, &["impl", "Lonely"]);
    assert!(lonely.contains("No concrete implementations found.") && !lonely.contains("note:"), "{lonely}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn desc_accepts_a_parameter_prefix_and_reports_other_overloads() {
    let dir = temp_dir("desc");
    compile(
        &dir,
        &[
            ("p/Repo.java", "package p; public class Repo { public void save(String s, int n){} public void save(int n){} }"),
            ("p/Use.java", "package p; public class Use { void run(){ new Repo().save(\"x\", 1); new Repo().save(1); } }"),
        ],
    );

    let hits = |desc: &str| {
        cw_json(&dir, &["callers", "Repo.save", "--desc", desc])["callers"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(hits("(Ljava/lang/String;"), 1);
    assert_eq!(hits("(Ljava/lang/String;I)"), 1);
    assert_eq!(hits("(Ljava/lang/String;I)V"), 1);
    assert_eq!(hits("(I)V"), 1);
    assert_eq!(hits("1"), 1);
    assert_eq!(hits("(J"), 0);
    let none = cw(&dir, &["callers", "Repo.save", "--desc", "(J"]);
    assert!(none.contains("note:") && none.contains("(I)V"), "{none}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repeated_annotations_are_found_inside_their_container() {
    let dir = temp_dir("repeat");
    compile(
        &dir,
        &[
            ("p/Sched.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) @Repeatable(Scheds.class) public @interface Sched { String cron(); }"),
            ("p/Scheds.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Scheds { Sched[] value(); }"),
            ("p/Job.java", "package p; public class Job {\n @Sched(cron=\"a\") @Sched(cron=\"b\") public void twice() {}\n @Sched(cron=\"c\") public void once() {}\n}"),
        ],
    );

    let json = cw_json(&dir, &["annotations", "Sched"]);
    let hits = json["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3, "{json}");
    assert_eq!(hits.iter().filter(|h| h["container"] == "p.Scheds").count(), 2);
    let text = cw(&dir, &["annotations", "Sched"]);
    assert!(text.contains("`@Sched(cron=\"a\")` in @Scheds"), "{text}");
    assert_eq!(cw_json(&dir, &["annotations", "Scheds"])["hits"].as_array().unwrap().len(), 1);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn same_named_classes_are_judged_separately() {
    let dir = temp_dir("twins");
    let (a, b) = (dir.join("a"), dir.join("b"));
    compile(&a, &[("r/Main.java", "package r; public class Main implements Runnable { public void run(){} }"), ("r/Sub.java", "package r; public class Sub extends Main {}")]);
    compile(&b, &[("r/Main.java", "package r; public class Main { void x(){} }"), ("r/Sub.java", "package r; public class Sub extends Main {}")]);
    let (d1, d2) = (dir.join("d1"), dir.join("d2"));
    jar(&d1.join("other.jar"), &a.join("out"));
    jar(&d2.join("other.jar"), &b.join("out"));
    fs::rename(b.join("out"), d1.join("classes")).unwrap();
    fs::rename(a.join("out"), d2.join("classes")).unwrap();

    for (root, prefix) in [(&d1, "other.jar!/"), (&d2, "classes/")] {
        let json = cw_json(root, &["impl", "Runnable"]);
        let hits = json["implementations"].as_array().unwrap();
        assert_eq!(hits.len(), 2, "{json}");
        assert!(hits.iter().all(|h| h["location"].as_str().unwrap().starts_with(prefix)), "{json}");
    }

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn war_files_are_read_and_nested_jars_are_reported() {
    let dir = temp_dir("fatjar");
    compile(
        &dir,
        &[
            ("p/Lib.java", "package p; public class Lib { public static void ping(){} }"),
            ("p/App.java", "package p; public class App { void run(){ Lib.ping(); } }"),
        ],
    );
    jar(&dir.join("war/app.war"), &dir.join("out"));
    let fat = dir.join("fat");
    fs::create_dir_all(fat.join("BOOT-INF/classes/p")).unwrap();
    fs::rename(dir.join("out/p/App.class"), fat.join("BOOT-INF/classes/p/App.class")).unwrap();
    jar(&fat.join("BOOT-INF/lib/lib.jar"), &dir.join("out"));
    jar(&dir.join("boot/app.jar"), &fat);

    let war = cw(&dir.join("war"), &["callers", "Lib.ping"]);
    assert!(war.contains("p.App.run()V") && !war.contains("note:"), "{war}");
    let boot = dir.join("boot");
    for args in [["callers", "Lib.ping"], ["impl", "Runnable"], ["sig", "p.Lib"], ["annotations", "Sched"]] {
        let text = cw(&boot, &args);
        assert!(text.contains("1 nested jar") && text.contains("app.jar!/BOOT-INF/lib/lib.jar"), "{text}");
        assert!(cw_json(&boot, &args)["notes"].to_string().contains("nested jar"));
    }
    assert!(!cw(&boot, &["callers", "Lib.ping", "--no-jars"]).contains("nested"));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn multi_release_copies_give_one_hit() {
    let dir = temp_dir("multirelease");
    let (base, newer) = (dir.join("base"), dir.join("newer"));
    let ann = ("p/Tag.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Tag {}");
    let repo = ("p/Repo.java", "package p; public class Repo { static void save(){} static void old(){} }");
    compile(&base, &[ann, repo, ("p/Use.java", "package p; @Tag public class Use implements Runnable { public void run(){ Repo.save(); Repo.old(); } }")]);
    compile(&newer, &[ann, repo, ("p/Use.java", "package p; @Tag public class Use implements Runnable {\n\n public void run(){ Repo.save(); } }")]);
    let versioned = base.join("out/META-INF/versions/9/p");
    fs::create_dir_all(&versioned).unwrap();
    fs::rename(newer.join("out/p/Use.class"), versioned.join("Use.class")).unwrap();
    let root = dir.join("lib");
    jar(&root.join("orders.jar"), &base.join("out"));

    let save = cw(&root, &["callers", "Repo.save"]);
    assert!(save.contains("(1 hit(s)") && save.contains("Use.java:3"), "{save}");
    // A call that only the base copy makes must not disappear.
    assert!(cw(&root, &["callers", "Repo.old"]).contains("(1 hit(s)"));
    assert!(cw(&root, &["impl", "Runnable"]).contains("(1 class(es)"));
    assert!(cw(&root, &["annotations", "Tag"]).contains("(1 hit(s)"));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn source_file_must_belong_to_the_same_package() {
    let dir = temp_dir("source");
    compile(
        &dir,
        &[
            ("x/Config.java", "package x; public class Config { void a(){ Runtime.getRuntime(); } }"),
            ("flat/Settings.java", "/* orders */\npackage x.deep; public class Settings { void a(){ Runtime.getRuntime(); } }"),
            ("Root.java", "public class Root { void a(){ Runtime.getRuntime(); } }"),
        ],
    );
    fs::create_dir_all(dir.join("src/y")).unwrap();
    fs::rename(dir.join("src/x/Config.java"), dir.join("src/y/Config.java")).unwrap();
    fs::write(dir.join("src/y/Config.java"), "package y; class Config {}").unwrap();
    fs::rename(dir.join("src/Root.java"), dir.join("src/y/Root.java")).unwrap();
    fs::write(dir.join("src/y/Root.java"), "package y; class Root {}").unwrap();

    let json = cw_json(&dir, &["callers", "Runtime.getRuntime"]);
    let by_class = |name: &str| {
        json["callers"].as_array().unwrap().iter().find(|c| c["caller_class"] == name).unwrap().clone()
    };
    assert_eq!(by_class("x.Config")["source_file"], "Config.java");
    assert_eq!(by_class("x.Config")["staleness"], "unknown");
    assert_eq!(by_class("Root")["source_file"], "Root.java");
    // A source outside its package folder still matches by its package line.
    assert_eq!(by_class("x.deep.Settings")["source_file"], "src/flat/Settings.java");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn source_file_comes_from_the_same_module() {
    let dir = temp_dir("modules");
    for module in ["orders", "users", "invoices"] {
        compile(&dir.join(module), &[("r/Main.java", "package r; public class Main {}")]);
    }
    let json = cw_json(&dir, &["sig", "r.Main"]);
    for class in json["classes"].as_array().unwrap() {
        let module = class["location"].as_str().unwrap().split('/').next().unwrap();
        assert_eq!(class["source_path"], format!("{module}/src/r/Main.java"));
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn sig_marks_compiler_generated_bridge_methods() {
    let dir = temp_dir("bridge");
    compile(&dir, &[("p/Id.java", "package p; public class Id implements Comparable<Id> { public int compareTo(Id o){ return 0; } }")]);
    let sig = cw(&dir, &["sig", "Id"]);
    assert!(sig.contains("public synthetic bridge compareTo(Ljava/lang/Object;)I"), "{sig}");
    assert!(sig.contains("  public compareTo(Lp/Id;)I"), "{sig}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn caveats_survive_truncation() {
    let dir = temp_dir("budget");
    let calls: String = (0..200).map(|i| format!(" void run{i}(Feed f) throws Exception {{ f.close(); Repo.close(); }}\n")).collect();
    compile(
        &dir,
        &[
            ("p/Feed.java", "package p; public class Feed extends java.io.InputStream { public int read(){ return -1; } }"),
            ("p/Repo.java", "package p; public class Repo { static void close(){} }"),
            ("p/Use.java", &format!("package p; public class Use {{\n{calls}}}")),
        ],
    );
    fs::create_dir_all(dir.join("node_modules/x")).unwrap();
    let text = cw(&dir, &["callers", "Repo.close"]);
    assert!(text.len() <= 4096, "{}", text.len());
    assert!(text.contains("truncated (") && text.contains("node_modules"), "{text}");
    assert_eq!(count(&text, "note:"), 1, "{text}");
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinks_that_may_hold_classes_are_reported() {
    let dir = temp_dir("symlink");
    compile(&dir, &[("p/Repo.java", "package p; public class Repo { static void save(){} }")]);
    let root = dir.join("root");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(dir.join("out"), root.join("bin")).unwrap();
    let text = cw(&root, &["sig", "Repo"]);
    assert!(text.contains("symlink") && text.contains("(bin)") && !text.contains("not built yet?"), "{text}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn jars_past_the_read_limit_are_reported() {
    let dir = temp_dir("limit");
    let big = dir.join("big");
    fs::create_dir_all(&big).unwrap();
    for i in 0..9 {
        fs::File::create(big.join(format!("Blob{i}.class")))
            .and_then(|f| f.set_len(15 * 1024 * 1024))
            .unwrap();
    }
    jar(&dir.join("root/blobs.jar"), &big);
    let text = cw(&dir.join("root"), &["impl", "Runnable"]);
    assert!(text.contains("128 MB") && text.contains("(blobs.jar)"), "{text}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn calls_through_a_supertype_are_mentioned_for_an_overriding_method() {
    let dir = temp_dir("dispatch");
    compile(
        &dir,
        &[
            ("p/Orders.java", "package p; public interface Orders { void save(String id); }"),
            ("p/SqlOrders.java", "package p; public class SqlOrders implements Orders { SqlOrders(){ super(); } public void save(String id){} public void drop(){} }"),
            ("p/Other.java", "package p; public class Other { void save(String id){} }"),
            ("p/Use.java", "package p; public class Use { void run(Orders o, Other x){ o.save(\"1\"); x.save(\"1\"); } }"),
        ],
    );
    let sql = cw(&dir, &["callers", "SqlOrders.save"]);
    assert!(sql.contains("(0 hit(s)") && !sql.contains("No bytecode callers found."), "{sql}");
    assert!(sql.contains("note: 1 `save` call(s)") && sql.contains("p.Orders"), "{sql}");
    assert_eq!(cw_json(&dir, &["callers", "Orders.save"])["callers"].as_array().unwrap().len(), 1);
    for unrelated in ["SqlOrders.drop", "SqlOrders.<init>"] {
        let text = cw(&dir, &["callers", unrelated]);
        assert!(text.contains("No bytecode callers found.") && !text.contains("note:"), "{text}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_supertype_without_the_overload_is_not_the_target() {
    let dir = temp_dir("overload");
    compile(
        &dir,
        &[(
            "F.java",
            "interface I { default void m(){} } class B { void m(int x){} } class A extends B implements I {}\n\
             interface P { void n(int x); } interface Q { void n(); } interface K extends P, Q {}\n\
             class Use { void u(A a, K k){ a.m(); k.n(); a.m(1); k.n(1); } }",
        )],
    );
    for (target, desc) in [("B.m", "m(I)V"), ("P.n", "n(I)V"), ("I.m", "m()V"), ("Q.n", "n()V")] {
        let out = cw(&dir, &["callers", target]);
        assert!(out.contains("(1 hit(s)") && out.contains(desc), "{target}: {out}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_class_with_exactly_that_name_comes_before_nested_ones() {
    let dir = temp_dir("exact");
    let nested: String = (0..60)
        .map(|i| format!(" static class R{i} {{ static class Config implements Plug {{ static void load(){{}} public void go(){{}} }} void x(){{ Config.load(); }} }}\n"))
        .collect();
    compile(
        &dir,
        &[
            ("a/Plug.java", "package a; public interface Plug { void go(); }"),
            ("a/S.java", &format!("package a; public class S {{\n{nested}}}")),
            ("z/Config.java", "package z; public class Config { public static void load(){} }"),
            ("z/Main.java", "package z; public class Main { void m(){ Config.load(); } }"),
        ],
    );
    let callers = cw(&dir, &["callers", "Config.load"]);
    assert!(callers.contains("truncated") && callers.contains("z.Main.m()V"), "{callers}");
    assert!(callers.contains("matches 61 classes: z.Config, "), "{callers}");
    let sig = cw(&dir, &["sig", "Config"]);
    assert!(sig.contains("`z.Config`") && sig.contains("matches 61 classes"), "{sig}");
    assert!(sig.len() <= 4096);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn lambdas_references_and_overrides_are_named_in_notes() {
    let dir = temp_dir("lambda");
    compile(
        &dir,
        &[
            ("Fn.java", "interface Fn { int f(int x); }"),
            ("Repo.java", "interface Repo<T> { void save(T t); }"),
            ("Impl.java", "class Impl implements Repo<String> { public void save(String s){} }"),
            ("Base.java", "class Base { public void run(){} }"),
            ("Target.java", "class Target extends Base implements Runnable {}"),
            ("Uses.java", "class Uses { Fn fn = x -> x;\n void a(Repo<String> r, Impl i){ r.save(\"x\"); i.save(\"y\"); }\n void b(java.util.List<String> l, Impl i){ l.forEach(i::save); }\n void c(Runnable r){ r.run(); } void d(Base b){ b.run(); } }"),
        ],
    );
    let lambda = cw(&dir, &["impl", "Fn"]);
    assert!(lambda.contains("lambda or method reference: Uses"), "{lambda}");
    assert!(!lambda.contains("No concrete implementations found."), "{lambda}");
    let refs = cw(&dir, &["callers", "Impl.save"]);
    assert!(refs.contains("method reference (`::save`): Uses"), "{refs}");
    let repo = cw(&dir, &["callers", "Repo.save"]);
    assert!(repo.contains("(1 hit(s)") && repo.contains("own version: Impl"), "{repo}");
    // Target inherits run() from Base, and runs it when called through Runnable.
    let run = cw(&dir, &["callers", "Target.run"]);
    assert!(run.contains("2 `run` call(s) on its supertypes") || run.contains("java.lang.Runnable"), "{run}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn staleness_survives_a_tie_and_a_leading_comment() {
    let dir = temp_dir("tie");
    let x = "package p; public class X { static void a(){ b(); } static void b(){} }";
    compile(&dir, &[("p/X.java", x)]);
    fs::create_dir_all(dir.join("src9/p")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(25));
    fs::write(dir.join("src/p/X.java"), x).unwrap();
    fs::write(dir.join("src9/p/X.java"), x).unwrap();
    assert!(cw(&dir, &["callers", "X.b"]).contains("[STALE]"));
    fs::remove_dir_all(&dir).unwrap();

    let dir = temp_dir("pkg");
    let z = "/* licence\n * package text */ package  z ;\npublic class Z { static void a(){ b(); } static void b(){} }";
    compile(&dir, &[("Z.java", z)]);
    std::thread::sleep(std::time::Duration::from_millis(25));
    fs::write(dir.join("src/Z.java"), z).unwrap();
    assert!(cw(&dir, &["callers", "Z.b"]).contains("[STALE]"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn secrets_in_annotations_are_masked() {
    let dir = temp_dir("secret");
    compile(
        &dir,
        &[
            ("p/Prop.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Prop { String name() default \"\"; String value() default \"\"; String password() default \"\"; String[] args() default {}; int passcode() default 0; }"),
            ("p/Password.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Password { String value(); }"),
            ("p/A.java", "package p; public class A {\n @Prop(passcode=857392) int e;\n @Password(\"q7Rz0fKe1\") int f;\n @Prop(password=\"q7Rz0fKe1\") int a;\n @Prop(name=\"db.password\", value=\"q7Rz0fKe1\") int b;\n @Prop(args={\"token=q7Rz0fKe1\", \"port=8080\", \"--token\", \"q7Rz0fKe1\"}) int c;\n @Prop(value=\"${db.password}\") int d;\n}"),
        ],
    );
    for args in [&["annotations", "Prop"][..], &["annotations", "Prop", "--json"], &["sig", "A"], &["sig", "A", "--json"]] {
        let out = cw(&dir, args);
        assert!(!out.contains("q7Rz0f") && !out.contains("857392"), "{out}");
        assert!(out.contains("<redacted>") && out.contains("port=8080") && out.contains("${db.password}"), "{out}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn parameter_annotations_are_listed_and_shown_in_sig() {
    let dir = temp_dir("param");
    compile(
        &dir,
        &[
            ("p/Slot.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Slot { String value(); }"),
            ("p/Slots.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Slots { Slot[] value(); }"),
            ("p/Quiet.java", "package p; public @interface Quiet {}"),
            ("p/Garden.java", "package p; public class Garden {\n @Slot(\"field\") String f;\n Garden(@Slot(\"ctor\") String s){}\n void plant(long n, @Quiet @Slot(\"second\") String s){}\n void water(@Slots({@Slot(\"in\")}) int n){}\n void rest(int n){}\n}"),
            // javac leaves the hidden constructor parameters out of the attribute.
            ("p/Season.java", "package p; public enum Season { WET(\"w\"); Season(@Slot(\"season\") String s){} }"),
        ],
    );

    let text = cw(&dir, &["annotations", "Slot"]);
    assert!(text.contains("(5 hit(s)"), "{text}");
    assert!(text.contains("- [field] `p.Garden.f : Ljava/lang/String;` -> `@Slot(value=\"field\")`"), "{text}");
    assert!(text.contains("- [param 1/1] `p.Garden.<init>(Ljava/lang/String;)V` -> `@Slot(value=\"ctor\")`"), "{text}");
    assert!(text.contains("- [param 2/2] `p.Garden.plant(JLjava/lang/String;)V` -> `@Slot(value=\"second\")`"), "{text}");
    assert!(text.contains("- [param 1/1] `p.Garden.water(I)V` -> `@Slot(value=\"in\")` in @Slots"), "{text}");
    assert!(text.contains("- [param] `p.Season.<init>(Ljava/lang/String;ILjava/lang/String;)V` -> `@Slot(value=\"season\")`"), "{text}");
    let json = cw_json(&dir, &["annotations", "Slot"]);
    let second = json["hits"].as_array().unwrap().iter().find(|h| h["values"][0][1] == "\"second\"").unwrap();
    assert_eq!((&second["target_kind"], &second["param"]), (&"param".into(), &2.into()), "{json}");
    // Class-retained annotations are in the invisible attribute of the same parameter.
    assert!(cw(&dir, &["annotations", "Quiet"]).contains("- [param 2/2] `p.Garden.plant("));

    let sig = cw(&dir, &["sig", "Garden"]);
    assert!(sig.contains("  plant(JLjava/lang/String;)V [param 2/2: @Slot(value=\"second\") @Quiet]\n"), "{sig}");
    assert!(sig.contains("  rest(I)V\n"), "{sig}");
    let json = cw_json(&dir, &["sig", "Garden"]);
    let methods = json["classes"][0]["methods"].as_array().unwrap();
    let method = |name: &str| methods.iter().find(|m| m["name"] == name).unwrap();
    assert_eq!(method("plant")["param_annotations"][0]["param"], 2, "{json}");
    assert!(method("rest").get("param_annotations").is_none(), "{json}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn multi_release_copies_keep_different_parameters_apart() {
    let dir = temp_dir("paramrelease");
    let (base, newer) = (dir.join("base"), dir.join("newer"));
    let ann = ("p/Tag.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Tag {}");
    compile(&base, &[ann, ("p/Use.java", "package p; public class Use { void go(@Tag int a, @Tag int b){} }")]);
    compile(&newer, &[ann, ("p/Use.java", "package p; public class Use { void go(@Tag int a, int b){} }")]);
    let versioned = base.join("out/META-INF/versions/9/p");
    fs::create_dir_all(&versioned).unwrap();
    fs::rename(newer.join("out/p/Use.class"), versioned.join("Use.class")).unwrap();
    let root = dir.join("lib");
    jar(&root.join("orders.jar"), &base.join("out"));

    let tags = cw(&root, &["annotations", "Tag"]);
    assert!(tags.contains("(2 hit(s)") && tags.contains("[param 1/2]") && tags.contains("[param 2/2]"), "{tags}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn secrets_in_parameter_annotations_are_masked() {
    let dir = temp_dir("paramsecret");
    compile(
        &dir,
        &[
            ("p/Prop.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Prop { String name() default \"\"; String value() default \"\"; String password() default \"\"; }"),
            ("p/Password.java", "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) public @interface Password { String value(); }"),
            ("p/A.java", "package p; public class A {\n A(@Prop(password=\"q7Rz0fKe1\") String s){}\n void b(int n, @Prop(name=\"db.password\", value=\"q7Rz0fKe1\") String s){}\n void c(@Password(\"q7Rz0fKe1\") String s){}\n void d(@Prop(\"${db.password}\") String s){}\n}"),
        ],
    );
    for args in [&["annotations", "Prop"][..], &["annotations", "Prop", "--json"], &["sig", "A"], &["sig", "A", "--json"]] {
        let out = cw(&dir, args);
        assert!(!out.contains("q7Rz0f"), "{out}");
        assert!(out.contains("<redacted>") && out.contains("${db.password}"), "{out}");
    }
    let password = cw(&dir, &["annotations", "Password"]);
    assert!(password.contains("[param 1/1]") && password.contains("<redacted>") && !password.contains("q7Rz0f"), "{password}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_root_without_class_files_is_named_as_the_reason() {
    let dir = temp_dir("unbuilt");
    fs::create_dir_all(dir.join("src/p")).unwrap();
    fs::create_dir_all(dir.join("node_modules")).unwrap();
    fs::write(dir.join("src/p/Barn.java"), "package p; class Barn {}").unwrap();
    for args in [["callers", "Barn.open"], ["impl", "Barn"], ["sig", "Barn"], ["annotations", "Barn"]] {
        let text = cw(&dir, &args);
        assert!(text.contains("note: no .class files were read under --root; not built yet?"), "{text}");
        assert!(!text.contains("check the name"), "{text}");
        assert!(cw_json(&dir, &args)["notes"].to_string().contains("not built yet?"));
    }
    fs::write(dir.join("barn.jar"), "x").unwrap();
    let no_jars = cw(&dir, &["sig", "Barn", "--no-jars"]);
    assert!(no_jars.contains("under --root; --no-jars left archives out") && !no_jars.contains("not built"), "{no_jars}");
    fs::remove_file(dir.join("barn.jar")).unwrap();
    // A broken class file is a build that could not be read, and the header counts it.
    fs::write(dir.join("Barn.class"), "x").unwrap();
    let broken = cw(&dir, &["impl", "Barn"]);
    assert!(broken.contains("1 parse error(s)") && !broken.contains("not built yet?"), "{broken}");
    fs::remove_dir_all(&dir).unwrap();

    let dir = temp_dir("built");
    compile(&dir, &[("p/Barn.java", "package p; class Barn {}")]);
    let built = cw(&dir, &["callers", "Shed.open"]);
    assert!(built.contains("`Shed` is not in the loaded classes; check the name") && !built.contains("not built"), "{built}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_class_is_never_said_to_have_possible_implementations() {
    let dir = temp_dir("notiface");
    compile(
        &dir,
        &[
            ("p/Lamp.java", "package p; public class Lamp {}"),
            ("p/Shape.java", "package p; public interface Shape {}"),
            ("q/Lamp.java", "package q; public class Lamp {}"),
            ("lib/Gone.java", "package lib; public class Gone {}"),
            ("p/Uses.java", "package p; public class Uses extends lib.Gone {}"),
        ],
    );
    fs::remove_file(dir.join("out/lib/Gone.class")).unwrap();
    let lamp = cw(&dir, &["impl", "Lamp"]);
    assert!(lamp.contains("`Lamp` is a class, not an interface") && !lamp.contains("may implement it"), "{lamp}");
    // For an interface, loaded or not, the open question stays.
    for name in ["Shape", "Unseen"] {
        let text = cw(&dir, &["impl", name]);
        assert!(text.contains("1 more concrete class(es) may implement it") && !text.contains("is a class"), "{text}");
    }
    fs::remove_dir_all(&dir).unwrap();
}
