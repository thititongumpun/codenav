# order-java Service Notes

This module implements core order domain logic and payment gateway orchestration.

- Publishes events via `TopicNames` constants (e.g. `orders.created.v1`, `orders.refunded.v1`).
- Persists `OrderEntity` (`orders` table) and `PaymentEntity` (`payments` table).
- `PaymentProcessor.charge` has both 2-arg and 3-arg overloads; avoid confusing it with `OrderNotifier.charge`.
