//! HTTP verbs, clients by name, base URLs known only at run time, and what a trace leaves out.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::{run_from, run_ls, run_trace};
use wire::format::{format_from_text, format_ls_text, format_trace_text};
use wire::model::ContractKind::Route;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mk(files: &[(&str, &str)]) -> Workspace {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = Workspace(std::env::temp_dir().join(format!("wire-verbs-{}-{}", std::process::id(), id)));
    for (path, body) in files {
        let path = ws.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    ws
}

impl Workspace {
    fn trace(&self, query: &str) -> String {
        format_trace_text(&run_trace(query, std::slice::from_ref(&self.0)), 4096, false)
    }

    fn ls(&self) -> String {
        format_ls_text(&run_ls(Some(Route), std::slice::from_ref(&self.0)), 4096, false)
    }

    fn from(&self, at: &str) -> String {
        format_from_text(&run_from(at, std::slice::from_ref(&self.0)).unwrap(), 4096, false)
    }

    /// `ROLE file:line` of every row of a trace, `ROLE? file:line` for unresolved ones.
    fn rows(&self, query: &str) -> Vec<String> {
        let res = run_trace(query, std::slice::from_ref(&self.0));
        let hits = res.hits.iter().map(|h| format!("{} {}:{}", h.role.as_tag(), h.file, h.line));
        let open = res.unresolved.iter().map(|u| format!("{}? {}:{}", u.role_hint.as_tag(), u.file, u.line));
        let mut out: Vec<String> = hits.chain(open).collect();
        out.sort();
        out
    }

    fn check(&self, query: &str, expected: &[&str]) {
        let mut want = expected.to_vec();
        want.sort();
        assert_eq!(self.rows(query), want, "{}\n{}", query, self.trace(query));
    }

    /// Every route as `ROLE anchor line`, unresolved ones as `? partial line`.
    fn check_ls(&self, expected: &[&str]) {
        let res = run_ls(Some(Route), std::slice::from_ref(&self.0));
        let hits = res.contracts.iter().flat_map(|c| &c.hits);
        let mut got: Vec<String> = hits
            .map(|h| format!("{} {} {}", h.role.as_tag(), h.anchor, h.line))
            .chain(res.unresolved.iter().map(|u| {
                format!("? {} {}", u.partial_anchor.as_deref().unwrap_or("-"), u.line)
            }))
            .collect();
        got.sort();
        let mut want = expected.to_vec();
        want.sort();
        assert_eq!(got, want);
    }
}

// ---- the verb of a query ------------------------------------------------------

const KITES_PY: &str = r#"
@app.get("/kites/{id}")
def read(id): pass
@app.delete("/kites/{id}")
def drop(id): pass
@app.route("/kites/{id}", methods=["PUT", "PATCH"])
def change(id): pass
@app.route("/kites/{id}", methods=VERBS)
def some(id): pass
"#;

const KITES_TS: &str = r#"
axios.get(`/kites/${id}`);
axios.delete(`/kites/${id}`);
fetch(`/kites/${id}`);
fetch(`/kites/${id}`, { method: "DELETE" });
fetch(`/kites/${id}`, options);
fetch(`/kites/${id}`, { method });
"#;

#[test]
fn a_verb_in_the_query_leaves_out_known_other_verbs() {
    let ws = mk(&[("app.py", KITES_PY), ("web.ts", KITES_TS)]);
    ws.check(
        "DELETE /kites/{id}",
        &[
            "SERVE app.py:4",
            "SERVE app.py:8",
            "CALL web.ts:3",
            "CALL web.ts:5",
            "CALL web.ts:6",
            "CALL web.ts:7",
        ],
    );
    let text = ws.trace("delete /kites/{id}");
    assert!(text.contains("left out: 4 with another verb"), "{}", text);
    ws.check(
        "PATCH /kites/{id}",
        &["SERVE app.py:6", "SERVE app.py:8", "CALL web.ts:6", "CALL web.ts:7"],
    );
    // Nothing is left: the note still says why
    let ws = mk(&[("app.py", "@app.get(\"/kites\")\ndef read(): pass\n")]);
    let text = ws.trace("POST /kites");
    assert!(text.contains("left out: 1 with another verb") && text.contains("(no matches)"), "{}", text);
    // A server that answers GET answers HEAD
    ws.check("HEAD /kites", &["SERVE app.py:1"]);
}

#[test]
fn a_query_without_a_verb_shows_every_verb() {
    let ws = mk(&[("app.py", KITES_PY), ("web.ts", KITES_TS)]);
    assert_eq!(ws.rows("/kites/{id}").len(), 10);
    assert!(!ws.trace("/kites/{id}").contains("left out"));
}

#[test]
fn from_a_handler_follows_its_verb() {
    let ws = mk(&[("app.py", KITES_PY), ("web.ts", KITES_TS)]);
    let text = ws.from("app.py:4");
    assert!(text.contains("web.ts:3") && !text.contains("web.ts:2 "), "{}", text);
    assert!(!text.contains("app.py:2 "), "{}", text);
    assert!(text.contains("left out: 4 with another verb"), "{}", text);
    // The verb is not known: everything, as before
    let text = ws.from("app.py:8");
    assert!(text.contains("web.ts:2 ") && !text.contains("left out"), "{}", text);
}

/// Each file serves or calls `/kites` once per listed verb, one per line; `ANY` is a line whose verb is not known.
#[test]
fn verbs_are_read_in_every_language() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "a.js",
            "const app = express();\napp.post(\"/kites\", h);\napp.all(\"/kites\", h);\napp.route(\"/kites\").get(h).put(auth(x), h);\napp.route(\"/kites\").all(h);\n$.getJSON(\"/kites\");\n$.ajax({ url: \"/kites\", type: \"PUT\" });\naxios({ method: \"post\", url: \"/kites\" });\nxhr.open(\"PUT\", \"/kites\");\n",
            &["POST 2", "ANY 3", "GET 4", "PUT 4", "ANY 5", "GET 6", "PUT 7", "POST 8", "PUT 9"],
        ),
        (
            "nest.ts",
            "@Controller(\"kites\")\nclass K {\n  @Get()\n  a() {}\n  @Post()\n  b() {}\n  @All()\n  c() {}\n}\n",
            &["GET 3", "POST 5", "ANY 7"],
        ),
        (
            "app/kites/route.ts",
            "export async function GET() {}\nexport const POST = h;\nexport { a as PUT, b as DELETE };\n",
            &["GET 1", "POST 2", "PUT 3", "DELETE 3"],
        ),
        (
            "b.py",
            "import requests\n@bp.route(\"/kites\")\ndef a(): pass\n@app.api_route(\"/kites\", methods=[\"POST\"])\ndef b(): pass\nrequests.request(\"PUT\", \"/kites\")\nrequests.request(verb, \"/kites\")\napp.router.add_delete(\"/kites\", h)\napp.add_url_rule(\"/kites\", view_func=h)\n@route(\"/kites\", [\"GET\", \"PUT\"])\ndef c(): pass\n@app.route(\"/kites\", [\"GET\", \"PUT\"])\ndef d(): pass\n@app.route(\"/kites\", VERBS)\ndef e(): pass\n",
            &["GET 2", "POST 4", "PUT 6", "ANY 7", "DELETE 8", "ANY 9", "GET 12", "PUT 12", "ANY 14"],
        ),
        (
            "K.java",
            "@RestController\npublic class K {\n  @GetMapping(\"/kites\")\n  public void a() {}\n  @RequestMapping(value = \"/kites\", method = {RequestMethod.POST, RequestMethod.PUT})\n  public void b() {}\n  @RequestMapping(\"/kites\")\n  public void c() {}\n  @DELETE\n  @Path(\"/kites\")\n  public void d() {}\n  void e() {\n    rest.postForObject(\"/kites\", b, X.class);\n    restTemplate.exchange(\"/kites\", HttpMethod.PUT, b, X.class);\n    web.get()\n        .uri(\"/kites\");\n  }\n}\n",
            &["GET 3", "POST 5", "PUT 5", "ANY 7", "DELETE 10", "POST 13", "PUT 14", "GET 16"],
        ),
        (
            "m.go",
            "package m\n\nfunc f() {\n\tmux.HandleFunc(\"POST /kites\", h)\n\tmux.HandleFunc(\"/kites\", h)\n\thttp.Get(\"http://a:1/kites\")\n\thttp.NewRequest(http.MethodPut, \"http://a:1/kites\", nil)\n\thttp.NewRequest(\"DELETE\", \"http://a:1/kites\", nil)\n}\n",
            &["POST 4", "ANY 5", "GET 6", "PUT 7", "DELETE 8"],
        ),
        (
            "g.go",
            "package g\n\nimport \"github.com/gorilla/mux\"\n\nfunc f() {\n\tr := mux.NewRouter()\n\tr.HandleFunc(\"/kites\", h).Methods(\"GET\", http.MethodPost)\n\tr.Methods(\"PUT\").Path(\"/kites\").HandlerFunc(h)\n}\n",
            &["GET 7", "POST 7", "PUT 8"],
        ),
        (
            "r.rs",
            "fn f() -> Router {\n    Router::new()\n        .route(\"/kites\", get(a).post(b))\n        .route(\"/kites\", axum::routing::delete(c).layer(x))\n        .route(\"/kites\", any(d))\n}\n#[put(\"/kites\")]\nfn e() {}\n",
            &["GET 3", "POST 3", "DELETE 4", "ANY 5", "PUT 7"],
        ),
        (
            "k.kt",
            "fun Route.f() {\n    get(\"/kites\") { }\n    post(\"/kites\") { }\n}\n",
            &["GET 2", "POST 3"],
        ),
    ];
    for (file, body, want) in cases {
        let ws = mk(&[(file, body)]);
        for verb in ["GET", "POST", "PUT", "DELETE"] {
            let mut lines: Vec<String> = want
                .iter()
                .filter_map(|w| w.split_once(' '))
                .filter(|(v, _)| *v == verb || *v == "ANY")
                .map(|(_, line)| line.to_string())
                .collect();
            lines.sort();
            let mut got: Vec<String> = ws
                .rows(&format!("{} /kites", verb))
                .iter()
                .map(|r| r.rsplit(':').next().unwrap().to_string())
                .collect();
            got.sort();
            assert_eq!(got, lines, "{} in {}\n{}", verb, file, ws.trace("/kites"));
        }
    }
}

