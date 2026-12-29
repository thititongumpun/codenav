from app.deps import DatabaseSession


def fetch_order_summary(db: DatabaseSession) -> list[dict]:
    sql = """
        SELECT status, COUNT(*) AS order_count, SUM(total_amount) AS gross_amount
        FROM orders
        GROUP BY status
    """
    return db.execute(sql)


def fetch_payment_totals(db: DatabaseSession) -> list[dict]:
    sql = """
        SELECT p.provider, p.currency, SUM(p.amount) AS total_amount
        FROM payments p
        INNER JOIN orders o ON o.id = p.order_id
        GROUP BY p.provider, p.currency
    """
    return db.execute(sql)
