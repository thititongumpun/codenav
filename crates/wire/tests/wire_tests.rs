use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::{run_from, run_ls, run_trace, run_trace_with_kind};
use wire::format::{format_ls_text, format_trace_text};
use wire::model::{ContractKind, Lang, Role};
use wire::normalize::{anchors_match, normalize_route, partial_route_matches, routes_match};
use wire::walker::validate_roots;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("wire-test-{}-{}-{}", label, std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn test_path_param_normalization() {
    assert_eq!(normalize_route("/api/v1/orders/{id}"), "/api/v1/orders/*");
    assert_eq!(normalize_route("/api/v1/orders/:id"), "/api/v1/orders/*");
    assert_eq!(normalize_route("/api/v1/orders/${id}"), "/api/v1/orders/*");
    assert_eq!(
        normalize_route("/api/v1/orders/${order.id}"),
        "/api/v1/orders/*"
    );
    assert_eq!(
        normalize_route("/api/v1/orders/<int:id>"),
        "/api/v1/orders/*"
    );
    assert_eq!(normalize_route("/api/v1/orders/[id]"), "/api/v1/orders/*");
    assert_eq!(normalize_route("/api/v1/orders/%s"), "/api/v1/orders/*");
    assert_eq!(normalize_route("/api/v1/orders/{}"), "/api/v1/orders/*");
    assert_eq!(
        normalize_route("GET http://orders-svc:8080/api/v1/orders/{orderId}?expand=true#top"),
        "/api/v1/orders/*"
    );

    assert!(routes_match("/api/v1/orders/*", "/api/v1/orders/42"));
    assert!(!routes_match("/api/v1/orders/*", "/api/v1/orders"));
    assert!(partial_route_matches("/api/v1/orders/*", "/orders/*"));
    assert!(anchors_match(
        "/api/v1/orders/*",
        Some(ContractKind::Route),
        "/api/v1/orders/*",
        ContractKind::Route
    ));
}

#[test]
fn test_spring_request_mapping_and_get_mapping_prefix_concat() {
    let ws = TempWorkspace::new("spring-prefix");
    ws.write(
        "services/orders/OrderController.java",
        r#"
package com.acme.orders;

import org.springframework.web.bind.annotation.*;

@RestController
@RequestMapping("/api/v1/orders")
public class OrderController {

    @GetMapping("/{id}")
    public Order getOrder(@PathVariable String id) {
        return null;
    }

    @PostMapping("/create")
    public Order createOrder() {
        return null;
    }
}
"#,
    );
    ws.write(
        "web/src/api/orders.ts",
        r#"
export async function fetchOrder(id: string) {
    return fetch(`/api/v1/orders/${id}`);
}
"#,
    );
    ws.write(
        "gateway/routes.go",
        r#"
package gateway

import "net/http"

func getOrder(id string) {
    http.Get("http://orders:8080/api/v1/orders/" + id)
}
"#,
    );

    let res = run_trace("/api/v1/orders/:id", std::slice::from_ref(&ws.root));
    assert_eq!(res.normalized, "/api/v1/orders/*");
    assert!(
        res.hits.iter().any(|h| h.role == Role::Serve
            && h.lang == Lang::Java
            && h.symbol.as_deref() == Some("getOrder")),
        "expected Java SERVE hit for getOrder, got: {:?}",
        res.hits
    );
    assert!(
        res.hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::TypeScript),
        "expected TS CALL hit, got: {:?}",
        res.hits
    );
    assert!(
        res.hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Go),
        "expected Go CALL hit, got: {:?}",
        res.hits
    );

    // Also verify `/api/v1/orders/create`
    let create_res = run_trace("/api/v1/orders/create", std::slice::from_ref(&ws.root));
    assert!(create_res
        .hits
        .iter()
        .any(|h| h.role == Role::Serve && h.symbol.as_deref() == Some("createOrder")));
}

#[test]
fn test_yaml_and_constant_indirection_resolution() {
    let ws = TempWorkspace::new("yaml-const-indirection");
    ws.write(
        "services/billing/src/main/resources/application.yml",
        r#"
app:
  topics:
    payment-settled: payments.settled.v1
"#,
    );
    ws.write(
        "services/billing/TopicNames.java",
        r#"
public class TopicNames {
    public static final String PAYMENT_SETTLED = "payments.settled.v1";
}
"#,
    );
    ws.write(
        "services/billing/PaymentConsumer.java",
        r#"
public class PaymentConsumer {
    @KafkaListener(topics = "${app.topics.payment-settled}", groupId = "orders")
    public void onPaymentSettled(String payload) {
    }
}
"#,
    );
    ws.write(
        "services/payments/PaymentPublisher.java",
        r#"
public class PaymentPublisher {
    public void publish(String payload) {
        kafkaTemplate.send(TopicNames.PAYMENT_SETTLED, payload);
    }
}
"#,
    );

    let res = run_trace("payments.settled.v1", std::slice::from_ref(&ws.root));
    assert!(
        res.hits.iter().any(|h| h.role == Role::Consume
            && h.lang == Lang::Java
            && h.via
                .as_deref()
                .unwrap_or("")
                .contains("app.topics.payment-settled")),
        "expected CONSUME hit resolved via YAML placeholder, got: {:?}",
        res.hits
    );
    assert!(
        res.hits.iter().any(|h| h.role == Role::Produce
            && h.lang == Lang::Java
            && h.via
                .as_deref()
                .unwrap_or("")
                .contains("TopicNames.PAYMENT_SETTLED")),
        "expected PRODUCE hit resolved via Java constant, got: {:?}",
        res.hits
    );
    assert!(
        res.hits
            .iter()
            .any(|h| h.role == Role::ConfigDef && h.lang == Lang::Yaml),
        "expected CONFIG_DEF hit from application.yml, got: {:?}",
        res.hits
    );
}

#[test]
fn test_dynamic_url_and_dynamic_topic_reported_in_unresolved() {
    let ws = TempWorkspace::new("unresolved-honest");
    ws.write(
        "services/orders/app.py",
        r#"
from fastapi import APIRouter

router = APIRouter(prefix="/api/v1/orders")

@router.get("/{order_id}")
async def get_order(order_id: str):
    return {"id": order_id}
"#,
    );
    ws.write(
        "web/client.ts",
        r#"
export function loadOrder(baseUrl: string, id: string) {
    return fetch(`${baseUrl}/orders/${id}`);
}
"#,
    );
    ws.write(
        "worker/consumer.py",
        r#"
def start_worker(dynamic_topic):
    topics = [dynamic_topic]
    consumer.subscribe(topics)
"#,
    );

    let route_res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(
        route_res
            .hits
            .iter()
            .any(|h| h.role == Role::Serve && h.lang == Lang::Python),
        "expected Python FastAPI SERVE hit, got: {:?}",
        route_res.hits
    );
    assert!(
        route_res
            .unresolved
            .iter()
            .any(|u| u.lang == Lang::TypeScript && u.partial_anchor.as_deref() == Some("/orders/*")),
        "expected dynamic fetch(`${{baseUrl}}/orders/${{id}}`) in unresolved, got: {:?}",
        route_res.unresolved
    );

    let text = format_trace_text(&route_res, 4096, false);
    assert!(
        text.contains("unresolved:"),
        "text output should contain unresolved: section:\n{}",
        text
    );

    let topic_res = run_trace("payments.settled", std::slice::from_ref(&ws.root));
    assert!(
        topic_res
            .unresolved
            .iter()
            .any(|u| u.lang == Lang::Python && u.kind == ContractKind::Topic),
        "expected Python dynamic topics=[variable] in unresolved, got: {:?}",
        topic_res.unresolved
    );
}

#[test]
fn test_polyglot_role_tagging_all_languages() {
    let ws = TempWorkspace::new("polyglot-all");

    // 1. SQL DDL & Query
    ws.write(
        "db/migrations/001_orders.sql",
        r#"
CREATE TABLE IF NOT EXISTS public.orders (
    id UUID PRIMARY KEY,
    total_cents BIGINT NOT NULL
);

SELECT id, total_cents FROM public.orders WHERE total_cents > 0;
"#,
    );

    // 2. Debezium CDC JSON
    ws.write(
        "cdc/orders-connector.json",
        r#"{
  "name": "orders-pg-cdc",
  "config": {
    "connector.class": "io.debezium.connector.postgresql.PostgresConnector",
    "topic.prefix": "cdc",
    "table.include.list": "public.orders"
  }
}"#,
    );

    // 3. Docker Compose env def
    ws.write(
        "docker-compose.yml",
        r#"
services:
  orders-api:
    image: orders:latest
    environment:
      - DATABASE_URL=postgres://db:5432/orders
      - STRIPE_API_KEY=${HOST_STRIPE_KEY}
"#,
    );

    // 4. Rust Axum + rdkafka + env + DI impl
    ws.write(
        "rust-svc/src/main.rs",
        r#"
use axum::Router;

fn router() -> Router {
    let orders_router = Router::new()
        .route("/:id", get(get_order));
    Router::new().nest("/api/v1/orders", orders_router)
}

async fn consume() {
    let db = std::env::var("DATABASE_URL").unwrap();
    consumer.subscribe(&["cdc.public.orders"]);
    let _ = sqlx::query!("SELECT id FROM orders");
}

impl PaymentGateway for StripeGateway {}
"#,
    );

    // 5. Kotlin Ktor + DI
    ws.write(
        "kt-svc/Server.kt",
        r#"
class AdyenGateway : PaymentGateway

fun Routing.install() {
    route("/api/v1/health") {
        get("/live") { }
    }
}
"#,
    );

    // 6. Python SQLAlchemy + env + producer
    ws.write(
        "py-svc/worker.py",
        r#"
import os

class OrderModel:
    __tablename__ = "orders"

DB = os.getenv("DATABASE_URL")
producer.send("order.audit", b"ok")
"#,
    );

    // 7. Go Gin + Kafka + env
    ws.write(
        "go-svc/main.go",
        r#"
package main

import "os"

func setup() {
    _ = os.Getenv("DATABASE_URL")
    g := r.Group("/api/v1/orders")
    g.GET("/:id", handleOrder)
    w := kafka.Writer{ Topic: "order.audit" }
    _ = w
}
"#,
    );

    // 8. TS Next.js route + process.env + KafkaJS consumer
    ws.write(
        "web/app/api/v1/orders/[id]/route.ts",
        r#"
export async function GET() {
    const db = process.env.DATABASE_URL;
    await consumer.subscribe({ topic: "order.audit" });
    return Response.json({ db });
}
"#,
    );

    // Verify Table + Query + CDC across SQL, Rust, Python, Debezium JSON
    let tbl_res = run_trace("orders", std::slice::from_ref(&ws.root));
    assert!(tbl_res
        .hits
        .iter()
        .any(|h| h.role == Role::TableDef && h.lang == Lang::Sql));
    assert!(tbl_res
        .hits
        .iter()
        .any(|h| h.role == Role::TableDef && h.lang == Lang::Python));
    assert!(tbl_res
        .hits
        .iter()
        .any(|h| h.role == Role::Query && h.lang == Lang::Sql));
    assert!(tbl_res
        .hits
        .iter()
        .any(|h| h.role == Role::Query && h.lang == Lang::Rust));
    assert!(tbl_res
        .hits
        .iter()
        .any(|h| h.role == Role::Cdc && h.lang == Lang::Json));

    // Verify CDC derived topic `cdc.public.orders` links Debezium JSON -> Rust consumer!
    let cdc_topic = run_trace("cdc.public.orders", std::slice::from_ref(&ws.root));
    assert!(cdc_topic
        .hits
        .iter()
        .any(|h| h.role == Role::Cdc && h.lang == Lang::Json));
    assert!(cdc_topic
        .hits
        .iter()
        .any(|h| h.role == Role::Consume && h.lang == Lang::Rust));

    // Verify Env var across Docker Compose -> Rust, Python, Go, TS
    let env_res = run_trace("DATABASE_URL", std::slice::from_ref(&ws.root));
    assert!(env_res
        .hits
        .iter()
        .any(|h| h.role == Role::ConfigDef && h.lang == Lang::Yaml));
    assert!(env_res
        .hits
        .iter()
        .any(|h| h.role == Role::ConfigRead && h.lang == Lang::Rust));
    assert!(env_res
        .hits
        .iter()
        .any(|h| h.role == Role::ConfigRead && h.lang == Lang::Python));
    assert!(env_res
        .hits
        .iter()
        .any(|h| h.role == Role::ConfigRead && h.lang == Lang::Go));
    assert!(env_res
        .hits
        .iter()
        .any(|h| h.role == Role::ConfigRead && h.lang == Lang::TypeScript));

    // Verify Route across Rust Axum, Go Gin, TS Next.js
    let route_res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(route_res
        .hits
        .iter()
        .any(|h| h.role == Role::Serve && h.lang == Lang::Rust));
    assert!(route_res
        .hits
        .iter()
        .any(|h| h.role == Role::Serve && h.lang == Lang::Go));
    assert!(route_res
        .hits
        .iter()
        .any(|h| h.role == Role::Serve && h.lang == Lang::TypeScript));

    // Verify DI across Rust & Kotlin
    let di_res = run_trace("PaymentGateway", std::slice::from_ref(&ws.root));
    assert!(di_res
        .hits
        .iter()
        .any(|h| h.role == Role::DiImpl && h.lang == Lang::Rust));
    assert!(di_res
        .hits
        .iter()
        .any(|h| h.role == Role::DiImpl && h.lang == Lang::Kotlin));

    // Verify Topic across Python producer, Go producer, TS consumer
    let topic_res = run_trace("order.audit", std::slice::from_ref(&ws.root));
    assert!(topic_res
        .hits
        .iter()
        .any(|h| h.role == Role::Produce && h.lang == Lang::Python));
    assert!(topic_res
        .hits
        .iter()
        .any(|h| h.role == Role::Produce && h.lang == Lang::Go));
    assert!(topic_res
        .hits
        .iter()
        .any(|h| h.role == Role::Consume && h.lang == Lang::TypeScript));
}

#[test]
fn test_from_subcommand_and_ls_orphan_detection_and_budget() {
    let ws = TempWorkspace::new("from-ls-budget");
    ws.write(
        "api/OrderController.java",
        r#"
@RequestMapping("/api/v1/orders")
public class OrderController {
    @GetMapping("/{id}")
    public void getOrder() {}

    @GetMapping("/legacy-orphan")
    public void legacy() {}
}
"#,
    );
    ws.write(
        "web/orders.ts",
        r#"
export const load = (id: string) => fetch(`/api/v1/orders/${id}`);
"#,
    );

    // Test `wire from` pointing at `@GetMapping("/{id}")` (line 4)
    let from_res = run_from("api/OrderController.java:4", std::slice::from_ref(&ws.root)).unwrap();
    assert_eq!(from_res.extracted.len(), 1);
    assert_eq!(from_res.extracted[0].anchor, "/api/v1/orders/*");
    assert_eq!(from_res.traces.len(), 1);
    assert!(from_res.traces[0]
        .hits
        .iter()
        .any(|h| h.role == Role::Serve));
    assert!(from_res.traces[0].hits.iter().any(|h| h.role == Role::Call));

    // Test `wire ls --kind route` orphan detection
    let ls_res = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    let paired = ls_res
        .contracts
        .iter()
        .find(|c| c.anchor == "/api/v1/orders/*")
        .expect("paired route should exist");
    assert!(!paired.orphan, "route with SERVE+CALL must not be orphan");

    let orphan = ls_res
        .contracts
        .iter()
        .find(|c| c.anchor == "/api/v1/orders/legacy-orphan")
        .expect("orphan route should exist");
    assert!(orphan.orphan, "route with SERVE only must be marked orphan");

    let ls_text = format_ls_text(&ls_res, 4096, false);
    assert!(ls_text.contains("[ORPHAN]"));

    // Test strict byte-budget enforcement
    let tight = format_ls_text(&ls_res, 180, false);
    assert!(
        tight.len() <= 180,
        "output length {} exceeded 180B budget:\n{}",
        tight.len(),
        tight
    );
}

#[test]
fn test_properties_value_field_indirection_and_feign_client_and_skip_dirs() {
    let ws = TempWorkspace::new("props-feign-skip");

    ws.write(
        "config/application.properties",
        "app.topics.order-created=orders.created.v2\n",
    );
    ws.write(
        "billing/OrderEventPublisher.java",
        r#"
public class OrderEventPublisher {
    @Value("${app.topics.order-created}")
    private String orderCreatedTopic;

    public void emit(String msg) {
        kafkaTemplate.send(orderCreatedTopic, msg);
    }
}
"#,
    );
    ws.write(
        "billing/OrdersFeignClient.java",
        r#"
@FeignClient(name = "orders-service", path = "/api/v1/orders")
public interface OrdersFeignClient {
    @GetMapping("/{id}")
    OrderDto fetchOrder(@PathVariable String id);
}
"#,
    );
    // Files inside node_modules/ and target/ MUST be skipped!
    ws.write(
        "node_modules/fake-pkg/index.js",
        r#"fetch("/api/v1/orders/999");"#,
    );
    ws.write(
        "target/generated/Fake.java",
        r#"kafkaTemplate.send("orders.created.v2", "noise");"#,
    );

    let topic_res = run_trace("orders.created.v2", std::slice::from_ref(&ws.root));
    assert!(
        topic_res
            .hits
            .iter()
            .any(|h| h.role == Role::Produce && h.file.contains("OrderEventPublisher.java")),
        "expected PRODUCE hit resolved through @Value field indirection, got: {:?}",
        topic_res.hits
    );
    assert!(
        !topic_res.hits.iter().any(|h| h.file.contains("target/")),
        "target/ directory must be skipped"
    );

    let route_res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(
        route_res
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.file.contains("OrdersFeignClient.java")),
        "expected @FeignClient method to be tagged CALL, got: {:?}",
        route_res.hits
    );
    assert!(
        !route_res
            .hits
            .iter()
            .any(|h| h.file.contains("node_modules/")),
        "node_modules/ directory must be skipped"
    );

    // Ensure JSON serialization succeeds cleanly
    let json = serde_json::to_string_pretty(&route_res).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["normalized"], "/api/v1/orders/*");
}

