//! Python client classes and queues, loops over literals, Spring queues and collections, indexes.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::{run_ls, run_trace_with_kind};
use wire::format::{format_ls_text, format_trace_text};
use wire::model::ContractKind::{self, Env, Route, Table, Topic};
use wire::model::LsResult;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mk(files: &[(&str, &str)]) -> Workspace {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = Workspace(std::env::temp_dir().join(format!("wire-langs-{}-{}", std::process::id(), id)));
    for (path, body) in files {
        let path = ws.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    ws
}

impl Workspace {
    fn ls(&self, kind: ContractKind) -> LsResult {
        run_ls(Some(kind), std::slice::from_ref(&self.0))
    }

    fn ls_text(&self, kind: ContractKind) -> String {
        format_ls_text(&self.ls(kind), 4096, false)
    }

    fn trace(&self, query: &str, kind: ContractKind) -> String {
        let res = run_trace_with_kind(query, Some(kind), std::slice::from_ref(&self.0));
        format_trace_text(&res, 4096, false)
    }

    /// Every site as `ROLE anchor file:line`, unresolved ones as `ROLE? partial file:line`.
    fn sites(&self, kind: ContractKind) -> Vec<String> {
        let res = self.ls(kind);
        let hits = res.contracts.iter().flat_map(|c| &c.hits);
        let mut got: Vec<String> = hits
            .map(|h| format!("{} {} {}:{}", h.role.as_tag(), h.anchor, h.file, h.line))
            .chain(res.unresolved.iter().map(|u| {
                let partial = u.partial_anchor.as_deref().unwrap_or("-");
                format!("{}? {} {}:{}", u.role_hint.as_tag(), partial, u.file, u.line)
            }))
            .collect();
        got.sort();
        got
    }

    fn check(&self, kind: ContractKind, expected: &[&str]) {
        let mut want = expected.to_vec();
        want.sort();
        assert_eq!(self.sites(kind), want);
    }
}

/// The sites of one Python file, without those above line `from`: the client class itself.
fn py_calls(body: &str, from: usize) -> Vec<String> {
    let ws = mk(&[("app.py", body)]);
    let line = |s: &str| s.rsplit(':').next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut got = ws.sites(Route);
    got.retain(|s| line(s) >= from);
    got.iter().map(|s| s.replace(" app.py:", " ")).collect()
}

// ---- B1: Python classes that send requests --------------------------------------

const KITE_CLIENT: &str = r#"import requests
class KiteClient:
    def __init__(self, base):
        self.base = base
    def post(self, path, body=None):
        return requests.post(self.base + path, json=body)
    def fetch(self, path: str):
        url = f"{self.base}/v2{path}"
        return requests.get(url, timeout=3)
    def name_of(self, key):
        return self.names.get(key)
def make_client() -> KiteClient:
    return KiteClient("x")
def other_client():
    return KiteClient("x")
"#;

#[test]
fn a_method_that_sends_its_path_makes_its_calls_requests() {
    let calls = r#"
portal = make_client()
portal.post("/kites", {"a": 1})
portal.fetch(path=f"/kites/{kite_id}")
direct = KiteClient("x")
direct.post("/kites/fly")
other_client().post("/kites/land")
KiteClient("x").fetch("/kites/list")
with KiteClient("x") as opened:
    opened.post("/kites/open")
def run(given: KiteClient):
    given.post("/kites/given")
class Service:
    def __init__(self, api: KiteClient):
        self.api = api
        self.own = KiteClient("x")
    def go(self):
        self.api.post("/kites/api")
        self.own.post("/kites/own")
"#;
    let got = py_calls(&format!("{}{}", KITE_CLIENT, calls), 16);
    let want = [
        "CALL /kites 18",
        "CALL /kites/api 33",
        "CALL /kites/fly 21",
        "CALL /kites/given 27",
        "CALL /kites/land 22",
        "CALL /kites/open 25",
        "CALL /kites/own 34",
        "CALL /v2/kites/* 19",
        "CALL /v2/kites/list 23",
    ];
    assert_eq!(got, want);
}

#[test]
fn what_is_no_client_stays_no_call() {
    let calls = r#"
portal = make_client()
portal.name_of("/kites/name")
cache = {}
cache.get("/kites/cache")
def run(portal):
    portal.fetch("/kites/param")
def swap():
    portal = {}
    portal.post("/kites/dict")
class Store:
    def get(self, path):
        return self.items.get(path)
    def load(self, path):
        requests.post("https://kites.example.com/log", json={"p": path})
        return self.redis.get(path)
store = Store()
store.get("/kites/store")
store.load("/kites/store")
class Lookup:
    def by_id(self, kite_id):
        return requests.get(f"{self.base}/kites/{kite_id}")
    def by_tag(self, tag):
        return requests.get(self.base + url_quote(tag))
Lookup().by_id("/kites/7")
Lookup().by_tag("/kites/7")
"#;
    let got = py_calls(&format!("{}{}", KITE_CLIENT, calls), 17);
    assert_eq!(got, ["CALL /kites/* 37", "CALL /log 30", "CALL? - 39"]);
}

#[test]
fn a_client_class_passes_paths_through_its_own_methods() {
    let body = r#"import httpx
from urllib.parse import urljoin
class ReelClient:
    def __init__(self):
        self._http = httpx.AsyncClient(base_url=f"{HOST}/api")
    async def _send(self, method, path, **kw):
        return await self._http.request(method, path, **kw)
    async def drop(self, endpoint):
        return await self._send("DELETE", endpoint)
    async def wind(self):
        return await self._send("PUT", "/reels/wind")
class Joined:
    def get(self, path):
        with httpx.Client() as c:
            return c.get(urljoin(self.base, path))
class Special(Joined):
    def all(self):
        return self.get("reels/all")
api = ReelClient()
await api.drop("/reels/7")
class Named:
    def ask(self, method, pathname):
        return httpx.request(method, _make_url(self.base, pathname))
Named().ask("GET", "/reels/named")
"#;
    let ws = mk(&[("app.py", body)]);
    let got = ws.sites(Route);
    for want in [
        "CALL /api/reels/wind app.py:11",
        "CALL /reels/all app.py:18",
        "CALL /api/reels/7 app.py:20",
        "CALL /reels/named app.py:24",
    ] {
        assert!(got.contains(&want.to_string()), "{} in {:?}", want, got);
    }
    let text = ws.trace("DELETE /api/reels/7", Route);
    assert!(text.contains("[CALL]        py     app.py:20"), "{}", text);
    assert!(text.contains("[via base URL of the client, not a known string]"), "{}", text);
}

#[test]
fn client_classes_and_factories_are_followed_through_imports() {
    let ws = mk(&[
        ("core/client.py", KITE_CLIENT),
        ("core/deps.py", "from core.client import KiteClient\n\ndef get_client(size: int = 1) -> KiteClient:\n    return KiteClient(size)\n"),
        ("jobs/a.py", "from core.client import make_client as mk\n\napi = mk()\napi.post(\"/kites/a\")\n"),
        ("jobs/b.py", "from core.deps import get_client\n\ndef run():\n    return get_client().post(\"/kites/b\")\n"),
        ("jobs/c.py", "from core import client\n\napi = client.KiteClient(1)\napi.post(\"/kites/c\")\n"),
        // The same names from somewhere else
        ("jobs/d.py", "from toys.client import make_client\n\napi = make_client()\napi.post(\"/kites/d\")\n"),
        ("jobs/e.py", "class KiteClient:\n    def post(self, path):\n        self.log.append(path)\n\nKiteClient().post(\"/kites/e\")\n"),
        ("web.py", "@app.post(\"/kites/a\")\ndef a(): pass\n"),
    ]);
    let got: Vec<String> = ws.sites(Route).into_iter().filter(|s| s.contains(" jobs/")).collect();
    assert_eq!(
        got,
        ["CALL /kites/a jobs/a.py:4", "CALL /kites/b jobs/b.py:4", "CALL /kites/c jobs/c.py:4"]
    );
    let ls = ws.ls(Route);
    assert!(!ls.contracts.iter().find(|c| c.anchor == "/kites/a").unwrap().orphan);
}

#[test]
fn a_client_class_with_its_base_in_another_file_is_found_every_time() {
    let base = "import requests\nclass KiteApi:\n    def get(self, path):\n        return requests.get(BASE + path)\n";
    let child = |i: usize| {
        format!(
            "import requests\nfrom base import KiteApi\nclass Own{i}:\n    def send(self, path):\n        return requests.post(BASE + path)\nclass Sub{i}(KiteApi): pass\ndef make{i}():\n    return KiteApi()\nSub{i}().get(\"/kites/a{i}\")\nmake{i}().get(\"/kites/b{i}\")\n"
        )
    };
    let children: Vec<(String, String)> = (0..6).map(|i| (format!("c{i}.py"), child(i))).collect();
    let mut files = vec![("base.py", base)];
    files.extend(children.iter().map(|(f, b)| (f.as_str(), b.as_str())));
    let ws = mk(&files);
    let last = "import requests\nfrom c0 import Sub0\nclass Own:\n    def send(self, path):\n        return requests.post(BASE + path)\nclass Last(Sub0): pass\nLast().get(\"/kites/last\")\n";
    fs::write(ws.0.join("last.py"), last).unwrap();
    // The order of a hash map differs from run to run
    for _ in 0..8 {
        let calls = ws.sites(Route).iter().filter(|s| s.starts_with("CALL /kites/")).count();
        assert_eq!(calls, 13, "{:?}", ws.sites(Route));
    }
}

#[test]
fn super_is_the_base_class() {
    let body = r#"import requests
class KiteApi:
    def post(self, path):
        return requests.post(BASE + path)
class Child(KiteApi):
    def post(self, path):
        return super().post("/child" + path)
Child().post("/kites")
"#;
    assert_eq!(py_calls(body, 5), ["CALL /child/* 7", "CALL /child/kites 8"]);
}

#[test]
fn a_loop_header_over_several_lines_binds_its_literals() {
    let body = r#"import requests
for dest in (
    "/kites/a",
    "/kites/b",
):
    requests.post(base + dest)
for dest in ["/kites/c",
             "/kites/d"]:
    requests.post(dest)
for dest in (
    "/kites/e",
) + more:
    requests.post(dest)
"#;
    let want = ["CALL /kites/a 6", "CALL /kites/b 6", "CALL /kites/c 9", "CALL /kites/d 9", "CALL? - 13"];
    assert_eq!(py_calls(body, 1), want);
}

#[test]
fn a_password_in_the_base_of_a_client_class_is_not_shown() {
    let body = r#"import requests
BASE = "https://robot:hunter2pw@kites.example.com/api"
class KiteClient:
    def post(self, path, token=None):
        return requests.post(BASE + path)
KiteClient().post("/kites?api_key=sk9f8e7d6c5b4a3f2e1d", token="hunter3pwXk29")
"#;
    let ws = mk(&[("app.py", body)]);
    let json = serde_json::to_string(&ws.ls(Route)).unwrap();
    for text in [ws.trace("/api/kites", Route), ws.ls_text(Route), json] {
        assert!(text.contains("/api/kites"), "{}", text);
        assert!(!text.contains("hunter") && !text.contains("sk9f8e7d"), "{}", text);
    }
}

// ---- B2: loops over literals ----------------------------------------------------

#[test]
fn a_loop_over_literals_calls_each_of_them() {
    let body = r#"import requests
FRAME = "/frame"
for dest in (FRAME, "/canvas"):
    client.post(dest)
for part in ["a", "b"]:
    url = f"{cfg.base}/kites/{part}"
    requests.get(url)
[client.get(p) for p in ("/x/one", "/x/two")]
client.get(dest)
"#;
    let got = py_calls(body, 1);
    let want = [
        "CALL /canvas 4",
        "CALL /frame 4",
        "CALL /kites/a 7",
        "CALL /kites/b 7",
        "CALL /x/one 8",
        "CALL /x/two 8",
        "CALL? - 9",
    ];
    assert_eq!(got, want);
}

#[test]
fn a_loop_over_other_values_stays_as_it_was() {
    let body = r#"import requests
for dest in ("/a",) + more:
    client.post(dest)
for dest in load("/b", "/c"):
    client.post(dest)
for name, dest in (("a", "/d"), ("b", "/e")):
    client.post(dest)
for dest in ("/f", "/g"):
    dest = pick(dest)
    client.post(dest)
for n in (1, 2):
    client.post(f"/n/{n}")
"#;
    assert_eq!(py_calls(body, 1), ["CALL /n/* 12", "CALL? - 10", "CALL? - 3", "CALL? - 5", "CALL? - 7"]);
}

// ---- B3: RabbitMQ in Python -----------------------------------------------------

const QUEUES_PY: &str = r#"import os
JOBS = os.environ.get("KITE_QUEUE") or "kite-jobs"
LATE = os.getenv("LATE_QUEUE", "kite-late")
SOON = os.environ.get("SOON_QUEUE", "kite-soon")
def pull(ch):
    name = 'kite-pull'
    ch.queue_declare(queue=name, durable=True)
    ch.queue_bind(queue=name, exchange="kites", routing_key="k")
    ch.basic_get(queue=name, auto_ack=True)
    ch.basic_consume(queue=JOBS, on_message_callback=handle)
async def loop(channel, stream):
    q = await channel.declare_queue(JOBS, durable=True)
    await q.consume(handle)
    self.late: Queue = await channel.declare_queue(name=LATE)
    async with self.late.iterator() as it:
        pass
    await channel.declare_queue(SOON)
    await stream.consume(handle)
    await channel.declare_queue(exclusive=True)
    mine = ch.queue_declare(queue="", exclusive=True)
    ch.queue_bind(exchange="kites", queue=mine.method.queue)
"#;

#[test]
fn python_queues_have_a_declaration_role_and_consumers() {
    let ws = mk(&[("app.py", QUEUES_PY)]);
    ws.check(
        Topic,
        &[
            "DECLARE kite-pull app.py:7",
            "DECLARE kite-pull app.py:8",
            "CONSUME kite-pull app.py:9",
            "CONSUME kite-jobs app.py:10",
            "DECLARE kite-jobs app.py:12",
            "CONSUME kite-jobs app.py:13",
            "DECLARE kite-late app.py:14",
            "CONSUME kite-late app.py:15",
            "DECLARE kite-soon app.py:17",
        ],
    );
    let text = ws.trace("kite-jobs", Topic);
    assert!(text.contains("[DECLARE]     py     app.py:12"), "{}", text);
    assert!(text.contains("KITE_QUEUE (default)"), "{}", text);
    assert!(ws.ls_text(Topic).contains("CONSUME(2) DECLARE(1)"), "{}", ws.ls_text(Topic));
    let json = serde_json::to_string(&ws.ls(Topic)).unwrap();
    assert!(json.contains(r#""role":"DECLARE""#), "{}", json);
}

#[test]
fn a_declaration_is_no_consumer() {
    let send = "ch.basic_publish(exchange=\"\", routing_key=\"kite-out\", body=b)\n";
    let declare = "ch.queue_declare(queue=\"kite-out\")\n";
    let ws = mk(&[("app.py", &format!("{}{}", declare, send))]);
    assert!(ws.ls(Topic).contracts[0].orphan);
    let ws = mk(&[("app.py", &format!("{}{}ch.basic_get(\"kite-out\")\n", declare, send))]);
    assert!(!ws.ls(Topic).contracts[0].orphan);
}

#[test]
fn a_setting_in_the_repo_goes_before_the_default_and_routes_keep_the_run_time_base() {
    let ws = mk(&[
        (".env", "KITE_QUEUE=kite-real\n"),
        ("app.py", "import os\nJOBS = os.getenv(\"KITE_QUEUE\", \"kite-jobs\")\nch.basic_get(JOBS)\nAPI = os.getenv(\"KITE_API\", \"http://localhost:9000/api\")\nrequests.get(f\"{API}/kites\")\n"),
    ]);
    assert_eq!(ws.sites(Topic), ["CONSUME kite-real app.py:3"]);
    assert_eq!(ws.sites(Route), ["CALL /kites app.py:5"]);
    // An empty line in a template sets nothing; two different values leave the name open
    let app = ("app.py", "import os\nch.basic_get(os.getenv(\"KITE_QUEUE\", \"kite-jobs\"))\n");
    let ws = mk(&[(".env", "KITE_QUEUE=\n"), app]);
    assert_eq!(ws.sites(Topic), ["CONSUME kite-jobs app.py:2"]);
    let ws = mk(&[("a/.env", "KITE_QUEUE=a-kites\n"), ("b/.env", "KITE_QUEUE=b-kites\n"), app]);
    assert_eq!(ws.sites(Topic), ["CONSUME? - app.py:2"]);
}

#[test]
fn a_secret_default_is_never_a_queue_name() {
    let body = r#"import os
KEY = os.getenv("KITE_PASSWORD", "hunter2pw")
ch.queue_declare(queue=KEY)
ch.queue_declare(queue=os.environ.get("KITE_TOKEN") or "hunter3pw")
ch.queue_declare(queue="kites", arguments={"password": "hunter4pw"})
"#;
    let ws = mk(&[("app.py", body)]);
    let json = serde_json::to_string(&ws.ls(Topic)).unwrap();
    for text in [ws.trace("kites", Topic), ws.trace("hunter2pw", Topic), ws.ls_text(Topic), json] {
        let shown = text.replace("trace: hunter2pw", "");
        assert!(!shown.contains("hunter"), "{}", text);
    }
    assert_eq!(ws.sites(Topic).len(), 3);
}

// ---- B4: partly known topic names -----------------------------------------------

#[test]
fn a_topic_keeps_its_known_part_through_a_variable() {
    let body = "name = f\"{cfg.region}_kite_ready\"\nworker = AIOKafkaConsumer(name)\n";
    let ws = mk(&[("stream.py", body)]);
    assert_eq!(ws.sites(Topic), ["CONSUME? *_kite_ready stream.py:2"]);
    let is_listed = |q: &str| ws.trace(q, Topic).contains("stream.py:2");
    assert!(is_listed("east_kite_ready"));
    assert!(is_listed("kite_ready"));
    assert!(!is_listed("different.event"));
    assert!(!is_listed("east_reel_ready"), "{}", ws.trace("east_reel_ready", Topic));
    // Nothing is known: it may be any topic
    let ws = mk(&[("stream.py", "worker = AIOKafkaConsumer(pick())\n")]);
    assert!(ws.trace("different.event", Topic).contains("stream.py:1"));
}

// ---- B5: indexes ----------------------------------------------------------------

#[test]
fn an_index_names_its_table() {
    let sql = "CREATE TABLE kites (id int);\nCREATE INDEX by_id ON kites(id);\nCREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS by_tag\n  ON ONLY sky.kites USING gin (tag);\ncreate index on reels (id);\nCREATE TABLE spools (id int, INDEX by_id (id));\n";
    let py = "cur.execute(\"CREATE INDEX IF NOT EXISTS by_size ON kites (size)\")\ncur.execute(\"create index by_x on kites (x)\")\nlog(\"create index on the left\")\nlog(\"CREATE INDEX ON startup failed\")\n";
    let ws = mk(&[("a.sql", sql), ("b.py", py)]);
    ws.check(
        Table,
        &[
            "TABLE_DEF kites a.sql:1",
            "TABLE_DEF kites a.sql:2",
            "TABLE_DEF sky.kites a.sql:4",
            "TABLE_DEF reels a.sql:5",
            "TABLE_DEF spools a.sql:6",
            "TABLE_DEF kites b.py:1",
            "TABLE_DEF kites b.py:2",
        ],
    );
    // An index does not read the table: nobody uses it yet
    assert!(ws.ls(Table).contracts.iter().all(|c| c.orphan));
}

// ---- B6, B7, B8: Java and Kotlin ------------------------------------------------

#[test]
fn a_value_annotation_inside_a_parameter_list_reads_its_key() {
    let java = r#"public class KiteCfg {
  public KiteCfg(@Value("${kite.queues:}") List<String> queues, @Qualifier("q") @Value("${kite.size}") int size) {}
  // @Value("${kite.gone}")
  String text = "@Value(\"${kite.text}\")";
  void on(@org.springframework.beans.factory.annotation.Value(value = "${kite.late}") String late) {}
}
"#;
    let kotlin = "class KiteK(@Value(\"\\${kite.limit}\") private val limit: Int)\n";
    let ws = mk(&[("KiteCfg.java", java), ("KiteK.kt", kotlin)]);
    ws.check(
        Env,
        &[
            "CONFIG_READ kite.queues KiteCfg.java:2",
            "CONFIG_READ kite.size KiteCfg.java:2",
            "CONFIG_READ kite.late KiteCfg.java:5",
            "CONFIG_READ kite.limit KiteK.kt:1",
        ],
    );
}

#[test]
fn a_secret_default_of_an_inline_value_is_masked() {
    let java = "class K {\n  K(@Value(\"${kite.password:hunter2pw}\") String p) {}\n}\n";
    let ws = mk(&[("K.java", java)]);
    let json = serde_json::to_string(&ws.ls(Env)).unwrap();
    for text in [ws.trace("kite.password", Env), ws.ls_text(Env), json] {
        assert!(text.contains("kite.password") && !text.contains("hunter2pw"), "{}", text);
    }
}

#[test]
fn mongo_documents_and_spring_queues_are_contracts() {
    let docs = r##"@Document(collection = "kite_jobs") class A {}
@Document("kite_logs") class B {}
@Document(value = Names.REELS) class C {}
@Document(indexName = "kite_search") class D {}
@Document class E {}
@Document(collection = "#{@names.kites()}") class F {}
class Names { static final String REELS = "kite_reels"; }
"##;
    let ws = mk(&[("Docs.java", docs)]);
    ws.check(
        Table,
        &[
            "TABLE_DEF kite_jobs Docs.java:1",
            "TABLE_DEF kite_logs Docs.java:2",
            "TABLE_DEF kite_reels Docs.java:3",
            "TABLE_DEF? - Docs.java:6",
        ],
    );
    let mq = r#"import org.springframework.amqp.core.Queue;
class Mq {
  static final String NAME = "kite-events";
  Queue main() { return new Queue(NAME, true); }
  Queue any(String n) { return new Queue(n); }
  Queue late() { return QueueBuilder.durable("kite-late").build(); }
  void send(Object m) { rabbitTemplate.convertAndSend(NAME, m); }
}
"#;
    let kotlin = "import org.springframework.amqp.core.Queue\nclass K {\n  @Bean fun q() = Queue(\"kite-kt\", true)\n}\n";
    let own = "class Queue { Queue(String s) {} }\nclass Use { Object q = new Queue(\"kite-own\"); }\n";
    let ws = mk(&[("Mq.java", mq), ("K.kt", kotlin)]);
    ws.check(
        Topic,
        &[
            "DECLARE kite-events Mq.java:4",
            "DECLARE? - Mq.java:5",
            "DECLARE kite-late Mq.java:6",
            "PRODUCE kite-events Mq.java:7",
            "DECLARE kite-kt K.kt:3",
        ],
    );
    assert!(ws.ls(Topic).contracts.iter().all(|c| c.orphan));
    ws_is_empty(&mk(&[("Use.java", own)]), Topic);
}

fn ws_is_empty(ws: &Workspace, kind: ContractKind) {
    assert_eq!(ws.sites(kind), Vec::<String>::new());
}

#[test]
fn a_java_constant_is_no_setting() {
    let java = "class K {\n  static final String KITE_TOPIC = \"kites.flown\";\n  void f() { kafkaTemplate.send(KITE_TOPIC, m); System.getenv(\"KITE_HOME\"); }\n}\n";
    let ws = mk(&[("K.java", java), ("L.kt", "const val REEL_PATH = \"/reels\"\n")]);
    ws.check(Env, &["CONFIG_READ KITE_HOME K.java:3"]);
    // Still found by name and by value
    assert!(ws.trace("K.KITE_TOPIC", Env).contains("[CONFIG_DEF]  java   K.java:2"));
    assert!(ws.trace("kites.flown", Topic).contains("[CONFIG_DEF]  java   K.java:2"));
}

// ---- literal guards before a regex ------------------------------------------------

#[test]
fn a_guard_lets_every_spelling_its_regex_matches_through() {
    // U+017F folds to `s` where the regex ignores case
    let java = "class A {\n  void f() {\n    kiteConSumer.Subscribe(List.of(\"kites.flown\"));\n    KITECONſUMER.ſUBSCRIBE(List.of(\"kites.landed\"));\n    if (dry) return new Queue(\"kites.lost\");\n  }\n}\n";
    let python = "def queue(): return KafkaConsumer(\"kites.py\")\nkites_producer.send(\"kites.sent\")\n";
    let go = "package a\nfunc f() {\n  w := &kafka.Writer{Topic: \"kites.go\"}\n}\n";
    let ws = mk(&[("A.java", java), ("a.py", python), ("a.go", go)]);
    ws.check(
        Topic,
        &[
            "CONSUME kites.flown A.java:3",
            "CONSUME kites.landed A.java:4",
            "DECLARE kites.lost A.java:5",
            "CONSUME kites.py a.py:1",
            "PRODUCE kites.sent a.py:2",
            "PRODUCE kites.go a.go:3",
        ],
    );
}

#[test]
fn a_client_object_hides_a_constant_whatever_kind_is_asked_for() {
    let python = "import os\nimport requests\napi = \"kites.lit\"\nclass KiteApi(Base):\n    def get(self, path):\n        return requests.get(os.environ[\"KITE_URL\"] + path)\nclass Tower:\n    def __init__(self):\n        self.api = KiteApi()\n    def run(self):\n        x = self.api\n        producer.send(x)\n";
    let ws = mk(&[("a.py", python)]);
    ws.check(Topic, &["PRODUCE? - a.py:12"]);
    ws.check(Env, &["CONFIG_READ KITE_URL a.py:6"]);
    ws.check(ContractKind::Di, &["DI_IMPL Base a.py:4"]);
}
