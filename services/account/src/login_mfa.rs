use super::*;
use lightning_domain::user::models::User;
use serde_json::Value;
use user_service::operation_fingerprint as digest;

pub async fn begin(mut tx: Tx, h: &HeaderMap, user: &User) -> Result<Json<Value>> {
    let uid = user.id;
    let summary = sessions::summary(h);
    let source = sessions::source(h);
    let (version,unfamiliar):(i64,bool)=sqlx::query_as("SELECT security_version,email_verified_at IS NOT NULL
        AND EXISTS(SELECT 1 FROM account_known_devices WHERE user_id=$1)
        AND NOT EXISTS(SELECT 1 FROM account_known_devices WHERE user_id=$1 AND summary=$2 AND source=$3 AND source<>'')
        FROM users WHERE id=$1")
        .bind(uid).bind(&summary).bind(&source).fetch_one(&mut *tx).await?;
    let totp = totp::enabled(&mut tx, uid).await?;
    let factor = match (totp, unfamiliar) {
        (true, true) => "totp_email",
        (true, false) => "totp",
        (false, true) => "email",
        (false, false) => {
            let grant = sessions::issue(&mut tx, h, user).await?;
            audit(&mut tx, uid, "login_ok").await?;
            tx.commit().await?;
            return Ok(Json(grant));
        }
    };
    let ticket = email::random_hex()? + &email::random_hex()?;
    let mail = if unfamiliar {
        let sender = email::Mail::configured().map_err(|_| Failure::LoginEmailUnavailable)?;
        let (address, code) = email::prepare(&mut tx, uid, "login").await?;
        email::consume(&mut tx, uid, "login").await?;
        Some((sender, address, code))
    } else {
        None
    };
    let hash = mail
        .as_ref()
        .map(|(_, _, code)| digest(format!("login:{ticket}:{code}").as_bytes()));
    sqlx::query("DELETE FROM account_login_tickets WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO account_login_tickets(digest,user_id,version,summary,source,email_digest)
        VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(digest(ticket.as_bytes()))
    .bind(uid)
    .bind(version)
    .bind(summary)
    .bind(source)
    .bind(hash)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if let Some((sender, address, code)) = mail {
        sender.deliver(&address, "login", &code).await?
    }
    Ok(Json(json!({"ticket":ticket,"factor":factor,"kind":"mfa"})))
}
#[derive(Deserialize)]
pub struct Challenge {
    ticket: String,
    code: String,
    #[serde(default)]
    email_code: String,
}
pub async fn complete(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Challenge>,
) -> Result<Json<Value>> {
    let key = digest(req.ticket.as_bytes());
    let uid: i64 = sqlx::query_scalar("SELECT user_id FROM account_login_tickets WHERE digest=$1")
        .bind(&key)
        .fetch_optional(&*s.db)
        .await?
        .ok_or(Failure::Unauthorized)?;
    if user_service::is_revoked(uid) {
        return Err(Failure::Unauthorized);
    }
    let mut tx = s.db.begin().await?;
    let version = lock(&mut tx, uid).await?;
    let expected: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT email_digest FROM account_login_tickets WHERE digest=$1 AND version=$2
        AND summary=$3 AND source=$4 AND failures<5 AND expires_at>now() FOR UPDATE",
    )
    .bind(&key)
    .bind(version)
    .bind(sessions::summary(&h))
    .bind(sessions::source(&h))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Failure::Unauthorized)?;
    let enabled = totp::enabled(&mut tx, uid).await?;
    if let Some(hash) = expected {
        let code = if enabled { &req.email_code } else { &req.code };
        if digest(format!("login:{}:{code}", req.ticket).as_bytes()) != hash {
            sqlx::query("UPDATE account_login_tickets SET failures=failures+1 WHERE digest=$1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Err(Failure::Unauthorized);
        }
    } else if !enabled {
        return Err(Failure::Unauthorized);
    }
    if enabled {
        tx = totp::check(tx, uid, &req.code, totp::Proof::OrRecovery).await?
    }
    sqlx::query("DELETE FROM account_login_tickets WHERE digest=$1")
        .bind(key)
        .execute(&mut *tx)
        .await?;
    let user = sqlx::query_as("SELECT * FROM users WHERE id=$1")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
    let grant = sessions::issue(&mut tx, &h, &user).await?;
    audit(&mut tx, uid, "login_mfa").await?;
    tx.commit().await?;
    Ok(Json(grant))
}
