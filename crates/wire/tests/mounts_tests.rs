//! Where routers are mounted: reported cases of lost, wrong and phantom prefixes.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::run_ls;
use wire::model::ContractKind::Route;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn mk(files: &[(&str, &str)]) -> TempWorkspace {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("wire-mounts-{}-{}", std::process::id(), id));
    let _ = fs::remove_dir_all(&root);
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    TempWorkspace { root }
}

/// Every route as `ROLE anchor file:line`, unresolved ones as `? partial file:line`.
fn check(files: &[(&str, &str)], expected: &[&str]) {
    let ws = mk(files);
    let res = run_ls(Some(Route), std::slice::from_ref(&ws.root));
    let hits = res.contracts.iter().flat_map(|c| &c.hits);
    let mut got: Vec<String> = hits
        .map(|h| format!("{} {} {}:{}", h.role.as_tag(), h.anchor, h.file, h.line))
        .collect();
    got.extend(res.unresolved.iter().map(|u| {
        let partial = u.partial_anchor.as_deref().unwrap_or("-");
        format!("? {} {}:{}", partial, u.file, u.line)
    }));
    got.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want, "files: {:#?}", files);
}

// ---- Block parameters --------------------------------------------------------

#[test]
fn a_closed_function_is_not_the_header_of_the_next_block() {
    check(
        &[("main.go", "package main\n\nimport (\n\t\"net/http\"\n\t\"github.com/gin-gonic/gin\"\n)\n\nfunc main() {\n\tr := gin.Default()\n\tr.GET(\"/ping\", func(c *gin.Context) {\n\t\tc.JSON(200, \"pong\")\n\t})\n\tv1 := r.Group(\"/v1\")\n\t{\n\t\tv1.GET(\"/users\", list)\n\t}\n\tr.Run()\n}\n")],
        &["SERVE /ping main.go:10", "SERVE /v1/users main.go:15"],
    );
    check(
        &[("a.js", "function a(x) {\n  return x\n}\nconst url = '/api/a'\nif (cond) {\n  fetch(url)\n}\n")],
        &["CALL /api/a a.js:6"],
    );
    // A type closes before the body opens; the parameters still hide the outer name.
    check(
        &[("b.ts", "const url = '/api/a'\nfunction c(url: string): { a: string } {\n  fetch(url)\n}\n")],
        &["? - b.ts:3"],
    );
}

// ---- Go ------------------------------------------------------------------------

#[test]
fn go_each_router_parameter_has_its_own_prefix() {
    let setup = "func setup(pub *gin.RouterGroup, admin *gin.RouterGroup) {\n\tpub.GET(\"/a\", a)\n\tadmin.GET(\"/b\", b)\n}\n";
    let main = format!("package main\n\nimport \"github.com/gin-gonic/gin\"\n\nfunc main() {{\n\tr := gin.Default()\n\tpub := r.Group(\"/v1\")\n\tadmin := r.Group(\"/admin\")\n\tsetup(pub, admin)\n}}\n\n{setup}");
    check(
        &[("go.mod", "module example.com/shop\n"), ("main.go", &main)],
        &["SERVE /v1/a main.go:13", "SERVE /admin/b main.go:14"],
    );
    // Another file, arguments between the routers, and names that share a type
    check(
        &[
            ("go.mod", "module example.com/shop\n"),
            ("main.go", "package main\n\nimport (\n\t\"example.com/shop/users\"\n\t\"github.com/gin-gonic/gin\"\n)\n\nfunc main() {\n\tr := gin.Default()\n\tusers.Register(db, r.Group(\"/public\"), r.Group(\"/private\"))\n}\n"),
            ("users/u.go", "package users\n\nimport \"github.com/gin-gonic/gin\"\n\nfunc Register(db *sql.DB, pub, priv *gin.RouterGroup) {\n\tpub.GET(\"/a\", a)\n\tpriv.GET(\"/b\", b)\n\tnested(priv.Group(\"/n\"))\n}\n\nfunc nested(g *gin.RouterGroup) {\n\tg.GET(\"/c\", c)\n}\n"),
        ],
        &["SERVE /public/a users/u.go:6", "SERVE /private/b users/u.go:7", "SERVE /private/n/c users/u.go:12"],
    );
}

