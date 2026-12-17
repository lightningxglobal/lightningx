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
use lightning_domain::user::user_service;
use lightning_infra::extract::JsonBody;
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

mod auth;
mod gateway_auth;
mod security;
mod notice;
mod retention;
mod settings;
mod keys;
mod directory;
mod admin;
mod totp;
mod totp_keys;
mod passkeys;
mod history;
mod step_up;
use step_up::Action;
mod login_mfa;
mod email;
mod mail;
mod metrics;
mod google;
mod identity;
mod hashing;
mod profile;
mod revocation;
mod state;
mod sessions;

use auth::*;
use profile::*;
use state::*;

fn router(state: AppState) -> Router {
    Router::new()
        .nest("/internal/v1/account",admin::routes())
        .route("/metrics",get(metrics::scrape))
        .route("/api/subaccounts",get(directory::list).post(directory::create))
        .route("/api/api-keys",get(keys::list).post(keys::create).delete(keys::revoke))
        .route("/api/auth/unfreeze/request",post(email::request_unfreeze))
        .route("/api/auth/unfreeze/confirm",post(security::unfreeze))
        .route("/api/auth/freeze",post(security::freeze))
        .route("/api/auth/email/change",post(security::change))
        .route("/api/auth/notifications",get(notice::list).put(notice::update))
        .route("/api/auth/anti-phishing",get(settings::phrase).put(settings::set_phrase))
        .route("/api/auth/withdrawal-addresses",get(settings::addresses).post(settings::add))
        .route("/api/auth/withdrawal-addresses/:id",axum::routing::delete(settings::remove))
        .route("/api/auth/history",get(history::list))
        .route("/api/auth/passkeys",get(passkeys::list).patch(passkeys::rename).delete(passkeys::remove))
        .route("/api/auth/passkeys/register/start",post(passkeys::register_start))
        .route("/api/auth/passkeys/register/finish",post(passkeys::register_finish))
        .route("/api/auth/passkeys/login/start",post(passkeys::login_start))
        .route("/api/auth/passkeys/login/finish",post(passkeys::login_finish))
        .route("/api/auth/login/mfa",post(login_mfa::complete))
        .route("/api/auth/totp/enroll",post(totp::enroll))
        .route("/api/auth/totp/confirm",post(totp::confirm))
        .route("/api/auth/totp/disable",post(totp::disable))
        .route("/api/auth/totp/pending",axum::routing::delete(totp::discard))
        .route("/api/auth/recovery-codes",get(totp::remaining))
        .route("/api/auth/recovery-codes/regenerate",post(totp::regenerate))
        .route("/api/auth/email/otp/send",post(email::send_otp))
        .route("/api/auth/google/nonce",post(google::nonce))
        .route("/api/auth/google",post(google::sign_in))
        .route("/api/auth/password/reset/request",post(email::request_reset))
        .route("/api/auth/password/reset/confirm",post(email::reset))
        .route("/api/auth/google/password",post(google::set_password))
        .route("/api/auth/google/totp/nonce",post(google::totp_nonce))
        .route("/api/auth/google/link/nonce",post(google::link_nonce))
        .route("/api/auth/google/link",post(google::link))
        .route("/api/auth/email/verify/send",post(email::send))
        .route("/api/auth/email/verify/confirm",post(email::confirm))
        .route("/api/auth/register", post(handle_register))
        .route("/api/auth/login", post(handle_login))
        .route("/api/auth/refresh", post(handle_refresh))
        .route("/api/auth/sessions", get(sessions::list))
        .route("/api/auth/logout", post(sessions::logout))
        .route("/api/auth/logout-all", post(sessions::revoke))
        .route("/api/auth/sessions/revoke", post(sessions::revoke))
        .route("/api/auth/sessions/revoke-others", post(sessions::revoke))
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
    if lightning_limits::control::start(lightning_limits::control::Owner::Account).await? { return Ok(()); }
    if std::env::var_os("ACCOUNT_TEST_PROVIDER_PORT").is_some() {
        anyhow::ensure!(cfg!(debug_assertions) && std::env::var("EXCHANGE_ENV").as_deref()==Ok("test")
            && std::env::var("ACCOUNT_TEST_PROVIDER_PORT")?.parse::<u16>()? > 0
            && std::env::var_os("ACCOUNT_MAIL_CONFIG").is_none()
            && std::env::var("RESEND_API_KEY").as_deref()==Ok("fixture"), "invalid test provider configuration");
    }
    let host = std::env::var("ACCOUNT_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let trust = Arc::new(gateway_auth::Trust::load(&host)?);
    hashing::initialize()?;
    mail::initialize()?;
    passkeys::initialize()?;
    tracing_subscriber::fmt::init();
    lightning_infra::util::install_panic_hook();

    // Resolve the signing secret now: a bad configuration should stop the
    // process at startup, not fail the first request.
    let _ = user_service::verify_token("");

    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let db = Arc::new(lightning_infra::db::create_pool(&database_url).await?);

    lightning_domain::counter_shard::check_directory(&db).await?;
    admin::maintenance::initialize(&db).await?;
    // Load the revocation list before accepting requests.
    revocation::start().await;

    let port = std::env::var("ACCOUNT_PORT").unwrap_or_else(|_| "4030".to_string());
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    trust.watch(host.clone());
    let rpc=trust.clone();
    if std::env::var_os("ACCOUNT_PROJECTION_CONFIG").is_some(){anyhow::ensure!(rpc.configured(),"projection requires gateway trust");}
    lightning_authorization::serve((*db).clone(),Arc::new(move |id,key|rpc.matches(id,key))).await?;
    totp_keys::start(db.clone()).await?;
    retention::start(db.clone())?;
    notice::start(db.clone());
    let mut app = router(AppState { db:db.clone() });
    if std::env::var_os("ACCOUNT_PROJECTION_CONFIG").is_some(){
        app=app.layer(axum::middleware::from_fn_with_state(db, gateway_auth::progress));
    }
    let app=app
        .layer(axum::middleware::from_fn(admin::maintenance::admit))
        .layer(axum::middleware::from_fn_with_state(trust, gateway_auth::require))
        .layer(cors);
    let addr = format!("{host}:{port}");
    tracing::info!("Account service listening on {addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_service::Service;

    #[tokio::test]
    async fn google_password_requires_session() {
        let lazy=sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap();
        let mut app=router(AppState{db:Arc::new(lazy)});
        let req=axum::http::Request::post("/api/auth/google/password").header("content-type","application/json").body(axum::body::Body::from(r#"{"new_password":"sample","totp":"123456"}"#)).unwrap();
        assert_eq!(app.call(req).await.unwrap().status(),StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn google_totp_nonce_requires_session() {
        let lazy=sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap();
        let mut app=router(AppState{db:Arc::new(lazy)});
        let req=axum::http::Request::post("/api/auth/google/totp/nonce").header("content-type","application/json").body(axum::body::Body::from(r#"{"action":"enroll"}"#)).unwrap();
        assert_eq!(app.call(req).await.unwrap().status(),StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn address_delete_reaches_the_authenticated_handler() {
        let lazy=sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap();
        let mut app=router(AppState{db:Arc::new(lazy)});
        let req=axum::http::Request::delete("/api/auth/withdrawal-addresses/17").header("idempotency-key","remove").body(axum::body::Body::empty()).unwrap();
        assert_eq!(app.call(req).await.unwrap().status(),StatusCode::UNAUTHORIZED);
    }

    /// A body that is not valid JSON is a JSON 400 on every route that
    /// takes one; no database is reached.
    #[tokio::test]
    async fn refused_json_body_is_a_json_400() {
        let lazy = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        let mut app = router(AppState { db: Arc::new(lazy) });
        for (method, uri) in [
            ("POST", "/api/auth/register"),
            ("POST", "/api/auth/login"),
            ("PATCH", "/api/user/profile"),
            ("POST", "/api/kyc"),
            ("POST", "/api/auth/google"),
            ("POST", "/api/auth/password/reset/request"),
            ("POST", "/api/auth/password/reset/confirm"),
            ("POST", "/api/auth/google/link"),
            ("POST", "/api/auth/email/verify/confirm"),

            ("PATCH", "/api/user/password"),
        ] {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{"))
                .unwrap();
            let response = app.call(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{method} {uri}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(body["error"].is_string(), "{method} {uri}: {body}");
        }
    }
}
