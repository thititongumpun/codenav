//! End-to-end regressions: each case runs the real CLI path on a small repo.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Parser;
use serde_json::Value;

use crate::{run_cli, AppError, Cli};

struct Repo(PathBuf);

impl Repo {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "twgrep-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        for (rel, content) in files {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        Repo(dir)
    }

    fn run(&self, args: &[&str]) -> Result<String, AppError> {
        let root = self.0.to_str().unwrap();
        let argv = [&["twgrep"], args, &["--root", root]].concat();
        run_cli(Cli::try_parse_from(argv).unwrap())
    }

    /// Markdown for `compare`, checked against the default budget.
    fn md(&self, refs: [&str; 2], target: &str) -> String {
        let out = self.run(&["compare", refs[0], refs[1], "--target", target]).unwrap();
        assert!(out.len() <= 4096, "{} bytes", out.len());
        out
    }

    fn json(&self, refs: [&str; 2], target: &str) -> Value {
        let out = self
            .run(&["compare", refs[0], refs[1], "--target", target, "--json"])
            .unwrap();
        serde_json::from_str(&out).unwrap()
    }

    /// `(normalized path, target present)` for every consensus slot.
    fn slots(&self, refs: [&str; 2], target: &str) -> Vec<(String, bool)> {
        self.json(refs, target)["consensus_slots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["normalized_path"].as_str().unwrap().to_string(),
                    s["target_present"].as_bool().unwrap(),
                )
            })
            .collect()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(Path::new(&self.0));
    }
}

const ORDERS: [&str; 2] = ["CreateOrder", "CancelOrder"];

fn slot(path: &str, present: bool) -> Vec<(String, bool)> {
    vec![(path.to_string(), present)]
}

#[test]
fn mention_inside_another_features_file_is_not_target_evidence() {
    let repo = Repo::new(&[
        ("src/CreateOrderHandler.java", "class CreateOrderHandler {}\n"),
        (
            "src/CancelOrderHandler.java",
            "class CancelOrderHandler {\n  boolean blocked(Ctx c) { return c.hasReturnOrder(); }\n}\n",
        ),
    ]);
    assert_eq!(repo.slots(ORDERS, "ReturnOrder"), slot("src/<FEATURE>Handler.java", false));
    let md = repo.md(ORDERS, "ReturnOrder");
    assert!(md.contains("1 mention(s)"), "{md}");

    let dirs = Repo::new(&[
        ("src/user/service.ts", "export class UserService {}\n"),
        ("src/order/service.ts", "export class OrderService { constructor(private invoice: InvoiceClient) {} }\n"),
    ]);
    assert_eq!(dirs.slots(["User", "Order"], "Invoice"), slot("src/<FEATURE>/service.ts", false));

    let complete = Repo::new(&[
        ("src/user/service.ts", "export class UserService {}\n"),
        ("src/order/service.ts", "export class OrderService {}\n"),
        ("src/invoice/service.ts", "export class InvoiceService {}\n"),
    ]);
    assert_eq!(complete.slots(["User", "Order"], "Invoice"), slot("src/<FEATURE>/service.ts", true));
}

#[test]
fn innermost_path_feature_owns_the_file() {
    let repo = Repo::new(&[
        ("src/order/user.ts", "export const a = 1;\n"),
        ("src/order/invoice.ts", "export const a = 1;\n"),
    ]);
    // No src/order/order.ts: the directory name alone must not mark Order present.
    assert_eq!(
        repo.slots(["User", "Invoice"], "Order"),
        slot("src/<FEATURE>/<FEATURE>.ts", false)
    );
}

#[test]
fn shared_file_under_one_features_directory_still_compares_all_features() {
    let repo = Repo::new(&[(
        "services/order/permissions.ts",
        "allow('order');\nallow('user');\n",
    )]);
    assert_eq!(repo.slots(["Order", "User"], "Invoice"), slot("services/order/permissions.ts", false));

    let all = Repo::new(&[(
        "services/order/permissions.ts",
        "allow('order');\nallow('user');\nallow('invoice');\n",
    )]);
    assert_eq!(all.slots(["Order", "User"], "Invoice"), slot("services/order/permissions.ts", true));
}

