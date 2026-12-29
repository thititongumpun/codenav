use std::env;

pub fn connect(database_url: &str) -> String {
    let fallback = env::var("DATABASE_URL").unwrap_or_else(|_| database_url.to_string());
    format!("connected:{}", fallback)
}

pub fn fetch_payment_state(order_id: &str) -> String {
    let sql = format!(
        "SELECT state, amount, currency FROM payments WHERE order_id = '{}'",
        order_id
    );
    sql
}

pub fn fetch_ledger_entries(order_id: &str) -> String {
    let sql = format!(
        "SELECT entry_id, debit, credit FROM ledger_entries WHERE order_id = '{}'",
        order_id
    );
    sql
}