#[test]
fn broken_source_around_a_route_does_not_panic() {
    for body in ["app.route(\"/kites\"", "app.route(\"/kites\").get(", "x.route(\"/kites\").get(é"] {
        mk(&[("a.js", body), ("a.rs", body), ("a.go", body)]).ls();
    }
}

// ---- clients by name ------------------------------------------------------------

#[test]
fn a_client_by_name_calls_whatever_its_second_argument_is() {
    mk(&[(
        "a.ts",
        r#"
export const find = (axiosInstance: any, filter: object) => axiosInstance.post(`/v1/kites/find`, filter);
apiInstance.post("/kites/a", params);
kiteClient.put("/kites/b", filter);
this.http.post("/kites/c", filter);
kiteApi.patch("/kites/d", filter);
myAxios.post("/kites/e", filter);
axiosInstance.post("/kites/f", (body) => body);
"#,
    )])
    .check_ls(&[
        "CALL /v1/kites/find 2",
        "CALL /kites/a 3",
        "CALL /kites/b 4",
        "CALL /kites/c 5",
        "CALL /kites/d 6",
        "CALL /kites/e 7",
        "CALL /kites/f 8",
    ]);
}

#[test]
fn real_servers_still_serve() {
    mk(&[(
        "a.ts",
        r#"
const apiInstance = express();
apiInstance.get("/kites/a", listKites);
app.get("/kites/b", listKites);
router.post("/kites/c", auth, listKites);
server.get("/kites/d", listKites);
fastify.get("/kites/e", listKites);
fastifyInstance.get("/kites/f", listKites);
serverInstance.get("/kites/g", listKites);
kiteInstance.get("/kites/h", async (req, reply) => 1);
"#,
    )])
    .check_ls(&[
        "SERVE /kites/a 3",
        "SERVE /kites/b 4",
        "SERVE /kites/c 5",
        "SERVE /kites/d 6",
        "SERVE /kites/e 7",
        "SERVE /kites/f 8",
        "SERVE /kites/g 9",
        "SERVE /kites/h 10",
    ]);
    // `instance` is what Fastify plugins call their server
    mk(&[("p.ts", "import { FastifyInstance } from \"fastify\";\ninstance.get(\"/kites\", listKites);\n")])
        .check_ls(&["SERVE /kites 2"]);
}