#[test]
fn name_inside_a_longer_queried_name_is_not_evidence() {
    let refs = ["BulkCreateOrder", "CancelOrder"];
    let guard = "void checkBulkCreateOrder() {}\nvoid checkCancelOrder() {}\n";
    let repo = Repo::new(&[
        ("src/Guard.java", guard),
        ("src/BulkCreateOrderHandler.java", "class BulkCreateOrderHandler {}\n"),
        ("src/CancelOrderHandler.java", "class CancelOrderHandler {}\n"),
    ]);
    let slots = repo.slots(refs, "CreateOrder");
    assert_eq!(slots.len(), 2);
    assert!(slots.iter().all(|(_, present)| !present), "{slots:?}");

    let own_use = Repo::new(&[(
        "src/Guard.java",
        "void checkBulkCreateOrder() { createOrder(); }\nvoid checkCancelOrder() {}\n",
    )]);
    assert_eq!(own_use.slots(refs, "CreateOrder"), slot("src/Guard.java", true));
}

#[test]
fn bare_language_keyword_is_not_evidence() {
    let repo = Repo::new(&[(
        "src/routes.ts",
        "export function refund() { return 1; }\nexport function cancel() { return 2; }\n",
    )]);
    assert_eq!(repo.slots(["Refund", "Cancel"], "Return"), slot("src/routes.ts", false));
    assert!(repo.md(["Refund", "Cancel"], "Return").contains("keyword"));

    for usage in [
        "router.post('/return', handler);",
        "const map = { return: handler };",
        "export function handleReturn() {}",
        "const return_url = 1;",
        "call('return-label');",
    ] {
        let used = Repo::new(&[("src/routes.ts", &format!("refund();\ncancel();\n{usage}\n"))]);
        assert_eq!(used.slots(["Refund", "Cancel"], "Return"), slot("src/routes.ts", true), "{usage}");
    }

    // `delete` is an ordinary method name in Java and in TS classes, an operator in TS bodies.
    for (file, usage, present) in [
        ("src/Repo.java", "void delete(Long id) {}", true),
        ("src/repo.ts", "  delete(id: string) {}", true),
        ("src/repo.ts", "  delete cache[id];", false),
        ("src/load.ts", "const x = import('./x');", false),
        ("src/load.sql", "insert into t select 1 order by id;", false),
    ] {
        let target = match usage {
            u if u.contains("delete") => "Delete",
            u if u.contains("import") => "Import",
            _ => "Order",
        };
        let used = Repo::new(&[(file, &format!("refund();\ncancel();\n{usage}\n"))]);
        assert_eq!(used.slots(["Refund", "Cancel"], target), slot(file, present), "{usage}");
    }

    let path = Repo::new(&[
        ("src/refund/service.ts", "export {};\n"),
        ("src/cancel/service.ts", "export {};\n"),
        ("src/return/service.ts", "export {};\n"),
    ]);
    assert_eq!(path.slots(["Refund", "Cancel"], "Return"), slot("src/<FEATURE>/service.ts", true));
}

#[test]
fn file_path_alone_is_evidence() {
    let repo = Repo::new(&[
        ("jobs/create_order.py", "def create_order(): pass\n"),
        ("jobs/cancel_order.py", "def cancel_order(): pass\n"),
        ("jobs/return_order.py", "def run(): pass\n"),
    ]);
    assert_eq!(repo.slots(ORDERS, "ReturnOrder"), slot("jobs/<FEATURE>.py", true));
    let md = repo.md(ORDERS, "ReturnOrder");
    assert!(md.contains("| ✓ :1 | ✓ :1 | ✓ path |"), "{md}");
    let hit = &repo.json(ORDERS, "ReturnOrder")["consensus_slots"][0]["evidence"]["ReturnOrder"][0];
    assert_eq!(hit["path_match"], Value::Bool(true));
    let shown = repo
        .run(&["show", "jobs/<FEATURE>.py", "--refs", "CreateOrder,CancelOrder", "--target", "ReturnOrder"])
        .unwrap();
    assert!(shown.contains("- `jobs/return_order.py` (`return_order`): file path"), "{shown}");

    let page = "export default function Page() { return null }\n";
    let pages = Repo::new(&[
        ("app/create-order/page.tsx", page),
        ("app/cancel-order/page.tsx", page),
    ]);
    assert_eq!(pages.slots(ORDERS, "ReturnOrder"), slot("app/<FEATURE>/page.tsx", false));
    let md = pages.md(ORDERS, "ReturnOrder");
    assert!(md.contains("? (ref: page.tsx)") && !md.contains("page.tsx:1"), "{md}");
}

