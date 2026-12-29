from fastapi import FastAPI
from app.deps import get_settings
from app.routes.metrics import router as metrics_router

app = FastAPI(title="Commerce Analytics API")
app.include_router(metrics_router, prefix="/api/v1/metrics")


@app.get("/healthz")
def healthz() -> dict:
    settings = get_settings()
    return {
        "status": "ok",
        "kafka_configured": bool(settings["kafka_brokers"]),
        "stripe_secret_loaded": bool(settings["stripe_webhook_secret"]),
    }