// ---- base URLs known only at run time ---------------------------------------------

#[test]
fn a_call_below_a_run_time_base_is_a_call() {
    let ws = mk(&[
        (
            "web/a.js",
            r#"
const API_BASE = window.__conf__?.KITES ?? import.meta.env.VITE_KITES ?? "http://localhost:9000";
export const list = () => axios.get(`${API_BASE}/kites/list`);
export const add = (b) => axios.post(API_BASE + "/kites/create", b);
const url = `${API_BASE}/kites/${id}/tail`;
fetch(url);
const v1 = `${API_BASE}/v1`;
fetch(`${v1}/kites/wind`);
const client = axios.create({ baseURL: import.meta.env.VITE_KITES });
client.get("/kites/client");
"#,
        ),
        (
            "svc/b.py",
            "import requests\ndef f(cfg, name):\n    requests.get(f\"{cfg.base}/kites/py\")\n    requests.get(cfg.base + \"/kites/sum\")\n    requests.get(\"{}/kites/fmt\".format(cfg.base))\n",
        ),
    ]);
    ws.check_ls(&[
        "CALL /kites/list 3",
        "CALL /kites/create 4",
        "CALL /kites/*/tail 6",
        "CALL /v1/kites/wind 8",
        "CALL /kites/client 10",
        "CALL /kites/py 3",
        "CALL /kites/sum 4",
        "CALL /kites/fmt 5",
    ]);
    let text = ws.trace("/kites/list");
    assert!(text.contains("[CALL]") && text.contains("[via base `API_BASE`]"), "{}", text);
    assert!(ws.trace("/kites/client").contains("[via base "), "{}", ws.trace("/kites/client"));
}

