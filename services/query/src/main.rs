//! Query service: read-only access to a user's own funding and trading
//! accounts, positions, orders, trades and transfers, served from
//! PostgreSQL. Other processes write the data; this one never changes it.
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use lightning_domain::user::models::DbAccount;
use lightning_domain::user::user_service;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod accounts;
mod catalog;
mod activity;
mod auth;
mod orders;
mod page;
mod positions;
mod revocation;
mod reports;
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
    units: catalog::Positions,
    db: Arc<PgPool>,
    /// `None`: REDIS_URL set to empty, no revocation check.
    revocations: Option<Arc<revocation::Revocations>>,
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/orders", get(handle_orders))
        .route("/api/ledger", get(activity::ledger))
        .route("/api/funding-payments", get(activity::payments))
        .route("/api/futures-pnl", get(activity::pnl))
        .route("/api/funding-account", get(handle_funding_account))
        .route("/api/accounts", get(handle_funding_account))
        .route("/api/trading-account", get(handle_trading_account))
        .route("/api/positions", get(handle_positions))
        .route("/api/fills", get(handle_fills))
        .route("/api/trades", get(handle_fills))
        .route("/api/transfers", get(handle_transfers))
        .route(
            "/health",
            get(|| async { Json(json!({"status": "ok", "service": "query-service"})) }),
        )
        .with_state(state)
}

const DEFAULT_STATEMENT_TIMEOUT_MS: u64 = 2000;

const DEFAULT_ACQUIRE_TIMEOUT_MS: u64 = 1000;

/// The service's own pool: every connection is read-only and cuts a
/// statement off after `statement_timeout_ms`; a request waits at most
/// `acquire_timeout_ms` for a free connection. Both limits answer 503.
fn pool_options(
    statement_timeout_ms: u64,
    acquire_timeout_ms: u64,
) -> sqlx::postgres::PgPoolOptions {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .acquire_timeout(std::time::Duration::from_millis(acquire_timeout_ms))
        .after_connect(move |conn, _meta| {
            Box::pin(async move {
                sqlx::query(&format!("SET statement_timeout = {statement_timeout_ms}"))
                    .execute(&mut *conn)
                    .await?;
                sqlx::query("SET default_transaction_read_only = on")
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
}

async fn connect(
    database_url: &str,
    statement_timeout_ms: u64,
    acquire_timeout_ms: u64,
) -> Result<PgPool, sqlx::Error> {
    pool_options(statement_timeout_ms, acquire_timeout_ms)
        .connect(database_url)
        .await
}

/// A positive integer of milliseconds from `var`, or `default` when unset.
fn millis_env(var: &str, default: u64) -> anyhow::Result<u64> {
    match std::env::var(var) {
        Ok(v) => v
            .parse::<u64>()
            .ok()
            .filter(|ms| *ms > 0)
            .ok_or_else(|| anyhow::anyhow!("{var} must be a positive integer")),
        Err(_) => Ok(default),
    }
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

    let statement_timeout_ms =
        millis_env("QUERY_STATEMENT_TIMEOUT_MS", DEFAULT_STATEMENT_TIMEOUT_MS)?;
    let acquire_timeout_ms = millis_env("QUERY_ACQUIRE_TIMEOUT_MS", DEFAULT_ACQUIRE_TIMEOUT_MS)?;
    let pool = connect(&database_url, statement_timeout_ms, acquire_timeout_ms).await?;
    let (_catalog, units) = catalog::start().await?;
    reports::start(&pool).await?;
    let state = AppState {
        units,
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
