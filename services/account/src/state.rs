use super::*;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) db: Arc<PgPool>,
}

pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

pub type Result<T> = std::result::Result<T, Failure>;
pub type Tx = sqlx::Transaction<'static, sqlx::Postgres>;
#[derive(Debug)]
pub enum Failure {
    Input,
    Unauthorized,
    Conflict,
    NotFound,
    Limited,
    Busy,
    LoginEmailUnavailable,
    Internal,
}
impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        if matches!(e, sqlx::Error::Database(ref d) if d.is_unique_violation()) {
            Self::Conflict
        } else {
            Self::Internal
        }
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Input => (StatusCode::BAD_REQUEST, "Invalid input"),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "Invalid credentials or expired session",
            ),
            Self::Conflict => (StatusCode::CONFLICT, "Account or operation already exists"),
            Self::NotFound => (StatusCode::NOT_FOUND, "Not found"),
            Self::Limited => (StatusCode::TOO_MANY_REQUESTS,"Account operation limit reached"),
            Self::LoginEmailUnavailable => {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({
                    "code": "login_email_unavailable",
                    "error": "New device email verification is unavailable"
                }))).into_response();
            }
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Account service unavailable",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Account operation failed",
            ),
        };
        error(status, message)
    }
}

pub struct Actor {
    pub trading:i64,
    pub uid: i64,
    pub sid: String,
    pub absolute: i64,
}

pub async fn authorize(db: &PgPool, h: &HeaderMap) -> Result<(Actor, Tx)> {
    let token = h
        .get("authorization")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.strip_prefix("Bearer "))
        .ok_or(Failure::Unauthorized)?;
    let claims = user_service::verify_session(token).map_err(|_| Failure::Unauthorized)?;
    let sid = claims.sid.ok_or(Failure::Unauthorized)?;
    let trading=claims.claims.sub;
    let uid = lightning_domain::counter_shard::account_owner(trading);
    if user_service::is_revoked(uid) {
        return Err(Failure::Unauthorized);
    }
    let mut tx = db.begin().await?;
    let version = lock(&mut tx, uid).await?;
    let absolute = sqlx::query_scalar(
        "UPDATE account_sessions SET last_seen=now()
        WHERE user_id=$1 AND sid=$2 AND security_version=$3
        AND ($4=$1 OR EXISTS (SELECT 1 FROM users WHERE id=$4 AND owner_id=$1 AND NOT admin_frozen)) AND revoked_at IS NULL
        AND expires_at>now() AND last_seen>now()-interval '30 minutes'
        RETURNING floor(extract(epoch from expires_at))::bigint",
    )
    .bind(uid)
    .bind(&sid)
    .bind(version).bind(trading)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Failure::Unauthorized)?;
    Ok((Actor { uid, sid, absolute,trading }, tx))
}

pub async fn lock(tx: &mut Tx, uid: i64) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT security_version FROM users WHERE id=$1 AND NOT admin_frozen AND NOT self_frozen FOR UPDATE")
        .bind(uid).fetch_optional(&mut **tx).await?.ok_or(Failure::Unauthorized)?)
}

pub async fn audit(tx: &mut Tx, uid: i64, action: &str) -> Result<()> {
    notice::queue(tx,uid,action).await?;
    sqlx::query("INSERT INTO account_security_events(actor_user_id,action) VALUES($1,$2)")
        .bind(uid)
        .bind(action)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