#[test]
fn go_the_engine_itself_and_with_are_routers_too() {
    check(
        &[("main.go", "package main\n\nimport \"github.com/gin-gonic/gin\"\n\nfunc main() {\n\tr := gin.Default()\n\tusers(r.Group(\"/v1\"))\n\tusers(&r.RouterGroup)\n}\n\nfunc users(g *gin.RouterGroup) {\n\tg.GET(\"/x\", h)\n}\n")],
        &["SERVE /v1/x main.go:12", "SERVE /x main.go:12"],
    );
    check(
        &[("main.go", "package main\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc main() {\n\tr := chi.NewRouter()\n\tr.With(auth).Mount(\"/p\", users())\n\tr.Mount(\"/u\", users())\n\tr.With(auth).Route(\"/q\", func(r chi.Router) {\n\t\tr.Get(\"/z\", h)\n\t})\n}\n\nfunc users() chi.Router {\n\tr := chi.NewRouter()\n\tr.Get(\"/x\", h)\n\treturn r\n}\n")],
        &["SERVE /p/x main.go:16", "SERVE /u/x main.go:16", "SERVE /q/z main.go:10"],
    );
}

#[test]
fn go_only_the_returned_router_is_mounted() {
    let api = |ret: &str| {
        format!("package main\n\nimport (\n\t\"net/http\"\n\n\t\"github.com/go-chi/chi/v5\"\n)\n\nfunc main() {{\n\tr := chi.NewRouter()\n\tr.Mount(\"/api\", api())\n}}\n\nfunc api() http.Handler {{\n\tr := chi.NewRouter()\n\tr.Get(\"/a\", a)\n\tinternal := chi.NewRouter()\n\tinternal.Get(\"/metrics\", m)\n\tgo http.ListenAndServe(\":9\", internal)\n\treturn {ret}\n}}\n")
    };
    let expected = ["SERVE /api/a main.go:16", "SERVE /metrics main.go:18"];
    check(&[("main.go", &api("r"))], &expected);
    check(&[("main.go", &api("cors(r)"))], &expected);
}

#[test]
fn go_a_subrouter_built_in_the_argument_keeps_every_prefix() {
    check(
        &[
            ("go.mod", "module example.com/shop\n"),
            ("main.go", "package main\n\nimport (\n\t\"example.com/shop/users\"\n\t\"github.com/gorilla/mux\"\n)\n\nfunc main() {\n\tr := mux.NewRouter()\n\tapi := r.PathPrefix(\"/api\").Subrouter()\n\tusers.Register(api.PathPrefix(\"/users\").Subrouter())\n}\n"),
            ("users/u.go", "package users\n\nimport \"github.com/gorilla/mux\"\n\nfunc Register(r *mux.Router) {\n\tr.HandleFunc(\"/{id}\", one)\n}\n"),
        ],
        &["SERVE /api/users/* users/u.go:6"],
    );
}

// ---- JavaScript and TypeScript ---------------------------------------------------

const EXPRESS_USERS: &str =
    "const router = require('express').Router();\nrouter.get('/a', h);\nmodule.exports = router;\n";

