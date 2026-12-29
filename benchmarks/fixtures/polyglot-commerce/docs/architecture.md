# Architecture Overview

Distractor documentation summarizing the polyglot commerce platform:

- HTTP gateway exposes `/api/v1/orders/{id}` and `/api/v1/webhooks/stripe`.
- Kafka topics include `orders.created.v1`, `orders.cancelled.v1`, `orders.refunded.v1`, `orders.returned.v1`, `payments.settled.v1`, and `cdc.orders.v1`.
- Database tables: `orders`, `payments`, `ledger_entries`.
- Secrets: `STRIPE_WEBHOOK_SECRET` is injected via container environment.
- Gateways: `PaymentGateway` implementations (`StripePaymentGateway`, `PromptPayGateway`).
