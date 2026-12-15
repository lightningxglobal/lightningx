/// Lightning Data Service — read-only historical data API on port 4002.
/// Serves tickers, symbols, klines and public trades from PostgreSQL.
/// No matching engine, no WebSocket, no fund mutation.
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use lightning_infra::db;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod market;
mod rules;
mod funding;

use market::*;

#[derive(Clone)]
struct AppState {
    db: Arc<PgPool>,
}

// ─── Router ───────────────────────────────────────────────────────────────────

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/tickers", get(handle_tickers))
        .route("/api/symbols", get(handle_symbols))
        .route("/api/instruments", get(handle_instruments))
        .route("/api/trading-rules", get(rules::trading_rules))
        .route("/api/funding-history", get(funding::history))
        .route("/api/klines", get(handle_klines))
        .route("/api/agg-trades", get(handle_agg_trades))
        .route("/api/market-trades", get(handle_market_trades))
        .with_state(state)
}

// ─── Main ─────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let port = std::env::var("DATA_PORT").unwrap_or_else(|_| "4002".to_string());

    tracing::info!("Connecting to database…");
    let pool = db::create_pool(&database_url).await?;
    tracing::info!("Database connected");

    let state = AppState { db: Arc::new(pool) };

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = router(state).layer(cors);

    let addr = format!("0.0.0.0:{}", port);
    tracing::info!("Lightning Data Service listening on {}", addr);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