#[test]
fn test_unresolved_dynamic_overlap_in_trace_text_and_json() {
    let ws = TempWorkspace::new("unresolved-domain-overlap");

    ws.write(
        "services/orders/OrderController.java",
        r#"
@RestController
@RequestMapping("/api/v1/orders")
public class OrderController {
    @GetMapping("/{id}")
    public void getOrder() {}

    @PostMapping("/{id}/cancel")
    public void cancelOrder() {}

    @GetMapping("/confirmation")
    public void confirmation() {}
}
"#,
    );
    ws.write(
        "web/client.ts",
        r#"
export function callOrders(action: string) {
    return fetch(`${getApiBase()}/orders/${action}`);
}
export function callOrdersViaApi(action: string) {
    return api.post(`${getApiBase()}/orders/${action}`);
}
export function callPayments(action: string) {
    return fetch(`${getApiBase()}/payments/${action}`);
}
"#,
    );
    ws.write(
        "py/producer.py",
        r#"
def emit(event_type, payload):
    producer.send(f"orders.{event_type}", payload)
    producer.send(f"invoices.{event_type}", payload)
"#,
    );
    ws.write(
        "web/producer.ts",
        r#"
export async function emitTs(action: string) {
    await producer.send({ topic: `orders.${action}`, messages: [] });
}
"#,
    );

    // 1. Tracing `/api/v1/orders/*` surfaces both dynamic `/orders/${action}` calls, NOT `/payments/${action}`
    let route_res = run_trace("/api/v1/orders/*", std::slice::from_ref(&ws.root));
    assert!(
        route_res
            .unresolved
            .iter()
            .any(|u| u.file == "web/client.ts"
                && u.snippet.contains("fetch(")
                && u.partial_anchor.as_deref() == Some("/orders/*")),
        "expected fetch(`${{getApiBase()}}/orders/${{action}}`) in unresolved, got: {:?}",
        route_res.unresolved
    );
    assert!(
        route_res
            .unresolved
            .iter()
            .any(|u| u.file == "web/client.ts"
                && u.snippet.contains("api.post(")
                && u.partial_anchor.as_deref() == Some("/orders/*")),
        "expected api.post(`${{getApiBase()}}/orders/${{action}}`) in unresolved, got: {:?}",
        route_res.unresolved
    );
    assert!(
        !route_res
            .unresolved
            .iter()
            .any(|u| u.snippet.contains("payments")),
        "unrelated /payments/ dynamic site must not appear: {:?}",
        route_res.unresolved
    );

    // Verify both text and JSON outputs include unresolved entries
    let text = format_trace_text(&route_res, 4096, false);
    assert!(
        text.contains("unresolved:"),
        "text must contain unresolved section:\n{}",
        text
    );
    assert!(
        text.contains("web/client.ts"),
        "text must list web/client.ts:\n{}",
        text
    );
    let json = serde_json::to_string_pretty(&route_res).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(!parsed["unresolved"].as_array().unwrap().is_empty());

    // 2. A call that ends elsewhere is another route; a parameter still stands for any one segment
    let cancel_res = run_trace("/api/v1/orders/{id}/cancel", std::slice::from_ref(&ws.root));
    assert!(
        cancel_res.unresolved.is_empty(),
        "/orders/* does not end like /api/v1/orders/{{id}}/cancel, got: {:?}",
        cancel_res.unresolved
    );
    let confirm_res = run_trace(
        "/api/v1/orders/confirmation",
        std::slice::from_ref(&ws.root),
    );
    assert!(
        confirm_res
            .unresolved
            .iter()
            .any(|u| u.file == "web/client.ts" && u.partial_anchor.as_deref() == Some("/orders/*")),
        "expected /orders/* overlap for /api/v1/orders/confirmation, got: {:?}",
        confirm_res.unresolved
    );

    // 3. Dynamic topic prefix overlap for `orders.created.v1`
    let topic_res = run_trace("orders.created.v1", std::slice::from_ref(&ws.root));
    assert!(
        topic_res
            .unresolved
            .iter()
            .any(|u| u.file == "py/producer.py" && u.snippet.contains("orders.")),
        "expected Python dynamic orders.* topic in unresolved, got: {:?}",
        topic_res.unresolved
    );
    assert!(
        topic_res
            .unresolved
            .iter()
            .any(|u| u.file == "web/producer.ts" && u.snippet.contains("orders.")),
        "expected TS dynamic orders.* topic in unresolved, got: {:?}",
        topic_res.unresolved
    );
    assert!(
        !topic_res
            .unresolved
            .iter()
            .any(|u| u.snippet.contains("invoices.")),
        "unrelated invoices.* dynamic topic must not appear: {:?}",
        topic_res.unresolved
    );
}

#[test]
fn test_kotlin_escaped_placeholder_yaml_indirection() {
    let ws = TempWorkspace::new("kotlin-escaped-ph");

    ws.write(
        "src/main/resources/application.yml",
        r#"
app:
  topics:
    payment-settled: payments.settled.v1
"#,
    );
    ws.write(
        "src/main/kotlin/PaymentListener.kt",
        r#"
import org.springframework.beans.factory.annotation.Value
import org.springframework.kafka.annotation.KafkaListener

class PaymentListener(
    @Value("\${app.topics.payment-settled}")
    private val topicName: String
) {
    @KafkaListener(topics = ["\${app.topics.payment-settled}"], groupId = "ledger")
    fun onPaymentSettled(payload: String) {
        println(payload)
    }
}
"#,
    );

    let topic_res = run_trace("payments.settled.v1", std::slice::from_ref(&ws.root));
    let consume_hit = topic_res
        .hits
        .iter()
        .find(|h| h.role == Role::Consume && h.lang == Lang::Kotlin);
    assert!(
        consume_hit.is_some(),
        "expected Kotlin CONSUME hit resolved from escaped \\${{...}}, got: {:?}",
        topic_res.hits
    );
    let hit = consume_hit.unwrap();
    assert_eq!(hit.anchor, "payments.settled.v1");
    assert!(
        !hit.raw_anchor.starts_with('\\'),
        "raw_anchor should not have stray leading backslash: {}",
        hit.raw_anchor
    );
    assert!(
        hit.via
            .as_deref()
            .unwrap_or("")
            .contains("app.topics.payment-settled"),
        "expected via to reference YAML key, got: {:?}",
        hit.via
    );
    assert!(
        !hit.via.as_deref().unwrap_or("").contains(r"\${"),
        "via should not contain stray backslash: {:?}",
        hit.via
    );

    // `@Value("\${app.topics.payment-settled}")` should also resolve cleanly as CONFIG_READ
    let env_res = run_trace("app.topics.payment-settled", std::slice::from_ref(&ws.root));
    assert!(
        env_res.hits.iter().any(|h| h.role == Role::ConfigRead
            && h.lang == Lang::Kotlin
            && h.anchor == "app.topics.payment-settled"),
        "expected Kotlin CONFIG_READ hit without stray backslash, got: {:?}",
        env_res.hits
    );
}

#[test]
fn test_broader_polyglot_go_java_python_patterns() {
    let ws = TempWorkspace::new("broader-polyglot");

    // 1. Go fmt.Sprintf HTTP URLs + Go Kafka reader/consumer configs + writer distinction
    ws.write(
        "go-svc/client.go",
        r#"
package client

import (
    "context"
    "fmt"
    "net/http"
)

func fetchOrder(ctx context.Context, baseURL, id string) error {
    url := fmt.Sprintf("%s/api/v1/orders/%s", baseURL, id)
    req, _ := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
    _ = req
    _, _ = http.NewRequest("DELETE", fmt.Sprintf("%s/api/v1/orders/%s", baseURL, id), nil)
    cfgPath := fmt.Sprintf("%s/config.json", "/etc/app")
    _ = cfgPath
    return nil
}
"#,
    );
    ws.write(
        "go-svc/kafka.go",
        r#"
package kafka

func setup() {
    r := kafka.NewReader(kafka.ReaderConfig{
        Brokers:        []string{"localhost:9092"},
        GroupID:        "billing",
        MinBytes:       10e3,
        MaxBytes:       10e6,
        CommitInterval: 0,
        StartOffset:    -1,
        Topic:          "orders.created.v1",
    })
    _ = r

    c := ConsumerConfig{
        Topic: "orders.cancelled.v1",
    }
    _ = c

    sub := MultiConfig{
        Topics: []string{"payments.settled.v1", "payments.failed.v1"},
    }
    _ = sub

    consumer.SubscribeTopics([]string{"shipping.dispatched.v1"}, nil)

    w := kafka.Writer{
        Addr:  nil,
        Topic: "orders.audited.v1",
    }
    _ = w
}
"#,
    );

    // 2. Java constants + bare send() + @RequestMapping with constant
    ws.write(
        "java-svc/TopicNames.java",
        r#"
public final class TopicNames {
    public static final String ORDER_CREATED = "orders.created.v1";
    public static final String ERROR_NOT_FOUND = "Order not found";
}
"#,
    );
    ws.write(
        "java-svc/ApiPaths.java",
        r#"
public final class ApiPaths {
    public static final String ORDERS_BASE = "/api/v1/orders";
}
"#,
    );
    ws.write(
        "java-svc/OrderService.java",
        r#"
@RestController
@RequestMapping(ApiPaths.ORDERS_BASE)
public class OrderService {
    @GetMapping("/{id}")
    public void getOrder(@PathVariable String id) {
        send(TopicNames.ORDER_CREATED, id);
        httpClient.send(req, bodyHandler);
    }
}
"#,
    );
    ws.write(
        "java-svc/AltController.java",
        r#"
public class AltController {
    @RequestMapping(ApiPaths.ORDERS_BASE, method = RequestMethod.GET)
    public void listOrders() {}
}
"#,
    );

    // 3. Python Kafka consumer patterns
    ws.write(
        "py-svc/consumers.py",
        r#"
from confluent_kafka import Consumer
from kafka import KafkaConsumer

def start():
    kc = KafkaConsumer("orders.created.v1", "payments.settled.v1", bootstrap_servers=["localhost:9092"])
    Consumer({"bootstrap.servers": "localhost:9092"}).subscribe(["orders.cancelled.v1"])
    c = make_client()
    c.subscribe(["shipping.dispatched.v1"])
    return kc, c
"#,
    );

    // Verify Go fmt.Sprintf URLs produce [CALL] hits and ignore .json file paths
    let route_res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(
        route_res
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Go && h.file == "go-svc/client.go"),
        "expected Go fmt.Sprintf CALL hit for /api/v1/orders/*, got: {:?}",
        route_res.hits
    );
    assert!(
        route_res.hits.iter().any(|h| h.role == Role::Serve
            && h.lang == Lang::Java
            && h.file == "java-svc/OrderService.java"),
        "expected Java SERVE hit resolved via ApiPaths.ORDERS_BASE, got: {:?}",
        route_res.hits
    );
    assert!(
        route_res.hits.iter().any(|h| h.role == Role::ConfigDef
            && h.lang == Lang::Java
            && h.anchor == "ApiPaths.ORDERS_BASE"),
        "expected Java CONFIG_DEF hit for ApiPaths.ORDERS_BASE, got: {:?}",
        route_res.hits
    );
    let ls_routes = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    assert!(
        !ls_routes
            .contracts
            .iter()
            .any(|c| c.anchor.contains("config.json")),
        "file path fmt.Sprintf should not be emitted as route: {:?}",
        ls_routes.contracts
    );

    // Verify Java constant positional arg with trailing named arg
    let base_res = run_trace("/api/v1/orders", std::slice::from_ref(&ws.root));
    assert!(
        base_res.hits.iter().any(|h| h.role == Role::Serve
            && h.lang == Lang::Java
            && h.file == "java-svc/AltController.java"),
        "expected Java SERVE hit for @RequestMapping(ApiPaths.ORDERS_BASE, method=...), got: {:?}",
        base_res.hits
    );

    // Verify Java bare send(TopicNames.ORDER_CREATED, ...) + CONFIG_DEF + non-contract filtering
    let order_created = run_trace("orders.created.v1", std::slice::from_ref(&ws.root));
    assert!(
        order_created.hits.iter().any(|h| h.role == Role::ConfigDef
            && h.lang == Lang::Java
            && h.anchor == "TopicNames.ORDER_CREATED"),
        "expected Java CONFIG_DEF for TopicNames.ORDER_CREATED, got: {:?}",
        order_created.hits
    );
    assert!(
        order_created.hits.iter().any(|h| h.role == Role::Produce
            && h.lang == Lang::Java
            && h.file == "java-svc/OrderService.java"),
        "expected Java PRODUCE for bare send(TopicNames.ORDER_CREATED, ...), got: {:?}",
        order_created.hits
    );
    assert!(
        !order_created
            .hits
            .iter()
            .any(|h| h.snippet.contains("httpClient.send")),
        "httpClient.send must not be tagged as Kafka PRODUCE: {:?}",
        order_created.hits
    );
    let ls_env = run_ls(Some(ContractKind::Env), std::slice::from_ref(&ws.root));
    assert!(
        !ls_env
            .contracts
            .iter()
            .any(|c| c.anchor.contains("ERROR_NOT_FOUND")),
        "non-contract string constant should not be emitted as CONFIG_DEF: {:?}",
        ls_env.contracts
    );

    // Verify Go Kafka consumer patterns
    assert!(
        order_created
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Go && h.file == "go-svc/kafka.go"),
        "expected Go multi-line ReaderConfig CONSUME for orders.created.v1, got: {:?}",
        order_created.hits
    );
    let cancelled = run_trace("orders.cancelled.v1", std::slice::from_ref(&ws.root));
    assert!(
        cancelled
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go ConsumerConfig Topic CONSUME for orders.cancelled.v1, got: {:?}",
        cancelled.hits
    );
    assert!(
        cancelled
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Python),
        "expected Python Consumer(...).subscribe CONSUME for orders.cancelled.v1, got: {:?}",
        cancelled.hits
    );
    let settled = run_trace("payments.settled.v1", std::slice::from_ref(&ws.root));
    assert!(
        settled
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go Topics: []string CONSUME for payments.settled.v1, got: {:?}",
        settled.hits
    );
    assert!(
        settled.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Python),
        "expected Python KafkaConsumer 2nd positional arg CONSUME for payments.settled.v1, got: {:?}",
        settled.hits
    );
    let failed = run_trace("payments.failed.v1", std::slice::from_ref(&ws.root));
    assert!(
        failed
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go Topics: []string 2nd item CONSUME for payments.failed.v1, got: {:?}",
        failed.hits
    );
    let dispatched = run_trace("shipping.dispatched.v1", std::slice::from_ref(&ws.root));
    assert!(
        dispatched
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go SubscribeTopics CONSUME for shipping.dispatched.v1, got: {:?}",
        dispatched.hits
    );
    assert!(
        dispatched
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Python),
        "expected Python c.subscribe([...]) CONSUME for shipping.dispatched.v1, got: {:?}",
        dispatched.hits
    );
    let audited = run_trace("orders.audited.v1", std::slice::from_ref(&ws.root));
    assert!(
        audited
            .hits
            .iter()
            .any(|h| h.role == Role::Produce && h.lang == Lang::Go),
        "expected Go kafka.Writer PRODUCE for orders.audited.v1, got: {:?}",
        audited.hits
    );
    assert!(
        !audited
            .hits
            .iter()
            .any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "Go kafka.Writer must not be tagged CONSUME: {:?}",
        audited.hits
    );
}

#[test]
fn test_go_servemux_method_prefix_normalization_and_trace() {
    assert_eq!(normalize_route("POST /ingest"), "/ingest");
    assert_eq!(normalize_route("GET /events"), "/events");
    assert_eq!(normalize_route("DELETE /items/{id}"), "/items/*");
    assert_eq!(normalize_route("GET example.com/path"), "/path");
    assert_eq!(normalize_route("GET example.com/items/{id}"), "/items/*");
    assert_eq!(normalize_route("GET /{$}"), "/");

    let ws = TempWorkspace::new("go-servemux-verb");
    ws.write(
        "hub/main.go",
        r#"
package main

import "net/http"

func routes(h *hub) *http.ServeMux {
    mux := http.NewServeMux()
    mux.HandleFunc("POST /ingest", h.ingest)
    mux.HandleFunc("GET /events", h.events)
    mux.HandleFunc("DELETE /items/{id}", h.deleteItem)
    mux.HandleFunc("GET example.com/healthz", h.health)
    return mux
}
"#,
    );
    ws.write(
        "hub/main_test.go",
        r#"
package main

import (
    "net/http"
    "strings"
)

func testIngest(srv *httptest.Server, body string) {
    req, _ := http.NewRequest("POST", srv.URL+"/ingest", strings.NewReader(body))
    _ = req
}
"#,
    );
    ws.write(
        "studio/unrelated.py",
        r#"
URL = "https://other.example.com/news/archive/"
"#,
    );

    let ingest = run_trace("/ingest", std::slice::from_ref(&ws.root));
    assert!(
        ingest.hits.iter().any(|h| h.role == Role::Serve
            && h.lang == Lang::Go
            && h.file == "hub/main.go"
            && h.anchor == "/ingest"),
        "expected Go SERVE hit for HandleFunc(\"POST /ingest\"), got: {:?}",
        ingest.hits
    );
    assert!(
        ingest.hits.iter().any(|h| h.role == Role::Call
            && h.lang == Lang::Go
            && h.file == "hub/main_test.go"
            && h.anchor == "/ingest"),
        "expected Go CALL hit for http.NewRequest(\"POST\", baseURL+\"/ingest\"), got: {:?}",
        ingest.hits
    );

    let items = run_trace("/items/{id}", std::slice::from_ref(&ws.root));
    assert!(
        items
            .hits
            .iter()
            .any(|h| h.role == Role::Serve && h.anchor == "/items/*"),
        "expected Go SERVE hit for DELETE /items/{{id}}, got: {:?}",
        items.hits
    );

    let health = run_trace("/healthz", std::slice::from_ref(&ws.root));
    assert!(
        health
            .hits
            .iter()
            .any(|h| h.role == Role::Serve && h.anchor == "/healthz"),
        "expected Go SERVE hit for GET example.com/healthz, got: {:?}",
        health.hits
    );

    let ls = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    assert!(
        !ls.contracts.iter().any(|c| c.anchor.starts_with("/POST/")
            || c.anchor.starts_with("/GET/")
            || c.anchor.starts_with("/DELETE/")),
        "ServeMux verb prefixes must not remain in route anchors: {:?}",
        ls.contracts
    );
}

#[test]
fn test_header_and_dict_get_not_emitted_as_routes() {
    let ws = TempWorkspace::new("no-header-dict-routes");
    ws.write(
        "go-svc/handler.go",
        r#"
package handler

import "net/http"

func handle(w http.ResponseWriter, r *http.Request) {
    _ = r.Header.Get("X-Hub-Key")
    _ = r.Header.Get("Authorization")
    _ = r.Header.Get("Content-Type")
    q := r.URL.Query()
    _ = q.Get("after")
    _ = env.Get("SOME_VAR")
    _ = params.Get("Location")
}
"#,
    );
    ws.write(
        "web/middleware.ts",
        r#"
export function check(req: Request, map: Map<string, string>) {
    const auth = req.headers.get("Authorization");
    const ct = headers.get("Content-Type");
    const val = map.get("X-Hub-Key");
    const p = params.get("after");
    return { auth, ct, val, p };
}
"#,
    );
    ws.write(
        "py-svc/auth.py",
        r#"
def check(req, headers, data, session, client):
    a = req.headers.get("Authorization")
    b = headers.get("Content-Type")
    c = data.get("X-Hub-Key")
    d = session.get("user_id")
    e = client.get("cache_key")
    return a, b, c, d, e
"#,
    );

    let ls = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    assert!(
        ls.contracts.is_empty(),
        "header/dict/query/session .get/.Get calls must NOT emit routes, got: {:?}",
        ls.contracts
    );
}

