use super::*;
use data_encoding::HEXLOWER;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use std::time::Duration;
use user_service::operation_fingerprint as digest;

pub fn random_hex() -> Result<String> {
    let mut raw = [0; 16];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| Failure::Internal)?;
    Ok(HEXLOWER.encode(&raw))
}
fn otp() -> Result<String> {
    loop {
        let mut bytes = [0; 4];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| Failure::Internal)?;
        let n = u32::from_be_bytes(bytes);
        if n < 4_294_000_000 {
            return Ok(format!("{:06}", n % 1_000_000));
        }
    }
}
pub fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| Failure::Busy)
}
pub fn endpoint(url: &str, _path: &str) -> String {
    #[cfg(debug_assertions)]
    if std::env::var("EXCHANGE_ENV").as_deref() == Ok("test") {
        if let Ok(port) = std::env::var("ACCOUNT_TEST_PROVIDER_PORT")
            .unwrap_or_default()
            .parse::<u16>()
        {
            return format!("http://127.0.0.1:{port}/{_path}");
        }
    }
    url.to_owned()
}

pub use super::mail::Mail;
impl Mail {
    pub async fn deliver(&self, db: &PgPool, uid: i64, to: &str, purpose: &str, code: &str, phrase: &str) -> Result<()> {
        let (title, minutes) = match purpose {
            "passkey_add" => ("Add a passkey", 5),
            "passkey_remove" => ("Remove a passkey", 5),
            "password_set" => ("Set your first password", 5),
            "reset" => ("Password reset", 15),
            "totp_confirm" => ("Enable authenticator", 5),
            "totp_disable" => ("Disable authenticator", 5),
            "unfreeze" => ("Unfreeze account", 5),
            "email_change" => ("Change email", 5),
            "login" => ("New device sign-in", 5),
            _ => ("Email verification", 5),
        };
        let text = format!(
            "LightningX {title}\n\n{code}\n\nExpires in {minutes} minutes. Never share this code. Ignore this email if you did not request it."
        );
        let result = self.send(to, &format!("LightningX {title}"), &text, phrase, None).await;
        self.report(db,uid,purpose,None,result.is_ok()).await;
        result
    }
}

fn code_hash(uid: i64, purpose: &str, code: &str) -> Vec<u8> {
    if purpose == "reset" {
        digest(format!("reset:{code}").as_bytes())
    } else {
        digest(format!("{purpose}:{uid}:{code}").as_bytes())
    }
}

// The caller holds the user lock. Never hold it across the mail provider request.
pub async fn prepare(tx: &mut Tx, uid: i64, purpose: &str) -> Result<(String, String, String)> {
    let reset = purpose == "reset";
    let (address, version, phrase): (String, i64, String) = sqlx::query_as(
        "SELECT lower(btrim(email)),security_version,
       CASE WHEN email_verified_at IS NOT NULL THEN anti_phishing ELSE '' END FROM users
      WHERE id=$1 AND (email_verified_at IS NOT NULL)=$2",
    )
    .bind(uid)
    .bind(purpose != "verify")
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Failure::Conflict)?;
    identity::email(&address)?;
    let target = digest(address.as_bytes());
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,94))")
        .bind(&address)
        .execute(&mut **tx)
        .await?;

    let limited: bool = sqlx::query_scalar(
        "SELECT count(*)>=10 OR count(*) FILTER
        (WHERE purpose=$2 AND sent_at>now()-interval '60 seconds')>0 OR EXISTS
        (SELECT 1 FROM account_email_codes WHERE user_id=$3 AND purpose=$2 AND locked_until>now())
        FROM account_email_sends WHERE address_hash=$1 AND sent_at>now()-interval '1 hour'",
    )
    .bind(&target)
    .bind(purpose)
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    if limited {
        metrics::THROTTLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Err(Failure::Limited);
    }
    let code = if reset { random_hex()? } else { otp()? };
    sqlx::query("INSERT INTO account_email_codes(user_id,purpose,address,version,digest,expires_at)
        VALUES ($1,$2,$3,$4,$5,now()+$6*interval '1 minute')
        ON CONFLICT(user_id,purpose) DO UPDATE SET address=excluded.address,version=excluded.version,
        digest=excluded.digest,expires_at=excluded.expires_at,locked_until=NULL,
        failures=CASE WHEN account_email_codes.expires_at>now() THEN account_email_codes.failures ELSE 0 END")
        .bind(uid).bind(purpose).bind(&address).bind(version).bind(code_hash(uid,purpose,&code))
        .bind(if reset{15f64}else{5f64}).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO account_email_sends(address_hash,purpose) VALUES ($1,$2)")
        .bind(target)
        .bind(purpose)
        .execute(&mut **tx)
        .await?;
    Ok((address, code, phrase))
}