#[test]
fn only_a_real_path_below_the_base_is_a_call() {
    // No literal segment, or the literal does not start at a slash
    mk(&[(
        "a.js",
        "fetch(`${base}/${id}`);\nfetch(base + \"kites/list\");\nfetch(`${base}kites/list`);\nfetch(`${host}:8080/kites`);\nfetch(base);\nmyClient.get(key);\n",
    )])
    .check_ls(&["? - 1", "? /list 2", "? /list 3", "? /kites 4", "? - 5"]);
    // The same rule for Go
    mk(&[(
        "a.go",
        "package a\n\nfunc f() {\n\thttp.Get(base + \"kites/list\")\n\thttp.Get(base + \"/kites/list\")\n}\n",
    )])
    .check_ls(&["? /list 4", "CALL /kites/list 5"]);
}

#[test]
fn a_server_below_the_prefix_that_a_base_may_hold_gets_a_hint() {
    let ws = mk(&[
        (
            "app.py",
            "@app.get(\"/yard/kites\")\ndef read(): pass\n@app.get(\"/yard/ropes\")\ndef other(): pass\n",
        ),
        ("web.ts", "fetch(`${base}/kites`);\nfetch(`${base}/yard/tails`);\n"),
    ]);
    // Not claimed as a match on either side
    ws.check("/yard/kites", &["SERVE app.py:1", "CALL? web.ts:1"]);
    ws.check("/kites", &["CALL web.ts:1", "SERVE? app.py:1"]);
    ws.check("/yard/ropes", &["SERVE app.py:3"]);
    let text = ws.trace("/yard/kites");
    assert!(text.contains("unresolved:\n  [CALL?]") && text.contains("base `base`"), "{}", text);
    let ls = ws.ls();
    let row = |a: &str| ls.lines().find(|l| l.contains(a)).unwrap_or("").to_string();
    assert!(row(" /yard/kites ").contains("[ORPHAN]  (maybe called at web.ts:1"), "{}", ls);
    assert!(row(" /kites ").contains("[ORPHAN]  (maybe served as /yard/kites"), "{}", ls);
    assert!(row(" /yard/ropes ").ends_with("[ORPHAN]"), "{}", ls);
    assert!(row(" /yard/tails ").ends_with("[ORPHAN]"), "{}", ls);
    // A parameter of the call is not the last word of another route
    let ws = mk(&[
        ("app.py", "@app.get(\"/yard/kites/total\")\ndef read(): pass\n@app.get(\"/yard/ropes/{id}\")\ndef rope(id): pass\n"),
        ("web.ts", "fetch(`${base}/kites/${id}`);\nfetch(`${base}/ropes/${id}`);\n"),
    ]);
    let ls = ws.ls();
    let hinted: Vec<&str> = ls.lines().filter(|l| l.contains("maybe")).collect();
    assert!(hinted.len() == 2 && hinted.iter().all(|l| l.contains("ropes")), "{}", ls);
    // A test that calls it does not say that production does
    let ws = mk(&[
        ("app.py", "@app.get(\"/yard/kites\")\ndef read(): pass\n"),
        ("web.test.ts", "fetch(`${base}/kites`);\n"),
    ]);
    assert!(!ws.ls().contains("maybe called"), "{}", ws.ls());
    // Without a base that may hold a prefix there is nothing to hint at
    let ws = mk(&[
        ("app.py", "@app.get(\"/yard/kites\")\ndef read(): pass\n"),
        ("web.ts", "fetch(\"/kites\");\n"),
    ]);
    ws.check("/kites", &["CALL web.ts:1"]);
    assert!(!ws.ls().contains("maybe"), "{}", ws.ls());
}

