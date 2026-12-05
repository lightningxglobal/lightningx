//! Query service: read-only access to a user's own funding and trading
//! accounts, positions, orders, trades and transfers, served from
//! PostgreSQL. Other processes write the data; this one never changes it.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use lightning_domain::user::models::DbAccount;
use lightning_domain::user::user_service;
use lightning_infra::db;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod accounts;
mod auth;
mod orders;
mod page;
mod positions;
mod revocation;
#[cfg(test)]
mod tests;
mod trading_account;
mod transfers;

use accounts::*;
use auth::*;
use orders::*;
use page::*;
use positions::*;
use trading_account::*;
use transfers::*;

#[derive(Clone)]
struct AppState {
    db: Arc<PgPool>,
    /// `None`: REDIS_URL unset or empty, no revocation check.
    revocations: Option<Arc<revocation::Revocations>>,
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/orders", get(handle_orders))
        .route("/api/orders/:id", get(handle_order))
        .route("/api/funding-account", get(handle_funding_account))
        .route("/api/accounts", get(handle_funding_account))
        .route("/api/trading-account", get(handle_trading_account))
        .route("/api/positions", get(handle_positions))
        .route("/api/trades", get(handle_trades))
        .route("/api/transfers", get(handle_transfers))
        .route(
            "/health",
            get(|| async { Json(json!({"status": "ok", "service": "query-service"})) }),
        )
        .with_state(state)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    lightning_infra::util::install_panic_hook();

    // Resolve the signing secret now: a bad configuration should stop the
    // process at startup, not fail the first request.
    let _ = user_service::verify_token("");

    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let port = std::env::var("QUERY_PORT").unwrap_or_else(|_| "4050".to_string());

    let pool = db::create_pool(&database_url).await?;
    let state = AppState {
        db: Arc::new(pool),
        revocations: revocation::Revocations::from_env().await?.map(Arc::new),
    };

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    let app = router(state).layer(cors);

    let addr = format!("0.0.0.0:{port}");
    tracing::info!("query-service listening on {addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
