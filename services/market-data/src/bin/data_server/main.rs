/// Lightning Data Service — read-only historical data API on port 4002.
/// Serves tickers, klines, orders, trades, and account balances from PostgreSQL.
/// No matching engine, no WebSocket, no fund mutation.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use jsonwebtoken::{DecodingKey, Validation, decode};
use lightning_infra::db;
use lightning_oms::positions;
use lightning_storage::pg::account_repository::AccountRepository;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod accounts;
mod auth;
mod market;
mod orders;

use accounts::*;
use auth::*;
use market::*;
use orders::*;

#[derive(Clone)]
struct AppState {
    db: Arc<PgPool>,
    jwt_secret: Arc<String>,
}

// ─── Router ───────────────────────────────────────────────────────────────────

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/tickers", get(handle_tickers))
        .route("/api/symbols", get(handle_symbols))
        .route("/api/klines", get(handle_klines))
        .route("/api/orders", get(handle_orders))
        .route("/api/orders/:id", get(handle_order))
        .route("/api/accounts", get(handle_accounts))
        .route("/api/positions", get(handle_positions))
        .route("/api/agg-trades", get(handle_agg_trades))
        .route("/api/trades", get(handle_trades))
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
    let jwt_secret = std::env::var("JWT_SECRET")
        .unwrap_or_else(|_| "exchange_jwt_secret_change_in_prod".to_string());

    tracing::info!("Connecting to database…");
    let pool = db::create_pool(&database_url).await?;
    tracing::info!("Database connected");

    let state = AppState {
        db: Arc::new(pool),
        jwt_secret: Arc::new(jwt_secret),
    };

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
