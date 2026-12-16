#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_six_digits_and_replay() {
        let seed = b"12345678901234567890";
        assert_eq!(matching_step(seed, "287082", 1, -1), Some(1));
        assert_eq!(matching_step(seed, "287082", 1, 1), None);
        assert_eq!(matching_step(seed, "287082", 3, -1), None);
    }

    #[test]
    fn seed_encryption_binds_account_and_recovery_is_normalized() {
        let key = [7; 32];
        let encrypted = seal(&key, 7, b"12345678901234567890").unwrap();
        assert!(open(&key, 8, &encrypted).is_err());
        assert_eq!(open(&key, 7, &encrypted).unwrap(), b"12345678901234567890");
        assert_eq!(
            recovery_hash(7, "abcd2-eFGH3"),
            recovery_hash(7, "ABCD2EFGH3")
        );
        assert_ne!(
            recovery_hash(7, "ABCD2EFGH3"),
            recovery_hash(8, "ABCD2EFGH3")
        );
    }
}

use super::*;
use data_encoding::{BASE32_NOPAD, HEXLOWER};
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::Value;

fn key() -> Result<[u8; 32]> {
    let encoded = std::env::var("ACCOUNT_TOTP_KEY").map_err(|_| Failure::Busy)?;
    HEXLOWER
        .decode(encoded.as_bytes())
        .ok()
        .and_then(|raw| raw.try_into().ok())
        .ok_or(Failure::Busy)
}
fn cipher(key: &[u8]) -> Result<LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| Failure::Busy)
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut raw = [0; N];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| Failure::Internal)?;
    Ok(raw)
}
fn seal(key: &[u8], uid: i64, seed: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<12>()?;
    let mut buf = seed.to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(uid.to_be_bytes()),
            &mut buf,
        )
        .map_err(|_| Failure::Internal)?;
    Ok([nonce.as_slice(), &buf].concat())
}
fn open(key: &[u8], uid: i64, data: &[u8]) -> Result<Vec<u8>> {
    let (nonce, encrypted) = data.split_at_checked(12).ok_or(Failure::Busy)?;
    let mut buf = encrypted.to_vec();
    cipher(key)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| Failure::Busy)?,
            Aad::from(uid.to_be_bytes()),
            &mut buf,
        )
        .map(|v| v.to_vec())
        .map_err(|_| Failure::Busy)
}
fn matching_step(seed: &[u8], code: &str, step: i64, last: i64) -> Option<i64> {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, seed);
    (step - 1..=step + 1).rev().find(|&n| {
        if n <= last {
            return false;
        }
        let tag = hmac::sign(&key, &n.to_be_bytes());
        let bytes = tag.as_ref();
        let i = (bytes[19] & 15) as usize;
        let pin =
            (u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) & 0x7fff_ffff) % 1_000_000;
        format!("{pin:06}") == code
    })
}
fn recovery_hash(uid: i64, code: &str) -> Vec<u8> {
    user_service::operation_fingerprint(
        format!(
            "recovery:{uid}:{}",
            code.replace('-', "").to_ascii_uppercase()
        )
        .as_bytes(),
    )
}
async fn generate(tx: &mut Tx, uid: i64) -> Result<Vec<String>> {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut codes = Vec::new();
    sqlx::query("DELETE FROM account_recovery_codes WHERE user_id=$1")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    for _ in 0..10 {
        let code: String = random::<10>()?
            .iter()
            .map(|v| ALPHABET[(v % 32) as usize] as char)
            .collect();
        sqlx::query("INSERT INTO account_recovery_codes VALUES($1,$2)")
            .bind(uid)
            .bind(recovery_hash(uid, &code))
            .execute(&mut **tx)
            .await?;
        codes.push(code)
    }
    Ok(codes)
}
#[derive(Clone, Copy, PartialEq)]
pub enum Proof {
    Pending,
    Current,
    Required,
    OrRecovery,
}