#[test]
fn js_an_http_client_given_to_use_is_not_a_router() {
    check(
        &[("main.js", "import Vue from 'vue';\nimport VueAxios from 'vue-axios';\nimport axios from 'axios';\nVue.use(VueAxios, axios);\naxios.post('/api/users', { a: 1 });\n")],
        &["CALL /api/users main.js:5"],
    );
    check(
        &[
            ("main.js", "import Vue from 'vue';\nimport VueAxios from 'vue-axios';\nimport http from './http';\nVue.use(VueAxios, http);\nhttp.post('/api/users', { a: 1 });\n"),
            ("http.js", "import axios from 'axios';\nexport default axios.create({ baseURL: '/v1' });\n"),
        ],
        &["CALL /v1/api/users main.js:5"],
    );
    // `baseUrl` makes a module of the project look like a package
    check(
        &[
            ("src/users/index.ts", "import { app } from 'server';\nconst users = Router();\napp.use('/users', users);\nusers.get('/a', auth, h);\n"),
            ("src/server.ts", "export const app = express();\n"),
        ],
        &["SERVE /users/a src/users/index.ts:4"],
    );
    // A router that only its mount gives away
    check(
        &[("r.js", "const app = express();\nconst api = makeRouter();\napp.use('/v1', api);\napi.get('/x', auth, h);\n")],
        &["SERVE /v1/x r.js:4"],
    );
}

#[test]
fn js_the_same_import_name_twice_follows_its_scope() {
    check(
        &[
            ("app.js", "const app = require('express')();\nfunction one() {\n  const router = require('./users');\n  app.use('/users', router);\n}\nfunction two() {\n  const router = require('./posts');\n  app.use('/posts', router);\n}\n"),
            ("users.js", "const router = require('express').Router();\nrouter.get('/u', h);\nmodule.exports = router;\n"),
            ("posts.js", "const router = require('express').Router();\nrouter.get('/p', h);\nmodule.exports = router;\n"),
        ],
        &["SERVE /users/u users.js:2", "SERVE /posts/p posts.js:2"],
    );
}

#[test]
fn js_a_mount_on_an_imported_router_keeps_the_prefix_of_that_router() {
    check(
        &[
            ("server.js", "const express = require('express');\nconst app = express();\nconst api = require('./api');\napi.use('/users', require('./users'));\napp.use('/api', api);\n"),
            ("api.js", "const router = require('express').Router();\nrouter.get('/x', h);\nmodule.exports = router;\n"),
            ("users.js", EXPRESS_USERS),
        ],
        &["SERVE /api/users/a users.js:2", "SERVE /api/x api.js:2"],
    );
    // Routes added to an imported router
    check(
        &[
            ("app.js", "const app = require('express')();\nconst api = require('./api');\napp.use('/api', api);\n"),
            ("api.js", "const router = require('express').Router();\nmodule.exports = router;\n"),
            ("more.js", "const api = require('./api');\napi.get('/more', auth, h);\n"),
        ],
        &["SERVE /api/more more.js:2"],
    );
}

#[test]
fn js_cyclic_barrels_end_at_once() {
    let mut files = vec![(
        "app.ts".to_string(),
        "import express from 'express';\nimport { f0 } from './b';\nconst app = express();\napp.use('/u', f0);\n".to_string(),
    )];
    let index: String = (0..60).map(|i| format!("export * from './m{i}';\n")).collect();
    files.push(("b/index.ts".into(), index));
    for i in 0..60 {
        files.push((
            format!("b/m{i}.ts"),
            format!("import {{ Router }} from 'express';\nexport * from '.';\nexport const f{i} = Router();\nf{i}.get('/x{i}', h);\n"),
        ));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(p, b)| (p.as_str(), b.as_str())).collect();
    let ws = mk(&files);
    let started = std::time::Instant::now();
    let res = run_ls(Some(Route), std::slice::from_ref(&ws.root));
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    assert!(res.contracts.iter().any(|c| c.anchor == "/u/x0"));
}

#[test]
fn js_a_config_object_in_module_exports_names_the_path() {
    let server = "const app = require('express')();\nconst config = require('./config');\napp.use(config.API, require('./users'));\n";
    let users = "const router = require('express').Router();\nrouter.get('/users/list', h);\nmodule.exports = router;\n";
    for config in [
        "module.exports = { API: '/api/v3' };\n",
        "module.exports = {\n  API: '/api/v3',\n};\n",
        "export default {\n  API: '/api/v3',\n};\n",
    ] {
        check(
            &[("server.js", server), ("config.js", config), ("users.js", users)],
            &["SERVE /api/v3/users/list users.js:2"],
        );
    }
}

