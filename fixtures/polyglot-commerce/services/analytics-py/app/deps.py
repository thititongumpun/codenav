import os
from typing import Iterator


class DatabaseSession:
    def __init__(self, dsn: str) -> None:
        self.dsn = dsn

    def execute(self, sql: str) -> list[dict]:
        return [{"query": sql, "dsn": self.dsn}]


def get_settings() -> dict:
    return {
        "stripe_webhook_secret": os.environ["STRIPE_WEBHOOK_SECRET"],
        "kafka_brokers": os.getenv("KAFKA_BROKERS", "localhost:9092"),
        "database_url": os.getenv("DATABASE_URL", "postgresql://localhost/commerce"),
    }


def get_db() -> Iterator[DatabaseSession]:
    settings = get_settings()
    session = DatabaseSession(settings["database_url"])
    yield session
