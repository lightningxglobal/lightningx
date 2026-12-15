/// Internal historical data, authenticated management and catalog downloads.
/// Serves tickers, symbols, klines and public trades from PostgreSQL.
/// No matching engine, no WebSocket, no fund mutation.
use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use lightning_catalog::internal_addr;
use lightning_infra::db;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

mod catalog;
mod market;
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
        .route("/api/funding-history", get(funding::history))
        .route("/api/funding-samples", get(funding::samples))
        .route("/api/klines", get(handle_klines))
        .route("/api/agg-trades", get(handle_agg_trades))
        .route("/api/ticker-minutes", get(handle_ticker_minutes))
        .route("/api/market-trades", get(handle_market_trades))
        .with_state(state)
}

// ─── Main ─────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let url = db::database_url_from_env()
        .unwrap_or_else(|| "postgres://user:password@localhost:5432/mydb".into());
    let port = std::env::var("DATA_PORT").unwrap_or_else(|_| "4002".into());
    let http =
        internal_addr(&std::env::var("DATA_ADDR").unwrap_or_else(|_| format!("127.0.0.1:{port}")))?;
    let grpc = std::env::var("DATA_CATALOG_GRPC_ADDR")
        .ok()
        .map(|v| internal_addr(&v))
        .transpose()?;
    let mgmt = std::env::var("DATA_MGMT_ADDR")
        .ok()
        .map(|v| internal_addr(&v))
        .transpose()?;
    let pool = db::create_pool(&url).await?;
    let config = std::env::var_os("CATALOG_CONFIG");
    if grpc.is_some() || mgmt.is_some() || config.is_some() {
        db::run_migrations(&pool).await?;
        catalog::init(&pool).await?;
    }
    let state = AppState {
        db: Arc::new(pool.clone()),
    };
    let mut servers = tokio::task::JoinSet::<anyhow::Result<()>>::new();
    if let Some(path) = config {
        let file: catalog::Config = serde_json::from_slice(&std::fs::read(path)?)?;
        servers.spawn(catalog::publish(pool.clone(), file.catalog.redpanda));
    }
    if let Some(addr) = mgmt {
        let token = std::env::var("DATA_MGMT_TOKEN")?;
        anyhow::ensure!(!token.trim().is_empty(), "empty management token");
        let app = Router::new().nest("/api/pri/v1/admin", catalog::router(pool.clone(), token));
        let listener = tokio::net::TcpListener::bind(addr).await?;
        servers.spawn(async move { Ok(axum::serve(listener, app).await?) });
    }
    if let Some(addr) = grpc {
        servers.spawn(catalog::serve(pool, addr));
    }
    let listener = tokio::net::TcpListener::bind(http).await?;
    tracing::info!(%http,?mgmt,?grpc,"internal lightning-data endpoints");
    servers.spawn(async move { Ok(axum::serve(listener, router(state)).await?) });
    servers.join_next().await.expect("HTTP server is running")?
}