#[test]
fn numbered_migrations_share_a_slot() {
    for (create, cancel, expected) in [
        ("db/001_create_order.sql", "db/002_cancel_order.sql", "db/*_<FEATURE>.sql"),
        ("db/V1__create_order.sql", "db/V2__cancel_order.sql", "db/V*__<FEATURE>.sql"),
        ("migrations/1700000000001-CreateOrder.ts", "migrations/1700000000002-CancelOrder.ts", "migrations/*-<FEATURE>.ts"),
        ("orders/migrations/0001_create_order.py", "orders/migrations/0002_cancel_order.py", "orders/migrations/*_<FEATURE>.py"),
        ("db/20240101_create_order/migration.sql", "db/20240102_cancel_order/migration.sql", "db/*_<FEATURE>/migration.sql"),
    ] {
        let repo = Repo::new(&[(create, "select 1;\n"), (cancel, "select 1;\n")]);
        assert_eq!(repo.slots(ORDERS, "ReturnOrder"), slot(expected, false));
    }
}

#[test]
fn acronyms_digits_and_interface_prefix_match() {
    let logins = Repo::new(&[
        ("auth/saml_login.py", "def saml_login(): pass\n"),
        ("auth/magic_login.py", "def magic_login(): pass\n"),
        ("auth/oauth2_login.py", "def oauth2_login(): pass\n"),
    ]);
    assert_eq!(logins.slots(["SamlLogin", "MagicLogin"], "OAuth2Login"), slot("auth/<FEATURE>.py", true));

    let camel = Repo::new(&[("src/login.ts", "samlLogin();\nmagicLogin();\nstartOAuth2Login();\n")]);
    for target in ["OAuth2Login", "Oauth2Login", "oauth2_login"] {
        assert_eq!(camel.slots(["SamlLogin", "MagicLogin"], target), slot("src/login.ts", true), "{target}");
    }

    let servers = Repo::new(&[(
        "srv/server.go",
        "package srv\nfunc StartGRPCServer() {}\nfunc StartHTTPServer() {}\nfunc StartTCPServer() {}\n",
    )]);
    assert_eq!(servers.slots(["GRPCServer", "TCPServer"], "HttpServer"), slot("srv/server.go", true));
    assert_eq!(servers.slots(["grpc_server", "tcp_server"], "http_server"), slot("srv/server.go", true));

    let types = Repo::new(&[(
        "src/types.ts",
        "export interface CancelOrderRequest {}\nexport interface CreateOrderRequest {}\nexport interface IReturnOrderRequest {}\n",
    )]);
    assert_eq!(types.slots(ORDERS, "ReturnOrder"), slot("src/types.ts", true));
}

#[test]
fn lookalike_words_are_still_rejected() {
    for text in ["const USERNAME = 1;", "const username = 1;", "ABUSER = 1;", "const superuser = 1;", "const USERS_ = 0; USERIDS()"] {
        let repo = Repo::new(&[("src/a.ts", &format!("invoice();\npayment();\n{text}\n"))]);
        let present = text.contains("USERS_");
        assert_eq!(repo.slots(["Invoice", "Payment"], "User"), slot("src/a.ts", present), "{text}");
    }
    for (target, text) in [("Auth", "useOAuth();"), ("Asset", "rows.asSet();"), ("Https", "HTTPServer();"), ("HttpsServer", "HTTPServer();"), ("HttpServer", "https_server();"), ("NewItem", "news_item();"), ("NewsItem", "new_item();")] {
        let repo = Repo::new(&[("src/a.ts", &format!("invoice();\npayment();\n{text}\n"))]);
        assert_eq!(repo.slots(["Invoice", "Payment"], target), slot("src/a.ts", false), "{text}");
    }
}

