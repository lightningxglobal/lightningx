use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    enabled: bool,
}

struct Admin {
    stats: Arc<Stats>,
    authorization: String,
}

impl Admin {
    fn authorize(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        if headers
            .get("authorization")
            .is_some_and(|h| h.as_bytes() == self.authorization.as_bytes())
        {
            Ok(())
        } else {
            Err(StatusCode::UNAUTHORIZED)
        }
    }

    fn status(&self) -> Json<Value> {
        let s = &self.stats;
        Json(json!({
            "enabled": s.enabled.load(Relaxed),
            "skipped": s.skipped.load(Relaxed),
            "queued": s.queued.load(Relaxed),
            "delivered": s.delivered.load(Relaxed),
            "dropped": s.dropped.load(Relaxed)
        }))
    }
}

async fn read(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    admin.authorize(&headers)?;
    Ok(admin.status())
}

async fn update(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
    Json(body): Json<Switch>,
) -> Result<Json<Value>, StatusCode> {
    admin.authorize(&headers)?;
    admin.stats.enabled.store(body.enabled, Relaxed);
    tracing::info!(enabled = body.enabled, "updated matching event audit");
    Ok(admin.status())
}

pub(super) async fn start(addr: SocketAddr, stats: Arc<Stats>) -> Result<()> {
    let token =
        std::env::var("PG_WRITER_EVENTS_TOKEN").context("missing PG_WRITER_EVENTS_TOKEN")?;
    ensure!(!token.trim().is_empty(), "empty PG_WRITER_EVENTS_TOKEN");
    let app = Router::new()
        .route("/mgmt/v1/matching-events", get(read).put(update))
        .with_state(Arc::new(Admin {
            stats,
            authorization: format!("Bearer {token}"),
        }));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("events admin listener failed: {e}");
        }
    });
    Ok(())
}
