use super::*;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use lightning_domain::user::models::User;
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use user_service::operation_fingerprint as digest;

fn client_id() -> Result<String> {
    std::env::var("GOOGLE_CLIENT_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or(Failure::Busy)
}

async fn challenge(tx: &mut Tx, sid: Option<&str>) -> Result<Json<Value>> {
    let client = client_id()?;
    let nonce = email::random_hex()?;
    let browser = email::random_hex()?;
    sqlx::query("DELETE FROM google_challenges WHERE expires_at<=now()")
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO google_challenges(nonce_hash,browser_hash,session_id) VALUES ($1,$2,$3)",
    )
    .bind(digest(nonce.as_bytes()))
    .bind(digest(browser.as_bytes()))
    .bind(sid)
    .execute(&mut **tx)
    .await?;
    Ok(Json(
        json!({"client_id":client,"nonce":nonce,"browser":browser}),
    ))
}
pub async fn nonce(State(s): State<AppState>) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let value = challenge(&mut tx, None).await?;
    tx.commit().await?;
    Ok(value)
}
pub async fn link_nonce(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let value = challenge(&mut tx, Some(&actor.sid)).await?;
    tx.commit().await?;
    Ok(value)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum TotpAction {
    Enroll,
    Disable,
    Regenerate,
}

impl TotpAction {
    pub(super) fn scope(self) -> &'static str {
        match self {
            Self::Enroll => "totp:enroll",
            Self::Disable => "totp:disable",
            Self::Regenerate => "totp:regenerate",
        }
    }
}

pub(super) async fn require_passwordless(tx: &mut Tx, uid: i64) -> Result<()> {
    let eligible: bool = sqlx::query_scalar(
        "SELECT password_hash='!google' AND email_verified_at IS NOT NULL
         AND google_sub IS NOT NULL AND (locked_until IS NULL OR locked_until<=now())
         FROM users WHERE id=$1",
    )
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    if !eligible {
        return Err(Failure::Unauthorized);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FirstPassword {
    new_password: String,
    #[serde(default)]
    email_code: String,
    #[serde(default)]
    totp: String,
}

pub(super) async fn set_password(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<FirstPassword>,
) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    require_passwordless(&mut tx, actor.uid).await?;
    if totp::enabled(&mut tx, actor.uid).await? {
        tx = totp::check(tx, actor.uid, &req.totp, totp::Proof::Required).await?;
    } else {
        tx = email::check(tx, actor.uid, "password_set", &req.email_code).await?;
        email::consume(&mut tx, actor.uid, "password_set").await?;
    }
    let hash = identity::hash(req.new_password).await?;
    let updated = sqlx::query(
        "UPDATE users SET password_hash=$1,updated_at=now(),failed_logins=0,
         failure_window=NULL,locked_until=NULL WHERE id=$2 AND password_hash='!google'",
    )
    .bind(hash)
    .bind(actor.uid)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Failure::Conflict);
    }
    sqlx::query("DELETE FROM account_totp WHERE user_id=$1 AND NOT enabled")
        .bind(actor.uid)
        .execute(&mut *tx)
        .await?;
    sessions::security_changed(&mut tx, &actor, "password_set").await?;
    tx.commit().await?;
    Ok(Json(json!({"password_set":true})))
}

#[derive(Deserialize)]
pub(super) struct TotpChallenge {
    action: TotpAction,
}

pub(super) async fn totp_nonce(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<TotpChallenge>,
) -> Result<Json<Value>> {
    reauth_nonce(&s, &h, req.action.scope()).await
}

async fn reauth_nonce(s: &AppState, h: &HeaderMap, scope: &str) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, h).await?;
    let value = challenge(&mut tx, Some(&format!("{scope}:{}", actor.sid))).await?;
    tx.commit().await?;
    Ok(value)
}

pub(super) async fn prove_passwordless(
    s: &AppState,
    h: &HeaderMap,
    req: Credential,
    scope: &str,
) -> Result<(Actor, Tx)> {
    let claims = req.verify().await?;
    let (actor, mut tx) = authorize(&s.db, h).await?;
    let matches: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND password_hash='!google'
         AND email_verified_at IS NOT NULL AND google_sub=$2 AND lower(btrim(email))=$3
         AND (locked_until IS NULL OR locked_until<=now()))",
    )
    .bind(actor.uid)
    .bind(&claims.sub)
    .bind(&claims.email)
    .fetch_one(&mut *tx)
    .await?;
    if !matches {
        return Err(Failure::Unauthorized);
    }
    req.consume(&mut tx, &claims, Some(&format!("{scope}:{}", actor.sid))).await?;
    Ok((actor, tx))
}