#[test]
fn plural_and_singular_files_match_for_any_noun() {
    let repo = Repo::new(&[
        ("api/orders.py", "def list_orders(): pass\n"),
        ("api/users.py", "def list_users(): pass\n"),
        ("api/products.py", "def list_products(): pass\n"),
        ("api/categories.py", "def list_categories(): pass\n"),
        ("api/refunds.py", "def list_refunds(): pass\n"),
        ("api/addresses.py", "def list_addresses(): pass\n"),
    ]);
    for target in ["Product", "Products", "Category", "Categories", "Refund", "Address", "Addresses"] {
        assert_eq!(repo.slots(["Order", "User"], target), slot("api/<FEATURE>.py", true), "{target}");
    }
    assert_eq!(repo.slots(["Order", "User"], "Supplier"), slot("api/<FEATURE>.py", false));

    let singular = Repo::new(&[("src/a.ts", "order();\nuser();\nproduct();\n")]);
    assert_eq!(singular.slots(["Orders", "Users"], "Products"), slot("src/a.ts", true));
}

#[test]
fn names_too_short_to_search_are_rejected() {
    let repo = Repo::new(&[("src/billing.ts", "refund();\ncancel();\npay();\n")]);
    for short in ["Pay", "Job"] {
        let err = repo.run(&["compare", "Refund", "Cancel", "--target", short]).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(err.message.contains(">=4"), "{}", err.message);
    }
}

#[test]
fn source_folder_named_like_a_skipped_folder_is_scanned_or_reported() {
    let base = [
        ("src/customer/service.ts", "export const customerService = 1;\n"),
        ("src/supplier/service.ts", "export const supplierService = 1;\n"),
        ("src/vendor/service.ts", "export const vendorService = 1;\n"),
    ];
    let refs = ["Customer", "Supplier"];
    let repo = Repo::new(&base);
    assert_eq!(repo.slots(refs, "Vendor"), slot("src/<FEATURE>/service.ts", true));
    let md = repo.md(refs, "Vendor");
    assert!(md.contains("`src/<FEATURE>/service.ts`"), "{md}");
    assert!(!md.contains("Skipped folders"), "{md}");
    assert!(md.contains("Scanned src/vendor"), "{md}");

    // A real dependency folder stays skipped, and the output says so.
    let mut with_deps = base[..2].to_vec();
    with_deps.push(("vendor/modules.txt", "# deps\n"));
    with_deps.push(("vendor/lib/service.go", "package lib\n"));
    let deps = Repo::new(&with_deps);
    assert_eq!(deps.slots(refs, "Vendor"), slot("src/<FEATURE>/service.ts", false));
    assert!(deps.md(refs, "Vendor").contains("Skipped folders"));

    // Notes must survive on the no-consensus path and in `show`.
    let other = Repo::new(&[("src/vendor/a.ts", "x\n"), ("src/a.ts", "customer();\n")]);
    let md = other.md(refs, "Invoice");
    assert!(md.contains("No consensus") && md.contains("src/vendor"), "{md}");
    let shown = other
        .run(&["show", "src/a.ts", "--refs", "Customer", "--target", "Invoice"])
        .unwrap();
    assert!(shown.contains("src/vendor"), "{shown}");
}

