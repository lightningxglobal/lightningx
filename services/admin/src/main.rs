//! Private administration API. Exchange credentials are never accepted here.
mod account;
mod admission;
mod auth;
mod catalog;
mod credentials;
mod iam;
mod intents;
mod matcher;
mod monitor;
mod oms;
mod operations;
mod reports;
mod roles;
#[cfg(test)]
mod tests;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use data_encoding::HEXLOWER;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{env, sync::Arc};

struct Backend {
    pairs: std::collections::BTreeMap<String, matcher::Pair>,
    monitor: monitor::Cache,
    trusted_proxy: Option<std::net::IpAddr>,
    catalog_grpc: Option<std::net::SocketAddr>,
    reports: Option<operations::Destination>,
    account: Option<operations::Destination>,
    catalog: Option<operations::Destination>,
    db: PgPool,
    policy: Option<PgPool>,
    expected: std::collections::BTreeMap<String, Vec<String>>,
    origin: String,
    key: [u8; 32],
    hashing: Arc<tokio::sync::Semaphore>,
}
type App = Arc<Backend>;
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
enum Error {
    Auth,
    Denied,
    Busy,
    Invalid,
    Conflict,
    Unavailable,
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Busy
    }
}
impl From<anyhow::Error> for Error {
    fn from(_: anyhow::Error) -> Self {
        Self::Busy
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code, msg) = match self {
            Error::Auth => (StatusCode::UNAUTHORIZED, 2013, "Authentication failed"),
            Error::Denied => (StatusCode::FORBIDDEN, 2014, "Access denied"),
            Error::Unavailable => (StatusCode::NOT_IMPLEMENTED, 9001, "Service not connected"),
            Error::Invalid => (StatusCode::BAD_REQUEST, 1001, "Invalid parameters"),
            Error::Conflict => (
                StatusCode::CONFLICT,
                4090,
                "Idempotency key reused with different parameters",
            ),
            Error::Busy => (StatusCode::SERVICE_UNAVAILABLE, 9000, "Unavailable"),
        };
        (status, Json(json!({"err_code":code,"err_msg":msg}))).into_response()
    }
}

async fn state(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    let actor = auth::session(&app, &headers, false).await?;
    actor.require("state.read")?;
    Ok(Json(
        json!({"audit_degraded":false,"subsystems":app.monitor.items().await,"groups":[],"pending":intents::pending(&app.db,&actor).await?}),
    ))
}

fn router(app: App) -> Router {
    let api = Router::new()
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route(
            "/session/status",
            get(|| async { Json(json!({"bootstrap_required":false,"totp_required":true})) }),
        )
        .route("/session/login", post(auth::login))
        .route("/session/logout", post(auth::logout))
        .route("/whoami", get(auth::whoami))
        .route("/reports/:name", get(reports::read))
        .route("/state", get(state))
        .route("/matchers", get(matcher::list))
        .route("/subsystems", get(monitor::list))
        .route(
            "/instruments",
            get(catalog::read).post(operations::create_instrument),
        )
        .route("/instruments/assets", get(catalog::read))
        .route("/operations/:id", get(operations::read))
        .route("/intents", get(intents::list))
        .route("/me/history", get(operations::history))
        .route("/audit/records", get(operations::history))
        .route("/iam/*path", axum::routing::any(iam::handle))
        .route("/*path", axum::routing::any(operations::write))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            auth::source,
        ))
        .with_state(app);
    Router::new().nest("/api/pri/v1/admin", api)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if lightning_limits::control::start(lightning_limits::control::Owner::Admin).await? {
        return Ok(());
    }
    let db = PgPool::connect(&env::var("ADMIN_DATABASE_URL")?).await?;
    let key: [u8; 32] = HEXLOWER
        .decode(env::var("ADMIN_FACTOR_KEY")?.as_bytes())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected 32-byte admin factor key"))?;
    if env::args().nth(1).as_deref() == Some("enroll") {
        return iam::enroll(&db, &key).await;
    }
    if env::args().nth(1).as_deref() == Some("bootstrap") {
        return auth::bootstrap(&db, &key).await;
    }
    let addr = lightning_catalog::internal_addr(&env::var("ADMIN_ADDR")?)?;
    let origin = env::var("ADMIN_ORIGIN")?;
    let url = reqwest::Url::parse(&origin)?;
    anyhow::ensure!(
        url.origin().ascii_serialization() == origin
            && (url.scheme() == "https"
                || (addr.ip().is_loopback()
                    && url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1")))),
        "invalid admin origin"
    );
    let app = Arc::new(Backend {
        pairs: matcher::configure()?,
        monitor: monitor::Cache::start().await?,
        expected: serde_json::from_str(
            &env::var("ADMISSION_INSTANCES").unwrap_or_else(|_| "{}".into()),
        )?,
        policy: match env::var("ADMISSION_DATABASE_URL") {
            Ok(url) => Some(PgPool::connect(&url).await?),
            Err(_) => None,
        },
        trusted_proxy: env::var("ADMIN_TRUSTED_PROXY")
            .ok()
            .map(|s| s.parse())
            .transpose()?,
        catalog_grpc: env::var("DATA_CATALOG_GRPC_ADDR")
            .ok()
            .map(|a| lightning_catalog::internal_addr(&a))
            .transpose()?,
        reports: operations::Destination::configured("QUERY_ADMIN", "internal/v1/reports")?,
        account: operations::Destination::configured("ACCOUNT_ADMIN", "internal/v1/account")?,
        catalog: operations::Destination::configured("DATA_MGMT", "api/pri/v1/admin")?,
        db,
        key,
        origin,
        hashing: Arc::new(tokio::sync::Semaphore::new(4)),
    });
    if !app.pairs.is_empty()
        || app.policy.is_some()
        || app.catalog.is_some()
        || app.account.is_some()
    {
        tokio::spawn(operations::recover(app.clone()));
    }
    axum::serve(
        tokio::net::TcpListener::bind(addr).await?,
        router(app).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
