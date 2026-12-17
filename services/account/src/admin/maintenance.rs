use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct Gate {
    mode: &'static str,
    in_flight: u64,
}
static GATE: Mutex<Gate> = Mutex::new(Gate {
    mode: "RUNNING",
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
        if gate.mode != "RUNNING" {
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
static BOOT: std::sync::OnceLock<uuid::Uuid> = std::sync::OnceLock::new();
static BUILD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static UPDATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    instance_id: String,
    #[serde(default)]
    paused: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    paused: Option<bool>,
    mode: Option<String>,
    #[serde(default)]
    reason: String,
    instance_id: Option<String>,
}
fn mode(m: &str) -> Result<&'static str> {
    match m {
        "RUNNING" => Ok("RUNNING"),
        "DRAINING" => Ok("DRAINING"),
        "MAINTENANCE" => Ok("MAINTENANCE"),
        _ => Err(Failure::Input),
    }
}
pub(super) async fn status() -> Json<Value> {
    snapshot()
}
pub fn snapshot() -> Json<Value> {
    let g = GATE.lock().unwrap();
    Json(
        json!({"boot":BOOT.get(),"sha256":BUILD.get(),"mode":g.mode,"paused":g.mode!="RUNNING","instance_id":ID.get(),"in_flight":g.in_flight,"pid":std::process::id()}),
    )
}
pub async fn initialize(db: &PgPool) -> anyhow::Result<()> {
    let Some(path) = std::env::var_os("ACCOUNT_MAINTENANCE_CONFIG") else {
        return Ok(());
    };
    BOOT.set(uuid::Uuid::new_v4()).unwrap();
    use std::io::Read;
    let mut binary = std::fs::File::open(std::env::current_exe()?)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 65536];
    loop {
        let count = binary.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    BUILD
        .set(data_encoding::HEXLOWER.encode(hash.finish().as_ref()))
        .unwrap();
    let c: Config = serde_json::from_slice(&std::fs::read(path)?)?;
    anyhow::ensure!(!c.instance_id.trim().is_empty());
    sqlx::query("INSERT INTO account_service_controls(instance_id,mode) VALUES ($1,$2) ON CONFLICT DO NOTHING").bind(&c.instance_id).bind(if c.paused{"MAINTENANCE"}else{"RUNNING"}).execute(db).await?;
    let saved: String =
        sqlx::query_scalar("SELECT mode FROM account_service_controls WHERE instance_id=$1")
            .bind(&c.instance_id)
            .fetch_one(db)
            .await?;
    let m = mode(&saved).map_err(|_| anyhow::anyhow!("invalid maintenance mode"))?;
    ID.set(c.instance_id).unwrap();
    GATE.lock().unwrap().mode = m;
    Ok(())
}
pub(super) async fn set(
    State(s): State<AppState>,
    Extension(Operator(actor)): Extension<Operator>,
    JsonBody(c): JsonBody<Change>,
) -> Result<Json<Value>> {
    let _serial = UPDATE.lock().await;
    if c.instance_id.is_some() && c.instance_id.as_ref() != ID.get() {
        return Err(Failure::Conflict);
    }
    let next = match (c.mode.as_deref(), c.paused) {
        (Some(m), None) => mode(m)?,
        (None, Some(true)) => "DRAINING",
        (None, Some(false)) => "RUNNING",
        _ => return Err(Failure::Input),
    };
    if next == "MAINTENANCE" {
        let g = GATE.lock().unwrap();
        if g.mode == "RUNNING" || g.in_flight != 0 {
            return Err(Failure::Conflict);
        }
    }
    let mut tx = s.db.begin().await?;
    if let Some(id) = ID.get() {
        let n=sqlx::query("UPDATE account_service_controls SET mode=$2,version=version+1,updated_at=now(),reason=$3,updated_by=$4 WHERE instance_id=$1").bind(id).bind(next).bind(&c.reason).bind(actor).execute(&mut *tx).await?;
        if n.rows_affected() != 1 {
            return Err(Failure::Busy);
        }
    }
    sqlx::query(
        "INSERT INTO audit_log(actor_user_id,action,detail) VALUES($1,'account_maintenance',$2)",
    )
    .bind(actor)
    .bind(json!({"mode":next,"reason":c.reason,"instance":ID.get()}))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    GATE.lock().unwrap().mode = next;
    Ok(snapshot())
}
#[test]
fn reject_unknown_mode() {
    assert!(mode("OPEN").is_err());
    assert!(mode("DRAINING").is_ok());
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