#[test]
fn promoted_calls_and_hints_mask_credentials() {
    let secret = "hunter2Kq9ZxW4mPv7T";
    let body = format!(
        "fetch(`${{base}}/kites?api_key={s}&x=1`);\nfetch(env(\"https://bob:{s}@h.test\") + \"/kites\");\nfetch(cfg({{ password: \"{s}\" }}) + \"/ropes/kites\", {{ headers: {{ Authorization: \"Bearer {s}\" }} }});\n",
        s = secret
    );
    let ws = mk(&[("web.ts", &body), ("app.py", "@app.get(\"/yard/kites\")\ndef read(): pass\n")]);
    let roots = std::slice::from_ref(&ws.0);
    let all = [
        ws.trace("/kites"),
        ws.trace("/yard/kites"),
        ws.trace("GET /x/ropes/kites"),
        ws.ls(),
        ws.from("web.ts:3"),
        serde_json::to_string(&run_trace("/yard/kites", roots)).unwrap(),
        serde_json::to_string(&run_trace("/ropes/kites", roots)).unwrap(),
        serde_json::to_string(&run_ls(None, roots)).unwrap(),
        serde_json::to_string(&run_from("web.ts:2", roots).unwrap()).unwrap(),
    ];
    assert!(all[0].contains("[CALL]"), "{}", all[0]);
    for out in all {
        assert!(!out.contains(secret), "{}", out);
    }
}

#[test]
fn an_unknown_scheme_and_host_are_no_part_of_the_path() {
    let ws = mk(&[
        (
            "a.js",
            "fetch(`${location.protocol}//${location.host}/api/kites/a`);\nfetch(`${scheme}://${host}:${port}/api/kites/b`);\nfetch(location.protocol + \"//\" + location.host + \"/api/kites/c\");\nfetch(`${scheme}://kites.test/api/kites/d`);\nfetch(`${base}//kites/e`);\nfetch(`${scheme}://${host}`);\n",
        ),
        (
            "b.py",
            "import requests\nrequests.get(f\"{scheme}://{host}/api/kites/f\")\nrequests.get(\"%s://%s:%s/api/kites/g\" % (s, h, p))\n",
        ),
        ("c.go", "package c\n\nfunc f() {\n\thttp.Get(scheme + \"://\" + host + \"/api/kites/h\")\n}\n"),
    ]);
    ws.check_ls(&[
        "CALL /api/kites/a 1",
        "CALL /api/kites/b 2",
        "CALL /api/kites/c 3",
        "CALL /api/kites/d 4",
        "CALL /kites/e 5",
        "? - 6",
        "CALL /api/kites/f 2",
        "CALL /api/kites/g 3",
        "CALL /api/kites/h 4",
    ]);
}