#[test]
fn test_all_wildcard_routes_never_match_concrete_route_queries() {
    assert!(!routes_match("/api/promo-revalidate", "/*/*"));
    assert!(!routes_match("/content/news/hot", "/*/*/*"));
    assert!(!routes_match("/ingest", "/*"));
    assert!(!routes_match("/api/promo-revalidate", "/api/*"));
    assert!(routes_match("/", "/"));
    assert!(!routes_match("/", "/ingest"));
    assert!(!partial_route_matches("/api/promo-revalidate", "/*/*"));
    assert!(!partial_route_matches("/content/news/hot", "/*/*/*"));
    assert!(!partial_route_matches("/ingest", "/*"));

    let ws = TempWorkspace::new("no-all-wildcard-match");
    ws.write(
        "web/app/api/promo-revalidate/route.ts",
        r#"
export async function POST(request: Request) {
    return Response.json({ ok: true });
}
"#,
    );
    ws.write(
        "studio/fb.py",
        r#"
import requests

GRAPH_BASE = "https://graph.facebook.com"
VERSION_UPLOAD = "v21.0"

def check_video(video_id):
    return requests.get(f"{GRAPH_BASE}/{VERSION_UPLOAD}/{video_id}")

def check_unknown(base, ver, item_id):
    return requests.get(f"{base}/{ver}/{item_id}")
"#,
    );
    ws.write(
        "web/fb.ts",
        r#"
export async function ping(version: string) {
    return fetch(`https://graph.facebook.com/${version}/`);
}
"#,
    );

    let res = run_trace("/api/promo-revalidate", std::slice::from_ref(&ws.root));
    assert!(
        res.hits
            .iter()
            .any(|h| h.role == Role::Serve && h.file.contains("promo-revalidate/route.ts")),
        "expected Next.js SERVE hit, got: {:?}",
        res.hits
    );
    assert!(
        !res.hits.iter().any(|h| h.file.contains("studio/fb.py")),
        "all-wildcard requests.get(f\"{{BASE}}/{{VER}}/{{id}}\") must NOT match /api/promo-revalidate: {:?}",
        res.hits
    );
    assert!(
        !res.unresolved
            .iter()
            .any(|u| u.file.contains("studio/fb.py")),
        "all-wildcard unresolved call must NOT pollute /api/promo-revalidate unresolved: {:?}",
        res.unresolved
    );

    let ls = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    assert!(
        !ls.contracts
            .iter()
            .any(|c| c.anchor == "/*" || c.anchor == "/*/*" || c.anchor == "/*/*/*"),
        "all-wildcard dynamic URLs must be classified as unresolved, not verified route contracts: {:?}",
        ls.contracts
    );
}

#[test]
fn test_go_custom_http_client_concat_and_tight_constant_prefix_matching() {
    let ws = TempWorkspace::new("go-client-concat-and-const");
    ws.write(
        "studio/content_router.py",
        r#"
from fastapi import APIRouter

router = APIRouter(prefix="/content")

@router.post("/news/hot")
async def trigger_news_hot():
    return {"ok": True}
"#,
    );
    ws.write(
        "studio/news_post.py",
        r#"
HONE_SITE = "https://www.honekrasae.com/content/"
"#,
    );
    ws.write(
        "worker/reels.go",
        r#"
package service

import (
    "context"
    "net/http"
    "net/url"
)

func postPhoto(ctx context.Context, studioHTTP *http.Client, studioURL, reelID string) {
    resp, _ := studioHTTP.Post(studioURL+"/content/news/hot?video_id="+url.QueryEscape(reelID), "", nil)
    _ = resp
    req, _ := http.NewRequestWithContext(ctx, "GET", studioURL+"/content/news/status", nil)
    _, _ = studioHTTP.Do(req)
    _, _ = studioHTTP.Get(studioURL + "/content/news/latest?limit=5")
}
"#,
    );

    let hot = run_trace("/content/news/hot", std::slice::from_ref(&ws.root));
    assert!(
        hot.hits.iter().any(|h| h.role == Role::Serve
            && h.lang == Lang::Python
            && h.file == "studio/content_router.py"),
        "expected Python SERVE hit for /content/news/hot, got: {:?}",
        hot.hits
    );
    assert!(
        hot.hits.iter().any(|h| h.role == Role::Call
            && h.lang == Lang::Go
            && h.file == "worker/reels.go"
            && h.anchor == "/content/news/hot"),
        "expected Go CALL hit for studioHTTP.Post(studioURL+\"/content/news/hot?...\"), got: {:?}",
        hot.hits
    );
    assert!(
        !hot.hits
            .iter()
            .any(|h| h.role == Role::ConfigDef && h.anchor.contains("HONE_SITE")),
        "unrelated 1-segment external base URL HONE_SITE must NOT match /content/news/hot: {:?}",
        hot.hits
    );

    let status = run_trace("/content/news/status", std::slice::from_ref(&ws.root));
    assert!(
        status
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Go && h.anchor == "/content/news/status"),
        "expected Go CALL hit for http.NewRequestWithContext with base+\"/content/news/status\", got: {:?}",
        status.hits
    );

    let latest = run_trace("/content/news/latest", std::slice::from_ref(&ws.root));
    assert!(
        latest
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Go && h.anchor == "/content/news/latest"),
        "expected Go CALL hit for studioHTTP.Get(studioURL + \"/content/news/latest?limit=5\"), got: {:?}",
        latest.hits
    );
}

#[test]
fn test_missing_root_exits_with_code_2() {
    let missing =
        std::env::temp_dir().join(format!("wire-nonexistent-root-{}", std::process::id()));
    let _ = fs::remove_dir_all(&missing);

    assert!(validate_roots(std::slice::from_ref(&missing)).is_err());

    let bin = env!("CARGO_BIN_EXE_wire");
    for args in [
        vec!["ls", "--root", missing.to_str().unwrap()],
        vec![
            "trace",
            "/api/v1/orders",
            "--root",
            missing.to_str().unwrap(),
        ],
        vec!["from", "a.rs:1", "--root", missing.to_str().unwrap()],
    ] {
        let output = Command::new(bin).args(&args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "expected exit code 2 for {:?}, got {:?}, stderr: {}",
            args,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("root path does not exist"),
            "expected clear stderr error for {:?}, got: {}",
            args,
            stderr
        );
    }
}

#[test]
fn test_dynamic_template_literal_binding_emitted_in_unresolved() {
    let ws = TempWorkspace::new("dynamic-template-binding");
    ws.write(
        "services/orders/OrderController.java",
        r#"
@RestController
@RequestMapping("/api/v1/orders")
public class OrderController {
    @GetMapping("/{id}")
    public void getOrder() {}
}
"#,
    );
    ws.write(
        "apps/web-ts/src/api/dynamicClient.ts",
        r#"
function getApiBase(): string {
  return process.env.API_BASE_URL ?? '/api/v1';
}

export async function callOrderAction(action: string, body?: unknown): Promise<Response> {
  const endpoint = `${getApiBase()}/orders/${action}`;
  return fetch(endpoint, {
    method: body ? 'POST' : 'GET',
    headers: { 'content-type': 'application/json' },
    body: body ? JSON.stringify(body) : undefined,
  });
}
"#,
    );

    let res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(
        res.unresolved.iter().any(|u| {
            u.file == "apps/web-ts/src/api/dynamicClient.ts"
                && u.role_hint == Role::Call
                && u.partial_anchor.as_deref() == Some("/orders/*")
                && u.snippet.contains("fetch(endpoint")
        }),
        "expected dynamicClient.ts `const endpoint = ...; fetch(endpoint)` in unresolved, got: {:?}",
        res.unresolved
    );

    let text = format_trace_text(&res, 4096, false);
    assert!(
        text.contains("unresolved:")
            && text.contains("[CALL?]")
            && text.contains("dynamicClient.ts"),
        "expected formatted unresolved section with [CALL?] and dynamicClient.ts:\n{}",
        text
    );
}

#[test]
fn test_path_variable_not_emitted_as_route() {
    let ws = TempWorkspace::new("path-variable-no-false-route");
    ws.write(
        "api/OrderController.java",
        r#"
@RestController
@RequestMapping("/api/v1/orders")
public class OrderController {
    @GetMapping("/{id}")
    public Order getOrder(
        @PathVariable("id")
        String id
    ) {
        return null;
    }
}
"#,
    );
    ws.write(
        "api/JaxRsResource.java",
        r#"
@Path("/api/v1/items")
public class JaxRsResource {
    @Path("/{itemId}")
    public Item getItem(
        @PathParam("itemId")
        String itemId
    ) {
        return null;
    }
}
"#,
    );

    let ls = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    assert!(
        !ls.contracts
            .iter()
            .any(|c| c.anchor == "/api/v1/orders/id" || c.anchor == "/id"),
        "@PathVariable must NOT emit a fake route, got: {:?}",
        ls.contracts
    );
    assert!(
        !ls.contracts
            .iter()
            .any(|c| c.anchor.contains("itemId") && !c.anchor.contains('*')),
        "@PathParam must NOT emit a fake route, got: {:?}",
        ls.contracts
    );
    assert!(
        ls.contracts.iter().any(|c| c.anchor == "/api/v1/orders/*"),
        "expected real @GetMapping route, got: {:?}",
        ls.contracts
    );
    assert!(
        ls.contracts.iter().any(|c| c.anchor == "/api/v1/items/*"),
        "expected genuine JAX-RS @Path route, got: {:?}",
        ls.contracts
    );
}

#[test]
fn test_secret_config_values_masked_as_redacted() {
    let ws = TempWorkspace::new("secret-redaction");
    ws.write(
        ".env",
        r#"
DB_PASSWORD=hunter2
JWT_SECRET=super-secret-value
STRIPE_API_KEY=sk_live_99999
AUTH_TOKEN=tok_abc_123
SERVICE_APIKEY=key_xyz
SSH_PRIVATE_KEY=-----BEGIN-KEY-----
ADMIN_PASSWD=p@ss
DATABASE_URL=postgres://db:5432/app
"#,
    );
    ws.write(
        "app.py",
        r#"
import os
pw = os.getenv("DB_PASSWORD")
db = os.getenv("DATABASE_URL")
"#,
    );

    for secret_key in [
        "DB_PASSWORD",
        "JWT_SECRET",
        "STRIPE_API_KEY",
        "AUTH_TOKEN",
        "SERVICE_APIKEY",
        "SSH_PRIVATE_KEY",
        "ADMIN_PASSWD",
    ] {
        let res = run_trace(secret_key, std::slice::from_ref(&ws.root));
        let def = res
            .hits
            .iter()
            .find(|h| h.role == Role::ConfigDef)
            .unwrap_or_else(|| panic!("expected CONFIG_DEF for {}", secret_key));
        assert!(
            def.snippet.contains("<redacted>"),
            "expected <redacted> in snippet for {}, got: {}",
            secret_key,
            def.snippet
        );
        let text = format_trace_text(&res, 4096, true);
        assert!(
            !text.contains("hunter2")
                && !text.contains("super-secret-value")
                && !text.contains("sk_live_99999")
                && !text.contains("tok_abc_123")
                && !text.contains("key_xyz")
                && !text.contains("BEGIN-KEY")
                && !text.contains("p@ss"),
            "raw secret leaked in trace text for {}:\n{}",
            secret_key,
            text
        );
    }

    // Non-secret config values remain visible
    let db_res = run_trace("DATABASE_URL", std::slice::from_ref(&ws.root));
    let db_def = db_res
        .hits
        .iter()
        .find(|h| h.role == Role::ConfigDef)
        .expect("expected CONFIG_DEF for DATABASE_URL");
    assert!(
        db_def.snippet.contains("postgres://db:5432/app"),
        "non-secret DATABASE_URL should not be redacted, got: {}",
        db_def.snippet
    );
}

#[test]
fn test_multiline_http_and_router_call_extraction() {
    let ws = TempWorkspace::new("multiline-calls");
    ws.write(
        "web/client.ts",
        r#"
export async function createOrder(id: string, body: unknown) {
    await fetch(
        `/api/v1/orders/${id}`,
        {
            method: "POST",
            body: JSON.stringify(body),
        }
    );
    await axios.post(
        "/api/v1/orders/bulk",
        body
    );
}
"#,
    );
    ws.write(
        "py/api.py",
        r#"
from fastapi import APIRouter
import requests

router = APIRouter(
    prefix="/api/v1/orders",
    tags=["orders"],
)

@router.post(
    "/{id}",
    status_code=201,
)
async def update_order(id: str):
    requests.post(
        "http://billing:8080/api/v1/orders/bulk",
        json={"id": id},
    )
    return {"id": id}
"#,
    );

    let order_res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(
        order_res
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::TypeScript),
        "expected multi-line TS fetch() CALL hit, got: {:?}",
        order_res.hits
    );
    assert!(
        order_res.hits.iter().any(|h| {
            h.role == Role::Serve
                && h.lang == Lang::Python
                && h.symbol.as_deref() == Some("update_order")
        }),
        "expected multi-line Python APIRouter + @router.post SERVE hit with symbol update_order, got: {:?}",
        order_res.hits
    );

    let bulk_res = run_trace("/api/v1/orders/bulk", std::slice::from_ref(&ws.root));
    assert!(
        bulk_res
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::TypeScript),
        "expected multi-line TS axios.post() CALL hit, got: {:?}",
        bulk_res.hits
    );
    assert!(
        bulk_res
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Python),
        "expected multi-line Python requests.post() CALL hit, got: {:?}",
        bulk_res.hits
    );
}