static KEYS: Mutex<Option<(Instant, Duration, JwkSet)>> = Mutex::const_new(None);
async fn key(kid: &str) -> Result<DecodingKey> {
    let mut cache = KEYS.lock().await;
    if cache.as_ref().is_none_or(|(at, ttl, keys)| {
        at.elapsed() >= *ttl || (keys.find(kid).is_none() && at.elapsed() > Duration::from_secs(60))
    }) {
        let response = email::client()?
            .get(email::endpoint(
                "https://www.googleapis.com/oauth2/v3/certs",
                "certs",
            ))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| Failure::Busy)?;
        let ttl = response
            .headers()
            .get("cache-control")
            .and_then(|s| s.to_str().ok())
            .and_then(|s| {
                s.split(',')
                    .find_map(|v| v.trim().strip_prefix("max-age=")?.parse::<u64>().ok())
            })
            .unwrap_or(300);
        let keys = response.json().await.map_err(|_| Failure::Busy)?;
        *cache = Some((Instant::now(), Duration::from_secs(ttl), keys));
    }
    let jwk = cache
        .as_ref()
        .and_then(|(_, _, keys)| keys.find(kid))
        .ok_or(Failure::Unauthorized)?;
    DecodingKey::from_jwk(jwk).map_err(|_| Failure::Unauthorized)
}

#[derive(Deserialize)]
pub struct Credential {
    credential: String,
    browser: String,
    password: Option<String>,
    #[serde(default)]
    totp: String,
}
#[derive(Deserialize)]
struct Claims {
    sub: String,
    email: String,
    email_verified: bool,
    nonce: String,
    iat: i64,
    exp: i64,
    azp: Option<String>,
}
impl Credential {
    async fn verify(&self) -> Result<Claims> {
        let client = client_id()?;
        let header = decode_header(&self.credential).map_err(|_| Failure::Unauthorized)?;
        if header.alg != Algorithm::RS256 || self.browser.len() != 32 {
            return Err(Failure::Unauthorized);
        }
        let key = key(&header.kid.ok_or(Failure::Unauthorized)?).await?;
        let mut policy = Validation::new(Algorithm::RS256);
        policy.set_issuer(&["accounts.google.com", "https://accounts.google.com"]);
        policy.set_audience(&[&client]);
        policy.set_required_spec_claims(&["iss", "aud", "exp", "sub"]);
        policy.leeway = 0;
        let mut claims = decode::<Claims>(&self.credential, &key, &policy)
            .map_err(|_| Failure::Unauthorized)?
            .claims;
        claims.email = identity::email(&claims.email).map_err(|_| Failure::Unauthorized)?;
        let now = chrono::Utc::now().timestamp();
        if !claims.email_verified
            || !claims.email.ends_with("@gmail.com")
            || claims.sub.is_empty()
            || claims.sub.len() > 255
            || claims.azp.as_ref().is_some_and(|v| v != &client)
            || claims.exp <= now
            || claims.iat > now + 30
            || claims.iat < now - 330
        {
            return Err(Failure::Unauthorized);
        }
        Ok(claims)
    }
    async fn consume(&self, tx: &mut Tx, claims: &Claims, sid: Option<&str>) -> Result<()> {
        let n = sqlx::query(
            "DELETE FROM google_challenges WHERE nonce_hash=$1 AND browser_hash=$2
             AND session_id IS NOT DISTINCT FROM $3 AND expires_at>now()",
        )
        .bind(digest(claims.nonce.as_bytes()))
        .bind(digest(self.browser.as_bytes()))
        .bind(sid)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Err(Failure::Unauthorized);
        }
        Ok(())
    }
}

pub async fn sign_in(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Credential>,
) -> Result<Json<Value>> {
    let claims = req.verify().await?;
    let mut tx = s.db.begin().await?;
    req.consume(&mut tx, &claims, None).await?;
    let existing = sqlx::query_as::<_, User>("SELECT * FROM users WHERE google_sub=$1 FOR UPDATE")
        .bind(&claims.sub)
        .fetch_optional(&mut *tx)
        .await?;
    let user = if let Some(user) = existing {
        lock(&mut tx, user.id).await?;
        if user_service::is_revoked(user.id) || !user.email.eq_ignore_ascii_case(&claims.email) {
            return Err(Failure::Unauthorized);
        }
        user
    } else {
        // The unique email constraint rejects implicit linking to any existing identity.
        let user = create(
            &mut tx,
            &h,
            &claims.email,
            &claims.email,
            None,
            None,
            "!google",
        )
        .await?;
        sqlx::query("UPDATE users SET google_sub=$1,email_verified_at=now() WHERE id=$2")
            .bind(claims.sub)
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
        user
    };
    login_mfa::begin(tx, &h, &user).await
}

pub async fn link(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(mut req): JsonBody<Credential>,
) -> Result<Json<Value>> {
    let claims = req.verify().await?;
    let (actor, tx) = authorize(&s.db, &h).await?;
    let mut tx = sessions::prove(tx, actor.uid, req.password.take().ok_or(Failure::Input)?).await?;
    req.consume(&mut tx, &claims, Some(&actor.sid)).await?;
    let mut tx = totp::check(tx, actor.uid, &req.totp, totp::Proof::Current).await?;
    let n = sqlx::query(
        "UPDATE users SET google_sub=$1,email_verified_at=now() WHERE id=$2
        AND lower(btrim(email))=$3 AND google_sub IS NULL",
    )
    .bind(claims.sub)
    .bind(actor.uid)
    .bind(claims.email)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n != 1 {
        return Err(Failure::Conflict);
    }
    audit(&mut tx, actor.uid, "google_link").await?;
    tx.commit().await?;
    Ok(Json(json!({"linked":true})))
}
