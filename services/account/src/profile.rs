use super::*;
use lightning_domain::user::models::User;
use serde_json::Value;

pub async fn handle_get_profile(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let row:Value=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'email',email,'login',login_name,'phone',phone,
        'totp_enabled',EXISTS(SELECT 1 FROM account_totp WHERE user_id=users.id AND enabled),
        'password_set',password_hash<>'!google','email_verified',email_verified_at IS NOT NULL,'google_linked',google_sub IS NOT NULL,
        'full_name',full_name,'kyc_status',kyc_status,'registration_ip',registration_ip,'created_at',created_at,
        'updated_at',updated_at) FROM users WHERE id=$1").bind(actor.uid).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(row))
}

#[derive(Deserialize)]
pub struct UpdateProfileRequest {
    full_name: Option<String>,
}

pub async fn handle_update_profile(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<UpdateProfileRequest>,
) -> Result<Json<User>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let user=sqlx::query_as("UPDATE users SET full_name=coalesce($1,full_name), updated_at=now() WHERE id=$2 RETURNING *")
        .bind(req.full_name).bind(actor.uid).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(user))
}

#[derive(Deserialize)]
pub struct KycRequest {
    full_name: String,
}

pub async fn handle_submit_kyc(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<KycRequest>,
) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let name = req.full_name.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(Failure::Input);
    }
    let updated=sqlx::query("UPDATE users SET full_name=$1,kyc_status='PENDING',updated_at=now() WHERE id=$2 AND kyc_status='NONE'")
        .bind(name).bind(actor.uid).execute(&mut *tx).await?.rows_affected();
    if updated != 1 {
        return Err(Failure::Conflict);
    }
    audit(&mut tx, actor.uid, "kyc_submit").await?;
    tx.commit().await?;
    Ok(Json(
        json!({"kyc_status":"PENDING","message":"KYC submitted, pending review"}),
    ))
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    current_password: String,
    #[serde(default)]
    totp: String,
    new_password: String,
}

pub async fn replace_password(tx: &mut Tx, uid: i64, hash: &str) -> Result<()> {
    sqlx::query("UPDATE users SET password_hash=$1,updated_at=now(),failed_logins=0,failure_window=NULL,
        locked_until=NULL,withdrawal_blocked_until=greatest(withdrawal_blocked_until,now()+interval '24 hours') WHERE id=$2")
        .bind(hash).bind(uid).execute(&mut **tx).await?;
    sessions::invalidate(tx, uid, true).await
}

pub async fn handle_change_password(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<ChangePasswordRequest>,
) -> Result<Json<Value>> {
    let (actor, tx) = authorize(&s.db, &h).await?;
    let tx = sessions::prove(tx, actor.uid, req.current_password).await?;
    let mut tx = totp::check(tx, actor.uid, &req.totp, totp::Proof::Current).await?;
    let hash = identity::hash(req.new_password).await?;
    replace_password(&mut tx, actor.uid, &hash).await?;
    audit(&mut tx, actor.uid, "password_changed").await?;
    tx.commit().await?;
    Ok(Json(json!({"message":"Password updated"})))
}
