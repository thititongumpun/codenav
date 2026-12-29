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
        let root = std::env::temp_dir().join(format!(
            "wire-test-{}-{}-{}",
            label,
            std::process::id(),
            id
        ));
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
    assert_eq!(normalize_route("/api/v1/orders/${order.id}"), "/api/v1/orders/*");
    assert_eq!(normalize_route("/api/v1/orders/<int:id>"), "/api/v1/orders/*");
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
        res.hits
            .iter()
            .any(|h| h.role == Role::Serve && h.lang == Lang::Java && h.symbol.as_deref() == Some("getOrder")),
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
            && h.via.as_deref().unwrap_or("").contains("app.topics.payment-settled")),
        "expected CONSUME hit resolved via YAML placeholder, got: {:?}",
        res.hits
    );
    assert!(
        res.hits.iter().any(|h| h.role == Role::Produce
            && h.lang == Lang::Java
            && h.via.as_deref().unwrap_or("").contains("TopicNames.PAYMENT_SETTLED")),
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
    assert!(tbl_res.hits.iter().any(|h| h.role == Role::TableDef && h.lang == Lang::Sql));
    assert!(tbl_res.hits.iter().any(|h| h.role == Role::TableDef && h.lang == Lang::Python));
    assert!(tbl_res.hits.iter().any(|h| h.role == Role::Query && h.lang == Lang::Sql));
    assert!(tbl_res.hits.iter().any(|h| h.role == Role::Query && h.lang == Lang::Rust));
    assert!(tbl_res.hits.iter().any(|h| h.role == Role::Cdc && h.lang == Lang::Json));

    // Verify CDC derived topic `cdc.public.orders` links Debezium JSON -> Rust consumer!
    let cdc_topic = run_trace("cdc.public.orders", std::slice::from_ref(&ws.root));
    assert!(cdc_topic.hits.iter().any(|h| h.role == Role::Cdc && h.lang == Lang::Json));
    assert!(cdc_topic.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Rust));

    // Verify Env var across Docker Compose -> Rust, Python, Go, TS
    let env_res = run_trace("DATABASE_URL", std::slice::from_ref(&ws.root));
    assert!(env_res.hits.iter().any(|h| h.role == Role::ConfigDef && h.lang == Lang::Yaml));
    assert!(env_res.hits.iter().any(|h| h.role == Role::ConfigRead && h.lang == Lang::Rust));
    assert!(env_res.hits.iter().any(|h| h.role == Role::ConfigRead && h.lang == Lang::Python));
    assert!(env_res.hits.iter().any(|h| h.role == Role::ConfigRead && h.lang == Lang::Go));
    assert!(env_res.hits.iter().any(|h| h.role == Role::ConfigRead && h.lang == Lang::TypeScript));

    // Verify Route across Rust Axum, Go Gin, TS Next.js
    let route_res = run_trace("/api/v1/orders/{id}", std::slice::from_ref(&ws.root));
    assert!(route_res.hits.iter().any(|h| h.role == Role::Serve && h.lang == Lang::Rust));
    assert!(route_res.hits.iter().any(|h| h.role == Role::Serve && h.lang == Lang::Go));
    assert!(route_res.hits.iter().any(|h| h.role == Role::Serve && h.lang == Lang::TypeScript));

    // Verify DI across Rust & Kotlin
    let di_res = run_trace("PaymentGateway", std::slice::from_ref(&ws.root));
    assert!(di_res.hits.iter().any(|h| h.role == Role::DiImpl && h.lang == Lang::Rust));
    assert!(di_res.hits.iter().any(|h| h.role == Role::DiImpl && h.lang == Lang::Kotlin));

    // Verify Topic across Python producer, Go producer, TS consumer
    let topic_res = run_trace("order.audit", std::slice::from_ref(&ws.root));
    assert!(topic_res.hits.iter().any(|h| h.role == Role::Produce && h.lang == Lang::Python));
    assert!(topic_res.hits.iter().any(|h| h.role == Role::Produce && h.lang == Lang::Go));
    assert!(topic_res.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::TypeScript));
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
    assert!(from_res.traces[0].hits.iter().any(|h| h.role == Role::Serve));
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
        !route_res.hits.iter().any(|h| h.file.contains("node_modules/")),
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
            .any(|u| u.file == "web/client.ts" && u.snippet.contains("fetch(") && u.partial_anchor.as_deref() == Some("/orders/*")),
        "expected fetch(`${{getApiBase()}}/orders/${{action}}`) in unresolved, got: {:?}",
        route_res.unresolved
    );
    assert!(
        route_res
            .unresolved
            .iter()
            .any(|u| u.file == "web/client.ts" && u.snippet.contains("api.post(") && u.partial_anchor.as_deref() == Some("/orders/*")),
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
    assert!(text.contains("unresolved:"), "text must contain unresolved section:\n{}", text);
    assert!(text.contains("web/client.ts"), "text must list web/client.ts:\n{}", text);
    let json = serde_json::to_string_pretty(&route_res).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(!parsed["unresolved"].as_array().unwrap().is_empty());

    // 2. Also overlaps when anchor has extra trailing segments or longer non-domain segment
    let cancel_res = run_trace("/api/v1/orders/{id}/cancel", std::slice::from_ref(&ws.root));
    assert!(
        cancel_res
            .unresolved
            .iter()
            .any(|u| u.file == "web/client.ts" && u.partial_anchor.as_deref() == Some("/orders/*")),
        "expected /orders/* overlap for /api/v1/orders/{{id}}/cancel, got: {:?}",
        cancel_res.unresolved
    );
    let confirm_res = run_trace("/api/v1/orders/confirmation", std::slice::from_ref(&ws.root));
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
        hit.via.as_deref().unwrap_or("").contains("app.topics.payment-settled"),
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
        env_res
            .hits
            .iter()
            .any(|h| h.role == Role::ConfigRead && h.lang == Lang::Kotlin && h.anchor == "app.topics.payment-settled"),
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
        route_res
            .hits
            .iter()
            .any(|h| h.role == Role::Serve && h.lang == Lang::Java && h.file == "java-svc/OrderService.java"),
        "expected Java SERVE hit resolved via ApiPaths.ORDERS_BASE, got: {:?}",
        route_res.hits
    );
    assert!(
        route_res
            .hits
            .iter()
            .any(|h| h.role == Role::ConfigDef && h.lang == Lang::Java && h.anchor == "ApiPaths.ORDERS_BASE"),
        "expected Java CONFIG_DEF hit for ApiPaths.ORDERS_BASE, got: {:?}",
        route_res.hits
    );
    let ls_routes = run_ls(Some(ContractKind::Route), std::slice::from_ref(&ws.root));
    assert!(
        !ls_routes.contracts.iter().any(|c| c.anchor.contains("config.json")),
        "file path fmt.Sprintf should not be emitted as route: {:?}",
        ls_routes.contracts
    );

    // Verify Java constant positional arg with trailing named arg
    let base_res = run_trace("/api/v1/orders", std::slice::from_ref(&ws.root));
    assert!(
        base_res
            .hits
            .iter()
            .any(|h| h.role == Role::Serve && h.lang == Lang::Java && h.file == "java-svc/AltController.java"),
        "expected Java SERVE hit for @RequestMapping(ApiPaths.ORDERS_BASE, method=...), got: {:?}",
        base_res.hits
    );

    // Verify Java bare send(TopicNames.ORDER_CREATED, ...) + CONFIG_DEF + non-contract filtering
    let order_created = run_trace("orders.created.v1", std::slice::from_ref(&ws.root));
    assert!(
        order_created
            .hits
            .iter()
            .any(|h| h.role == Role::ConfigDef && h.lang == Lang::Java && h.anchor == "TopicNames.ORDER_CREATED"),
        "expected Java CONFIG_DEF for TopicNames.ORDER_CREATED, got: {:?}",
        order_created.hits
    );
    assert!(
        order_created
            .hits
            .iter()
            .any(|h| h.role == Role::Produce && h.lang == Lang::Java && h.file == "java-svc/OrderService.java"),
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
        !ls_env.contracts.iter().any(|c| c.anchor.contains("ERROR_NOT_FOUND")),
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
        cancelled.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go ConsumerConfig Topic CONSUME for orders.cancelled.v1, got: {:?}",
        cancelled.hits
    );
    assert!(
        cancelled.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Python),
        "expected Python Consumer(...).subscribe CONSUME for orders.cancelled.v1, got: {:?}",
        cancelled.hits
    );
    let settled = run_trace("payments.settled.v1", std::slice::from_ref(&ws.root));
    assert!(
        settled.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Go),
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
        failed.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go Topics: []string 2nd item CONSUME for payments.failed.v1, got: {:?}",
        failed.hits
    );
    let dispatched = run_trace("shipping.dispatched.v1", std::slice::from_ref(&ws.root));
    assert!(
        dispatched.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Go),
        "expected Go SubscribeTopics CONSUME for shipping.dispatched.v1, got: {:?}",
        dispatched.hits
    );
    assert!(
        dispatched.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Python),
        "expected Python c.subscribe([...]) CONSUME for shipping.dispatched.v1, got: {:?}",
        dispatched.hits
    );
    let audited = run_trace("orders.audited.v1", std::slice::from_ref(&ws.root));
    assert!(
        audited.hits.iter().any(|h| h.role == Role::Produce && h.lang == Lang::Go),
        "expected Go kafka.Writer PRODUCE for orders.audited.v1, got: {:?}",
        audited.hits
    );
    assert!(
        !audited.hits.iter().any(|h| h.role == Role::Consume && h.lang == Lang::Go),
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
        ingest
            .hits
            .iter()
            .any(|h| h.role == Role::Serve && h.lang == Lang::Go && h.file == "hub/main.go" && h.anchor == "/ingest"),
        "expected Go SERVE hit for HandleFunc(\"POST /ingest\"), got: {:?}",
        ingest.hits
    );
    assert!(
        ingest
            .hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Go && h.file == "hub/main_test.go" && h.anchor == "/ingest"),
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
        !ls.contracts.iter().any(|c| c.anchor.starts_with("/POST/") || c.anchor.starts_with("/GET/") || c.anchor.starts_with("/DELETE/")),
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
        !res.unresolved.iter().any(|u| u.file.contains("studio/fb.py")),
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
        hot.hits
            .iter()
            .any(|h| h.role == Role::Serve && h.lang == Lang::Python && h.file == "studio/content_router.py"),
        "expected Python SERVE hit for /content/news/hot, got: {:?}",
        hot.hits
    );
    assert!(
        hot.hits
            .iter()
            .any(|h| h.role == Role::Call && h.lang == Lang::Go && h.file == "worker/reels.go" && h.anchor == "/content/news/hot"),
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
    let missing = std::env::temp_dir().join(format!(
        "wire-nonexistent-root-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&missing);

    assert!(validate_roots(std::slice::from_ref(&missing)).is_err());

    let bin = env!("CARGO_BIN_EXE_wire");
    for args in [
        vec!["ls", "--root", missing.to_str().unwrap()],
        vec!["trace", "/api/v1/orders", "--root", missing.to_str().unwrap()],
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
        text.contains("unresolved:") && text.contains("[CALL?]") && text.contains("dynamicClient.ts"),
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
        !ls.contracts.iter().any(|c| c.anchor == "/api/v1/orders/id" || c.anchor == "/id"),
        "@PathVariable must NOT emit a fake route, got: {:?}",
        ls.contracts
    );
    assert!(
        !ls.contracts.iter().any(|c| c.anchor.contains("itemId") && !c.anchor.contains('*')),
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
    let env_only = run_trace_with_kind("ORDER_EVENTS", Some(ContractKind::Env), std::slice::from_ref(&ws.root));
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