#[test]
fn a_second_unknown_part_may_be_the_start_of_the_path() {
    // `/list` is only the end of these paths: no match for a server's own `/list`, but a candidate
    let ws = mk(&[
        ("a.ts", "fetch(`${this.base}${this.kind}/list`);\naxios.get(this.base + this.kind + \"/list\");\n"),
        ("b.py", "import requests\nrequests.get(self.base + path + \"/list\")\n"),
        ("c.go", "package c\n\nfunc f() {\n\thttp.Get(base + kind + \"/list\")\n}\n"),
        ("app.py", "@app.get(\"/list\")\ndef read(): pass\n"),
    ]);
    ws.check("/list", &["SERVE app.py:1", "CALL? a.ts:1", "CALL? a.ts:2", "CALL? b.py:2", "CALL? c.go:4"]);
}

#[test]
fn a_password_before_an_unknown_host_is_not_shown() {
    let secret = "hunter2Kq9ZxW4mPv7T";
    let js = format!("fetch(scheme + \"://bob:{secret}@\" + host + \"/kites/a\");\nfetch(`${{scheme}}://bob:{secret}@${{host}}/kites/b`);\n");
    let py = format!("import requests\nrequests.get(\"{{}}://bob:{secret}@kites.test/kites/c\".format(s))\nrequests.get(scheme + \"://bob:{secret}@\" + host + tail)\n");
    let ws = mk(&[("a.js", &js), ("b.py", &py)]);
    let json = serde_json::to_string(&run_ls(None, std::slice::from_ref(&ws.0))).unwrap();
    for out in [ws.ls(), ws.trace("/kites/a"), ws.trace("/kites/c"), json] {
        assert!(out.contains("/kites/") && !out.contains(secret), "{}", out);
    }
}

// ---- unresolved calls that say nothing about the query ------------------------------

#[test]
fn unresolved_calls_must_end_like_the_query() {
    let ws = mk(&[(
        "a.ts",
        "const c = axios.create({ baseURL: pick(\"/a\") });\nfetch(`${base}kites/spin/tail/${id}`);\nfetch(`${base}kites/spin/ropes/${id}`);\nfetch(`${base}kites/spin`);\nfetch(`${base}kites/TAIL/7`);\n",
    )]);
    ws.check("/north/spin/tail/{id}", &["CALL? a.ts:2", "CALL? a.ts:5"]);
}

#[test]
fn text_of_an_unresolved_call_is_compared_by_word() {
    let ws = mk(&[(
        "a.py",
        "import httpx\nasync def send(dest, kites_url, kitesUrl, RED_KITES, kitestring):\n    await client.post(dest)\n    await client.post(kites_url)\n    await client.post(kitesUrl)\n    await client.post(RED_KITES)\n    await client.post(kitestring)\n",
    )]);
    ws.check("/it/kites", &["CALL? a.py:4", "CALL? a.py:5", "CALL? a.py:6"]);
    ws.check("/it/red-kites", &["CALL? a.py:6"]);
}

// ---- Next.js --------------------------------------------------------------------------

#[test]
fn next_base_path_is_part_of_every_file_route() {
    for (config, body) in [
        ("web/next.config.ts", "export default { basePath: \"/harbor\", output: \"standalone\" };\n"),
        ("web/next.config.mjs", "const basePath = '/harbor';\nexport default { basePath };\n"),
        ("web/next.config.js", "const BASE = \"/harbor\";\nmodule.exports = {\n  basePath: BASE,\n};\n"),
    ] {
        let ws = mk(&[
            (config, body),
            ("web/src/app/api/[...path]/route.ts", "export const GET = () => new Response(\"ok\");\n"),
            ("web/pages/api/ropes.ts", "export default function h(req, res) {}\n"),
            ("web/src/lib/client.ts", "axios.get(\"/harbor/api/kites\");\n"),
            ("other/src/app/api/kites/route.ts", "export const GET = () => 1;\n"),
        ]);
        let ls = ws.ls();
        assert!(ls.contains("/harbor/api/** ") && !ls.contains("*/**"), "{}\n{}", config, ls);
        assert!(ls.contains("/harbor/api/ropes ") && ls.contains(" /api/kites "), "{}\n{}", config, ls);
        let rows = ws.rows("/harbor/api/kites");
        assert!(rows.contains(&"CALL web/src/lib/client.ts:1".to_string()), "{:?}", rows);
        assert!(rows.contains(&"SERVE web/src/app/api/[...path]/route.ts:1".to_string()), "{:?}", rows);
        let text = ws.trace("/harbor/api/kites");
        assert!(text.contains(&format!("basePath /harbor ({}:", config)), "{}", text);
    }
}

