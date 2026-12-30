//! Base URLs of HTTP clients, prefixes of chained and struct-field routers, and the frameworks around them.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::run_ls;
use wire::model::ContractKind::{self, Env, Route};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ls(files: &[(&str, &str)], kind: ContractKind) -> wire::model::LsResult {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = Workspace(std::env::temp_dir().join(format!("wire-http-{}-{}", std::process::id(), id)));
    for (path, body) in files {
        let path = ws.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    run_ls(Some(kind), std::slice::from_ref(&ws.0))
}

/// Every hit as `ROLE anchor line`, every unresolved site as `? partial line`.
fn check(kind: ContractKind, files: &[(&str, &str)], expected: &[&str]) {
    let result = ls(files, kind);
    let hits = result.contracts.iter().flat_map(|c| &c.hits);
    let mut rows: Vec<String> = hits
        .map(|h| format!("{} {} {}", h.role.as_tag(), h.anchor, h.line))
        .chain(result.unresolved.iter().map(|u| {
            format!("? {} {}", u.partial_anchor.as_deref().unwrap_or("-"), u.line)
        }))
        .collect();
    rows.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(rows, want, "files: {:#?}", files);
}

// ---- JS: which client a name stands for -------------------------------------

#[test]
fn js_client_belongs_to_the_function_that_creates_it() {
    let files = [
        (
            "a.js",
            r#"
export function one() {
  const client = axios.create({ baseURL: "https://api.stripe.com" });
  return client.get("/v1/charges");
}
export function two() {
  const client = axios.create({ baseURL: "http://users:8080/api" });
  return client.get("/users");
}
"#,
        ),
        ("s.js", "const app = express();\napp.get(\"/api/v1/charges\", (req, res) => 1);\n"),
    ];
    check(
        Route,
        &files,
        &["CALL /v1/charges 4", "CALL /api/users 8", "SERVE /api/v1/charges 2"],
    );
    let result = ls(&files, Route);
    let tag = |a: &str| {
        let c = result.contracts.iter().find(|c| c.anchor == a).unwrap();
        (c.orphan, c.external)
    };
    assert_eq!(tag("/v1/charges"), (false, true));
    assert_eq!(tag("/api/v1/charges"), (true, false));
}

#[test]
fn js_client_scopes_classes_shadows_and_fallbacks() {
    check(
        Route,
        &[(
            "a.ts",
            r#"
class Orders {
  private c = ky.create({ prefixUrl: "http://a:1/one" });
  list() {
    return this.c.get("/x");
  }
}
class Users {
  private c = ky.create({ prefixUrl: "http://b:1/two" });
  list() {
    return this.c.get("/y");
  }
}
"#,
        )],
        &["CALL /one/x 5", "CALL /two/y 11"],
    );
    // A local client hides the module's own only where it lives
    check(
        Route,
        &[(
            "a.js",
            r#"
function before() {
  return c.get("/s");
}
const c = axios.create({ baseURL: "http://a:1/outer" });
function inner() {
  const c = axios.create({ baseURL: "http://b:1/inner" });
  return c.get("/y");
}
function after() {
  return c.get("/t");
}
"#,
        )],
        &["CALL /outer/s 3", "CALL /inner/y 8", "CALL /outer/t 11"],
    );
    // Set in one method, used in the others; two classes in one file are ambiguous there
    let class = |name: &str, base: &str| {
        format!(
            "class {} {{\n  constructor() {{\n    this.c = axios.create({{ baseURL: \"{}\" }});\n  }}\n  list() {{\n    return this.c.get(\"/x\");\n  }}\n}}\n",
            name, base
        )
    };
    check(Route, &[("a.js", &class("A", "/one"))], &["CALL /one/x 6"]);
    let two = class("A", "/one") + &class("B", "/two");
    check(Route, &[("a.js", &two)], &["? /x 6", "? /x 14"]);
}

#[test]
fn js_local_client_does_not_replace_an_imported_one() {
    check(
        Route,
        &[
            ("api.js", "export const c = axios.create({ baseURL: \"/api/v1\" });\n"),
            (
                "a.js",
                r#"
import { c } from "./api";
export function users() {
  return c.get("/users");
}
export function inner() {
  const c = axios.create({ baseURL: "http://b:1/inner" });
  return c.get("/y");
}
export function orders() {
  return c.get("/orders");
}
"#,
            ),
        ],
        &["CALL /api/v1/users 4", "CALL /inner/y 8", "CALL /api/v1/orders 11"],
    );
}

// ---- Go: chained and struct-field routers -----------------------------------

const GIN_SERVER: &str = r#"package api

import "github.com/gin-gonic/gin"

const usersPath = "/api/users"

type Server struct {
	r *gin.Engine
}
"#;

#[test]
fn go_chained_group_keeps_its_prefix() {
    check(
        Route,
        &[(
            "a.go",
            r#"package a

import "github.com/gin-gonic/gin"

func f() {
	r := gin.Default()
	r.Group("/lit").GET("/bulbs", h)
	r.Group(cfg.Prefix).GET("/lamps", h)
	r.Group("/a").Group("/b", auth(x)).GET("/c", h)
	r.Use(mw).GET("/plain", h).POST("/other", h)
	g := r.Group("/d").Group("/e")
	g.GET("/f", h)
}
"#,
        )],
        &[
            "SERVE /lit/bulbs 7",
            "? /lamps 8",
            "SERVE /a/b/c 9",
            "SERVE /plain 10",
            "SERVE /other 10",
            "SERVE /d/e/f 12",
        ],
    );
    check(
        Route,
        &[(
            "a.go",
            r#"package a

import "github.com/gorilla/mux"

func f() {
	r := mux.NewRouter()
	r.PathPrefix("/v1").Subrouter().HandleFunc("/orders", h)
	r.PathPrefix("/v2").Methods("GET").Path("/users").HandlerFunc(h)
}
"#,
        )],
        &["SERVE /v1/orders 7", "SERVE /v2/users 8"],
    );
}

#[test]
fn go_struct_field_router_with_its_type_in_another_file() {
    check(
        Route,
        &[
            ("server.go", GIN_SERVER),
            (
                "routes.go",
                r#"package api

func (s *Server) routes() {
	g := s.r.Group(cfg.Prefix)
	g.GET("/lamps", s.list)
	v := s.r.Group("/v1")
	v.GET("/bulbs", s.list)
	s.r.Group("/v2").GET("/orders", s.list)
	s.r.Group(cfg.Prefix).POST("/orders", s.add)
	s.r.GET(paths.Lamps, s.list)
}
"#,
            ),
        ],
        &[
            "? /lamps 5",
            "SERVE /v1/bulbs 7",
            "SERVE /v2/orders 8",
            "? /orders 9",
            "? - 10",
        ],
    );
}

#[test]
fn go_struct_field_router_with_a_named_path() {
    let routes = format!(
        "{}\nfunc (s *Server) routes() {{\n\ts.r.GET(usersPath, s.list)\n\ts.r.GET(paths.Lamps, s.list)\n}}\n",
        GIN_SERVER
    );
    check(Route, &[("server.go", &routes)], &["SERVE /api/users 12", "? - 13"]);
    // Stores, loggers and a local variable of the same name register nothing
    check(
        Route,
        &[(
            "server.go",
            r#"package api

import "github.com/go-chi/chi/v5"

const usersKey = "/registry/users"

type Server struct {
	r chi.Router
}

func (s *Server) routes(ctx context.Context) {
	s.r.Get(paths.Lamps, s.list)
	r := newReader()
	r.Get(ctx, s.key)
	kvs.Put(usersKey, v)
	s.cache.Get(usersKey, s.fallback)
	log.Info("x", zap.Any(s.name, s.value))
	attr := slog.Group(s.name, s.value)
	m.EXPECT().Get("/registry/users", v.x)
}
"#,
        )],
        &["? - 12"],
    );
}

#[test]
fn go_chi_with_on_a_struct_field() {
    check(
        Route,
        &[(
            "server.go",
            r#"package api

import "github.com/go-chi/chi/v5"

type Server struct {
	mux chi.Router
}

func (s *Server) routes() {
	s.mux.With(paginate).Get("/articles", s.list)
	s.mux.With(paginate, auth(s.keys)).With(b).Post("/articles", create)
	s.mux.Get("/plain", s.list)
	s.mux.With(admin).Route("/admin", func(r chi.Router) {
		r.Get("/users", s.list)
	})
}
"#,
        )],
        &[
            "SERVE /articles 10",
            "SERVE /articles 11",
            "SERVE /plain 12",
            "SERVE /admin/users 14",
        ],
    );
}

#[test]
fn go_mount_behind_middleware() {
    check(
        Route,
        &[
            (
                "main.go",
                r#"package main

import (
	"example.com/shop/orders"
	"example.com/shop/users"
	"github.com/go-chi/chi/v5"
)

func Router() chi.Router {
	r := chi.NewRouter()
	r.With(auth).Mount("/orders", orders.Routes())
	r.Group("/v2").Mount("/users", users.Routes())
	return r
}
"#,
            ),
            (
                "orders/orders.go",
                "package orders\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc Routes() chi.Router {\n\tr := chi.NewRouter()\n\tr.Get(\"/{id}\", get)\n\treturn r\n}\n",
            ),
            (
                "users/users.go",
                "package users\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc Routes() chi.Router {\n\tr := chi.NewRouter()\n\tr.Get(\"/all\", get)\n\treturn r\n}\n",
            ),
        ],
        &["SERVE /orders/* 7", "SERVE /v2/users/all 7"],
    );
}

// ---- Spring -----------------------------------------------------------------

#[test]
fn spring_uri_components_builder() {
    check(
        Route,
        &[(
            "A.java",
            r#"
class A {
  void f() {
    URI u = UriComponentsBuilder.fromHttpUrl("http://users:8080").path("/api/x").build().toUri();
    String s = UriComponentsBuilder
        .fromUriString("http://users:8080/api")
        .queryParam("q", 1)
        .pathSegment("orders", id)
        .toUriString();
    rest.getForObject(UriComponentsBuilder.fromHttpUrl(base).path("/api/y").toUriString(), X.class);
    URI v = UriComponentsBuilder.fromHttpUrl(props.getUrl()).path("/api/z").build().toUri();
    URI back = UriComponentsBuilder.fromUriString(redirect).build().toUri();
  }
}
"#,
        )],
        &["CALL /api/x 4", "CALL /api/orders/* 5", "CALL /api/y 10", "CALL /api/z 11"],
    );
}

#[test]
fn spring_required_property() {
    check(
        Env,
        &[(
            "A.java",
            r#"
class A {
  void f() {
    String s = env.getRequiredProperty("app.x");
    String t = environment.getRequiredProperty("app.y", String.class) + env.getProperty("app.z");
  }
}
"#,
        )],
        &["CONFIG_READ app.x 4", "CONFIG_READ app.y 5", "CONFIG_READ app.z 5"],
    );
}

// ---- time -------------------------------------------------------------------

#[test]
fn large_generated_files_stay_linear() {
    let n = if cfg!(debug_assertions) { 8_000 } else { 32_000 };
    let mut go = "package a\n\nimport \"net/http\"\n\nfunc f() {\n\tmux := http.NewServeMux()\n".to_string();
    for i in 0..n {
        go += &format!("\tmux.Handle(\"/r{i}/\", h)\n\thttp.Get(\"http://a:1/r{i}/z\")\n");
    }
    let start = std::time::Instant::now();
    ls(&[("x.go", &(go + "}\n"))], Route);
    let chain = "package a\n\nimport \"github.com/gofiber/fiber/v2\"\n\nfunc f() {\n\tapp := fiber.New()\n\tapp".to_string();
    ls(&[("x.go", &(chain + &".Get(\"/x\", h)".repeat(3000) + "\n}\n"))], Route);
    ls(&[("a.js", &"a = `x ${ y\n".repeat(n))], Route);
    assert!(start.elapsed().as_secs() < 12, "{:?}", start.elapsed());
}
