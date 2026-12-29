import os
from app.deps import DatabaseSession

SUBSCRIBED_TOPICS = (
    "orders.created.v1",
    "orders.refunded.v1",
)


def handle_order_event(topic: str, payload: dict, db: DatabaseSession) -> str:
    if topic == "orders.created.v1":
        db.execute(f"INSERT INTO orders (id, status) VALUES ('{payload['order_id']}', 'CREATED')")
        return "recorded_created"
    if topic == "orders.refunded.v1":
        db.execute(f"UPDATE orders SET status = 'REFUNDED' WHERE id = '{payload['order_id']}'")
        return "recorded_refunded"
    raise ValueError(f"Unsupported topic: {topic}")


def run_consumer() -> dict:
    brokers = os.getenv("KAFKA_BROKERS", "localhost:9092")
    return {"brokers": brokers, "topics": list(SUBSCRIBED_TOPICS)}
