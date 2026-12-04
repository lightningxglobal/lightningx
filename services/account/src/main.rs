//! Account service: registration, login and profile endpoints. It only
//! talks to PostgreSQL (and reads the token revocation list from Redis);
//! balances, deposits and everything else that lives in OMS memory stay
//! in the OMS.

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use lightning_domain::user::profile_service;
use lightning_domain::user::user_service::{self, LoginRequest, RegisterRequest};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod auth;
mod profile;
mod revocation;
mod state;

use auth::*;
use profile::*;
use state::*;

fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/auth/register", post(handle_register))
        .route("/api/auth/login", post(handle_login))
        .route("/api/auth/refresh", post(handle_refresh))
        .route(
            "/api/user/profile",
            get(handle_get_profile).patch(handle_update_profile),
        )
        .route("/api/kyc", post(handle_submit_kyc))
        .route("/api/user/password", patch(handle_change_password))
        .route(
            "/health",
            get(|| async { Json(json!({"status": "ok", "service": "account-service"})) }),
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
    let db = Arc::new(lightning_infra::db::create_pool(&database_url).await?);

    // Load the revocation list before accepting requests.
    revocation::start().await;

    let port = std::env::var("ACCOUNT_PORT").unwrap_or_else(|_| "4030".to_string());
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    let app = router(AppState { db }).layer(cors);
    let addr = format!("0.0.0.0:{port}");
    tracing::info!("Account service listening on {addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
