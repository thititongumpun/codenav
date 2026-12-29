import os
from app.deps import DatabaseSession

PAYMENT_SETTLED_TOPIC = "payments.settled.v1"


def handle_payment_settled(payload: dict, db: DatabaseSession) -> str:
    payment_id = payload["payment_id"]
    db.execute(f"UPDATE payments SET state = 'SETTLED' WHERE payment_id = '{payment_id}'")
    return "recorded_settled"


def run_payment_consumer() -> dict:
    brokers = os.getenv("KAFKA_BROKERS", "localhost:9092")
    return {"brokers": brokers, "topics": [PAYMENT_SETTLED_TOPIC]}