#[test]
fn test_all_caps_topic_and_table_fallback_and_explicit_kind() {
    let ws = TempWorkspace::new("all-caps-fallback");
    ws.write(
        "svc/events.py",
        r#"
producer.send("ORDER_EVENTS", b"payload")
consumer.subscribe(["ORDER_EVENTS"])
"#,
    );
    ws.write(
        "db/schema.sql",
        r#"
CREATE TABLE USER_ACCOUNTS (
    id BIGINT PRIMARY KEY
);
SELECT id FROM USER_ACCOUNTS;
"#,
    );
    ws.write(
        "svc/impl.rs",
        r#"
impl OrderRepo for PgOrderRepo {}
"#,
    );

    // Auto-inferred Env for ALL_CAPS yields 0 hits -> retries with kind = None
    let topic_res = run_trace("ORDER_EVENTS", std::slice::from_ref(&ws.root));
    assert_eq!(topic_res.kind, Some(ContractKind::Topic));
    assert!(
        topic_res.hits.iter().any(|h| h.role == Role::Produce),
        "expected PRODUCE hit for ALL_CAPS topic ORDER_EVENTS, got: {:?}",
        topic_res.hits
    );
    assert!(
        topic_res.hits.iter().any(|h| h.role == Role::Consume),
        "expected CONSUME hit for ALL_CAPS topic ORDER_EVENTS, got: {:?}",
        topic_res.hits
    );

    let table_res = run_trace("USER_ACCOUNTS", std::slice::from_ref(&ws.root));
    assert_eq!(table_res.kind, Some(ContractKind::Table));
    assert!(
        table_res.hits.iter().any(|h| h.role == Role::TableDef),
        "expected TABLE_DEF hit for ALL_CAPS table USER_ACCOUNTS, got: {:?}",
        table_res.hits
    );
    assert!(
        table_res.hits.iter().any(|h| h.role == Role::Query),
        "expected QUERY hit for ALL_CAPS table USER_ACCOUNTS, got: {:?}",
        table_res.hits
    );

    // Explicit `--kind env` must NOT fall back to topic
    let env_only = run_trace_with_kind(
        "ORDER_EVENTS",
        Some(ContractKind::Env),
        std::slice::from_ref(&ws.root),
    );
    assert!(
        env_only.hits.is_empty(),
        "explicit --kind env should not return topic hits: {:?}",
        env_only.hits
    );

    // Explicit `--kind di` on `wire ls` and `wire trace`
    let di_ls = run_ls(Some(ContractKind::Di), std::slice::from_ref(&ws.root));
    assert!(
        di_ls.contracts.iter().any(|c| c.anchor == "OrderRepo"),
        "expected DI contract OrderRepo in ls --kind di, got: {:?}",
        di_ls.contracts
    );
    let bin = env!("CARGO_BIN_EXE_wire");
    let out = Command::new(bin)
        .args(["ls", "--kind", "di", "--root", ws.root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("OrderRepo"));

    let out_trace = Command::new(bin)
        .args([
            "trace",
            "ORDER_EVENTS",
            "--kind",
            "topic",
            "--root",
            ws.root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out_trace.status.success());
    assert!(String::from_utf8_lossy(&out_trace.stdout).contains("[PRODUCE]"));
}

#[test]
fn test_constant_resolution_scope_no_cross_file_bare_var_leak() {
    let ws = TempWorkspace::new("const-scope");
    ws.write(
        "other-service/defs.ts",
        r#"
const url = "/api/v1/secret-admin";
const message = "unrelated.topic";
"#,
    );
    ws.write(
        "orders-service/client.ts",
        r#"
export function sendDynamic(url: string) {
    return fetch(url);
}
"#,
    );
    ws.write(
        "orders-service/publisher.java",
        r#"
public class Publisher {
    public void emit(String message) {
        kafkaTemplate.send(message, "body");
    }
}
"#,
    );

    let route_res = run_trace("/api/v1/secret-admin", std::slice::from_ref(&ws.root));
    assert!(
        !route_res
            .hits
            .iter()
            .any(|h| h.file == "orders-service/client.ts"),
        "bare variable `url` must NOT resolve to another file's `const url`: {:?}",
        route_res.hits
    );

    let topic_res = run_trace("unrelated.topic", std::slice::from_ref(&ws.root));
    assert!(
        !topic_res
            .hits
            .iter()
            .any(|h| h.file == "orders-service/publisher.java"),
        "bare variable `message` must NOT resolve across unrelated languages/files: {:?}",
        topic_res.hits
    );
}

// ---------------------------------------------------------------------------
// Compact helpers: write files, list every extracted hit as `ROLE anchor file:line`
// ---------------------------------------------------------------------------

fn mk(files: &[(&str, &str)]) -> TempWorkspace {
    let ws = TempWorkspace::new("case");
    for (path, body) in files {
        ws.write(path, body);
    }
    ws
}

fn ls(ws: &TempWorkspace, kind: ContractKind) -> wire::model::LsResult {
    run_ls(Some(kind), std::slice::from_ref(&ws.root))
}

fn rows(files: &[(&str, &str)], kind: ContractKind) -> Vec<String> {
    let mut out: Vec<String> = ls(&mk(files), kind)
        .contracts
        .iter()
        .flat_map(|c| &c.hits)
        .map(|h| format!("{} {} {}:{}", h.role.as_tag(), h.anchor, h.file, h.line))
        .collect();
    out.sort();
    out
}

fn check(kind: ContractKind, files: &[(&str, &str)], expected: &[&str]) {
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(rows(files, kind), want, "files: {:#?}", files);
}

fn unresolved(files: &[(&str, &str)], kind: ContractKind) -> Vec<String> {
    ls(&mk(files), kind)
        .unresolved
        .iter()
        .map(|u| {
            format!(
                "{} {}:{}",
                u.partial_anchor.as_deref().unwrap_or("-"),
                u.file,
                u.line
            )
        })
        .collect()
}

/// `anchor -> ORPHAN | EXTERNAL | ok` for every contract of a kind.
fn tags(ws: &TempWorkspace, kind: ContractKind) -> Vec<(String, &'static str)> {
    ls(ws, kind)
        .contracts
        .iter()
        .map(|c| {
            assert!(
                !(c.orphan && c.external),
                "orphan and external are exclusive: {:?}",
                c
            );
            (
                c.anchor.clone(),
                if c.orphan {
                    "ORPHAN"
                } else if c.external {
                    "EXTERNAL"
                } else {
                    "ok"
                },
            )
        })
        .collect()
}

fn tag_of(ws: &TempWorkspace, kind: ContractKind, anchor: &str) -> &'static str {
    tags(ws, kind)
        .into_iter()
        .find(|(a, _)| a == anchor)
        .unwrap_or_else(|| panic!("no contract {} in {:?}", anchor, tags(ws, kind)))
        .1
}

use wire::model::ContractKind::{Di, Env, Route, Table, Topic};

// ---- W1: ORPHAN vs EXTERNAL ------------------------------------------------

#[test]
fn w1_public_hosts_are_external_and_internal_ones_stay_orphan() {
    let ws = mk(&[
        (
            "svc/calls.py",
            r#"
import requests
BOT = "https://api.telegram.org"
requests.post("https://bigquery.googleapis.com/bigquery/v2/jobs")
requests.post(f"{BOT}/bot/sendMessage")
requests.post(f"https://{REGION}-lamps.googleapis.com/v1/predict")
requests.get("http://orders:8080/internal/orders")
requests.get("http://localhost:8080/internal/local")
requests.get("http://10.0.4.2/internal/ten")
requests.get("http://172.20.0.3:80/internal/docker")
requests.get("http://lamps.prod.svc.cluster.local/internal/kube")
requests.get("https://lamps.corp.internal/internal/corp")
requests.get("https://api.example.com/internal/example")
requests.get(f"https://{HOST}/internal/unknown")
requests.get("https://api.lamps.dev/shared/lamps")
"#,
        ),
        (
            "svc/app.py",
            "@app.get(\"/shared/lamps\")\ndef lamps():\n    pass\n",
        ),
    ]);
    for ext in ["/bigquery/v2/jobs", "/bot/sendMessage", "/v1/predict"] {
        assert_eq!(tag_of(&ws, Route, ext), "EXTERNAL", "{}", ext);
    }
    for own in [
        "orders", "local", "ten", "docker", "kube", "corp", "example", "unknown",
    ] {
        assert_eq!(
            tag_of(&ws, Route, &format!("/internal/{}", own)),
            "ORPHAN",
            "{}",
            own
        );
    }
    assert_eq!(
        tag_of(&ws, Route, "/shared/lamps"),
        "ok",
        "a route this repo serves is never external"
    );

    let res = ls(&ws, Route);
    let json = serde_json::to_value(&res).unwrap();
    for c in json["contracts"].as_array().unwrap() {
        assert_ne!(
            c.get("external"),
            Some(&serde_json::Value::Bool(false)),
            "external is serialized only when true"
        );
    }
    let text = format_ls_text(&res, 65536, false);
    assert!(
        text.starts_with("contracts: 12  (orphans: 8, external: 3, unresolved: 0)\n"),
        "{}",
        text
    );
    assert!(text.contains("[EXTERNAL]"), "{}", text);
}

#[test]
fn w1_env_orphans_are_reads_without_definition_and_unread_env_definitions() {
    let ws = mk(&[
        ("app.py", "import os\nos.environ['HOME']\nos.getenv('GITHUB_SHA')\nos.getenv('LAMP_MISSING')\nos.getenv('LAMP_URL')\n"),
        (".env", "LAMP_URL=http://lamps\nLAMP_UNREAD=1\n"),
        ("settings.yml", "logging:\n  level: info\n"),
        ("conf/tool.toml", "[tool]\nwidth = 100\n"),
        ("docker-compose.yml", "services:\n  a:\n    image: lamps\n    environment:\n      LAMP_COMPOSE: 1\n"),
        ("Dockerfile", "FROM scratch\nENV LAMP_DOCKER=1\n"),
        ("K.java", "class K {\n  static final String TOPIC_NAME = \"lamps.created\";\n}\n"),
    ]);
    let got = tags(&ws, Env);
    let of = |k: &str| {
        got.iter()
            .find(|(a, _)| a == k)
            .unwrap_or_else(|| panic!("{} in {:?}", k, got))
            .1
    };
    assert_eq!(of("HOME"), "EXTERNAL");
    assert_eq!(of("GITHUB_SHA"), "EXTERNAL");
    assert_eq!(of("LAMP_MISSING"), "ORPHAN");
    assert_eq!(of("LAMP_URL"), "ok");
    assert_eq!(of("LAMP_UNREAD"), "ORPHAN");
    assert_eq!(of("LAMP_COMPOSE"), "ORPHAN");
    assert_eq!(of("LAMP_DOCKER"), "ORPHAN");
    // Settings that nothing reads are no orphans, and are left out of the list
    let unread: Vec<_> = ls(&ws, Env).unread.into_iter().map(|c| (c.anchor, c.orphan)).collect();
    let paths = ["logging.level", "services.a.image", "tool.width"];
    assert_eq!(unread, paths.map(|p| (p.to_string(), false)));
    assert!(!got.iter().any(|(a, _)| paths.contains(&a.as_str())), "{:?}", got);
    // A constant in code is no setting
    assert!(!got.iter().any(|(a, _)| a == "K.TOPIC_NAME"), "{:?}", got);
}

#[test]
fn w1_system_tables_are_external_and_unknown_tables_stay_orphan() {
    let ws = mk(&[(
        "q.sql",
        "SELECT 1 FROM information_schema.tables;\nSELECT 1 FROM pg_catalog.pg_class;\nSELECT 1 FROM pg_stat_activity;\nSELECT 1 FROM sqlite_master;\nSELECT 1 FROM lamps;\n",
    )]);
    for t in [
        "information_schema.tables",
        "pg_catalog.pg_class",
        "pg_stat_activity",
        "sqlite_master",
    ] {
        assert_eq!(tag_of(&ws, Table, t), "EXTERNAL", "{}", t);
    }
    assert_eq!(tag_of(&ws, Table, "lamps"), "ORPHAN");
}

#[test]
fn w1_orphans_come_first_in_text_and_footer_counts_stay_correct() {
    let mut app = String::new();
    let mut calls = String::new();
    for i in 0..60 {
        app.push_str(&format!(
            "@app.get(\"/a{}/paired\")\ndef f{}():\n    pass\n",
            i, i
        ));
        calls.push_str(&format!("fetch(\"/a{}/paired\");\n", i));
    }
    calls.push_str("fetch(\"/zz/orphan\");\n");
    let ws = mk(&[("app.py", &app), ("web.ts", &calls)]);
    let res = ls(&ws, Route);
    let text = format_ls_text(&res, 1024, false);
    assert!(text.len() <= 1024);
    let first = text.lines().find(|l| l.starts_with("route")).unwrap();
    assert!(
        first.contains("/zz/orphan") && first.ends_with("[ORPHAN]"),
        "{}",
        text
    );
    let shown = text.lines().filter(|l| l.starts_with("route")).count();
    assert!(
        text.contains(&format!("truncated ({}/61 items, 0/0 unresolved", shown)),
        "{}",
        text
    );
    // JSON order is unchanged (sorted by anchor)
    assert_eq!(res.contracts[0].anchor, "/a0/paired");
}

// ---- W2/W3 and SQL findings ------------------------------------------------

#[test]
fn w2_select_into_is_not_a_table() {
    check(
        Table,
        &[(
            "f.sql",
            r#"CREATE FUNCTION f() RETURNS void AS $$
DECLARE a record;
BEGIN
  SELECT * INTO a FROM accounts;
  SELECT id INTO STRICT v_id FROM ledgers WHERE id = 1;
  INSERT INTO audits(id) VALUES (1);
  MERGE INTO wallets w USING staging s ON 1=1 WHEN MATCHED THEN DELETE;
END $$ LANGUAGE plpgsql;
REPLACE INTO coins VALUES (1);
INSERT OVERWRITE TABLE vaults SELECT 1;
"#,
        )],
        &[
            "QUERY accounts f.sql:4",
            "QUERY ledgers f.sql:5",
            "QUERY audits f.sql:6",
            "QUERY wallets f.sql:7",
            "QUERY staging f.sql:7",
            "QUERY coins f.sql:9",
            "QUERY vaults f.sql:10",
        ],
    );
}

#[test]
fn w3_multi_line_sql_literals_report_the_line_of_each_table() {
    check(
        Table,
        &[
            (
                "a.py",
                "def f(cur):\n    cur.execute(\"\"\"\n        SELECT p.id\n        FROM parcels p\n        JOIN depots d ON d.id = p.id\n    \"\"\")\n    cur.execute(\"SELECT id \"\n                \"FROM hubs \"\n                f\"WHERE id = {x}\")\n    q = (\"DELETE \" +\n         \"FROM drops\")\n",
            ),
            ("b.ts", "const q = `\n  SELECT \"id\"\n  FROM \"docks\"\n`;\nconst r = \"SELECT id \" +\n  \"FROM quays WHERE a = \" + a + \" ORDER BY id\";\n"),
            ("C.java", "class C {\n  String q = \"SELECT id \"\n    + \"FROM piers\";\n  String t = \"\"\"\n    SELECT id\n    FROM berths\n    \"\"\";\n}\n"),
            ("d.go", "package d\n\nvar q = `\nSELECT id\nFROM ramps`\nvar r = \"SELECT id \" +\n\t\"FROM cranes\"\n"),
            ("e.rs", "fn f() {\n    sqlx::query(r#\"\n        SELECT id\n        FROM \"holds\"\n    \"#);\n    sqlx::query(\"SELECT id \\\n        FROM masts\");\n}\n"),
        ],
        &[
            "QUERY parcels a.py:4",
            "QUERY depots a.py:5",
            "QUERY hubs a.py:8",
            "QUERY drops a.py:11",
            "QUERY docks b.ts:3",
            "QUERY quays b.ts:6",
            "QUERY piers C.java:3",
            "QUERY berths C.java:6",
            "QUERY ramps d.go:5",
            "QUERY cranes d.go:7",
            "QUERY holds e.rs:4",
            "QUERY masts e.rs:7",
        ],
    );
}

#[test]
fn prose_and_comments_never_become_tables() {
    check(
        Table,
        &[
            (
                "a.py",
                "\"\"\"Select a file from disk and update the cache.\n\nselect the row from store\n\"\"\"\nlog.info(\"select a file from disk\")\nraise ValueError(\"could not update settings from cache\")\nst.markdown(\"Update your profile\")\nst.button(\"Delete from favourites\")\n# db.execute(\"SELECT * FROM dead_py\")\ndb.execute(\"SELECT id FROM parcels\")  # then SELECT x FROM dead_tail\n",
            ),
            ("a.ts", "/*\n db.query(\"SELECT * FROM dead_code\");\n*/\ntoast(\"Select a colour from palette\");\nit(\"should delete the item from basket\", () => {});\nconst d = <p>Don't select anything from here</p>;\ndb.query('SELECT id FROM kites');\n"),
            ("A.java", "class A {\n  void f() { log.info(\"Update stock from supplier\"); }\n}\n"),
            ("a.go", "package a\n// SELECT * FROM dead_go\nfunc f() { log.Println(\"failed to update cache from cluster\") }\n"),
            ("a.rs", "fn f() { println!(\"select an entry from list\"); }\n"),
            (
                "a.sql",
                "/*\n select stuff from legacy_things;\n*/\nSELECT id -- pulled from legacy_store\nFROM parcels;\nINSERT INTO notes(body) VALUES ('moved from kitchen into garage');\n/* CREATE TABLE ghost2 (id int); */\nSELECT id, -- first; then\n  name\nFROM crates;\n",
            ),
        ],
        &[
            "QUERY parcels a.py:10",
            "QUERY kites a.ts:7",
            "QUERY parcels a.sql:5",
            "QUERY notes a.sql:6",
            "QUERY crates a.sql:10",
        ],
    );
}

#[test]
fn sql_non_table_syntax_yields_no_phantom_tables() {
    let one = |sql: &str, expected: &[&str]| {
        let mut got: Vec<String> = rows(&[("a.sql", sql)], Table)
            .iter()
            .map(|r| r.rsplit_once(' ').unwrap().0.to_string())
            .collect();
        got.dedup();
        assert_eq!(got, expected, "{}", sql);
    };
    one(
        "SELECT EXTRACT(epoch FROM created_at) FROM parcels;",
        &["QUERY parcels"],
    );
    one(
        "SELECT id FROM parcels WHERE a IS DISTINCT FROM other_col;",
        &["QUERY parcels"],
    );
    one(
        "SELECT id FROM parcels WHERE a IS NOT DISTINCT FROM other_col;",
        &["QUERY parcels"],
    );
    one(
        "SELECT TRIM(BOTH ' ' FROM label), SUBSTRING(label FROM 2) FROM parcels;",
        &["QUERY parcels"],
    );
    one(
        "INSERT INTO parcels(id) VALUES (1) ON DUPLICATE KEY UPDATE label='x';",
        &["QUERY parcels"],
    );
    one(
        "INSERT INTO parcels(id) VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 1;",
        &["QUERY parcels"],
    );
    one("UPDATE p SET p.a=1 FROM parcels p;", &["QUERY parcels"]);
    one("SELECT * FROM list_parcels(3);", &[]);
    one(
        "SELECT * FROM generate_series(1, 3) g, parcels, UNNEST(tags) t;",
        &["QUERY parcels"],
    );
    one("REVOKE SELECT ON parcels FROM app_role;", &[]);
    one("SELECT x FROM a_t ARRAY JOIN tags;", &["QUERY a_t"]);
    one(
        "WITH recent AS (SELECT id FROM parcels) SELECT * FROM recent;",
        &["QUERY parcels"],
    );
    one("WITH RECURSIVE t(n) AS (SELECT 1), u AS MATERIALIZED (SELECT 1 FROM t) SELECT * FROM u JOIN t ON 1=1;", &[]);
    one(
        "WITH parcels AS (SELECT id FROM parcels) SELECT * FROM parcels;",
        &["QUERY parcels"],
    );
    one(
        "SELECT id FROM jobs FOR UPDATE SKIP LOCKED;",
        &["QUERY jobs"],
    );
    one("SELECT id FROM jobs FOR UPDATE NOWAIT;", &["QUERY jobs"]);
    one("SELECT id FROM jobs j FOR UPDATE OF j;", &["QUERY jobs"]);
    one(
        "CREATE TRIGGER t BEFORE UPDATE OF amount ON depots FOR EACH ROW EXECUTE FUNCTION touch();",
        &[],
    );
    one(
        "CREATE TRIGGER t AFTER INSERT OR UPDATE ON depots FOR EACH ROW EXECUTE FUNCTION touch();",
        &[],
    );
    one("ALTER TABLE a_t ADD FOREIGN KEY (x) REFERENCES b_t(id) ON UPDATE CASCADE ON DELETE SET NULL;", &["TABLE_DEF a_t"]);
    one("CREATE POLICY p ON parcels FOR UPDATE USING (true);", &[]);
    one("FETCH NEXT FROM cur INTO @x;", &[]);
}

#[test]
fn sql_statement_forms_report_every_table_with_its_role() {
    check(
        Table,
        &[(
            "a.sql",
            r#"SELECT * FROM parcels p, depots d;
UPDATE ONLY hubs SET a=1;
CREATE TABLE daily AS SELECT * FROM src_daily;
CREATE TABLE IF NOT EXISTS
  docks (id int);
CREATE TABLE
  quays (id int);
TRUNCATE TABLE piers;
CREATE EXTERNAL TABLE lake (id int);
CREATE OR REPLACE VIEW v_parcels AS SELECT 1 FROM ramps;
SELECT * FROM (SELECT 1 FROM cranes) x, masts m;
DELETE FROM holds USING keels k WHERE 1=1;
"#,
        ), ("t.sql", "CREATE TABLE oars (id int)\nGO\nSELECT 1\nFROM oars\nGO\n"),
        ("m.py", "cur.execute(\"SELECT DATE_FORMAT(d, '%Y') FROM sails\")\ncur.execute(\"\"\"CREATE TABLE IF NOT EXISTS decks (\n id int)\"\"\")\n")],
        &[
            "QUERY parcels a.sql:1",
            "QUERY depots a.sql:1",
            "QUERY hubs a.sql:2",
            "TABLE_DEF daily a.sql:3",
            "QUERY src_daily a.sql:3",
            "TABLE_DEF docks a.sql:5",
            "TABLE_DEF quays a.sql:7",
            "QUERY piers a.sql:8",
            "TABLE_DEF lake a.sql:9",
            "TABLE_DEF v_parcels a.sql:10",
            "QUERY ramps a.sql:10",
            "QUERY cranes a.sql:11",
            "QUERY masts a.sql:11",
            "QUERY holds a.sql:12",
            "QUERY keels a.sql:12",
            "TABLE_DEF oars t.sql:1",
            "QUERY oars t.sql:4",
            "QUERY sails m.py:1",
            "TABLE_DEF decks m.py:2",
        ],
    );
}

#[test]
fn sql_names_keep_every_part_and_interpolated_names_are_unresolved() {
    let files = [
        (
            "a.sql",
            "SELECT * FROM warehouse.ops.parcels;\nSELECT * FROM [Ops].[dbo].[Depot];\nSELECT * FROM `acme-ops-1.logistics.parcels`;\nCREATE TABLE `acme-ops-1.logistics.depots` (id INT64);\nSELECT * FROM \"Parcel Items\";\nSELECT * FROM acme-ops-1.logistics.hubs;\n",
        ),
        (
            "a.py",
            "TBL = \"kites\"\ncur.execute(f\"SELECT * FROM events_{year}\")\ncur.execute(f\"SELECT * FROM {TBL}\")\ncur.execute(f\"SELECT * FROM {ds}.lamps\")\n",
        ),
    ];
    check(
        Table,
        &files,
        &[
            "QUERY warehouse.ops.parcels a.sql:1",
            "QUERY ops.dbo.depot a.sql:2",
            "QUERY acme-ops-1.logistics.parcels a.sql:3",
            "TABLE_DEF acme-ops-1.logistics.depots a.sql:4",
            "QUERY parcel items a.sql:5",
            "QUERY acme-ops-1.logistics.hubs a.sql:6",
            "QUERY kites a.py:3",
            "QUERY lamps a.py:4",
        ],
    );
    assert_eq!(unresolved(&files, Table), ["events_* a.py:2"]);
    let ws = mk(&files);
    let q = |t: &str| run_trace(t, std::slice::from_ref(&ws.root)).hits.len();
    assert_eq!(q("parcels"), 2);
    assert_eq!(q("ops.parcels"), 1);
    assert_eq!(q("acme-ops-1.logistics.parcels"), 1);
    let ev = run_trace_with_kind("events_2024", Some(Table), std::slice::from_ref(&ws.root));
    assert_eq!(ev.unresolved.len(), 1, "{:?}", ev);
}

#[test]
fn sql_line_numbers_point_at_each_reference_and_from_works_there() {
    let sql = "SELECT 1 FROM hubs;\n/* note */\nSET search_path = ops\n\nSELECT p.id,\n  p.a\nFROM parcels p\nJOIN depots d ON 1=1;\n";
    check(
        Table,
        &[("a.sql", sql)],
        &[
            "QUERY hubs a.sql:1",
            "QUERY parcels a.sql:7",
            "QUERY depots a.sql:8",
        ],
    );
    let ws = mk(&[("a.sql", sql)]);
    let res = run_from("a.sql:8", std::slice::from_ref(&ws.root)).unwrap();
    assert_eq!(
        res.extracted
            .iter()
            .map(|e| e.anchor.as_str())
            .collect::<Vec<_>>(),
        ["depots"]
    );
}

#[test]
fn ls_keeps_tables_of_different_schemas_apart() {
    let ws = mk(&[(
        "a.sql",
        "CREATE TABLE sales.events (id int);\nSELECT 1 FROM audit.events;\n",
    )]);
    assert_eq!(
        tags(&ws, Table),
        [
            ("audit.events".to_string(), "ORPHAN"),
            ("sales.events".to_string(), "ORPHAN")
        ]
    );
    let ws = mk(&[(
        "a.sql",
        "CREATE TABLE sales.events (id int);\nSELECT 1 FROM events;\n",
    )]);
    assert_eq!(tags(&ws, Table), [("sales.events".to_string(), "ok")]);
}

#[test]
fn jpql_entities_map_to_their_table() {
    check(
        Table,
        &[
            ("Parcel.java", "@Entity\n@Table(name = \"ops_parcels\")\nclass Parcel {}\n"),
            (
                "R.java",
                "interface R {\n  @Query(\"SELECT p FROM Parcel p JOIN FETCH p.items JOIN p.tags t\")\n  List<Parcel> f();\n  @Query(value = \"SELECT * FROM raw_parcels\", nativeQuery = true)\n  List<Parcel> g();\n  @Query(\"SELECT d FROM Dock d\")\n  List<Dock> h();\n}\n",
            ),
        ],
        &["TABLE_DEF ops_parcels Parcel.java:2", "QUERY ops_parcels R.java:2", "QUERY raw_parcels R.java:4"],
    );
}

// ---- W4 and URL expressions ------------------------------------------------

#[test]
fn w4_adjacent_and_concatenated_literals_in_urls() {
    check(
        Route,
        &[
            (
                "a.py",
                "requests.post(f\"https://h.dev/v4/accounts/{x}\" f\"/ai/run/{m}\")\nrequests.post(\n    f\"https://h.dev/v4/zones/{x}\"\n    f\"/purge/{m}\",\n    json={},\n)\nrequests.get(\"http://lamps\" + \"/lamps\")\nrequests.get(\"http://lamps/api/lamps?fields=id,name\")\nrequests.get(\"http://lamps/kites/%s\" % kite)\n",
            ),
            (
                "c.ts",
                "fetch(\"/api/lamps?fields=id,name\");\nfetch(`/api/lamps/${encodeURIComponent(String(id))}`);\nfetch(new URL(\"/api/bulbs\", base));\nfetch(new Request(\"https://h.dev/api/wicks\", { method: \"POST\" }));\nfetch(`/api/lamps/${lamp?.id}/bulbs`);\nfetch(`/api/lamps/${on ? left : right}/x`);\nfetch(`/api/shades${qs}`);\n",
            ),
        ],
        &[
            "CALL /v4/accounts/*/ai/run/* a.py:1",
            "CALL /v4/zones/*/purge/* a.py:2",
            "CALL /lamps a.py:7",
            "CALL /api/lamps a.py:8",
            "CALL /kites/* a.py:9",
            "CALL /api/lamps c.ts:1",
            "CALL /api/lamps/* c.ts:2",
            "CALL /api/bulbs c.ts:3",
            "CALL /api/wicks c.ts:4",
            "CALL /api/lamps/*/bulbs c.ts:5",
            "CALL /api/lamps/*/x c.ts:6",
            "CALL /api/shades c.ts:7",
        ],
    );
}

#[test]
fn js_interpolation_never_reads_unrelated_yaml_keys() {
    check(
        Route,
        &[
            ("deploy.yaml", "kind: Deployment\nname: garden\n"),
            (
                "s.py",
                "@app.get(\"/api/{k}/count\")\ndef f(k):\n    pass\n",
            ),
            (
                "c.ts",
                "fetch(`/api/${kind}/count`);\nfetch(`${name}/api/kites`);\n",
            ),
            (".env", "API_BASE=http://lamps:8080/v2\n"),
            ("d.ts", "fetch(`${process.env.API_BASE}/lamps`);\n"),
        ],
        &[
            "SERVE /api/*/count s.py:1",
            "CALL /api/*/count c.ts:1",
            "CALL /api/kites c.ts:2",
            "CALL /v2/lamps d.ts:1",
        ],
    );
}

#[test]
fn fetch_method_definitions_are_not_calls() {
    let files = [("w.ts", "export default {\n  async fetch(req: Request, env: Env): Promise<Response> {\n    return new Response();\n  },\n};\n")];
    check(Route, &files, &[]);
    assert!(
        unresolved(&files, Route).is_empty(),
        "{:?}",
        unresolved(&files, Route)
    );
}

#[test]
fn normalize_route_handles_nested_and_catch_all_params() {
    for (raw, want) in [
        ("/api/lamps/${lamp?.id}/bulbs?x=1#y", "/api/lamps/*/bulbs"),
        ("/codes/{id:[0-9]{4}}", "/codes/*"),
        ("/docs/:id{[0-9]+}", "/docs/*"),
        ("/docs/:id(\\d+)/x", "/docs/*/x"),
        ("/files/*filepath", "/files/**"),
        ("/files/{path...}", "/files/**"),
        ("/files/{p:path}", "/files/**"),
        ("/files/<path:p>", "/files/**"),
        ("/files/{*rest}", "/files/**"),
        ("/api/lamps/[[...slug]]", "/api/lamps/**"),
        ("/api/lamps/[...slug]", "/api/lamps/*/**"),
        ("/files/**", "/files/**"),
        ("/api/*/count", "/api/*/count"),
    ] {
        assert_eq!(normalize_route(raw), want, "{}", raw);
        assert_eq!(normalize_route(want), want, "idempotent {}", want);
    }
    assert!(routes_match("/files/**", "/files/a/b"));
    assert!(routes_match("/files/a", "/files/**"));
    assert!(!routes_match("/files/**", "/other/a"));
    assert!(!routes_match("/api/lamps/*/**", "/api/lamps"));
    assert!(!routes_match("/**", "/files/a"));
}

#[test]
fn catch_all_and_subtree_servers_are_found_for_deeper_paths() {
    let ws = mk(&[
        ("a.go", "package a\n\nfunc f() {\n\tr.GET(\"/files/*filepath\", get)\n\tmux.HandleFunc(\"/lamps/\", h)\n}\n"),
        ("app/api/kites/[[...slug]]/route.ts", "export async function GET() {}\n"),
        ("c.ts", "fetch(\"/files/a/b\");\nfetch(\"/lamps/7\");\nfetch(\"/lamps\");\nfetch(\"/api/kites\");\n"),
    ]);
    for q in [
        "/files/a",
        "/lamps/{id}",
        "/lamps",
        "/api/kites",
        "/api/kites/a/b",
    ] {
        let hits = run_trace(q, std::slice::from_ref(&ws.root)).hits;
        assert!(
            hits.iter().any(|h| h.role == Role::Serve),
            "{}: {:?}",
            q,
            hits
        );
    }
    assert!(
        tags(&ws, Route).iter().all(|(_, t)| *t == "ok"),
        "{:?}",
        tags(&ws, Route)
    );
}

// ---- Routes: servers -------------------------------------------------------

#[test]
fn spring_braces_in_strings_and_one_line_annotations() {
    check(
        Route,
        &[
            (
                "L.java",
                "@RequestMapping(\"/lamps\")\npublic class L {\n  @GetMapping(\"/first\")\n  public String a() { return \"}\"; }\n  @GetMapping(\"/{id}\") public Lamp one(@PathVariable(\"id\") String id) {\n    return null;\n  }\n  @GetMapping(\"/count\")\n  public int c() { return '}'; }\n  @PostMapping(value = \"/{id}/dim\", params = {\"a\", \"b\"})\n  public int d() { return 1; }\n}\n",
            ),
            ("K.kt", "@RequestMapping(\"/kites\") class K {\n  @GetMapping(\"/{id}\") fun one(@PathVariable id: String): Kite {\n    return x\n  }\n  @GetMapping(\"/count\")\n  fun c() = 1\n}\n"),
        ],
        &[
            "SERVE /lamps/first L.java:3",
            "SERVE /lamps/* L.java:5",
            "SERVE /lamps/count L.java:8",
            "SERVE /lamps/*/dim L.java:10",
            "SERVE /kites/* K.kt:2",
            "SERVE /kites/count K.kt:5",
        ],
    );
}

#[test]
fn routers_named_api_are_servers() {
    check(
        Route,
        &[
            ("s.go", "package s\n\nfunc f() {\n\tapi := r.Group(\"/api\")\n\tapi.GET(\"/lamps\", list)\n}\n"),
            ("s.py", "api = APIRouter()\n\n@api.get(\"/kites\")\ndef kites():\n    pass\n\nclient = Blueprint(\"c\", __name__)\n\n@client.route(\"/docks\")\ndef docks():\n    pass\n"),
            ("s.js", "const api = express.Router();\napi.get(\"/quays\", listQuays);\n"),
        ],
        &["SERVE /api/lamps s.go:5", "SERVE /kites s.py:3", "SERVE /docks s.py:9", "SERVE /quays s.js:2"],
    );
}

#[test]
fn http_clients_with_a_second_argument_are_calls() {
    check(
        Route,
        &[
            (
                "c.ts",
                "const lampHttp = axios.create({ baseURL: \"http://lamps:8080/v1\" });\nlampHttp.post(\"/lamps\", body);\nlampHttp.get(\"/bulbs\");\napiClient.get(\"/kites/1\", { params });\nrouter.get(\"/docks\", (req, res) => res.end());\n",
            ),
            ("c.go", "package c\n\nfunc f() {\n\tlampClient.Post(\"/lamps\", body)\n\tlampSvc.Post(\"/lamps\", body)\n\tr.Get(\"/quays\", listQuays)\n}\n"),
            (
                "LampClient.java",
                "@Path(\"/lamps\")\n@RegisterRestClient\npublic interface LampClient {\n  @GET\n  @Path(\"/{id}\")\n  Lamp one(@PathParam(\"id\") String id);\n}\n",
            ),
        ],
        &[
            "CALL /v1/lamps c.ts:2",
            "CALL /v1/bulbs c.ts:3",
            "CALL /kites/1 c.ts:4",
            "SERVE /docks c.ts:5",
            "CALL /lamps c.go:4",
            "CALL /lamps c.go:5",
            "SERVE /quays c.go:6",
            "CALL /lamps/* LampClient.java:5",
        ],
    );
}

#[test]
fn nest_controller_prefix_resets_and_reads_the_object_form() {
    check(
        Route,
        &[(
            "a.controller.ts",
            "@Controller(\"lamps\")\nexport class A {\n  @Get(\":id\")\n  one() {}\n}\n@Controller()\nexport class B {\n  @Get(\"health\")\n  health() {}\n}\n@Controller({ path: \"kites\", version: \"1\" })\nexport class C {\n  @Get(\":id\")\n  one() {}\n}\n",
        )],
        &["SERVE /lamps/* a.controller.ts:3", "SERVE /health a.controller.ts:8", "SERVE /kites/* a.controller.ts:13"],
    );
}

#[test]
fn webclient_base_url_belongs_to_its_own_variable() {
    check(
        Route,
        &[(
            "C.java",
            "class C {\n  WebClient a = WebClient.builder().baseUrl(\"http://a/v1\").build();\n  WebClient b = WebClient.builder()\n      .baseUrl(\"http://b/v2\")\n      .build();\n  void f() {\n    a.get().uri(\"/lamps\").retrieve();\n    b.get()\n        .uri(\"/kites\")\n        .retrieve();\n  }\n}\n",
        )],
        &["CALL /v1/lamps C.java:7", "CALL /v2/kites C.java:9"],
    );
}

#[test]
fn in_file_router_prefixes_compose() {
    check(
        Route,
        &[
            ("a.go", "package a\n\nfunc f() {\n\troot := r.Group(\"/api\")\n\tv1 := root.Group(\"/v1\")\n\tv1.GET(\"/lamps\", list)\n}\n"),
            ("chi.go", "package a\n\nfunc f() {\n\tr.Route(\"/api/lamps\", func(r chi.Router) {\n\t\tr.Get(\"/{id}\", getLamp)\n\t\tr.Route(\"/bulbs\", func(r chi.Router) {\n\t\t\tr.Get(\"/\", getBulbs)\n\t\t})\n\t})\n\tr.Get(\"/health\", health)\n}\n"),
            ("e.js", "app.use(\"/api/kites\", auth, kites);\nkites.get(\"/:id\", h);\nkites.use(\"/:id/tails\", tails);\ntails.get(\"/all\", h);\n"),
            ("h.ts", "const app = new Hono().basePath(\"/hono\");\napp.get(\"/x\", (c) => c.text(\"\"));\nconst koa = new Router({ prefix: \"/koa\" });\nkoa.get(\"/x\", h);\n"),
            (
                "f.py",
                "router = APIRouter(dependencies=[Depends(auth)], prefix=\"/docks\")\n\n@router.get(\"/{id}\")\ndef one(id):\n    pass\n\napp.include_router(router, prefix=\"/api/v1\")\n",
            ),
            ("x.rs", "fn app() -> Router {\n    Router::new()\n        .nest(\"/api\", Router::new().route(\"/quays\", get(list)))\n        .nest(\"/v2\", piers())\n        .route(\"/health\", get(health))\n}\n\nfn piers() -> Router {\n    Router::new().route(\"/piers\", get(list))\n}\n"),
        ],
        &[
            "SERVE /api/v1/lamps a.go:6",
            "SERVE /api/lamps/* chi.go:5",
            "SERVE /api/lamps/bulbs chi.go:7",
            "SERVE /health chi.go:10",
            "SERVE /api/kites/* e.js:2",
            "SERVE /api/kites/*/tails/all e.js:4",
            "SERVE /hono/x h.ts:2",
            "SERVE /koa/x h.ts:4",
            "SERVE /api/v1/docks/* f.py:3",
            "SERVE /api/quays x.rs:3",
            "SERVE /health x.rs:5",
            "SERVE /v2/piers x.rs:9",
        ],
    );
}

#[test]
fn unprefixed_handlers_of_cross_file_mounts_are_reported_as_unresolved() {
    let ws = mk(&[
        (
            "main.py",
            "app.include_router(lamps.router, prefix=\"/api/v1\")\n",
        ),
        (
            "lamps.py",
            "router = APIRouter()\n\n@router.get(\"/lamps\")\ndef lamps():\n    pass\n",
        ),
        ("c.ts", "fetch(\"/api/v1/lamps\");\n"),
        (
            "urls.py",
            "urlpatterns = [path(\"shop/\", include(\"kites.urls\"))]\n",
        ),
    ]);
    let res = run_trace("/api/v1/lamps", std::slice::from_ref(&ws.root));
    assert_eq!(res.hits.len(), 1);
    assert_eq!(res.unresolved.len(), 1, "{:?}", res.unresolved);
    let u = &res.unresolved[0];
    assert_eq!(
        (u.file.as_str(), u.line, u.role_hint),
        ("lamps.py", 3, Role::Serve)
    );
    assert!(u.reason.contains("mount prefix"), "{}", u.reason);
    assert!(
        !tags(&ws, Route).iter().any(|(a, _)| a == "/shop"),
        "include() is a mount, not a handler"
    );
}

#[test]
fn ls_pairs_routes_with_the_same_rule_as_trace() {
    let ws = mk(&[
        (
            "s.py",
            "@app.get(\"/api/lamps/{id}\")\ndef one(id):\n    pass\n",
        ),
        ("c.ts", "fetch(\"/api/lamps/42\");\n"),
    ]);
    assert!(
        tags(&ws, Route).iter().all(|(_, t)| *t == "ok"),
        "{:?}",
        tags(&ws, Route)
    );
}

#[test]
fn common_server_declarations_are_recognised() {
    check(
        Route,
        &[
            ("app/api/lamps/route.ts", "export const GET = auth(async () => {});\n"),
            ("app/api/kites/route.ts", "async function handler() {}\nexport { handler as GET, handler as POST };\n"),
            ("app/(shop)/api/docks/route.ts", "export async function GET() {}\n"),
            ("app/hooks/drum/route.ts", "export async function POST() {}\n"),
            ("src/routes/quays/[id]/+server.ts", "export async function GET() {}\n"),
            ("e.js", "router.route(\"/r1\").get(list).post(add);\nrouter.get(\n  \"/r2\",\n  list,\n);\nfastify.route({\n  method: \"GET\",\n  url: \"/r3\",\n  handler,\n});\n"),
            ("d.py", "urlpatterns = [\n    re_path(r\"^r4/(?P<id>[0-9]+)/$\", one),\n    path(\"r5/<int:id>/\", one),\n]\nrouter.register(r\"r6\", R6ViewSet)\nroutes = [Route(\"/r7\", seven)]\napp.add_url_rule(\"/r8\", view_func=eight)\n\n@app.get(path=\"/r9\")\ndef nine():\n    pass\n"),
            ("J.java", "@Path(\"/r10\")\npublic class J {\n  @GET\n  public String all() { return \"\"; }\n  @GET\n  @Path(\"/{id}\")\n  public String one() { return \"\"; }\n}\n"),
            ("M.java", "@Controller(\"/r11\")\npublic class M {\n  @Get(\"/{id}\")\n  public String one() { return \"\"; }\n}\n"),
            ("W.java", "class W {\n  RouterFunction<?> r() { return route(GET(\"/r12\"), h::list); }\n}\n"),
            ("a.rs", "fn cfg(c: &mut ServiceConfig) {\n    c.service(web::resource(\"/r13\").route(web::get().to(list)));\n    c.service(web::scope(\"/s\").route(\"/r14\", web::get().to(list)));\n}\n\n#[post(\"/r15\", data = \"<x>\")]\nfn fifteen() {}\n"),
        ],
        &[
            "SERVE /api/lamps app/api/lamps/route.ts:1",
            "SERVE /api/kites app/api/kites/route.ts:2",
            "SERVE /api/docks app/(shop)/api/docks/route.ts:1",
            "SERVE /hooks/drum app/hooks/drum/route.ts:1",
            "SERVE /quays/* src/routes/quays/[id]/+server.ts:1",
            "SERVE /r1 e.js:1",
            "SERVE /r2 e.js:2",
            "SERVE /r3 e.js:6",
            "SERVE /r4/* d.py:2",
            "SERVE /r5/* d.py:3",
            "SERVE /r6 d.py:5",
            "SERVE /r6/* d.py:5",
            "SERVE /r7 d.py:6",
            "SERVE /r8 d.py:7",
            "SERVE /r9 d.py:9",
            "SERVE /r10 J.java:3",
            "SERVE /r10/* J.java:6",
            "SERVE /r11/* M.java:3",
            "SERVE /r12 W.java:2",
            "SERVE /r13 a.rs:2",
            "SERVE /s/r14 a.rs:3",
            "SERVE /r15 a.rs:6",
        ],
    );
}

#[test]
fn common_http_client_forms_are_recognised() {
    check(
        Route,
        &[
            ("c.kt", "suspend fun f() {\n  client.get(\"http://h/c1\")\n}\n"),
            ("c.ts", "axios({ method: \"post\", url: \"/c2\" });\nky(\"/c3\");\nuseSWR(\"/c4\", fetcher);\nsuperagent.get(\"http://h/c5\");\n"),
            (
                "c.py",
                "requests.request(\"GET\", \"http://h/c6\")\nasync def f():\n    async with httpx.AsyncClient() as c:\n        await c.get(\"http://h/c7\")\n    self.api_client.get(\"/c8\")\n",
            ),
            (
                "C.java",
                "class C {\n  void f() {\n    HttpRequest.newBuilder(URI.create(\"http://h/c9\")).build();\n    rest.getForObject(\"http://h/c10\", Lamp.class);\n  }\n}\ninterface X {\n  @GetExchange(\"/c11\")\n  Lamp one();\n}\n",
            ),
            (
                "c.rs",
                "async fn f() {\n    reqwest::Client::new().post(\"http://h/c12\").send();\n    let url = format!(\"http://h/c13/{}\", id);\n    client.get(&url).send();\n    client.get(&format!(\"http://h/c14/{}\", id)).send();\n}\n",
            ),
        ],
        &[
            "CALL /c1 c.kt:2",
            "CALL /c2 c.ts:1",
            "CALL /c3 c.ts:2",
            "CALL /c4 c.ts:3",
            "CALL /c5 c.ts:4",
            "CALL /c6 c.py:1",
            "CALL /c7 c.py:4",
            "CALL /c8 c.py:5",
            "CALL /c9 C.java:3",
            "CALL /c10 C.java:4",
            "CALL /c11 C.java:8",
            "CALL /c12 c.rs:2",
            "CALL /c13/* c.rs:4",
            "CALL /c14/* c.rs:5",
        ],
    );
}

// ---- W5: test files --------------------------------------------------------

#[test]
fn w5_test_only_callers_do_not_pair_a_route_and_test_unresolved_collapse() {
    let ws = mk(&[
        ("app.py", "@app.get(\"/lamps\")\ndef lamps():\n    pass\n\n@app.get(\"/kites\")\ndef kites():\n    pass\n"),
        ("web.ts", "fetch(\"/kites\");\nfetch(buildUrl(1));\n"),
        ("tests/test_app.py", "client.get(\"/lamps\")\nclient.get(make_url(1))\nclient.get(make_url(2))\n"),
        ("web.test.ts", "fetch(\"/kites\");\nfetch(makeUrl(3));\n"),
        ("latest/contest.ts", "fetch(buildUrl(2));\n"),
    ]);
    assert_eq!(tag_of(&ws, Route, "/lamps"), "ORPHAN");
    assert_eq!(tag_of(&ws, Route, "/kites"), "ok");
    let res = ls(&ws, Route);
    assert_eq!(
        res.unresolved.len(),
        5,
        "JSON keeps every entry: {:?}",
        res.unresolved
    );
    let text = format_ls_text(&res, 4096, false);
    assert!(text.contains("CALL(1, 1 in tests)"), "{}", text);
    assert!(text.contains("CALL(2, 1 in tests)"), "{}", text);
    assert!(
        text.contains("\n  (+3 unresolved in test files; pass --full)\n"),
        "{}",
        text
    );
    assert!(
        text.contains("web.ts:2") && text.contains("latest/contest.ts:1"),
        "{}",
        text
    );
    assert!(!text.contains("test_app.py:2"), "{}", text);
    assert!(format_ls_text(&res, 4096, true).contains("test_app.py:2"));

    let tr = run_trace("/lamps", std::slice::from_ref(&ws.root));
    assert!(
        tr.hits.iter().any(|h| h.file == "tests/test_app.py"),
        "test calls stay visible in trace"
    );
}

#[test]
fn w5_collapsed_test_line_keeps_the_budget_footer_correct() {
    let mut body = String::new();
    for i in 0..80 {
        body.push_str(&format!("fetch(buildSomeLongDynamicUrl{}(1));\n", i));
    }
    let ws = mk(&[("a.ts", &body), ("a.test.ts", &body)]);
    let text = format_ls_text(&ls(&ws, Route), 1500, false);
    assert!(text.len() <= 1500);
    let shown = text.lines().filter(|l| l.contains("[CALL?]")).count();
    assert!(
        shown > 0 && text.contains("(+80 unresolved in test files; pass --full)"),
        "{}",
        text
    );
    assert!(
        text.contains(&format!("{}/160 unresolved", shown)),
        "{}",
        text
    );
}

// ---- Env -------------------------------------------------------------------

#[test]
fn env_keys_are_parsed_cleanly() {
    check(
        Env,
        &[
            ("Dockerfile", "FROM scratch\nENV LAMP_MODE=fast LAMP_URL=\"http://l l\" \\\n    LAMP_X=1\nENV LAMP_OLD some value\n"),
            ("docker-compose.yml", "services:\n  a:\n    environment:\n      - LAMP_URL=${LAMP_HOST-localhost}/x\n      - LAMP_PASS\n    ports:\n      - \"${LAMP_PORT:-80}:80\"\n"),
            (".github/workflows/ci.yml", "jobs:\n  t:\n    env:\n      LAMP_TOKEN: ${{ secrets.LAMP_TOKEN }}\n      LAMP_OS: ${{ matrix.os }}\n"),
        ],
        &[
            "CONFIG_DEF LAMP_MODE Dockerfile:2",
            "CONFIG_DEF LAMP_URL Dockerfile:2",
            "CONFIG_DEF LAMP_X Dockerfile:3",
            "CONFIG_DEF LAMP_OLD Dockerfile:4",
            "CONFIG_DEF LAMP_URL docker-compose.yml:4",
            "CONFIG_READ LAMP_HOST docker-compose.yml:4",
            "CONFIG_DEF LAMP_PASS docker-compose.yml:5",
            "CONFIG_READ LAMP_PASS docker-compose.yml:5",
            "CONFIG_READ LAMP_PORT docker-compose.yml:7",
            "CONFIG_DEF LAMP_TOKEN .github/workflows/ci.yml:4",
            "CONFIG_READ LAMP_TOKEN .github/workflows/ci.yml:4",
            "CONFIG_DEF LAMP_OS .github/workflows/ci.yml:5",
        ],
    );
}

#[test]
fn env_definitions_in_k8s_and_workflows_use_the_bare_name() {
    let files = [
        (
            "deploy.yaml",
            "kind: Deployment\nspec:\n  containers:\n    - name: web\n      env:\n        - name: LAMP_URL\n          value: http://lamps\n        - name: LAMP_KEY\n          valueFrom:\n            secretKeyRef:\n              name: s\n",
        ),
        ("cm.yaml", "kind: ConfigMap\ndata:\n  LAMP_MODE: fast\n"),
        ("compose.dev.yml", "services:\n  a:\n    environment: { LAMP_A: 1, LAMP_B: two }\n"),
        ("app.py", "import os\nos.environ[\"LAMP_URL\"]\nos.getenv(\"LAMP_MODE\")\nos.getenv(\"LAMP_KEY\")\nos.getenv(\"LAMP_A\")\nos.getenv(\"LAMP_B\")\n"),
    ];
    let ws = mk(&files);
    for k in ["LAMP_URL", "LAMP_MODE", "LAMP_KEY", "LAMP_A", "LAMP_B"] {
        assert_eq!(tag_of(&ws, Env, k), "ok", "{}", k);
    }
}

#[test]
fn typed_env_reads_are_recognised() {
    let got = rows(
        &[
            ("a.py", "from os import getenv, environ\ngetenv(\"E1\")\nenviron[\"E2\"]\nenviron.get(\"E3\")\n\nclass Settings(BaseSettings):\n    lamp_a: str\n    lamp_b: int = 3\n\n    def f(self):\n        x: int = 1\n"),
            ("a.ts", "const { E4, E5: five } = process.env;\nimport.meta.env[\"E6\"];\n"),
            ("a.go", "package a\n\ntype C struct {\n\tA string `env:\"E7\"`\n\tB string `envconfig:\"E8\"`\n}\n\nfunc f() { v.GetString(\"lamp.url\") }\n"),
            ("a.rs", "struct C {\n    #[arg(long, env = \"E9\")]\n    a: String,\n}\n"),
        ],
        Env,
    );
    for want in [
        "E1 a.py:2",
        "E2 a.py:3",
        "E3 a.py:4",
        "LAMP_A a.py:7",
        "LAMP_B a.py:8",
        "E4 a.ts:1",
        "E5 a.ts:1",
        "E6 a.ts:2",
        "E7 a.go:4",
        "E8 a.go:5",
        "lamp.url a.go:8",
        "E9 a.rs:2",
    ] {
        assert!(
            got.contains(&format!("CONFIG_READ {}", want)),
            "{} missing in {:#?}",
            want,
            got
        );
    }
    assert_eq!(got.len(), 12, "{:#?}", got);
}

#[test]
fn configuration_properties_prefix_reads_its_keys() {
    let ws = mk(&[
        (
            "P.java",
            "@ConfigurationProperties(prefix = \"app.lamp\")\nclass P {}\n",
        ),
        ("application.yml", "app:\n  lamp:\n    url: http://l\n"),
    ]);
    let res = run_trace("app.lamp.url", std::slice::from_ref(&ws.root));
    assert!(
        res.hits
            .iter()
            .any(|h| h.role == Role::ConfigRead && h.file == "P.java"),
        "{:?}",
        res.hits
    );
    assert_eq!(tag_of(&ws, Env, "app.lamp"), "ok");
}

// ---- Constants and local variables -----------------------------------------

#[test]
fn local_string_variables_are_scoped_to_their_function() {
    let py = [(
        "a.py",
        "def a():\n    topic = \"parcels.created\"\n    producer.send(topic, 1)\ndef b(topic):\n    producer.send(topic, 2)\ndef c(cfg):\n    topic = cfg.topic\n    producer.send(topic, 3)\ndef d():\n    call(\n        topic=\"depots.created\",\n    )\n    producer.send(topic, 4)\n",
    )];
    check(Topic, &py, &["PRODUCE parcels.created a.py:3"]);
    assert_eq!(
        unresolved(&py, Topic),
        ["- a.py:5", "- a.py:8", "- a.py:13"]
    );
    let ts = [(
        "a.ts",
        "function a() {\n  const topic = \"parcels.created\";\n  producer.send({ topic: topic, messages });\n}\nfunction b(topic: string) {\n  producer.send({ topic: topic, messages });\n}\n",
    )];
    check(Topic, &ts, &["PRODUCE parcels.created a.ts:3"]);
    assert_eq!(unresolved(&ts, Topic), ["- a.ts:6"]);
    let go = [(
        "a.go",
        "package a\n\nfunc a() {\n\ttopic := \"parcels.created\"\n\tw := kafka.Writer{Topic: topic}\n}\n\nfunc b(topic string) {\n\tw := kafka.Writer{Topic: topic}\n}\n",
    )];
    check(Topic, &go, &["PRODUCE parcels.created a.go:5"]);
    assert_eq!(unresolved(&go, Topic), ["- a.go:9"]);
}

#[test]
fn imported_constants_resolve_through_the_import_or_stay_unresolved() {
    let base = [
        ("a.py", "TOPIC = \"alpha.created\"\n"),
        ("b.py", "TOPIC = \"beta.created\"\n"),
    ];
    check(
        Topic,
        &[
            base[0],
            base[1],
            ("c.py", "from b import TOPIC\nproducer.send(TOPIC, 1)\n"),
        ],
        &["PRODUCE beta.created c.py:2"],
    );
    let ambiguous = [
        base[0],
        base[1],
        ("c.py", "from pkg import *\nproducer.send(TOPIC, 1)\n"),
    ];
    check(Topic, &ambiguous, &[]);
    assert_eq!(unresolved(&ambiguous, Topic), ["- c.py:2"]);
}

// ---- Topics, DI, ORM -------------------------------------------------------

#[test]
fn topic_roles_and_non_topics() {
    check(
        Topic,
        &[
            ("a.go", "package a\n\nvar w = kafka.NewWriter(kafka.WriterConfig{Topic: \"depots.created\"})\nvar q = Lesson{Topic: \"fractions\"}\n"),
            ("A.java", "class A {\n  void f() {\n    session.send(\"hello world\");\n    bot.send(\"Parcel arrived today\");\n    kafkaTemplate.send(\"kites\", x);\n  }\n}\n"),
            ("a.py", "store.subscribe(\"change\", cb)\n"),
            ("lesson.json", "{\"title\":\"x\",\"topics\":\"algebra, geometry\"}"),
            ("sink.json", "{\"connector.class\":\"io.acme.Sink\",\"topics\":\"docks.created\"}"),
        ],
        &["PRODUCE depots.created a.go:3", "PRODUCE kites A.java:5", "CONSUME docks.created sink.json:1"],
    );
}

#[test]
fn debezium_include_lists_are_unescaped() {
    let ws = mk(&[
        ("cdc.json", "{\"connector.class\":\"io.debezium.X\",\"topic.prefix\":\"shop\",\"table.include.list\":\"public\\\\.parcels,public\\\\.log_.*\"}"),
        ("a.sql", "CREATE TABLE public.parcels (id int);\n"),
    ]);
    assert_eq!(tag_of(&ws, Table, "public.parcels"), "ok");
    let hits = run_trace("shop.public.parcels", std::slice::from_ref(&ws.root)).hits;
    assert_eq!(
        hits.iter().filter(|h| h.kind == Topic).count(),
        1,
        "{:?}",
        hits
    );
    assert!(ls(&ws, Table)
        .unresolved
        .iter()
        .any(|u| u.partial_anchor.as_deref() == Some("public.log_*")));
}

#[test]
fn di_names_are_whole_types_and_orphans_need_a_declaration() {
    let ws = mk(&[
        ("A.java", "class X implements Function<Parcel, Map<String, Depot>>, Lamp {}\ninterface Lamp {}\n"),
        ("a.ts", "class PgRepo implements Repo<Parcel, string> {}\n"),
        (
            "b.py",
            "class G(Repo[A, B]):\n    pass\nclass H(Hull, metaclass=ABCMeta):\n    pass\nclass Foo(ValueError):\n    pass\nclass Bar(models.Model):\n    pass\nclass T(unittest.TestCase):\n    pass\n",
        ),
        ("K.kt", "class PgRepo(val db: Db) : Base(db), Kites {}\n"),
        ("r.rs", "impl store::Quay for Pg {}\n"),
    ]);
    let got = tags(&ws, Di);
    let names: Vec<&str> = got.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        names,
        ["Base", "Function", "Hull", "Kites", "Lamp", "Quay", "Repo"]
    );
    assert_eq!(tag_of(&ws, Di, "Lamp"), "ok");
    assert_eq!(tag_of(&ws, Di, "Function"), "EXTERNAL");
}