#[test]
fn a_next_route_is_found_by_its_path_without_the_base_path() {
    let ws = mk(&[
        ("next.config.js", "module.exports = { basePath: \"/harbor\" };\n"),
        ("app/api/kites/route.ts", "export const GET = () => 1;\n"),
        ("lib/a.ts", "fetch(\"/api/kites\");\n"),
    ]);
    ws.check("/api/kites", &["CALL lib/a.ts:1", "SERVE? app/api/kites/route.ts:1"]);
    let text = ws.trace("/api/kites");
    assert!(text.contains("served below basePath /harbor (next.config.js:1)"), "{}", text);
    assert!(ws.trace("/kites").contains("only the end of this path (partial: /harbor/api/kites)"));
}

#[test]
fn next_config_without_a_known_base_path_changes_nothing() {
    for body in [
        "export default { output: \"standalone\" };\n",
        "export default { basePath: \"\" };\n",
        "export default { basePath: process.env.KITES_BASE || \"\" };\n",
        "// basePath: \"/old\"\nexport default {};\n",
    ] {
        let ws = mk(&[
            ("next.config.ts", body),
            ("app/api/kites/route.ts", "export const GET = () => 1;\n"),
            ("app/files/[id]/[...rest]/route.ts", "export const GET = () => 1;\n"),
        ]);
        let ls = ws.ls();
        assert!(ls.contains(" /api/kites ") && ls.contains(" /files/*/** "), "{}\n{}", body, ls);
    }
    // An app of its own inside the first one
    let ws = mk(&[
        ("next.config.ts", "export default { basePath: \"/harbor\" };\n"),
        ("apps/b/next.config.ts", "export default {};\n"),
        ("apps/b/app/api/kites/route.ts", "export const GET = () => 1;\n"),
    ]);
    assert!(ws.ls().contains(" /api/kites "), "{}", ws.ls());
}

#[test]
fn the_end_of_a_served_path_points_to_the_whole_path() {
    let ws = mk(&[(
        "api/router.go",
        "package api\nfunc Routes(r chi.Router) {\n\tr.Route(\"/api/v1\", func(r chi.Router) {\n\t\tr.Post(\"/kites/launch/batch\", h.Batch)\n\t})\n}\n",
    )]);
    assert!(ws.trace("/api/v1/kites/launch/batch").contains("[SERVE] "));
    let text = ws.trace("/kites/launch/batch");
    assert!(text.contains("[SERVE?]") && text.contains("only the end of this path (partial: /api/v1/kites/launch/batch)"), "{}", text);
    // Neighbours: half a segment, another verb, a path that something else serves
    assert!(ws.trace("/ites/launch/batch").contains("(no matches)"));
    assert!(ws.trace("GET /kites/launch/batch").contains("(no matches)"));
    let ws = mk(&[(
        "api/router.go",
        "package api\nfunc Routes(r *gin.Engine) {\n\tr.POST(\"/kites/batch\", a)\n\tr.POST(\"/api/v2/kites/batch\", b)\n}\n",
    )]);
    assert!(!ws.trace("/kites/batch").contains("only the end"));
}

#[test]
fn a_letter_outside_ascii_after_the_equals_sign_does_not_stop_the_run() {
    let ws = mk(&[("src/a.rs", "use axum::Router;\nn=été;\nlet app = Router::new().route(\"/kites\", get(all));\n")]);
    assert!(ws.trace("/kites").contains("[SERVE]"), "{}", ws.trace("/kites"));
}

#[test]
fn keys_of_one_line_keep_one_order() {
    let line = "    environment: { LAMP_URL: x, LAMP_MODE: y, LAMP_SIZE: z, LAMP_COLOR: q, LAMP_NAME: w }\n";
    let ws = mk(&[("docker-compose.yml", &format!("services:\n  a:\n{line}"))]);
    let first = ws.from("docker-compose.yml:3");
    assert!(first.contains("LAMP_SIZE"), "{}", first);
    for _ in 0..12 {
        assert_eq!(ws.from("docker-compose.yml:3"), first);
    }
}