#[test]
fn js_index_files_and_directories_in_the_import_path() {
    let api = "import { Router } from 'express';\nconst router = Router();\nrouter.get('/a', h);\nexport default router;\n";
    check(
        &[
            ("src/index.ts", "import express from 'express';\nimport api from './routes/index.js';\nconst app = express();\napp.use('/api', api);\n"),
            ("src/routes/index.ts", api),
        ],
        &["SERVE /api/a src/routes/index.ts:3"],
    );
    check(
        &[
            ("app.js", "const app = require('express')();\napp.use('/api', require('./routes/index'));\n"),
            ("routes/index.js", EXPRESS_USERS),
        ],
        &["SERVE /api/a routes/index.js:2"],
    );
    check(
        &[
            ("server.js", "const app = require('express')();\napp.use('/f', require('./users'));\napp.use('/d', require('./users/'));\n"),
            ("users.js", "const router = require('express').Router();\nrouter.get('/file', h);\nmodule.exports = router;\n"),
            ("users/index.js", "const router = require('express').Router();\nrouter.get('/dir', h);\nmodule.exports = router;\n"),
        ],
        &["SERVE /f/file users.js:2", "SERVE /d/dir users/index.js:2"],
    );
}

#[test]
fn js_more_export_import_and_mount_forms() {
    let app = "const app = require('express')();\napp.use('/u', require('./users'));\n";
    check(
        &[("app.js", app), ("users.js", &EXPRESS_USERS.replace("module.exports", "exports = module.exports"))],
        &["SERVE /u/a users.js:2"],
    );
    check(
        &[
            ("app.js", app),
            ("users.js", "const express = require('express');\nconst router = module.exports = express.Router();\nrouter.get('/a', h);\n"),
        ],
        &["SERVE /u/a users.js:3"],
    );
    check(
        &[
            ("app.ts", "import express = require('express');\nimport users = require('./users');\nconst app = express();\napp.use('/u', users);\n"),
            ("users.ts", "import { Router } from 'express';\nconst router = Router();\nrouter.get('/a', h);\nexport = router;\n"),
        ],
        &["SERVE /u/a users.ts:3"],
    );
    check(
        &[
            ("app.ts", "import express from 'express';\nimport { users } from './routes';\nconst app = express();\napp.use('/u', users.router);\n"),
            ("routes.ts", "export * as users from './users';\n"),
            ("users.ts", "import { Router } from 'express';\nexport const router = Router();\nrouter.get('/a', h);\n"),
        ],
        &["SERVE /u/a users.ts:3"],
    );
    check(
        &[
            ("app.js", "const app = require('express')();\nconst users = require('./users');\napp.use('/u', [auth, users]);\n"),
            ("users.js", EXPRESS_USERS),
        ],
        &["SERVE /u/a users.js:2"],
    );
    check(
        &[
            ("app.ts", "import { Elysia } from 'elysia';\nimport { users } from './users';\nnew Elysia().group('/v1', (app) => app.use(users)).listen(3000);\n"),
            ("users.ts", "import { Elysia } from 'elysia';\nexport const users = new Elysia({ prefix: '/users' });\nusers.get('/a', () => 1);\n"),
        ],
        &["SERVE /v1/users/a users.ts:3"],
    );
}

// ---- Rust ------------------------------------------------------------------------

