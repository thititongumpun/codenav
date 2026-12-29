# Polyglot Commerce Benchmark Fixture

Synthetic multi-service e-commerce monorepo across 6 languages (Java, Kotlin, Python, TypeScript, Go, Rust) plus Spring YAML, Docker Compose, Debezium CDC, and Flyway SQL migrations.

## Layout
- `services/order-java/` — Domain logic, JPA entities, Kafka producer/audit listener, overloaded `PaymentProcessor.charge` (compilable with zero external jars).
- `services/order-kotlin/` — REST controllers, Stripe webhook handler, YAML-configured Kafka listener.
- `services/analytics-py/` — FastAPI metrics API, Kafka consumers, SQL queries, E2E tests.
- `apps/web-ts/` — TypeScript fetch client, deliberate dynamic URL trap, React actions component, barrel re-exports.
- `services/fulfillment-go/` — Go Kafka worker and HTTP client.
- `services/ledger-rs/` — Rust Axum ledger API and SQL queries.
- `infra/` — Docker Compose, Debezium connector, SQL migrations, Kubernetes deployment.
- `docs/` — Architecture notes and runbook (realistic grep distractors).
