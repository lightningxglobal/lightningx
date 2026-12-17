use super::*;
use lightning_domain::user::models::User;
use serde_json::Value;
use uuid::Uuid;

pub fn source(h: &HeaderMap) -> String {
    use std::net::IpAddr;
    match h
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok()?.parse::<IpAddr>().ok())
    {
        Some(IpAddr::V4(ip)) => ip.to_string(),
        Some(IpAddr::V6(ip)) => format!(
            "{}/64",
            std::net::Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64))
        ),
        None => String::new(),
    }
}

pub fn summary(h: &HeaderMap) -> String {
    h.get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}

pub async fn read_only(tx:&mut Tx,uid:i64)->Result<bool>{
    Ok(sqlx::query_scalar("SELECT verification_required AND email_verified_at IS NULL FROM users WHERE id=$1")
        .bind(uid).fetch_one(&mut **tx).await?)
}

pub async fn issue(tx: &mut Tx, h: &HeaderMap, user: &User) -> Result<Value> {
    notice::login(tx,user.id,&summary(h),&source(h)).await?;
    sqlx::query("INSERT INTO account_known_devices(user_id,summary,source) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(user.id).bind(summary(h)).bind(source(h)).execute(&mut **tx).await?;
    let sid = Uuid::new_v4().simple().to_string();
    let device = Uuid::new_v4().simple().to_string();
    let expiry=sqlx::query_scalar("INSERT INTO account_sessions(sid,user_id,device_id,summary,source,security_version)
        SELECT $1,id,$3,$4,$5,security_version FROM users WHERE id=$2 AND NOT self_frozen AND NOT admin_frozen
        RETURNING floor(extract(epoch from expires_at))::bigint")
        .bind(&sid).bind(user.id).bind(&device).bind(summary(h)).bind(source(h)).fetch_one(&mut **tx).await?;
    let token = user_service::issue_session(user, sid, expiry,read_only(tx,user.id).await?,user.id).map_err(|_| Failure::Internal)?;
    Ok(
        json!({"token":token,"user":user,"account_id":user.id.to_string(),"device_id":device,
        "counter_shard_id":lightning_domain::counter_shard::owner_shard_for_user_id(user.id)}),
    )
}

pub async fn list(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('device_id',device_id,
        'summary',summary,'source',source,'current',sid=$2,'login_at',started_at,
        'last_seen',last_seen,'expires_at',expires_at) FROM account_sessions WHERE user_id=$1
        AND revoked_at IS NULL AND expires_at>now() AND last_seen>now()-interval '30 minutes'
        ORDER BY started_at DESC,device_id",
    )
    .bind(actor.uid)
    .bind(actor.sid)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"sessions":rows})))
}

pub async fn logout(State(s): State<AppState>, h: HeaderMap) -> Result<StatusCode> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    sqlx::query("UPDATE account_sessions SET revoked_at=now() WHERE sid=$1")
        .bind(actor.sid)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, actor.uid, "logout").await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Proof {
    pub password: String,
    #[serde(default)]
    totp: String,
    pub device_id: Option<String>,
}

pub async fn prove(mut tx: Tx, uid: i64, password: String) -> Result<Tx> {
    let stored = sqlx::query_scalar("SELECT password_hash FROM users WHERE id=$1 AND (locked_until IS NULL OR locked_until<=now())")
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?.ok_or(Failure::Unauthorized)?;
    if !identity::verify(password, stored).await? {
        return password_failed(tx, uid).await;
    }
    Ok(tx)
}

pub async fn security_changed(tx: &mut Tx, a: &Actor, action: &str) -> Result<()> {
    sqlx::query("UPDATE users SET withdrawal_blocked_until=greatest(withdrawal_blocked_until,now()+interval '24 hours'),
        security_version=security_version+1 WHERE id=$1").bind(a.uid).execute(&mut **tx).await?;
    sqlx::query("UPDATE account_sessions SET revoked_at=CASE WHEN sid<>$2 THEN now() END,security_version=u.security_version
        FROM users u WHERE user_id=$1 AND u.id=$1 AND revoked_at IS NULL").bind(a.uid).bind(&a.sid).execute(&mut **tx).await?;
    audit(tx, a.uid, action).await
}

pub async fn invalidate(tx: &mut Tx, uid: i64, keys: bool) -> Result<()> {
    sqlx::query("UPDATE users SET security_version=security_version+1 WHERE id=$1")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE account_sessions SET revoked_at=now() WHERE user_id=$1 AND revoked_at IS NULL",
    )
    .bind(uid)
    .execute(&mut **tx)
    .await?;
    if keys {
        keys::disable(&mut *tx,uid,None).await?;
        sqlx::query("WITH revoked AS (DELETE FROM api_keys WHERE user_id=$1 RETURNING api_key)
            INSERT INTO account_revoked_keys(fingerprint) SELECT encode(sha256(convert_to(api_key,'UTF8')),'hex') FROM revoked
            ON CONFLICT DO NOTHING").bind(uid).execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn revoke(
    State(s): State<AppState>,
    h: HeaderMap,
    uri: axum::http::Uri,
    JsonBody(req): JsonBody<Proof>,
) -> Result<StatusCode> {
    let (actor, tx) = authorize(&s.db, &h).await?;
    let tx = prove(tx, actor.uid, req.password).await?;
    let mut tx = totp::check(tx, actor.uid, &req.totp, totp::Proof::Current).await?;
    let action = match uri.path() {
        "/api/auth/logout-all" => {
            invalidate(&mut tx, actor.uid, true).await?;
            "logout_all"
        }
        "/api/auth/sessions/revoke-others" => {
            sqlx::query("UPDATE account_sessions SET revoked_at=now() WHERE user_id=$1 AND sid<>$2 AND revoked_at IS NULL")
                .bind(actor.uid).bind(actor.sid).execute(&mut *tx).await?;
            "revoke_others"
        }
        _ => {
            let affected=sqlx::query("UPDATE account_sessions SET revoked_at=COALESCE(revoked_at,now()) WHERE user_id=$1 AND device_id=$2")
                .bind(actor.uid).bind(req.device_id.ok_or(Failure::Input)?).execute(&mut *tx).await?.rows_affected();
            if affected == 0 {
                return Err(Failure::NotFound);
            }
            "revoke_session"
        }
    };
    audit(&mut tx, actor.uid, action).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