#[test]
fn rust_a_shadowed_router_keeps_the_prefix_of_the_earlier_one() {
    check(
        &[("src/main.rs", "use axum::{routing::get, Router};\nfn app() -> Router {\n    let api = Router::new().route(\"/a\", get(h));\n    let api = Router::new().nest(\"/api\", api);\n    api\n}\n")],
        &["SERVE /api/a src/main.rs:3"],
    );
    check(
        &[("src/main.rs", "use axum::{routing::get, Router};\nfn main() {\n    let app = Router::new().route(\"/a\", get(h));\n    let app = Router::new().nest(\"/api\", app).route(\"/health\", get(h));\n    serve(app);\n}\n")],
        &["SERVE /api/a src/main.rs:3", "SERVE /health src/main.rs:4"],
    );
    // The same router goes on: `app = app.route(...)`
    check(
        &[("src/main.rs", "use axum::{routing::get, Router};\nfn app() -> Router {\n    let mut api = Router::new().route(\"/a\", get(h));\n    api = api.route(\"/b\", get(h));\n    Router::new().nest(\"/api\", api)\n}\n")],
        &["SERVE /api/a src/main.rs:3", "SERVE /api/b src/main.rs:4"],
    );
    let conditional = |value: &str| {
        format!("use axum::{{routing::get, Router}};\nfn app() -> Router {{\n    let app = Router::new().route(\"/a\", get(h));\n    let app = {value};\n    app\n}}\nfn main() {{\n    let root = Router::new().nest(\"/root\", app());\n}}\n")
    };
    for value in ["if dev { app.layer(x) } else { app }", "with_docs(app)"] {
        check(&[("src/main.rs", &conditional(value))], &["SERVE /root/a src/main.rs:3"]);
    }
    check(
        &[("src/main.rs", &conditional("if sub { Router::new().nest(\"/sub\", app) } else { app }"))],
        &["SERVE /root/a src/main.rs:3", "SERVE /root/sub/a src/main.rs:3"],
    );
}

#[test]
fn rust_a_function_that_returns_another_router_passes_its_prefix_on() {
    check(
        &[
            ("src/main.rs", "use axum::Router;\nmod users;\nfn app() -> Router {\n    Router::new().nest(\"/v1\", v1()).nest(\"/u\", users::router())\n}\nfn v1() -> Router {\n    users::router()\n}\n"),
            ("src/users.rs", "use axum::{routing::get, Router};\npub fn router() -> Router {\n    Router::new().route(\"/a\", get(h))\n}\n"),
        ],
        &["SERVE /u/a src/users.rs:3", "SERVE /v1/a src/users.rs:3"],
    );
}

#[test]
fn rust_inline_modules_keep_their_routers_apart() {
    let module = |name: &str, path: &str| {
        format!("mod {name} {{\n    use axum::{{routing::get, Router}};\n    pub fn router() -> Router {{\n        Router::new().route(\"{path}\", get(h))\n    }}\n}}\n")
    };
    let main = format!(
        "use axum::Router;\n\nfn app() -> Router {{\n    Router::new()\n        .nest(\"/users\", users::router())\n        .nest(\"/posts\", posts::router())\n}}\n\n{}\n{}",
        module("users", "/a"),
        module("posts", "/b")
    );
    check(
        &[("src/main.rs", &main)],
        &["SERVE /users/a src/main.rs:12", "SERVE /posts/b src/main.rs:19"],
    );
}

#[test]
fn rust_a_nest_in_a_test_module_is_no_mount() {
    check(
        &[
            ("src/main.rs", "use axum::Router;\nmod users;\nfn app() -> Router {\n    Router::new().nest(\"/users\", users::router())\n}\n"),
            ("src/users.rs", "use axum::{routing::get, Router};\npub fn router() -> Router {\n    Router::new().route(\"/a\", get(h))\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[tokio::test]\n    async fn t() {\n        let app = Router::new().nest(\"/test\", router());\n    }\n}\n"),
        ],
        &["SERVE /users/a src/users.rs:3"],
    );
}

#[test]
fn rust_handlers_of_other_modules_get_the_rocket_and_actix_prefix() {
    check(
        &[
            ("src/main.rs", "mod users;\n#[launch]\nfn rocket() -> _ {\n    rocket::build().mount(\"/users\", routes![users::list])\n}\n"),
            ("src/users.rs", "#[get(\"/\")]\npub fn list() {}\n"),
        ],
        &["SERVE /users src/users.rs:1"],
    );
    check(
        &[
            ("src/main.rs", "mod users;\nfn main() {\n    App::new().service(web::scope(\"/api\").service(users::list));\n}\n"),
            ("src/users.rs", "#[get(\"/users\")]\npub async fn list() {}\n"),
        ],
        &["SERVE /api/users src/users.rs:1"],
    );
}

