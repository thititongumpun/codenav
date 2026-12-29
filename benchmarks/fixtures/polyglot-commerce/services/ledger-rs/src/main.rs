mod config;
mod db;
mod format;
mod routes;

use config::Config;
use routes::build_router;

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    let _pool = db::connect(&cfg.database_url);
    let _app = build_router();
    println!("ledger-rs ready with {}", format::redact_dsn(&cfg.database_url));
}