#[test]
fn orm_table_forms() {
    check(
        Table,
        &[
            ("D.java", "@Entity\n@Table(indexes = {@Index(name = \"ix_d\", columnList = \"a\")}, name = \"docks\")\nclass Dock {}\n@Table(\n    name = \"quays\",\n    schema = \"ops\")\nclass Quay {}\n"),
            ("m.py", "op.create_table(\"parcels\", sa.Column(\"id\"))\n\nclass K:\n    class Meta:\n        db_table = \"kites\"\n\nmigrations.CreateModel(name=\"Ignored\")\n"),
            ("e.ts", "@Entity({ name: \"depots\" })\nexport class Depot {}\nexport const hubs = pgTable(\n  \"hubs\",\n  {},\n);\nawait knex.schema.createTable(\"ramps\", (t) => {});\nconst ops = pgSchema(\"ops\");\nexport const o = ops.table(\"cranes\", {});\n"),
            ("t.go", "package t\n\nfunc (Mast) TableName() string {\n\treturn \"masts\"\n}\n"),
            ("s.rs", "diesel::table! {\n    holds (id) {\n        id -> Int4,\n    }\n}\n#[diesel(table_name = keels)]\nstruct K;\n"),
        ],
        &[
            "TABLE_DEF docks D.java:2",
            "TABLE_DEF ops.quays D.java:4",
            "TABLE_DEF parcels m.py:1",
            "TABLE_DEF kites m.py:5",
            "TABLE_DEF depots e.ts:1",
            "TABLE_DEF hubs e.ts:3",
            "TABLE_DEF ramps e.ts:7",
            "TABLE_DEF ops.cranes e.ts:9",
            "TABLE_DEF masts t.go:3",
            "TABLE_DEF holds s.rs:1",
            "QUERY keels s.rs:6",
        ],
    );
}

