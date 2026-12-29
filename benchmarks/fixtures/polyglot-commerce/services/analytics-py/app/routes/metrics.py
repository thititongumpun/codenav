from fastapi import APIRouter, Depends
from app.deps import DatabaseSession, get_db
from app.queries.order_queries import fetch_order_summary, fetch_payment_totals

router = APIRouter()


@router.get("/orders/summary")
def order_summary(db: DatabaseSession = Depends(get_db)) -> dict:
    return {"rows": fetch_order_summary(db)}


@router.get("/payments/totals")
def payment_totals(db: DatabaseSession = Depends(get_db)) -> dict:
    return {"rows": fetch_payment_totals(db)}