#[test]
fn notes_stay_bounded_and_survive_truncation() {
    let mut files = Vec::new();
    for i in 0..60 {
        files.push((format!("packages/{}{i}/vendor/a.ts", "p".repeat(100)), String::new()));
        files.push((format!("packages/{}{i}/handler.ts", "h".repeat(60)), "createOrder;cancelOrder;\n".to_string()));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let md = Repo::new(&files).md(ORDERS, "ReturnOrder");
    assert!(md.contains("Skipped folders") && md.contains("more"), "{md}");
    assert!(md.contains("truncated"));
    assert!(md.contains("| packages/") || md.contains("| `"), "table rows must still fit: {md}");
}

#[test]
fn regex_literal_with_escaped_slashes_is_not_a_comment() {
    let refs_src = "export const a = createOrder(x);\nexport const b = cancelOrder(x);\n";
    for (line, present) in [
        (r"export const c = /^https?:\/\//.test(x) ? returnOrder(x) : null;", true),
        (r"export const c = /\/*$/.test(x) ? returnOrder(x) : null;", true),
        (r"export const c = /^https?:\/\//.test(x); // returnOrder", false),
        (r"export const c = a / b; // returnOrder", false),
        (r"export const c = 1; //\/ returnOrder", false),
    ] {
        let repo = Repo::new(&[("src/links.ts", &format!("{refs_src}{line}\n"))]);
        assert_eq!(repo.slots(ORDERS, "ReturnOrder"), slot("src/links.ts", present), "{line}");
    }
}

#[test]
fn ambiguous_show_error_is_bounded() {
    let files: Vec<(String, String)> = (0..300)
        .map(|i| (format!("svc{i}/x/handler.ts"), "createOrder;cancelOrder;\n".to_string()))
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let err = Repo::new(&files)
        .run(&["show", "handler.ts", "--refs", "CreateOrder,CancelOrder", "--target", "ReturnOrder"])
        .unwrap_err();
    assert!(err.message.len() <= 2048, "{} bytes", err.message.len());
    assert!(err.message.contains("ambiguous") && err.message.contains("300"), "{}", err.message);
    assert!(err.message.contains("svc0/handler.ts"), "{}", err.message);
}

#[test]
fn keyword_shaped_names_are_still_evidence() {
    let keep: [(&str, &str, [&str; 2], &str); 13] = [
        ("src/r.ts", "r.post('/a', refundCtl.x);\nr.post('/b', cancelCtl.x);\nr.post('/c', returnCtl.x);\n", ["Refund", "Cancel"], "Return"),
        ("src/R.java", "refundJob.run();\ncancelJob.run();\nreturnJob.run();\n", ["Refund", "Cancel"], "Return"),
        ("src/r.go", "refundJob.Run()\ncancelJob.Run()\nreturnJob.Run()\n", ["Refund", "Cancel"], "Return"),
        ("db/t.sql", "CREATE TABLE [dbo].[Customer] (Id int);\nCREATE TABLE [dbo].[Product] (Id int);\nCREATE TABLE [dbo].[Order] (Id int);\n", ["Customer", "Product"], "Order"),
        ("db/s.sql", "INSERT INTO p VALUES ('view customer');\nINSERT INTO p VALUES ('view product');\nINSERT INTO p VALUES ('view order');\n", ["Customer", "Product"], "Order"),
        ("bin/nightly.sh", "./bin/app sync --all\n./bin/app fetch --all\n./bin/app export --all\n", ["Sync", "Fetch"], "Export"),
        ("src/Menu.tsx", "<li>Start a refund</li>\n<li>Start a cancel</li>\n<li>Start a return</li>\n", ["Refund", "Cancel"], "Return"),
        ("src/Svc.kt", "fun sync(f: File) {}\nfun fetch(f: File) {}\nfun import(f: File) {}\n", ["Sync", "Fetch"], "Import"),
        ("src/a.ts", "class S { sync<T>(a:T){} upload<T>(a:T){} delete<T>(a:T){} }\n", ["Sync", "Upload"], "Delete"),
        // Acronyms before an all-caps suffix
        ("src/b.ts", "new SendEmailDTO(); new SendPushDTO(); new SendSMSDTO();\n", ["SendEmail", "SendPush"], "SendSMS"),
        ("src/c.ts", "exportExcelV2(); exportWordV2(); exportPDFV2();\n", ["ExportExcel", "ExportWord"], "ExportPDF"),
        // Property access is a use of the entity itself
        ("src/d.ts", "if (user.role === 'admin') open(team.id);\n", ["UserRole", "Team"], "User"),
        ("src/e.py", "total = sum(i.price for i in order.items)\npayment.capture(total)\n", ["OrderItem", "Payment"], "Order"),
    ];
    for (file, content, refs, target) in keep {
        assert_eq!(Repo::new(&[(file, content)]).slots(refs, target), slot(file, true), "{content}");
    }
    for (file, line, target) in [
        ("src/a.py", "from jobs import x", "Import"),
        ("src/a.sh", "true && export A=1; then export B", "Export"),
        ("src/a.ts", "if (x) return 1; else return 2;", "Return"),
        ("src/a.rb", "return x unless y", "Return"),
        ("src/a.php", "<?php foreach ($a as $b) { return $b; }", "Return"),
        ("src/a.cs", "public int F() { return 1; }", "Return"),
        // `s` that is not a plural
        ("src/b.ts", "const [isSaving, setSaving] = useState(false);", "Savings"),
        ("src/b.tsx", "<CustomButton custom />", "Customs"),
        ("src/c.ts", "const isGood = 1;", "Goods"),
    ] {
        let repo = Repo::new(&[(file, &format!("invoice();\nshipment();\n{line}\n"))]);
        assert_eq!(repo.slots(["Invoice", "Shipment"], target), slot(file, false), "{line}");
    }
    let sql = "select customer, product from t order by 1;\nselect customer, product from t ORDER BY 1;\n";
    let md = Repo::new(&[("src/a.sql", sql)]).md(["Customer", "Product"], "Order");
    assert!(md.contains("Note: 2 use(s)"), "{md}");
}

#[test]
fn mention_in_another_services_file_is_named_next_to_the_missing_slot() {
    let repo = Repo::new(&[
        ("order-service/SecurityConfig.java", "class SecurityConfig {\n  void c() { allow(\"/orders\"); allow(\"/invoices\"); }\n}\n"),
        ("customer-service/SecurityConfig.java", "class SecurityConfig { void c() { allow(\"/customers\"); } }\n"),
    ]);
    let md = repo.md(["Order", "Customer"], "Invoice");
    assert!(md.contains("`Invoice` is mentioned in `order-service/SecurityConfig.java:2`"), "{md}");
}

#[test]
fn other_languages_are_searched_and_unsupported_types_are_named() {
    for (dir, ext) in [("app/policies", "php"), ("app/models", "rb"), ("Api", "cs"), ("lib", "dart"), ("src", "vue"), ("src", "mjs"), ("proto", "proto")] {
        let files = ["User", "Order"].map(|n| (format!("{dir}/{n}Policy.{ext}"), format!("class {n}Policy {{}}\n")));
        let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
        let expected = format!("{dir}/<FEATURE>Policy.{ext}");
        assert_eq!(Repo::new(&files).slots(["User", "Order"], "Product"), slot(&expected, false));
    }
    let xml = Repo::new(&[
        ("src/a.ts", "user();\norder();\n"),
        ("conf/beans.xml", "<bean id=\"productService\"/>\n"),
        ("conf/other.xml", "<bean id=\"clock\"/>\n"),
    ]);
    let md = xml.md(["User", "Order"], "Product");
    assert!(md.contains("Not searched, but naming a feature: 1 .xml file(s)"), "{md}");
}

#[test]
fn irregular_plurals_and_dated_migrations_match() {
    for (target, word) in [("Status", "statuses"), ("Person", "people"), ("Alias", "aliases")] {
        let files = ["users", "priorities", word].map(|p| format!("src/{p}/{p}.controller.ts"));
        let files: Vec<(&str, &str)> = files.iter().map(|p| (p.as_str(), "export {}\n")).collect();
        let expected = "src/<FEATURE>/<FEATURE>.controller.ts";
        assert_eq!(Repo::new(&files).slots(["User", "Priority"], target), slot(expected, true), "{word}");
    }
    let ids = Repo::new(&[("src/a.ts", "userNames; userEmails; userIds;\n")]);
    assert_eq!(ids.slots(["UserName", "UserEmail"], "UserId"), slot("src/a.ts", true));
    let diesel = Repo::new(&[
        ("migrations/2024-01-02-120000_create_users/up.sql", "select 1;\n"),
        ("migrations/2024-02-03-120000_create_orders/up.sql", "select 1;\n"),
    ]);
    assert_eq!(
        diesel.slots(["User", "Order"], "Product"),
        slot("migrations/*_create_<FEATURE>/up.sql", false)
    );
}

#[test]
fn secrets_in_snippets_are_masked() {
    let secret = "q7Rz0fKe1WbX9z";
    let line = |f: &str| format!("{f}Client.connect({{ password: \"{secret}\", port: 8080 }});\n");
    let repo = Repo::new(&[("src/a.ts", &(line("order") + &line("invoice")))]);
    let args = ["show", "src/a.ts", "--refs", "Order,Invoice", "--target", "Refund"];
    for extra in [&[][..], &["--json"]] {
        let out = repo.run(&[&args[..], extra].concat()).unwrap();
        assert!(!out.contains(&secret[..6]), "{out}");
        assert!(out.contains("<redacted>") && out.contains("port: 8080"), "{out}");
    }
}