#[test]
fn messaging_forms() {
    check(
        Topic,
        &[
            ("k.ts", "await producer.send({ messages: [{ value: v }], topic: \"depots.created\" });\nawait channel.sendToQueue(\"jobs.q\", buf);\n"),
            ("C.java", "class C {\n  void f() {\n    consumer.subscribe(List.of(\"docks.created\", \"docks.gone\"));\n    producer.send(new ProducerRecord<>(\"quays.created\", v));\n  }\n  @RabbitListener(bindings = @QueueBinding(value = @Queue(\"piers.q\"), exchange = @Exchange(\"x\")))\n  void g() {}\n}\n"),
            ("p.py", "channel.basic_publish(exchange=\"\", routing_key=\"hubs.q\", body=b)\nchannel.basic_consume(queue=\"hubs.q\", on_message_callback=cb)\n"),
        ],
        &[
            "PRODUCE depots.created k.ts:1",
            "PRODUCE jobs.q k.ts:2",
            "CONSUME docks.created C.java:3",
            "CONSUME docks.gone C.java:3",
            "PRODUCE quays.created C.java:4",
            "CONSUME piers.q C.java:6",
            "PRODUCE hubs.q p.py:1",
            "CONSUME hubs.q p.py:2",
        ],
    );
    assert!(unresolved(&[("C.java", "class C {\n  void f() {\n    producer.send(new ProducerRecord<>(\"quays.created\", v));\n  }\n}\n")], Topic).is_empty());
}

#[test]
fn chained_routes_with_arrow_handlers_and_kotlin_client_with_unknown_base() {
    check(
        Route,
        &[("s.ts", "const app = new Hono();\napp.get(\"/a\", (c) => c.json({ ok: 1 > 0 })).post(\"/b\", async (c) => c.text(\"\")).put(\"/c\", h);\n")],
        &["SERVE /a s.ts:2", "SERVE /b s.ts:2", "SERVE /c s.ts:2"],
    );
    let files = [("C.kt", "suspend fun f(id: String) {\n    httpClient.get(\"$base/lamps/${id}\")\n    redisClient.get(\"$ns/lamps\")\n}\n")];
    check(Route, &files, &["CALL /lamps/* C.kt:2"]);
    assert!(unresolved(&files, Route).is_empty());
}

#[test]
fn drop_table_is_ddl_on_every_listed_table() {
    check(
        Table,
        &[("a.sql", "DROP TABLE IF EXISTS piers, sails CASCADE;\nALTER TABLE hubs DROP COLUMN label;\nDROP TRIGGER t ON docks;\n")],
        &["TABLE_DEF piers a.sql:1", "TABLE_DEF sails a.sql:1", "TABLE_DEF hubs a.sql:2"],
    );
}

