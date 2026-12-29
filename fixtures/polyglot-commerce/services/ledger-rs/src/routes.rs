use axum::{extract::Path, routing::get, Json, Router};
use crate::db::{fetch_ledger_entries, fetch_payment_state};

pub fn build_router() -> Router {
    Router::new().route("/api/v1/ledger/{order_id}", get(get_order_ledger))
}

async fn get_order_ledger(Path(order_id): Path<String>) -> Json<String> {
    let payment = fetch_payment_state(&order_id);
    let entries = fetch_ledger_entries(&order_id);
    Json(format!("{{\"order_id\":\"{}\",\"payment\":\"{}\",\"entries\":\"{}\"}}", order_id, payment, entries))
}
