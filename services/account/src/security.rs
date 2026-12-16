use super::*;
use serde_json::Value;

#[derive(Deserialize)]
pub struct Sensitive {
    pub password: String,
    #[serde(default)]
    pub totp: String,
    #[serde(default)]
    pub email_code: String,
}

pub async fn prove(tx: Tx, uid: i64, proof: Sensitive) -> Result<Tx> {
    let tx = sessions::prove(tx, uid, proof.password).await?;
    totp::check(tx, uid, &proof.totp, totp::Proof::Current).await
}
pub async fn freeze(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Sensitive>,
) -> Result<Json<Value>> {
    let (a, tx) = authorize(&s.db, &h).await?;
    let mut tx = prove(tx, a.uid, req).await?;
    sqlx::query("UPDATE users SET self_frozen=true WHERE id=$1")
        .bind(a.uid)
        .execute(&mut *tx)
        .await?;
    sessions::invalidate(&mut tx, a.uid, true).await?;
    audit(&mut tx, a.uid, "self_frozen").await?;
    tx.commit().await?;
    Ok(Json(json!({"frozen":true})))
}

#[derive(Deserialize)]
pub struct Unfreeze {
    #[serde(alias = "email")]
    username: String,
    password: String,
    email_code: String,
    #[serde(default)]
    code: String,
}
pub async fn unfreeze(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<Unfreeze>,
) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let uid: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM users WHERE (login_name=$1 OR lower(btrim(email))=$1)
        AND self_frozen AND NOT admin_frozen AND email_verified_at IS NOT NULL
        AND (locked_until IS NULL OR locked_until<=now()) FOR UPDATE",
    )
    .bind(req.username.trim().to_ascii_lowercase())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(uid) = uid.filter(|id| !user_service::is_revoked(*id)) else {
        drop(tx);
        identity::verify(req.password, String::new()).await?;
        return Err(Failure::Unauthorized);
    };
    let tx = sessions::prove(tx, uid, req.password).await?;
    let tx = email::check(tx, uid, "unfreeze", &req.email_code)
        .await
        .map_err(|e| match e {
            Failure::Input => Failure::Unauthorized,
            _ => e,
        })?;
    let mut tx = totp::check(tx, uid, &req.code, totp::Proof::OrRecovery).await?;
    email::consume(&mut tx, uid, "unfreeze").await?;
    sqlx::query(
        "UPDATE users SET self_frozen=false,security_version=security_version+1 WHERE id=$1",
    )
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, uid, "self_unfrozen").await?;
    tx.commit().await?;
    Ok(Json(json!({"frozen":false})))
}

#[derive(Deserialize)]
pub struct Change {
    new_email: String,
    #[serde(flatten)]
    proof: Sensitive,
}
pub async fn change(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Change>,
) -> Result<Json<Value>> {
    let address = identity::email(&req.new_email)?;
    let (a, tx) = authorize(&s.db, &h).await?;
    let mut tx = sessions::prove(tx, a.uid, req.proof.password).await?;
    let verified:bool=sqlx::query_scalar("SELECT email_verified_at IS NOT NULL FROM users WHERE id=$1
        AND lower(btrim(email))<>$2 AND (email_changed_at IS NULL OR email_changed_at<=now()-interval '24 hours')")
        .bind(a.uid).bind(&address).fetch_optional(&mut *tx).await?.ok_or(Failure::Conflict)?;
    if verified {
        tx = email::check(tx, a.uid, "email_change", &req.proof.email_code).await?
    }
    let mut tx = totp::check(tx, a.uid, &req.proof.totp, totp::Proof::Current).await?;
    audit(&mut tx, a.uid, "email_changed").await?;
    sqlx::query("UPDATE users SET email=$2,login_name=CASE WHEN login_name=lower(btrim(email)) THEN $2 ELSE login_name END,
        google_sub=NULL,email_verified_at=NULL,email_changed_at=now(),verification_required=true WHERE id=$1")
        .bind(a.uid).bind(address).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM account_email_codes WHERE user_id=$1")
        .bind(a.uid)
        .execute(&mut *tx)
        .await?;
    sessions::invalidate(&mut tx, a.uid, true).await?;
    tx.commit().await?;
    Ok(Json(json!({"email_verified":false})))
}
