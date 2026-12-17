use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct Gate {
    paused: bool,
    in_flight: u64,
}
static GATE: Mutex<Gate> = Mutex::new(Gate {
    paused: false,
    in_flight: 0,
});

fn gated(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        && !matches!(
            path,
            "/internal/v1/account/maintenance"
                | "/api/auth/logout"
                | "/api/auth/logout-all"
                | "/api/auth/freeze"
                | "/api/auth/sessions/revoke"
                | "/api/auth/sessions/revoke-others"
        )
        && !(method == Method::DELETE && path == "/api/api-keys")
}

struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        GATE.lock().unwrap().in_flight -= 1;
    }
}

pub async fn admit(req: Request, next: Next) -> Response {
    let _permit = if gated(req.method(), req.uri().path()) {
        let mut gate = GATE.lock().unwrap();
        if gate.paused {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"code":"account_maintenance","error":"Account maintenance"})),
            )
                .into_response();
        }
        gate.in_flight += 1;
        Some(Permit)
    } else {
        None
    };
    next.run(req).await
}
#[derive(Deserialize)]
pub(super) struct Change {
    paused: bool,
}

pub(super) async fn status() -> Json<Value> {
    snapshot(None)
}
fn snapshot(change: Option<bool>) -> Json<Value> {
    let mut gate = GATE.lock().unwrap();
    if let Some(paused) = change {
        gate.paused = paused;
    }
    Json(json!({"paused":gate.paused,"in_flight":gate.in_flight,"pid":std::process::id()}))
}
pub fn initialize() -> anyhow::Result<()> {
    if let Some(path) = std::env::var_os("ACCOUNT_MAINTENANCE_CONFIG") {
        let c: Change = serde_json::from_slice(&std::fs::read(path)?)?;
        let _ = snapshot(Some(c.paused));
    }
    Ok(())
}
pub(super) async fn set(
    State(s): State<AppState>,
    Extension(Operator(actor)): Extension<Operator>,
    JsonBody(c): JsonBody<Change>,
) -> Result<Json<Value>> {
    sqlx::query("INSERT INTO audit_log(actor_user_id,action,detail) VALUES($1,'account_maintenance',jsonb_build_object('paused',$2::boolean,'pid',$3::bigint))")
 .bind(actor).bind(c.paused).bind(i64::from(std::process::id())).execute(&*s.db).await?;
    Ok(snapshot(Some(c.paused)))
}
#[test]
fn maintenance_exceptions() {
    use axum::http::Method;
    assert!(gated(&Method::POST, "/api/auth/login"));
    assert!(gated(&Method::PATCH, "/api/user/profile"));
    assert!(!gated(&Method::POST, "/api/auth/freeze"));
    assert!(!gated(&Method::GET, "/api/auth/history"));
    assert!(!gated(&Method::DELETE, "/api/api-keys"));
}