// ---- Python ------------------------------------------------------------------------

#[test]
fn python_the_same_import_name_twice_follows_its_order() {
    let bp = |path: &str| {
        format!("from flask import Blueprint\nbp = Blueprint('bp', __name__)\n@bp.route('{path}')\ndef h(): ...\n")
    };
    check(
        &[
            ("app.py", "from flask import Flask\n\ndef create_app():\n    app = Flask(__name__)\n    from auth import bp\n    app.register_blueprint(bp, url_prefix='/auth')\n    from blog import bp\n    app.register_blueprint(bp, url_prefix='/blog')\n    return app\n"),
            ("auth.py", &bp("/login")),
            ("blog.py", &bp("/list")),
        ],
        &["SERVE /auth/login auth.py:3", "SERVE /blog/list blog.py:3"],
    );
}

#[test]
fn python_routes_on_an_imported_router_get_its_prefix() {
    check(
        &[
            ("app/__init__.py", "from flask import Flask\nfrom app.auth import bp\napp = Flask(__name__)\napp.register_blueprint(bp, url_prefix='/auth')\n"),
            ("app/auth/__init__.py", "from flask import Blueprint\nbp = Blueprint('auth', __name__)\nfrom app.auth import routes\n"),
            ("app/auth/routes.py", "from app.auth import bp\n\n@bp.route('/login')\ndef login(): ...\n"),
        ],
        &["SERVE /auth/login app/auth/routes.py:3"],
    );
    // The router's own prefix counts as well, mounted or not.
    check(
        &[
            ("main.py", "from fastapi import FastAPI\nfrom api import api_router\nimport users\napp = FastAPI()\napp.include_router(api_router, prefix='/v1')\n"),
            ("api.py", "from fastapi import APIRouter\napi_router = APIRouter(prefix='/api')\nalone = APIRouter(prefix='/alone')\n"),
            ("users.py", "from api import api_router, alone\n\n@api_router.get('/a')\ndef a(): ...\n\n@alone.get('/b')\ndef b(): ...\n"),
        ],
        &["SERVE /v1/api/a users.py:3", "SERVE /alone/b users.py:6"],
    );
    // A router of the file itself is not the imported one of the same name.
    check(
        &[
            ("app.py", "from a import router\napp = FastAPI()\napp.include_router(router, prefix='/x')\ndef t():\n    router = APIRouter()\n    @router.get('/t')\n    def f(): ...\n"),
            ("a.py", "router = APIRouter(prefix='/own')\n@router.get('/1')\ndef f(): ...\n"),
        ],
        &["SERVE /x/own/1 a.py:2", "SERVE /t app.py:6"],
    );
}

#[test]
fn python_a_mount_on_an_imported_router_keeps_the_prefix_of_that_router() {
    check(
        &[
            ("main.py", "from fastapi import FastAPI\nfrom api import api_router\nimport registry\napp = FastAPI()\napp.include_router(api_router, prefix='/api/v1')\n"),
            ("api.py", "from fastapi import APIRouter\napi_router = APIRouter()\n"),
            ("registry.py", "from api import api_router\nimport users\napi_router.include_router(users.router, prefix='/users')\n"),
            ("users.py", "from fastapi import APIRouter\nrouter = APIRouter()\n@router.get('/a')\ndef a(): ...\n"),
        ],
        &["SERVE /api/v1/users/a users.py:3"],
    );
}

#[test]
fn python_urls_of_an_imported_drf_router_get_the_include_path() {
    check(
        &[
            ("proj/urls.py", "from django.urls import include, path\nfrom api.routers import router\nurlpatterns = [path('api/', include(router.urls))]\n"),
            ("api/routers.py", "from rest_framework.routers import DefaultRouter\nrouter = DefaultRouter()\nrouter.register('users', UserViewSet)\n"),
        ],
        &["SERVE /api/users api/routers.py:3", "SERVE /api/users/* api/routers.py:3"],
    );
}