#[test]
fn kubernetes_env_list_fields_are_not_config_keys() {
    let ws = mk(&[(
        "deploy.yaml",
        "kind: Deployment\nspec:\n  containers:\n    - env:\n        - name: LAMP_A\n          value: one\n        - name: LAMP_B\n          valueFrom:\n            secretKeyRef:\n              name: lamps\n              key: b\n",
    )]);
    let keys: Vec<String> = ls(&ws, Env)
        .contracts
        .into_iter()
        .map(|c| c.anchor)
        .filter(|a| a != "kind")
        .collect();
    assert_eq!(keys, ["LAMP_A", "LAMP_B"]);
}

// ---- Mounts across files ---------------------------------------------------

const FASTAPI: &[(&str, &str)] = &[
    ("shop/main.py", "from shop.api import api_router\nfrom shop.config import settings\n\napp = FastAPI()\napp.include_router(api_router, prefix=settings.API_PREFIX)\n"),
    ("shop/config.py", "class Settings:\n    API_PREFIX: str = \"/api/v1\"\n"),
    ("shop/api/__init__.py", "from .routes import lamps, kites\nfrom .routes.docks import router as docks_router\n\napi_router = APIRouter()\napi_router.include_router(lamps.router, prefix=\"/lamps\")\napi_router.include_router(kites.router)\napi_router.include_router(\n    docks_router,\n    prefix=\"/docks\",\n)\napi_router.include_router(docks_router, prefix=\"/piers\")\n"),
    ("shop/api/routes/lamps.py", "router = APIRouter()\n\n@router.get(\"/{lamp_id}\")\ndef one(lamp_id):\n    pass\n\n@router.post(\"\")\ndef add():\n    pass\n"),
    ("shop/api/routes/kites.py", "router = APIRouter(prefix=\"/kites\")\n\n@router.get(\"/tails\")\ndef tails():\n    pass\n"),
    ("shop/api/routes/docks.py", "router = APIRouter()\n\n@router.get(\"/open\")\ndef opened():\n    pass\n"),
    // Another service with the same module names must not be touched.
    ("crane/api/routes/lamps.py", "router = APIRouter()\n\n@router.get(\"/spare\")\ndef spare():\n    pass\n"),
];

#[test]
fn fastapi_mounts_compose_over_three_files() {
    check(
        Route,
        FASTAPI,
        &[
            "SERVE /api/v1/lamps/* shop/api/routes/lamps.py:3",
            "SERVE /api/v1/lamps shop/api/routes/lamps.py:7",
            "SERVE /api/v1/kites/tails shop/api/routes/kites.py:3",
            "SERVE /api/v1/docks/open shop/api/routes/docks.py:3",
            "SERVE /api/v1/piers/open shop/api/routes/docks.py:3",
            "SERVE /spare crane/api/routes/lamps.py:3",
        ],
    );
}

#[test]
fn trace_and_from_use_the_same_mount_table_as_ls() {
    let ws = mk(FASTAPI);
    ws.write(
        "web/c.ts",
        "fetch(\"/api/v1/lamps/42\");\nfetch(\"/api/v1/piers/open\");\n",
    );
    let root = std::slice::from_ref(&ws.root);
    // `lamps.py` only holds "/{lamp_id}", `docks.py` does not say "piers": the text prefilter alone would drop them.
    let res = run_trace("/api/v1/lamps/42", root);
    let serve: Vec<_> = res.hits.iter().filter(|h| h.role == Role::Serve).collect();
    assert_eq!(serve.len(), 1, "{:?}", res.hits);
    assert_eq!(
        (serve[0].file.as_str(), serve[0].line),
        ("shop/api/routes/lamps.py", 3)
    );
    let via = serve[0].via.as_deref().unwrap();
    assert!(
        via.contains("mount /api/v1/lamps (shop/api/__init__.py:5, shop/main.py:5)"),
        "{via}"
    );
    assert!(
        via.contains("const settings.API_PREFIX (shop/config.py:2)"),
        "{via}"
    );
    assert!(res.unresolved.is_empty(), "{:?}", res.unresolved);
    let docks = run_trace("/api/v1/piers/open", root).hits;
    assert!(
        docks
            .iter()
            .any(|h| h.role == Role::Serve && h.file.ends_with("docks.py")),
        "{docks:?}"
    );

    let from = run_from("shop/api/routes/lamps.py:3", root).unwrap();
    assert_eq!(from.extracted[0].anchor, "/api/v1/lamps/*");
    assert!(from.traces[0]
        .hits
        .iter()
        .any(|h| h.role == Role::Call && h.file == "web/c.ts"));
    assert_eq!(tag_of(&ws, Route, "/api/v1/piers/open"), "ok");
}

#[test]
fn mounts_that_cannot_be_resolved_keep_the_plain_path_and_the_hint() {
    let lamps = "router = APIRouter()\n\n@router.get(\"/lamps\")\ndef lamps():\n    pass\n";
    // two modules fit the import equally well
    let ws = mk(&[
        (
            "main.py",
            "from routes import lamps\napp.include_router(lamps.router, prefix=\"/api\")\n",
        ),
        ("a/routes/lamps.py", lamps),
        ("b/routes/lamps.py", "x = 1\n"),
    ]);
    assert!(
        tags(&ws, Route).iter().all(|(a, _)| a == "/lamps"),
        "{:?}",
        tags(&ws, Route)
    );
    let res = run_trace("/api/lamps", std::slice::from_ref(&ws.root));
    assert!(
        res.hits.iter().all(|h| h.role != Role::Serve),
        "{:?}",
        res.hits
    );
    assert!(
        res.unresolved
            .iter()
            .any(|u| u.reason.contains("no known mount prefix `/api`")),
        "{:?}",
        res.unresolved
    );
}

/// The prefix exists but its value is not in the repo: `/lamps` would be a wrong path, so nothing is claimed.
#[test]
fn a_route_below_an_unknown_prefix_is_unresolved_and_keeps_its_own_path() {
    let main = "import cfg\nimport lamps\napp.include_router(lamps.router, prefix=cfg.PFX)\n";
    let lamps = "router = APIRouter()\n\n@router.get(\"/lamps\")\ndef lamps():\n    pass\n";
    let py = [("main.py", main), ("lamps.py", lamps)];
    check(Route, &py, &[]);
    assert_eq!(unresolved(&py, Route), ["/lamps lamps.py:3"]);
    let ws = mk(&py);
    let res = run_trace("/api/lamps", std::slice::from_ref(&ws.root));
    assert!(res.hits.is_empty(), "{:?}", res.hits);
    assert_eq!(res.unresolved.len(), 1, "{:?}", res.unresolved);

    for (files, expected) in [
        (
            vec![("A.java", "@RestController\n@RequestMapping(Settings.BASE)\nclass A {\n @GetMapping(\"/masts\")\n public X a() {}\n}\n")],
            "/masts A.java:4",
        ),
        (
            vec![("B.java", "@RestController\n@RequestMapping(\"${api.prefix}/bulbs\")\nclass B {\n @GetMapping(\"/{id}\")\n public X a() {}\n}\n")],
            "/bulbs/* B.java:4",
        ),
        (
            vec![("s.js", "const app = express();\nconst r = express.Router();\napp.use(config.prefix, r);\nr.get(\"/kites\", (req, res) => 1);\n")],
            "/kites s.js:4",
        ),
        (
            vec![("n.ts", "@Controller(PREFIXES.sails)\nexport class N {\n @Get(\"hulls\")\n one() {}\n}\n")],
            "/hulls n.ts:3",
        ),
        (
            vec![
                ("main.ts", "const app = await NestFactory.create(M);\napp.setGlobalPrefix(cfg.prefix);\n"),
                ("n.ts", "@Controller(\"sails\")\nexport class N {\n @Get(\"hulls\")\n one() {}\n}\n"),
            ],
            "/sails/hulls n.ts:3",
        ),
        (
            vec![("a.go", "package a\nimport \"github.com/gin-gonic/gin\"\nfunc f() {\n\tr := gin.New()\n\tg := r.Group(cfg.Prefix)\n\tg.GET(\"/quays\", h)\n}\n")],
            "/quays a.go:6",
        ),
        (
            vec![("a.rs", "fn app() -> Router {\n    Router::new().nest(&cfg.prefix, Router::new().route(\"/piers\", get(list)))\n}\n")],
            "/piers a.rs:2",
        ),
        (
            vec![("urls.py", "urlpatterns = [path(settings.ROOT, include([path(\"docks/\", view)]))]\n")],
            "/docks urls.py:1",
        ),
    ] {
        check(Route, &files, &[]);
        assert_eq!(unresolved(&files, Route), [expected]);
    }
}

#[test]
fn a_controller_with_two_paths_serves_both() {
    check(
        Route,
        &[("A.java", "@RestController\n@RequestMapping({\"/api/a\", \"/api/b\"})\npublic class A {\n @GetMapping(\"/{id}\")\n public X one(@PathVariable String id) {}\n}\n")],
        &["SERVE /api/a/* A.java:4", "SERVE /api/b/* A.java:4"],
    );
}

#[test]
fn cyclic_mounts_end_and_keep_the_real_root() {
    check(
        Route,
        &[
            ("app.js", "const a = require(\"./a\");\nconst app = express();\napp.use(\"/x\", a);\n"),
            ("a.js", "const b = require(\"./b\");\nconst router = express.Router();\nrouter.use(\"/b\", b);\nrouter.get(\"/one\", h);\nmodule.exports = router;\n"),
            ("b.js", "const a = require(\"./a\");\nconst router = express.Router();\nrouter.use(\"/a\", a);\nrouter.get(\"/two\", h);\nmodule.exports = router;\n"),
        ],
        &["SERVE /x/one a.js:4", "SERVE /x/b/two b.js:4"],
    );
}

#[test]
fn flask_registration_overrides_the_blueprint_prefix_and_django_includes_nest() {
    check(
        Route,
        &[
            ("app/__init__.py", "from flask import Flask\n\ndef create_app():\n    app = Flask(__name__)\n    from . import lamps\n    from .kites import bp as kites_bp\n    app.register_blueprint(lamps.bp, url_prefix=\"/api/lamps\")\n    app.register_blueprint(kites_bp)\n    return app\n"),
            ("app/lamps.py", "bp = Blueprint(\"lamps\", __name__, url_prefix=\"/old\")\n\n@bp.route(\"/<int:id>\")\ndef one(id):\n    pass\n"),
            ("app/kites.py", "bp = Blueprint(\"kites\", __name__, url_prefix=\"/kites\")\n\n@bp.route(\"/all\")\ndef all_kites():\n    pass\n"),
            ("site/site/urls.py", "from django.urls import include, path, re_path\n\nurlpatterns = [\n    path(\"shop/\", include(\"docks.urls\")),\n    re_path(r\"^v2/\", include((\"docks.urls\", \"docks\"), namespace=\"v2\")),\n    path(\"inline/\", include([\n        path(\"quays/\", quays),\n    ])),\n]\n"),
            ("site/docks/urls.py", "piers = [path(\"<int:id>/\", pier)]\n\nurlpatterns = [\n    path(\"\", index),\n    path(\"open/\", opened),\n    path(\"piers/\", include(piers)),\n    path(\"ramps/\", include(\"docks.ramps.urls\")),\n]\n"),
            ("site/docks/ramps/urls.py", "urlpatterns = [path(\"<slug:name>/\", ramp)]\n"),
        ],
        &[
            "SERVE /api/lamps/* app/lamps.py:3",
            "SERVE /kites/all app/kites.py:3",
            "SERVE /inline/quays site/site/urls.py:7",
            "SERVE /shop site/docks/urls.py:4",
            "SERVE /v2 site/docks/urls.py:4",
            "SERVE /shop/open site/docks/urls.py:5",
            "SERVE /v2/open site/docks/urls.py:5",
            "SERVE /shop/piers/* site/docks/urls.py:1",
            "SERVE /v2/piers/* site/docks/urls.py:1",
            "SERVE /shop/ramps/* site/docks/ramps/urls.py:1",
            "SERVE /v2/ramps/* site/docks/ramps/urls.py:1",
        ],
    );
}

#[test]
fn express_koa_and_hono_mounts_follow_imports_requires_and_index_files() {
    check(
        Route,
        &[
            // Express, CommonJS: inline require, index file, object export
            ("ex/app.js", "const express = require(\"express\");\nconst routes = require(\"./routes\");\nconst { kites } = require(\"./more\");\nconst app = express();\napp.use(\"/api\", auth, routes);\napp.use(\"/kites\", kites);\napp.use([\"/d1\", \"/d2\"], require(\"./docks\").router);\n"),
            ("ex/routes/index.js", "const router = require(\"express\").Router();\nrouter.use(\"/lamps\", require(\"./lamps\"));\nmodule.exports = router;\n"),
            ("ex/routes/lamps.js", "const router = require(\"express\").Router();\nrouter.get(\"/:id\", h);\nmodule.exports = router;\n"),
            ("ex/more.js", "const k = express.Router();\nk.get(\"/tails\", h);\nmodule.exports = { kites: k };\n"),
            ("ex/docks.js", "const router = express.Router();\nrouter.get(\"/open\", h);\nexports.router = router;\n"),
            // TypeScript ESM with `.js` specifiers, default and named exports, a barrel, a path constant
            ("ts/src/server.ts", "import express, { Request } from \"express\";\nimport quayRouter, { extra } from \"./routes/quays.js\";\nimport { hubRouter as hubs } from \"@/routes\";\nimport { BASE } from \"./base\";\nconst app = express();\napp.use(BASE, quayRouter);\napp.use(`${BASE}/hubs`, hubs);\napp.use(process.env.PREFIX, extra);\n"),
            ("ts/src/base.ts", "export const BASE = \"/v3\";\n"),
            ("ts/src/routes/quays.ts", "const router = Router();\nexport const extra = Router();\nrouter.get(\"/quays\", h);\nextra.get(\"/extra\", h);\nexport default router;\n"),
            ("ts/src/routes/index.ts", "export * from \"./masts\";\nexport { default as hubRouter } from \"./hubs\";\n"),
            ("ts/src/routes/hubs.ts", "const r = Router();\nr.get(\"/list\", h);\nexport { r as default };\n"),
            ("ts/src/routes/masts.ts", "export const masts = Router();\nmasts.get(\"/masts\", h);\n"),
            // Koa and a Hono chain
            ("koa/app.js", "import lamps from \"./lamps.js\";\nconst api = new Router({ prefix: \"/koa\" });\napi.use(\"/lamps\", lamps.routes(), lamps.allowedMethods());\n"),
            ("koa/lamps.js", "const lamps = new Router();\nlamps.get(\"/on\", h);\nexport default lamps;\n"),
            ("hono/app.ts", "import sails from \"./sails\";\nimport { keels } from \"./keels\";\nconst app = new Hono().basePath(\"/hono\");\nconst routes = app\n  .route(\"/sails\", sails)\n  .route(\"/keels\", keels);\n"),
            ("hono/sails.ts", "const app = new Hono();\napp.get(\"/up\", h);\nexport default app;\n"),
            ("hono/keels.ts", "export const keels = new Hono();\nkeels.get(\"/down\", h);\n"),
        ],
        &[
            "SERVE /api/lamps/* ex/routes/lamps.js:2",
            "SERVE /kites/tails ex/more.js:2",
            "SERVE /d1/open ex/docks.js:2",
            "SERVE /d2/open ex/docks.js:2",
            "SERVE /v3/quays ts/src/routes/quays.ts:3",
            "SERVE /v3/hubs/list ts/src/routes/hubs.ts:2",
            "SERVE /masts ts/src/routes/masts.ts:2",
            "SERVE /koa/lamps/on koa/lamps.js:2",
            "SERVE /hono/sails/up hono/sails.ts:2",
            "SERVE /hono/keels/down hono/keels.ts:2",
        ],
    );
}

#[test]
fn fastify_plugins_get_their_prefix_per_function() {
    check(
        Route,
        &[
            ("app.js", "const fastify = require(\"fastify\")();\nfastify.register(require(\"./lamps\"), { prefix: \"/lamps\" });\nfastify.register(kites, { prefix: \"/kites\" });\nfastify.register(async (f) => {\n  f.get(\"/inline\", h);\n  f.register(import(\"./docks.js\"), { prefix: \"/docks\" });\n}, { prefix: \"/v1\" });\nasync function kites(fastify, opts) {\n  fastify.get(\"/tails\", h);\n}\nfastify.get(\"/health\", h);\n"),
            ("lamps.js", "module.exports = async function (fastify, opts) {\n  fastify.get(\"/:id\", h);\n};\n"),
            ("docks.js", "const docks = async (app) => {\n  app.route({ method: \"GET\", url: \"/open\", handler: h });\n};\nexport default docks;\n"),
        ],
        &[
            "SERVE /lamps/* lamps.js:2",
            "SERVE /kites/tails app.js:9",
            "SERVE /v1/inline app.js:5",
            "SERVE /v1/docks/open docks.js:2",
            "SERVE /health app.js:11",
        ],
    );
}

#[test]
fn axum_nest_and_merge_follow_modules() {
    check(
        Route,
        &[
            ("api/src/main.rs", "mod routes;\nuse crate::routes::{docks, kites::router as kite_router};\n\nfn app() -> Router {\n    let quays = routes::quays::router(state.clone());\n    Router::new()\n        .nest(\"/api\", routes::router())\n        .nest(\"/docks\", docks::router().layer(cors))\n        .merge(kite_router())\n        .nest(\"/quays\", quays)\n        .route(\"/health\", get(health))\n}\n"),
            ("api/src/routes/mod.rs", "pub mod lamps;\npub mod docks;\n\npub fn router() -> Router {\n    Router::new().nest(\"/lamps\", lamps::router())\n}\n"),
            ("api/src/routes/lamps.rs", "pub fn router() -> Router {\n    Router::new().route(\"/{id}\", get(one))\n}\n"),
            ("api/src/routes/docks.rs", "pub fn router() -> Router {\n    Router::new().route(\"/open\", get(one)).merge(super::lamps::router())\n}\n"),
            ("api/src/routes/kites.rs", "pub fn router() -> Router {\n    Router::new().route(\"/kites\", get(one))\n}\n"),
            ("api/src/routes/quays.rs", "pub fn router(s: S) -> Router {\n    Router::new().route(\"/list\", get(one))\n}\n"),
        ],
        &[
            "SERVE /api/lamps/* api/src/routes/lamps.rs:2",
            "SERVE /docks/* api/src/routes/lamps.rs:2",
            "SERVE /docks/open api/src/routes/docks.rs:2",
            "SERVE /kites api/src/routes/kites.rs:2",
            "SERVE /quays/list api/src/routes/quays.rs:2",
            "SERVE /health api/src/main.rs:11",
        ],
    );
}