pub async fn send(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let mail = Mail::configured()?;
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let (address, code, phrase) = prepare(&mut tx, actor.uid, "verify").await?;
    tx.commit().await?;
    mail.deliver(&s.db, actor.uid, &address, "verify", &code, &phrase).await?;
    Ok(Json(json!({"sent":true})))
}

#[derive(Deserialize)]
pub struct Verify {
    code: String,
}
pub async fn confirm(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Verify>,
) -> Result<Json<Value>> {
    let (actor, tx) = authorize(&s.db, &h).await?;
    let mut tx = check(tx, actor.uid, "verify", &req.code).await?;
    consume(&mut tx, actor.uid, "verify").await?;
    sqlx::query("UPDATE users SET email_verified_at=now() WHERE id=$1")
        .bind(actor.uid)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, actor.uid, "email_verified").await?;
    tx.commit().await?;
    Ok(Json(json!({"verified":true})))
}

#[derive(Deserialize)]
pub struct RequestReset {
    #[serde(alias = "email", alias = "login")]
    username: String,
}
async fn dispatch(s: AppState, name: String, mail: Mail, purpose: &'static str) -> Result<()> {
    let mut tx = s.db.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "SELECT id FROM users WHERE (login_name=$1 OR lower(btrim(email))=$1)
        AND email_verified_at IS NOT NULL AND NOT admin_frozen AND self_frozen=$2 FOR UPDATE",
    )
    .bind(name)
    .bind(purpose == "unfreeze")
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Failure::NotFound)?;
    if user_service::is_revoked(uid) {
        return Err(Failure::Unauthorized);
    }
    let (address, code, phrase) = prepare(&mut tx, uid, purpose).await?;
    tx.commit().await?;
    mail.deliver(&s.db, uid, &address, purpose, &code, &phrase).await
}
pub async fn request_reset(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<RequestReset>,
) -> Result<Json<Value>> {
    enqueue(s, req, "reset")
}
pub async fn request_unfreeze(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<RequestReset>,
) -> Result<Json<Value>> {
    enqueue(s, req, "unfreeze")
}
fn enqueue(s: AppState, req: RequestReset, purpose: &'static str) -> Result<Json<Value>> {
    static JOBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
    let mail = Mail::configured()?;
    let permit = JOBS.try_acquire().map_err(|_| Failure::Busy)?;
    let name = req.username.trim().to_ascii_lowercase();
    tokio::spawn(async move {
        let _permit = permit;
        if let Err(Failure::Busy | Failure::Internal) = dispatch(s, name, mail, purpose).await {
            tracing::warn!("account email delivery unavailable");
        }
    });
    Ok(Json(json!({"accepted":true})))
}

