use super::*;
use lightning_domain::user::models::User;
use serde_json::Value;
use user_service::operation_fingerprint as digest;

#[test]
fn authenticator_login_does_not_depend_on_mail() {
    assert_eq!(login_factor(true, true), Some("totp"));
    assert_eq!(login_factor(true, false), Some("totp"));
    assert_eq!(login_factor(false, true), Some("email"));
    assert_eq!(login_factor(false, false), None);
}

fn login_factor(totp: bool, unfamiliar: bool) -> Option<&'static str> {
    match (totp, unfamiliar) {
        (true, _) => Some("totp"),
        (false, true) => Some("email"),
        (false, false) => None,
    }
}

async fn device_state(tx: &mut Tx, uid: i64, summary: &str, source: &str) -> Result<(i64, bool)> {
    Ok(sqlx::query_as("SELECT security_version,email_verified_at IS NOT NULL
        AND EXISTS(SELECT 1 FROM account_known_devices WHERE user_id=$1)
        AND NOT EXISTS(SELECT 1 FROM account_known_devices WHERE user_id=$1 AND summary=$2 AND source=$3 AND source<>'')
        FROM users WHERE id=$1")
        .bind(uid).bind(summary).bind(source).fetch_one(&mut **tx).await?)
}

pub async fn begin(mut tx: Tx, h: &HeaderMap, user: &User) -> Result<Json<Value>> {
    let uid = user.id;
    let summary = sessions::summary(h);
    let source = sessions::source(h);
    let (version, unfamiliar) = device_state(&mut tx, uid, &summary, &source).await?;
    let totp = totp::enabled(&mut tx, uid).await?;
    let Some(factor) = login_factor(totp, unfamiliar) else {
        let grant = sessions::issue(&mut tx, h, user).await?;
        history::login(&mut tx, uid, &h, "login_ok").await?;
        tx.commit().await?;
        return Ok(Json(grant));
    };
    let ticket = email::random_hex()? + &email::random_hex()?;
    sqlx::query("DELETE FROM account_login_tickets WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO account_login_tickets(digest,user_id,version,summary,source)
        VALUES($1,$2,$3,$4,$5)",
    )
    .bind(digest(ticket.as_bytes()))
    .bind(uid)
    .bind(version)
    .bind(summary)
    .bind(source)
    .execute(&mut *tx)
    .await?;
    if factor == "email" {
        return challenge_email(tx, uid, &ticket, factor).await;
    }
    tx.commit().await?;
    Ok(Json(json!({"ticket":ticket,"factor":factor,"kind":"mfa"})))
}

async fn challenge_email(mut tx: Tx, uid: i64, ticket: &str, factor: &str) -> Result<Json<Value>> {
    let sender = email::Mail::configured().map_err(|_| Failure::LoginEmailUnavailable)?;
    let (address, code, phrase) = email::prepare(&mut tx, uid, "login").await?;
    email::consume(&mut tx, uid, "login").await?;
    sqlx::query("UPDATE account_login_tickets SET email_digest=$2 WHERE digest=$1")
        .bind(digest(ticket.as_bytes()))
        .bind(digest(format!("login:{ticket}:{code}").as_bytes()))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sender.deliver(&address, "login", &code, &phrase).await?;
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
    // A new device needs email only for the recovery-code fallback, never for a live TOTP.
    let recovery = enabled && req.code.len() >= 10;
    if recovery && expected.is_none() {
        let (_, unfamiliar) = device_state(&mut tx, uid, &sessions::summary(&h), &sessions::source(&h)).await?;
        if unfamiliar {
            return challenge_email(tx, uid, &req.ticket, "totp_email").await;
        }
    }
    if let Some(hash) = expected.filter(|_| !enabled || recovery) {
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
        let proof = if recovery { totp::Proof::OrRecovery } else { totp::Proof::Required };
        tx = totp::check(tx, uid, &req.code, proof).await?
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
    history::login(&mut tx, uid, &h, "login_mfa").await?;
    tx.commit().await?;
    Ok(Json(grant))
}
