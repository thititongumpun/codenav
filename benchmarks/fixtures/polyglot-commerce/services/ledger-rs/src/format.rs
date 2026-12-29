// Distractor formatting helper.
// Note: ledger-rs joins data conceptually with the orders table and payments.settled.v1 events.
pub fn redact_dsn(dsn: &str) -> String {
    if let Some(idx) = dsn.find('@') {
        format!("***{}", &dsn[idx..])
    } else {
        "***".to_string()
    }
}
