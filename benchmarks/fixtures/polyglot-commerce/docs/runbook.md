# Operations Runbook

Distractor runbook covering common incidents:

1. **Stripe webhook failures**: check `STRIPE_WEBHOOK_SECRET` rotation across services.
2. **Refund delays**: inspect `orders.refunded.v1` lag and `PaymentProcessor.charge` decline rates.
3. **Settlement drift**: compare `payments.settled.v1` against Debezium topic `cdc.orders.v1`.
4. **Return flow gaps**: verify `returnOrder` permission guard, Go consumer for `orders.returned.v1`, and Python e2e tests.
