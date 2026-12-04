//! Query service: read-only access to a user's own balances, orders and
//! trades, served from PostgreSQL. Other processes write the data; this
//! one never changes it.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use jsonwebtoken::{DecodingKey, Validation, decode};
use lightning_infra::db;
use lightning_storage::pg::account_repository::AccountRepository;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod accounts;
mod auth;
mod orders;

use accounts::*;
use auth::*;
use orders::*;

#[derive(Clone)]
struct AppState {
    db: Arc<PgPool>,
    jwt_secret: Arc<String>,
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/orders", get(handle_orders))
        .route("/api/orders/:id", get(handle_order))
        .route("/api/accounts", get(handle_accounts))
        .route("/api/trades", get(handle_trades))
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

    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let port = std::env::var("QUERY_PORT").unwrap_or_else(|_| "4050".to_string());
    let jwt_secret = std::env::var("JWT_SECRET")
        .unwrap_or_else(|_| "exchange_jwt_secret_change_in_prod".to_string());

    let pool = db::create_pool(&database_url).await?;
    let state = AppState {
        db: Arc::new(pool),
        jwt_secret: Arc::new(jwt_secret),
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
