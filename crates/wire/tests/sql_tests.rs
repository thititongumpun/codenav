//! Tables in SQL and ORM code, values of variables, and Kubernetes secrets.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::{run_ls, run_trace};
use wire::format::format_trace_text;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(files: &[(&str, &str)]) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("wire-sql-{}-{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for (name, content) in files {
            fs::write(root.join(name), content).unwrap();
        }
        Self { root }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// `anchor ROLE(n) ROLE(n)` per contract, then `?partial` per unresolved entry.
fn ls(files: &[(&str, &str)]) -> Vec<String> {
    let ws = TempWorkspace::new(files);
    let res = run_ls(None, std::slice::from_ref(&ws.root));
    let mut out: Vec<String> = res
        .contracts
        .iter()
        .map(|c| {
            let roles: Vec<String> = c.roles.iter().map(|(r, n)| format!(" {}({})", r, n)).collect();
            format!("{}{}", c.anchor, roles.concat())
        })
        .collect();
    let unresolved = res.unresolved.iter();
    out.extend(unresolved.map(|u| format!("?{}", u.partial_anchor.as_deref().unwrap_or(""))));
    out
}

/// Each case is a file of its own; reports every case that differs.
fn check(file: &str, cases: &[(&str, &[&str])]) {
    let wrong: Vec<String> = cases
        .iter()
        .map(|(text, expected)| (text, expected, ls(&[(file, text)])))
        .filter(|(_, expected, got)| got != *expected)
        .map(|(text, expected, got)| format!("{}\n  want {:?}\n  got  {:?}", text, expected, got))
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn test_entity_table_named_by_a_constant() {
    let entity = ("User.java", "@Entity\n@Table(name = Names.USERS)\nclass User {}\n");
    let repo = (
        "UserRepo.java",
        "interface UserRepo extends JpaRepository<User, Long> {\n  @Query(\"SELECT u FROM User u\")\n  User all();\n}\n",
    );
    let sql = ("q.sql", "CREATE TABLE users (id int);\n");
    let names = ("Names.java", "class Names { static final String USERS = \"users\"; }\n");
    assert_eq!(ls(&[entity, repo, sql, names]), ["users QUERY(1) TABLE_DEF(2)"]);
    // The constant is somewhere else: nothing may be called `names.users`.
    assert_eq!(ls(&[entity, repo, sql]), ["users TABLE_DEF(1)", "?", "?user"]);
    let schema = ("User.java", "@Entity\n@Table(name = Names.USERS, schema = \"shop\")\nclass User {}\n");
    assert_eq!(ls(&[schema, repo, names]), ["shop.users QUERY(1) TABLE_DEF(1)"]);
}

#[test]
fn test_room_query_without_its_import() {
    let dao = |a: &str| {
        format!("{}interface OrderDao {{\n  @Query(\"SELECT * FROM orders WHERE id = :id\")\n  fun one(id: Int): Order\n  @Query(\"DELETE FROM orders\")\n  fun clear()\n}}\n", a)
    };
    assert_eq!(ls(&[("OrderDao.kt", &dao("@Dao\n"))]), ["orders QUERY(2)"]);
    // Which language the query is in is not known: say so.
    assert_eq!(ls(&[("OrderDao.kt", &dao(""))]), ["?orders", "?orders"]);
}

#[test]
fn test_ls_time_is_linear_in_schemas_that_share_table_names() {
    let mut sql = String::new();
    for i in 0..12_000 {
        sql.push_str(&format!("CREATE TABLE s{}.orders (id int);\nSELECT * FROM orders;\n", i));
    }
    sql.push_str("CREATE TABLE shop.users (id int);\nSELECT * FROM users;\nSELECT * FROM db.shop.users;\n");
    let start = std::time::Instant::now();
    let found = ls(&[("dump.sql", &sql)]);
    let took = start.elapsed();
    assert_eq!(found.len(), 12_002);
    assert!(found.contains(&"orders QUERY(12000)".to_string()));
    assert!(found.contains(&"shop.users QUERY(2) TABLE_DEF(1)".to_string()));
    assert!(took.as_secs() < 8, "took {:?}", took);
}

#[test]
fn test_secret_values_in_every_yaml_style() {
    let cases = [
        ("CODE", "kind: Secret\nmetadata:\n  name: x\nstringData: {CODE: plain1}\n"),
        ("CODE", "stringData: {CODE: plain1}\nkind: Secret\n"),
        ("QUO", "kind: \"Secret\"\ndata:\n  QUO: plain1\n"),
        ("QUO", "'kind': 'Secret'\ndata:\n  QUO: plain1\n"),
        ("CMT", "kind: Secret # note\ndata:\n  CMT: plain1\n"),
        ("CODE", "kind: Secret\nstringData: {\n  CODE: plain1\n}\n"),
        (
            "items.stringData.CODE",
            "kind: List\nitems:\n  - apiVersion: v1\n    kind: Secret\n    stringData:\n      CODE: plain1\n",
        ),
        (
            "items.CODE",
            "kind: List\nitems:\n- data:\n    CODE: plain1\n  kind: Secret\n- kind: ConfigMap\n",
        ),
        (
            "items.data",
            "kind: List\nitems:\n  - kind: Secret\n    data: {CODE: plain1}\n",
        ),
        // Named beside it, before or after
        (
            "helm.parameters.value",
            "helm:\n  parameters:\n    - name: db.password\n      value: plain1\n",
        ),
        (
            "params.ParameterValue",
            "params:\n  - type: x\n    ParameterValue: plain1\n    ParameterKey: DbPassword\n",
        ),
    ];
    for (key, yaml) in cases {
        let ws = TempWorkspace::new(&[("s.yaml", yaml)]);
        let trace = |query| {
            let shown = format_trace_text(&run_trace(query, std::slice::from_ref(&ws.root)), 4096, false);
            shown.lines().skip(1).collect::<Vec<_>>().join("\n")
        };
        assert!(trace(key).contains(&format!("{} = <redacted>", key)), "{}\n{}", yaml, trace(key));
        assert!(!trace("plain1").contains("plain1"), "{}", yaml);
    }
    // A ConfigMap beside a Secret keeps its values.
    let list = "kind: List\nitems:\n  - kind: Secret\n    data:\n      CODE: plain1\n  - kind: ConfigMap\n    data:\n      MODE: plain2\n";
    let ws = TempWorkspace::new(&[("s.yaml", list)]);
    let shown = format_trace_text(&run_trace("items.data.MODE", std::slice::from_ref(&ws.root)), 4096, false);
    assert!(shown.contains("items.data.MODE = plain2"), "{}", shown);
}

#[test]
fn test_variable_reassigned_inside_a_line() {
    let js = |body: &str| format!("function f(b) {{\n  let u = \"/orders\";\n  {}\n  fetch(u);\n}}\n", body);
    let unknown: &[&str] = &["?"];
    let known: &[&str] = &["/orders CALL(1)"];
    let cases = [
        ("if (b) { u = \"/users\"; }", unknown),
        ("b && (u = \"/users\");", unknown),
        ("switch (b) { case 1: u = \"/users\"; break; }", unknown),
        ("run(() => { u = \"/users\"; });", unknown),
        // Not an assignment to `u`
        ("const g = ({ u = \"/users\" }) => 1;", known),
        ("function g(a, u = \"/users\") { return a; }", known),
        ("run(b == u, o.u = 1);", known),
        ("run(<Link key={b} u=\"/users\" />);", known),
    ];
    for (body, expected) in cases {
        check("a.js", &[(&js(body), expected)]);
    }
    check(
        "a.js",
        &[("function f(b) {\n  let u = \"/orders\"; if (b) { u = \"/users\"; } fetch(u);\n}\n", unknown)],
    );
    check(
        "A.java",
        &[
            ("class A {\n  void f(int k) {\n    String t = \"orders\";\n    switch (k) { case 1: t = \"users\"; break; }\n    kafkaTemplate.send(t, x);\n  }\n}\n", unknown),
            ("class A {\n  void f(int k) {\n    String t = \"orders\";\n    switch (k) { case 1 -> t = \"users\"; }\n    kafkaTemplate.send(t, x);\n  }\n}\n", unknown),
        ],
    );
}

#[test]
fn test_field_assigned_in_another_method() {
    let unknown: &[&str] = &["?"];
    let known: &[&str] = &["orders PRODUCE(1)"];
    check(
        "A.java",
        &[
            ("class A {\n  private String topic = \"orders\";\n  void big() { topic = \"users\"; }\n  void f() { kafkaTemplate.send(topic, x); }\n}\n", unknown),
            // Methods come in any order.
            ("class A {\n  private String topic = \"orders\";\n  void f() { kafkaTemplate.send(topic, x); }\n  void big() {\n    this.topic = \"users\";\n  }\n}\n", unknown),
            ("class A {\n  private String topic = \"orders\";\n  void f() { kafkaTemplate.send(topic, x); }\n  void big() {\n    other.topic = \"users\";\n  }\n}\n", known),
            // A setter does not make an injected value unknown.
            ("class A {\n  @Value(\"${topic:orders}\")\n  private String topic;\n  void setTopic(String topic) { this.topic = topic; }\n  void f() { kafkaTemplate.send(topic, x); }\n}\n", &["orders PRODUCE(1)", "topic CONFIG_READ(1)"]),
        ],
    );
    check(
        "a.ts",
        &[
            ("class A {\n  private topic = \"orders\";\n  f() { producer.send({ topic: this.topic, messages: [] }); }\n  big() {\n    this.topic = \"users\";\n  }\n}\n", unknown),
            ("class A {\n  topic = \"orders\";\n  big() { this.topic = \"users\"; }\n  f() { producer.send({ topic: this.topic, messages: [] }); }\n}\n", unknown),
            ("let topic = \"orders\";\nfunction f() { producer.send({ topic: topic, messages: [] }); }\nfunction big() {\n  topic = \"users\";\n}\n", unknown),
            ("let topic = \"orders\";\nproducer.send({ topic: topic, messages: [] });\ntopic = \"users\";\n", known),
            ("class A {\n  constructor(t) { this.topic = t; }\n}\nfunction f() {\n  let topic = \"orders\";\n  producer.send({ topic: topic, messages: [] });\n}\n", known),
        ],
    );
}

#[test]
fn test_destructured_loop_variable_hides_outer_name() {
    let ts = |head: &str| {
        format!("const topic = \"orders\";\nasync function f(items) {{\n  {}\n    await producer.send({{ topic, messages: [] }});\n  }}\n}}\n", head)
    };
    let unknown: &[&str] = &["?"];
    for head in [
        "for (const { topic } of items) {",
        "for (const { topic, messages } of items) {",
        "for (const [topic] of items) {",
        "each({ a: 1 }, function (topic) {",
    ] {
        check("a.ts", &[(&ts(head), unknown)]);
    }
    check("a.ts", &[(&ts("for (const { id } of items) {"), &["orders PRODUCE(1)"])]);
}

#[test]
fn test_escaped_quote_before_punctuation() {
    let mut cases = Vec::new();
    for row in [
        r"(1,'he said \'no\', then left',2)",
        r"('5\') wide','x')",
        r"('x \'y\'; z')",
        r"('5\') wide','6\') deep')",
        // Standard SQL: the backslash is an ordinary character.
        r"('C:\', 'x', 'D:\')",
        r"('C:\','D:\',N'x')",
        "('C:\\',\n 'it''s')",
    ] {
        cases.push(format!("INSERT INTO users VALUES {};\nCREATE TABLE orders (id int);\n", row));
    }
    for sql in &cases {
        check("a.sql", &[(sql, &["orders TABLE_DEF(1)", "users QUERY(1)"])]);
    }
}

#[test]
fn test_merge_with_hint_or_top() {
    let expected: &[&str] = &["dbo.orders QUERY(1)", "dbo.stage QUERY(1)"];
    for target in [
        "dbo.orders WITH (HOLDLOCK) AS t",
        "TOP (10) dbo.orders AS t",
        "TOP (10) PERCENT dbo.orders WITH (HOLDLOCK, ROWLOCK) t",
        "TOP (10) INTO dbo.orders AS t",
        "INTO dbo.orders WITH (HOLDLOCK) AS t",
    ] {
        let sql = format!("MERGE {} USING dbo.stage AS s ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = 1;\n", target);
        check("a.sql", &[(&sql, expected)]);
    }
}

#[test]
fn test_keywords_as_table_names() {
    for w in ["window", "partition", "pivot", "qualify", "unpivot", "fetch"] {
        let sql = format!("CREATE TABLE {w} (id int);\nSELECT * FROM {w};\nSELECT * FROM {w} c;\n");
        let expected = format!("{} QUERY(2) TABLE_DEF(1)", w);
        check("a.sql", &[(&sql, &[expected.as_str()])]);
    }
    let orders: &[&str] = &["orders QUERY(1)"];
    check(
        "a.sql",
        &[
            ("SELECT * FROM orders PIVOT (sum(a) FOR b IN (1, 2)) p;\n", orders),
            ("SELECT * FROM orders UNPIVOT (a FOR b IN (c, d));\n", orders),
            ("SELECT sum(a) OVER w FROM orders WINDOW w AS (PARTITION BY b);\n", orders),
            ("SELECT * FROM orders QUALIFY row_number() OVER (ORDER BY a) = 1;\n", orders),
            ("SELECT * FROM orders PARTITION (p0) FETCH FIRST 5 ROWS ONLY;\n", orders),
            ("ALTER TABLE orders TRUNCATE PARTITION p0;\n", &["orders TABLE_DEF(1)"]),
            ("ALTER TABLE orders MERGE PARTITIONS p0, p1 INTO PARTITION p2;\n", &["orders TABLE_DEF(1)"]),
            ("FETCH NEXT FROM c INTO v;\n", &[]),
        ],
    );
}

#[test]
fn test_sql_literals_and_prose() {
    let orders: &[&str] = &["orders QUERY(1)"];
    let cases: [(&str, &[&str]); 19] = [
        ("UPDATE orders SET ?", orders),
        ("update orders set ?", orders),
        ("Update orders set a=1", orders),
        ("Select id from orders where x = 1", orders),
        ("Select * from orders", orders),
        ("Insert into orders (a) values (1)", orders),
        ("Delete from orders where id=1", orders),
        ("insert into orders (a) values (1)", orders),
        ("insert into orders select a from users", &["orders QUERY(1)", "users QUERY(1)"]),
        ("delete from orders o where o.id = 1", orders),
        ("insert into database failed: %w", &[]),
        ("insert into database failed, retrying: %w", &[]),
        ("delete from database failed: %w", &[]),
        ("select id from database failed: %w", &[]),
        ("Select an item from orders where possible", &[]),
        ("Select a lamp from the list", &[]),
        ("Insert into slot the card", &[]),
        ("Delete from cart where needed", &[]),
        ("update the set?", &[]),
    ];
    for (text, expected) in cases {
        check("a.go", &[(&format!("package a\n\nvar e = fmt.Sprint(\"{}\", x)\n", text), expected)]);
    }
}