#[test]
fn go_routers_are_followed_through_mounts_and_function_calls() {
    check(
        Route,
        &[
            ("chi/go.mod", "module example.com/shop\n"),
            ("chi/main.go", "package main\n\nimport (\n\t\"github.com/go-chi/chi/v5\"\n\n\t\"example.com/shop/internal/lamps\"\n\tk \"example.com/shop/internal/kites\"\n)\n\nfunc main() {\n\tr := chi.NewRouter()\n\tr.Mount(\"/lamps\", lamps.Routes())\n\tr.Route(\"/v1\", func(r chi.Router) {\n\t\tr.Mount(\"/kites\", k.KiteResource{}.Routes())\n\t\tr.Route(\"/docks\", dockRoutes)\n\t})\n\tadmin := chi.NewRouter()\n\tadmin.Get(\"/users\", users)\n\tr.Mount(\"/admin\", admin)\n}\n"),
            ("chi/docks.go", "package main\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc dockRoutes(r chi.Router) {\n\tr.Get(\"/open\", opened)\n}\n"),
            ("chi/internal/lamps/routes.go", "package lamps\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc Routes() chi.Router {\n\tr := chi.NewRouter()\n\tr.Get(\"/{id}\", func(w http.ResponseWriter, r *http.Request) {\n\t\tw.Write(nil)\n\t})\n\treturn r\n}\n"),
            ("chi/internal/kites/k.go", "package kites\n\nimport \"github.com/go-chi/chi/v5\"\n\ntype KiteResource struct{}\n\nfunc (rs KiteResource) Routes() chi.Router {\n\tr := chi.NewRouter()\n\tr.Get(\"/tails\", rs.Tails)\n\treturn r\n}\n"),
            // Tests mount routers wherever they like
            ("chi/internal/lamps/routes_test.go", "package lamps\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc TestRoutes(t *testing.T) {\n\tr := chi.NewRouter()\n\tr.Mount(\"/fake\", Routes())\n}\n"),
            // The same package name in another module
            ("other/go.mod", "module example.com/other\n"),
            ("other/internal/lamps/routes.go", "package lamps\n\nimport \"github.com/go-chi/chi/v5\"\n\nfunc Routes() chi.Router {\n\tr := chi.NewRouter()\n\tr.Get(\"/spare\", one)\n\treturn r\n}\n"),
            ("gin/main.go", "package main\n\nimport (\n\t\"example.com/gin/quays\"\n\t\"github.com/gin-gonic/gin\"\n)\n\nfunc main() {\n\tr := gin.Default()\n\tapi := r.Group(\"/api\")\n\th := quays.NewHandler(svc)\n\th.Register(api)\n\tquays.RegisterHubs(api.Group(\"/hubs\"), svc)\n\tquays.RegisterHubs(r, svc)\n}\n"),
            ("gin/quays/q.go", "package quays\n\nimport \"github.com/gin-gonic/gin\"\n\nfunc (h *Handler) Register(rg *gin.RouterGroup) {\n\tg := rg.Group(\"/quays\")\n\tg.GET(\"/:id\", h.One)\n}\n\nfunc RegisterHubs(\n\trg gin.IRouter,\n\tsvc *Service,\n) {\n\trg.GET(\"/list\", list)\n}\n"),
        ],
        &[
            "SERVE /lamps/* chi/internal/lamps/routes.go:7",
            "SERVE /v1/kites/tails chi/internal/kites/k.go:9",
            "SERVE /v1/docks/open chi/docks.go:6",
            "SERVE /admin/users chi/main.go:18",
            "SERVE /spare other/internal/lamps/routes.go:7",
            "SERVE /api/quays/* gin/quays/q.go:7",
            "SERVE /api/hubs/list gin/quays/q.go:14",
            "SERVE /list gin/quays/q.go:14",
        ],
    );
}

#[test]
fn nest_global_prefix_stays_inside_its_own_app() {
    let c = |name: &str| {
        format!("@Controller(\"{name}\")\nexport class C {{\n  @Get(\":id\")\n  one() {{}}\n}}\n")
    };
    let (lamps, kites, docks, shared) = (c("lamps"), c("kites"), c("docks"), c("shared"));
    let main = |body: &str| {
        format!("async function bootstrap() {{\n  const app = await NestFactory.create(AppModule);\n{body}  await app.listen(3000);\n}}\n")
    };
    let (api, admin) = (
        main("  app.setGlobalPrefix(\"api\", { exclude: [\"health\"] });\n"),
        main(""),
    );
    check(
        Route,
        &[
            ("package.json", "{}"),
            ("apps/api/src/main.ts", &api),
            ("apps/api/src/lamps/lamps.controller.ts", &lamps),
            (
                "apps/api/src/health.controller.ts",
                "@Controller()\nexport class H {\n  @Get(\"health\")\n  up() {}\n}\n",
            ),
            ("apps/admin/src/main.ts", &admin),
            ("apps/admin/src/kites.controller.ts", &kites),
            ("libs/shared/src/shared.controller.ts", &shared),
            ("solo/package.json", "{}"),
            ("solo/src/main.ts", &api),
            ("solo/lib/docks.controller.ts", &docks),
        ],
        &[
            "SERVE /api/lamps/* apps/api/src/lamps/lamps.controller.ts:3",
            "SERVE /health apps/api/src/health.controller.ts:3",
            "SERVE /kites/* apps/admin/src/kites.controller.ts:3",
            "SERVE /shared/* libs/shared/src/shared.controller.ts:3",
            "SERVE /api/docks/* solo/lib/docks.controller.ts:3",
        ],
    );
    let ws = mk(&[("src/main.ts", &api), ("src/lamps.controller.ts", &lamps)]);
    let hits = run_trace("/api/lamps/7", std::slice::from_ref(&ws.root)).hits;
    assert_eq!(
        hits[0].via.as_deref(),
        Some("global prefix /api (src/main.ts:3)"),
        "{hits:?}"
    );
}

#[test]
fn python_tuple_assignment_binds_every_name_in_its_scope() {
    check(
        Route,
        &[(
            "a.py",
            "def a(client):\n    thumb, scene = \"/thumbs\", \"/scenes/draw\"\n    client.post(thumb)\n    client.post(scene)\n    thumb, scene = scene, thumb\n    client.get(thumb)\n    thumb, scene = pick()\n    client.get(thumb)\ndef b(client, scene):\n    client.get(scene)\n",
        )],
        &["CALL /thumbs a.py:3", "CALL /scenes/draw a.py:4", "CALL /scenes/draw a.py:6"],
    );
}

#[test]
fn js_object_constants_resolve_in_the_file_and_through_imports() {
    let topics = "export const Topics = {\n  CREATED: \"parcels.created\", // first\n  \"GONE\": 'parcels.gone',\n  NESTED: { LATE: \"parcels.late\" },\n  dynamic: `x.${y}`,\n} as const;\nexport const Other = Object.freeze({ CREATED: \"depots.created\" });\nproducer.send({ topic: Topics.CREATED });\n";
    let files = [
        ("topics.ts", topics),
        ("a.ts", "import { Topics as T, Other } from \"./topics\";\nproducer.send({ topic: T.GONE });\nproducer.send({ topic: Other.CREATED });\nproducer.send({ topic: T.NESTED.LATE });\n"),
        ("b.js", "const { Topics } = require(\"./topics\");\nconsumer.subscribe({ topic: Topics.CREATED });\n"),
        ("c.ts", "function f(Topics) {\n  producer.send({ topic: Topics.CREATED });\n}\n"),
        ("topics2.ts", "import { Topics } from \"./elsewhere\";\nproducer.send({ topic: Topics.CREATED });\n"),
    ];
    check(
        Topic,
        &files,
        &[
            "PRODUCE parcels.created topics.ts:8",
            "PRODUCE parcels.gone a.ts:2",
            "PRODUCE depots.created a.ts:3",
            "PRODUCE parcels.late a.ts:4",
            "CONSUME parcels.created b.js:2",
        ],
    );
    let ws = mk(&files);
    let hits = run_trace("parcels.gone", std::slice::from_ref(&ws.root)).hits;
    assert!(
        hits.iter().any(|h| h.file == "a.ts" && h.line == 2),
        "{hits:?}"
    );
    assert!(
        hits.iter()
            .any(|h| h.role == Role::ConfigDef && h.anchor == "Topics.GONE" && h.line == 3),
        "{hits:?}"
    );
}

#[test]
fn routers_that_share_a_name_keep_their_own_mounts() {
    let py = "from fastapi import APIRouter, FastAPI\n\ndef shop():\n    app = FastAPI()\n    router = APIRouter(prefix=\"/shop\")\n    @router.get(\"/x\")\n    def x(): ...\n    app.include_router(router, prefix=\"/one\")\n\ndef admin():\n    app = FastAPI()\n    router = APIRouter(prefix=\"/admin\")\n    @router.get(\"/y\")\n    def y(): ...\n    app.include_router(router, prefix=\"/two\")\n\nrouter = APIRouter(prefix=\"/top\")\n@router.get(\"/z\")\ndef z(): ...\n";
    let main = "from fastapi import FastAPI\nfrom shop.a import router\napp = FastAPI()\napp.include_router(router, prefix=\"/main\")\n\"\"\"\napp.include_router(router, prefix=\"/docs\")\n\"\"\"\n";
    let js = "function one(app) {\n  const router = express.Router();\n  router.get(\"/x\", h);\n  app.use(\"/one\", router);\n}\nfunction two(app) { const router = express.Router(); router.get(\"/y\", h); app.use(\"/two\", router); }\nconst router = express.Router();\nrouter.get(\"/z\", h);\nmodule.exports = router;\n";
    let rs = "fn shop() -> Router {\n    let r = Router::new().route(\"/x\", get(x));\n    Router::new().nest(\"/one\", r)\n}\nfn admin() -> Router {\n    let r = Router::new().route(\"/y\", get(y));\n    Router::new().nest(\"/two\", r)\n}\n";
    check(
        Route,
        &[("shop/a.py", py), ("main.py", main)],
        &[
            "SERVE /one/shop/x shop/a.py:6",
            "SERVE /two/admin/y shop/a.py:13",
            "SERVE /main/top/z shop/a.py:18",
        ],
    );
    check(
        Route,
        &[
            ("a.js", js),
            (
                "app.js",
                "const app = express();\napp.use(\"/main\", require(\"./a\"));\n",
            ),
        ],
        &[
            "SERVE /one/x a.js:3",
            "SERVE /two/y a.js:6",
            "SERVE /main/z a.js:8",
        ],
    );
    check(
        Route,
        &[("src/main.rs", rs)],
        &["SERVE /one/x src/main.rs:2", "SERVE /two/y src/main.rs:6"],
    );
}

// ---- Broken and generated files --------------------------------------------

#[test]
fn half_written_files_never_hide_the_rest_of_the_repo() {
    let opens = "`${".repeat(40);
    let nested = format!("{}1{}", "`${".repeat(60_000), "}`".repeat(60_000));
    let parens = format!("fetch({}1", "new URL(".repeat(50_000));
    for (path, body) in [
        ("wip.js", "const app = express("),
        ("wip.js", opens.as_str()),
        ("wip.js", nested.as_str()),
        ("wip.js", parens.as_str()),
        ("wip.rs", "let s = web::scope(\"/x\""),
        ("wip.rs", "fn a() { web::scope("),
        ("wip.sql", "SELECT * FROM \"é"),
        ("wip.py", "requests.get(f\"/a/{"),
        ("wip.go", "package a\nvar x = `"),
    ] {
        check(
            Route,
            &[(path, body), ("ok.js", "fetch(\"/api/ok\");\n")],
            &["CALL /api/ok ok.js:1"],
        );
    }
}

// ---- SQL -------------------------------------------------------------------

#[test]
fn sql_strings_and_data_do_not_swallow_the_next_statement() {
    check(
        Table,
        &[
            (
                "copy.sql",
                "COPY notes (id, t) FROM stdin;\n1\tit's mail from partners\n\\.\nCREATE TABLE lamps (id int);\n",
            ),
            ("tag.sql", "COMMENT ON COLUMN x IS $$it's$$;\nCREATE TABLE docks (id int);\n"),
            (
                "body.sql",
                "CREATE FUNCTION f() AS $body$\nBEGIN\n  DELETE FROM poles; -- it's\nEND\n$body$;\nCREATE TABLE masts (id int);\n",
            ),
            ("q.sql", "SELECT q'[it's]' FROM piers;\nCREATE TABLE quays (id int);\n"),
            ("hash.sql", "#it's a comment\nCREATE TABLE sails (id int);\n"),
            (
                "esc.sql",
                "INSERT INTO n1 VALUES ('say \\'hi\\'');\nINSERT INTO n2 VALUES ('the dogs\\' bowls');\nCREATE TABLE kites (id int);\n",
            ),
            (
                "win.sql",
                "SELECT * FROM paths WHERE p LIKE 'C:\\' AND q IN ('D:\\', 'E:\\');\nCREATE TABLE vans (id int);\n",
            ),
        ],
        &[
            "TABLE_DEF lamps copy.sql:4",
            "TABLE_DEF docks tag.sql:2",
            "QUERY poles body.sql:3",
            "TABLE_DEF masts body.sql:6",
            "QUERY piers q.sql:1",
            "TABLE_DEF quays q.sql:2",
            "TABLE_DEF sails hash.sql:2",
            "QUERY n1 esc.sql:1",
            "QUERY n2 esc.sql:2",
            "TABLE_DEF kites esc.sql:3",
            "QUERY paths win.sql:1",
            "TABLE_DEF vans win.sql:2",
        ],
    );
}

#[test]
fn sql_names_that_look_like_keywords_aliases_or_placeholders() {
    let files: &[(&str, &str)] = &[
        (
            "words.sql",
            "CREATE TABLE sample (id int);\nSELECT * FROM cluster c;\nSELECT * FROM lamps SAMPLE 10;\nINSERT INTO output VALUES (1);\n",
        ),
        (
            "alias.sql",
            "SELECT * FROM audit.log audit;\nSELECT 1 FROM shop.orders orders JOIN orders.items i ON true;\nSELECT 1 FROM rows1 r, r.parts;\n",
        ),
        (
            "holes.sql",
            "CREATE TABLE ${schema}.docks (id int);\nSELECT * FROM $(db).kites;\nSELECT * FROM {{ ref('quays') }};\nSELECT * FROM ${name};\n",
        ),
        (
            "merge.sql",
            "MERGE poles AS t USING stage AS s ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = 1;\n",
        ),
        (
            "rename.sql",
            "ALTER TABLE t1 RENAME TO t2;\nALTER TABLE t3 RENAME COLUMN a TO b;\nRENAME TABLE t4 TO t5;\n",
        ),
    ];
    check(
        Table,
        files,
        &[
            "TABLE_DEF sample words.sql:1",
            "QUERY cluster words.sql:2",
            "QUERY lamps words.sql:3",
            "QUERY output words.sql:4",
            "QUERY audit.log alias.sql:1",
            "QUERY shop.orders alias.sql:2",
            "QUERY orders.items alias.sql:2",
            "QUERY rows1 alias.sql:3",
            "TABLE_DEF docks holes.sql:1",
            "QUERY kites holes.sql:2",
            "QUERY poles merge.sql:1",
            "QUERY stage merge.sql:1",
            "TABLE_DEF t1 rename.sql:1",
            "TABLE_DEF t2 rename.sql:1",
            "TABLE_DEF t3 rename.sql:2",
            "QUERY t4 rename.sql:3",
            "TABLE_DEF t5 rename.sql:3",
        ],
    );
    assert_eq!(
        unresolved(files, Table),
        ["quays holes.sql:3", "- holes.sql:4"]
    );
}

#[test]
fn sql_in_source_strings_versus_prose() {
    check(
        Table,
        &[
            (
                "a.go",
                "package a\nfunc f() {\n\tfmt.Errorf(\"create table failed: %w\", err)\n\tfmt.Errorf(\"drop table failed: %w\", err)\n\terrors.New(\"alter table timeout\")\n\terrors.New(\"insert into database failed\")\n\terrors.New(\"delete from database failed\")\n\tdb.Exec(\"drop table lamps\")\n\tdb.Exec(\"create table if not exists kites (id int)\")\n\tdb.Exec(\"UPDATE bulbs SET \" + strings.Join(sets, \",\"))\n}\n",
            ),
            (
                "a.py",
                "A = \"SELECT * from docks\"\nB = \"SELECT id From piers where x = 1\"\nC = \"insert INTO quays (a) values (1)\"\nD = \"Select a lamp from the list\"\nE = f\"UPDATE lights SET {cols}\"\nF = \"SELECT id\" + \\\n    \" FROM trucks\"\nq = \"SELECT id \"\nq += \"FROM vans\"\n",
            ),
            (
                "A.java",
                "class A {\n void f() {\n  StringBuilder sb = new StringBuilder(\"SELECT id \");\n  sb.append(\"FROM masts \");\n  log.append(\"x\").append(\"y\");\n }\n}\n",
            ),
        ],
        &[
            "TABLE_DEF lamps a.go:8",
            "TABLE_DEF kites a.go:9",
            "QUERY bulbs a.go:10",
            "QUERY docks a.py:1",
            "QUERY piers a.py:2",
            "QUERY quays a.py:3",
            "QUERY lights a.py:5",
            "QUERY trucks a.py:7",
            "QUERY vans a.py:9",
            "QUERY masts A.java:4",
        ],
    );
}

#[test]
fn secrets_never_reach_the_output() {
    let secret = "q7Rz0fKe1WbX9z";
    let fill = |text: &str| text.replace('§', secret);
    let files = [
        ("a.ts", "const orders = \"/orders\";\nfetch(\"https://x.test/orders?api_key=§\");\nfetch(`/orders`, { headers: { \"X-Api-Key\": \"§\" } });\nconst t = process.env.ORDERS_TOKEN || \"§\";\n"),
        ("long.ts", &format!("fetch(\"/orders/{}?token=§\");\n", "x".repeat(115))),
        (".env", "ORDERS_TOKEN=§\nMYSTERY=§\nDATABASE_URL=postgres://app:§@db/orders\nPORT=8080\nTOPIC=orders.created.v1\n"),
        ("app.yaml", "orders:\n  password: §\n  dsn: Server=db;Password=§;\n  url: ${ORDERS_URL:https://app:§@x.test}\n"),
        ("secret.yaml", "kind: Secret\nstringData:\n  ORDERS_KEY: §\n  other: §\n"),
        ("Dockerfile", "ENV ORDERS_PASSWORD §\n"),
        ("a.py", "ORDERS = os.getenv(\"ORDERS_TOKEN\", \"§\")\nrequests.get(\"/orders\", auth=(\"app\", \"§\"))\n"),
    ];
    let files: Vec<(&str, String)> = files.iter().map(|(p, t)| (*p, fill(t))).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let ws = mk(&files);
    let roots = [ws.root.clone()];
    let ls = run_ls(None, &roots);
    let mut out = serde_json::to_string(&ls).unwrap();
    out += &format_ls_text(&ls, 4096, true);
    for name in ["/orders", "ORDERS_TOKEN", "MYSTERY", "DATABASE_URL", "ORDERS_KEY", "orders.password"] {
        let trace = run_trace(name, &roots);
        out += &serde_json::to_string(&trace).unwrap();
        out += &format_trace_text(&trace, 4096, true);
    }
    assert!(!out.contains(&secret[..6]), "{out}");
    for kept in ["PORT = 8080", "TOPIC = orders.created.v1", "postgres://app:<redacted>@db/orders"] {
        assert!(out.contains(kept), "{kept}: {out}");
    }
}