#[derive(Deserialize)]
pub struct Reset {
    token: String,
    new_password: String,
    #[serde(default)]
    code: String,
}
pub async fn reset(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<Reset>,
) -> Result<Json<Value>> {
    if req.token.len() != 32 {
        return Err(Failure::Input);
    }
    let key = code_hash(0, "reset", &req.token);
    let uid:i64=sqlx::query_scalar("SELECT user_id FROM account_email_codes WHERE purpose='reset' AND digest=$1 AND expires_at>now()")
        .bind(&key).fetch_optional(&*s.db).await?.ok_or(Failure::Input)?;
    let hash = identity::hash(req.new_password).await?;
    let mut tx = s.db.begin().await?;
    lock(&mut tx, uid).await?;
    if user_service::is_revoked(uid) {
        return Err(Failure::Unauthorized);
    }
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_email_codes c JOIN users u ON u.id=c.user_id
        WHERE u.id=$1 AND c.purpose='reset' AND c.digest=$2 AND c.expires_at>now() AND c.version=u.security_version
        AND u.email_verified_at IS NOT NULL AND lower(btrim(u.email))=c.address)")
        .bind(uid).bind(key).fetch_one(&mut *tx).await?;
    if !valid {
        return Err(Failure::Input);
    }
    let mut tx = Action::ResetPassword.check(tx, uid, None, &req.code, "").await?;
    consume(&mut tx, uid, "reset").await?;
    replace_password(&mut tx, uid, &hash).await?;
    audit(&mut tx, uid, "password_reset").await?;
    tx.commit().await?;
    Ok(Json(json!({"reset":true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn smtp_requires_starttls_and_a_password_reference() {
        use crate::mail::MailConfig;
        let sample = include_str!("../mail.example.json");
        assert!(serde_json::from_str::<MailConfig>(sample).is_ok());
        for invalid in [sample.replace("starttls", "none"), sample.replace("password_env", "password"),
                        sample.replace("smtp", "unknown")] {
            assert!(serde_json::from_str::<MailConfig>(&invalid).is_err());
        }
    }

    #[test]
    fn codes_are_purpose_and_account_bound() {
        let code = otp().unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        assert_ne!(code_hash(1, "verify", &code), code_hash(2, "verify", &code));
        assert_ne!(code_hash(1, "reset", &code), code_hash(1, "verify", &code));
        assert_eq!(random_hex().unwrap().len(), 32);
    }
}

pub async fn check(mut tx: Tx, uid: i64, purpose: &str, code: &str) -> Result<Tx> {
    let valid:bool=sqlx::query_scalar("SELECT c.digest=$2 FROM account_email_codes c JOIN users u ON u.id=c.user_id
        WHERE c.user_id=$1 AND purpose=$3 AND c.version=u.security_version AND c.address=lower(btrim(u.email))
        AND (u.email_verified_at IS NOT NULL)=($3<>'verify') AND c.expires_at>now() AND c.locked_until IS NULL")
        .bind(uid).bind(code_hash(uid,purpose,code)).bind(purpose).fetch_optional(&mut *tx).await?.ok_or(Failure::Input)?;
    if !valid {
        sqlx::query("UPDATE account_email_codes SET failures=failures+1,
            locked_until=CASE WHEN failures>=4 THEN now()+interval '15 minutes' END WHERE user_id=$1 AND purpose=$2")
            .bind(uid).bind(purpose).execute(&mut *tx).await?;
        tx.commit().await?;
        return Err(Failure::Input);
    }
    Ok(tx)
}
pub async fn consume(tx: &mut Tx, uid: i64, purpose: &str) -> Result<()> {
    sqlx::query("DELETE FROM account_email_codes WHERE user_id=$1 AND purpose=$2")
        .bind(uid)
        .bind(purpose)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
#[derive(Deserialize)]
pub struct OtpRequest {
    action: String,
}
pub async fn send_otp(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<OtpRequest>,
) -> Result<Json<Value>> {
    if !matches!(
        req.action.as_str(),
        "totp_confirm" | "totp_disable" | "email_change" | "password_set" | "passkey_add" | "passkey_remove"
    ) {
        return Err(Failure::Input);
    }
    let mail = Mail::configured()?;
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    if req.action == "password_set" {
        google::require_passwordless(&mut tx, actor.uid).await?;
        if totp::enabled(&mut tx, actor.uid).await? {
            return Err(Failure::Unauthorized);
        }
    }
    if matches!(req.action.as_str(), "passkey_add" | "passkey_remove") && totp::enabled(&mut tx, actor.uid).await? {
        return Err(Failure::Unauthorized);
    }
    let (address, code, phrase) = prepare(&mut tx, actor.uid, &req.action).await?;
    tx.commit().await?;
    mail.deliver(&s.db, actor.uid, &address, &req.action, &code, &phrase).await?;
    Ok(Json(json!({"sent":true})))
}
