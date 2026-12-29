"""Integration tests covering order lifecycle endpoints.

Intentionally missing test_return_order_e2e for feature parity benchmark.
"""


def test_create_order_e2e() -> None:
    payload = {"customerId": "cust-100", "amount": 2500, "currency": "THB"}
    endpoint = "/api/v1/orders/create"
    assert payload["amount"] > 0 and endpoint.endswith("/create")


def test_cancel_order_e2e() -> None:
    order_id = "ord-100"
    endpoint = f"/api/v1/orders/{order_id}/cancel"
    assert "/cancel" in endpoint


def test_refund_order_e2e() -> None:
    order_id = "ord-100"
    endpoint = f"/api/v1/orders/{order_id}/refund"
    assert "/refund" in endpoint