// Called with the user row locked, before the protected mutation. Commit failed attempts only.
pub async fn check(mut tx: Tx, uid: i64, code: &str, proof: Proof) -> Result<Tx> {
    let row: Option<(Vec<u8>, i64, bool)> = sqlx::query_as(
        "SELECT encrypted_seed,last_step,coalesce(locked_until>now(),false)
        FROM account_totp WHERE user_id=$1 AND enabled=$2 AND (enabled OR pending_until>now())",
    )
    .bind(uid)
    .bind(proof != Proof::Pending)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((encrypted, last, locked)) = row else {
        return match proof {
            Proof::Pending => Err(Failure::Input),
            Proof::Required => Err(Failure::Unauthorized),
            Proof::Current | Proof::OrRecovery => Ok(tx),
        };
    };
    if locked || code.is_empty() {
        return Err(Failure::Unauthorized);
    }
    let seed = open(&key()?, uid, &encrypted)?;
    let step = matching_step(&seed, code, chrono::Utc::now().timestamp() / 30, last);
    let recovery = step.is_none()
        && proof == Proof::OrRecovery
        && code.len() >= 10
        && sqlx::query("DELETE FROM account_recovery_codes WHERE user_id=$1 AND digest=$2")
            .bind(uid)
            .bind(recovery_hash(uid, code))
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    if step.is_none() && !recovery {
        sqlx::query("UPDATE account_totp SET failures=CASE WHEN failure_since>now()-interval '5 minutes' THEN failures+1 ELSE 1 END,
         failure_since=CASE WHEN failure_since>now()-interval '5 minutes' THEN failure_since ELSE now() END,
         locked_until=CASE WHEN failure_since>now()-interval '5 minutes' AND failures>=4 THEN now()+interval '15 minutes' END
         WHERE user_id=$1").bind(uid).execute(&mut *tx).await?;
        tx.commit().await?;
        return Err(Failure::Unauthorized);
    }
    if recovery {
        audit(&mut tx, uid, "recovery_code_used").await?
    }
    sqlx::query("UPDATE account_totp SET failures=0,failure_since=NULL,locked_until=NULL,last_step=coalesce($2,last_step) WHERE user_id=$1")
        .bind(uid).bind(step).execute(&mut *tx).await?;
    Ok(tx)
}
#[derive(Deserialize)]
pub struct Input {
    google: Option<google::Credential>,
    #[serde(default)]
    password: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    email_code: String,
}
async fn prove(
    s: &AppState,
    h: &HeaderMap,
    req: &mut Input,
    action: google::TotpAction,
) -> Result<(Actor, Tx)> {
    if let Some(credential) = req.google.take() {
        return google::prove_totp(s, h, credential, action).await;
    }
    let (a, tx) = authorize(&s.db, h).await?;
    let tx = sessions::prove(tx, a.uid, std::mem::take(&mut req.password)).await?;
    Ok((a, tx))
}

pub async fn enroll(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(mut req): JsonBody<Input>,
) -> Result<Json<Value>> {
    let via_google = req.google.is_some();
    let (a, mut tx) = prove(&s, &h, &mut req, google::TotpAction::Enroll).await?;
    let email: String =
        sqlx::query_scalar("SELECT email FROM users WHERE id=$1 AND email_verified_at IS NOT NULL")
            .bind(a.uid)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Failure::Input)?;
    let raw = random::<20>()?;
    let rows=sqlx::query("INSERT INTO account_totp(user_id,encrypted_seed,pending_sid) VALUES ($1,$2,$3)
        ON CONFLICT(user_id) DO UPDATE SET encrypted_seed=excluded.encrypted_seed,pending_until=excluded.pending_until,pending_sid=excluded.pending_sid WHERE NOT account_totp.enabled")
        .bind(a.uid).bind(seal(&key()?,a.uid,&raw)?).bind(via_google.then_some(&a.sid)).execute(&mut *tx).await?.rows_affected();
    if rows == 0 {
        return Err(Failure::Conflict);
    }
    let seed = BASE32_NOPAD.encode(&raw);
    let label = email
        .replace("%", "%25")
        .replace("+", "%2B")
        .replace("@", "%40");
    let uri = format!(
        "otpauth://totp/LightningX:{label}?issuer=LightningX&algorithm=SHA1&digits=6&period=30&secret={seed}"
    );
    tx.commit().await?;
    Ok(Json(json!({"seed":seed,"uri":uri})))
}
pub async fn discard(State(s): State<AppState>, h: HeaderMap) -> Result<StatusCode> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    sqlx::query("DELETE FROM account_totp WHERE user_id=$1 AND NOT enabled AND (pending_sid IS NULL OR pending_sid=$2)")
        .bind(a.uid)
        .bind(&a.sid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn changed(tx: &mut Tx, a: &Actor, action: &str) -> Result<()> {
    sqlx::query("UPDATE users SET withdrawal_blocked_until=greatest(withdrawal_blocked_until,now()+interval '24 hours'),
        security_version=security_version+1 WHERE id=$1").bind(a.uid).execute(&mut **tx).await?;
    sqlx::query("UPDATE account_sessions SET revoked_at=CASE WHEN sid<>$2 THEN now() END,security_version=u.security_version
        FROM users u WHERE user_id=$1 AND u.id=$1 AND revoked_at IS NULL").bind(a.uid).bind(&a.sid).execute(&mut **tx).await?;
    audit(tx, a.uid, action).await
}
pub async fn confirm(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Input>,
) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let google: bool = sqlx::query_scalar(
        "SELECT pending_sid IS NOT NULL FROM account_totp t JOIN users u ON u.id=t.user_id
         WHERE u.id=$1 AND NOT t.enabled AND t.pending_until>now()
           AND (t.pending_sid IS NULL OR (t.pending_sid=$2 AND u.password_hash='!google'
                AND u.email_verified_at IS NOT NULL AND u.google_sub IS NOT NULL
                AND (u.locked_until IS NULL OR u.locked_until<=now())))",
    )
    .bind(a.uid)
    .bind(&a.sid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Failure::Unauthorized)?;
    if !google {
        tx = sessions::prove(tx, a.uid, req.password).await?;
        tx = email::check(tx, a.uid, "totp_confirm", &req.email_code).await?;
    }
    let mut tx = check(tx, a.uid, &req.code, Proof::Pending).await?;
    if !google {
        email::consume(&mut tx, a.uid, "totp_confirm").await?;
    }
    sqlx::query("UPDATE account_totp SET enabled=true,pending_sid=NULL WHERE user_id=$1")
        .bind(a.uid)
        .execute(&mut *tx)
        .await?;
    changed(&mut tx, &a, "totp_enabled").await?;
    let codes = generate(&mut tx, a.uid).await?;
    tx.commit().await?;
    Ok(Json(json!({"recovery_codes":codes})))
}
pub async fn disable(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(mut req): JsonBody<Input>,
) -> Result<Json<Value>> {
    let (a, mut tx) = prove(&s, &h, &mut req, google::TotpAction::Disable).await?;
    let recovery = req.code.len() >= 10;
    if recovery {
        tx = email::check(tx, a.uid, "totp_disable", &req.email_code).await?
    }
    let mut tx = check(tx, a.uid, &req.code, Proof::OrRecovery).await?;
    let n = sqlx::query("DELETE FROM account_totp WHERE user_id=$1 AND enabled")
        .bind(a.uid)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n != 1 {
        return Err(Failure::Input);
    }
    changed(&mut tx, &a, "totp_disabled").await?;
    tx.commit().await?;
    Ok(Json(json!({"enabled":false})))
}
pub async fn regenerate(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(mut req): JsonBody<Input>,
) -> Result<Json<Value>> {
    let (a, mut tx) = prove(&s, &h, &mut req, google::TotpAction::Regenerate).await?;
    if !enabled(&mut tx, a.uid).await? {
        return Err(Failure::Input);
    }
    let mut tx = check(tx, a.uid, &req.code, Proof::Current).await?;
    let codes = generate(&mut tx, a.uid).await?;
    audit(&mut tx, a.uid, "recovery_codes_regenerated").await?;
    tx.commit().await?;
    Ok(Json(json!({"recovery_codes":codes})))
}
pub async fn enabled(tx: &mut Tx, uid: i64) -> Result<bool> {
    Ok(
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM account_totp WHERE user_id=$1 AND enabled)",
        )
        .bind(uid)
        .fetch_one(&mut **tx)
        .await?,
    )
}
pub async fn remaining(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM account_recovery_codes WHERE user_id=$1")
            .bind(a.uid)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(Json(json!({"remaining":remaining})))
}
