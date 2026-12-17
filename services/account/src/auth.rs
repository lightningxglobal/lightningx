use super::*;
use lightning_domain::user::models::User;
use serde_json::Value;

#[derive(Deserialize)]
pub struct Register {
    email: String,
    #[serde(alias = "username")]
    login: Option<String>,
    phone: Option<String>,
    password: String,
    full_name: Option<String>,
    #[serde(alias = "operationId")]
    operation_id: Option<String>,
}

pub async fn create(
    tx: &mut Tx,
    h: &HeaderMap,
    email: &str,
    login: &str,
    phone: Option<&str>,
    full_name: Option<&str>,
    hash: &str,
) -> Result<User> {
    let demo = std::env::var("ACCOUNT_DEMO_FUNDS").as_deref() == Ok("1")
        && std::env::var("EXCHANGE_ENV").as_deref() != Ok("production");
    let user=sqlx::query_as::<_,User>("INSERT INTO users(email,login_name,phone,password_hash,full_name,registration_ip,security_version,verification_required)
        VALUES ($1,$2,$3,$4,$5,$6,1,$7) RETURNING *")
        .bind(email).bind(login).bind(phone).bind(hash).bind(full_name)
        .bind(h.get("x-real-ip").and_then(|v|v.to_str().ok())).bind(!demo).fetch_one(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO accounts(user_id,asset,balance_atoms,frozen_atoms) VALUES($1,'USDT',$2,0)",
    )
    .bind(user.id)
    .bind(if demo { 1_000_000_000_000i64 } else { 0 })
    .execute(&mut **tx)
    .await?;
    audit(tx, user.id, "register").await?;
    Ok(user)
}

pub async fn handle_register(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Register>,
) -> Result<Response> {
    let email = identity::email(&req.email)?;
    let login = match req.login.as_deref() {
        None => email.clone(),
        Some(name) => identity::login(name)?,
    };
    if login.contains('@') && login != email {
        return Err(Failure::Input);
    }
    let phone = req
        .phone
        .as_deref()
        .filter(|v| !v.is_empty())
        .map(identity::phone)
        .transpose()?;
    let operation = h
        .get("idempotency-key")
        .map(|v| v.to_str().map_err(|_| Failure::Input))
        .transpose()?
        .or(req.operation_id.as_deref());
    if operation.is_some_and(|v| v.is_empty() || v.len() > 128) {
        return Err(Failure::Input);
    }
    let fingerprint = user_service::operation_fingerprint(
        &serde_json::to_vec(&(&email, &login, &phone, &req.full_name, &req.password)).unwrap(),
    );
    let hash = identity::hash(req.password).await?;
    let mut tx = s.db.begin().await?;
    if let Some(id) = operation {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,42))")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if let Some((saved,user))=sqlx::query_as::<_,(Vec<u8>,String)>("SELECT fingerprint,result_id FROM account_operations WHERE owner_id=0 AND kind='register' AND operation_id=$1")
            .bind(id).fetch_optional(&mut *tx).await? {
            if saved!=fingerprint{return Err(Failure::Conflict)}
            return Ok(Json(json!({"account_id":user,"replayed":true})).into_response())
        }
    }
    let user = create(
        &mut tx,
        &h,
        &email,
        &login,
        phone.as_deref(),
        req.full_name.as_deref(),
        &hash,
    )
    .await?;
    if let Some(id) = operation {
        sqlx::query("INSERT INTO account_operations VALUES (0,'register',$1,$2,$3)")
            .bind(id)
            .bind(fingerprint)
            .bind(user.id.to_string())
            .execute(&mut *tx)
            .await?;
    }
    let grant = sessions::issue(&mut tx, &h, &user).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(grant)).into_response())
}

#[derive(Deserialize)]
pub struct Login {
    #[serde(alias = "email", alias = "username")]
    login: String,
    password: String,
}

pub async fn handle_login(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Login>,
) -> Result<Json<Value>> {
    let name = req.login.trim().to_ascii_lowercase();
    let stored = sqlx::query_as::<_, (i64, String)>(
        "SELECT id,password_hash FROM users WHERE
        lower(btrim(email))=$1 OR login_name=$1",
    )
    .bind(&name)
    .fetch_optional(&*s.db)
    .await?;
    let (uid, hash) = stored.unwrap_or_default();
    let valid = identity::verify(req.password.clone(), hash.clone()).await?;
    let upgrade = if valid && (hashing::upgrade(&hash) || hash.starts_with("pbkdf2-") || (hash.starts_with("$2") && req.password.len() < 72)) {
        Some(identity::derive(req.password).await?)
    } else { None };
    if uid == 0 || user_service::is_revoked(uid) {
        return Err(Failure::Unauthorized);
    }
    let mut tx = s.db.begin().await?;
    lock(&mut tx, uid).await?;
    let user=sqlx::query_as::<_,User>("SELECT * FROM users WHERE id=$1 AND password_hash=$2
        AND (login_name=$3 OR lower(btrim(email))=$3) AND (locked_until IS NULL OR locked_until<=now())")
        .bind(uid).bind(hash).bind(name).fetch_optional(&mut *tx).await?.ok_or(Failure::Unauthorized)?;

    if !valid {
        return password_failed(tx, uid, Some(&h)).await;
    }
    sqlx::query(
        "UPDATE users SET failed_logins=0,failure_window=NULL,locked_until=NULL,
        security_version=greatest(security_version,1),password_hash=coalesce($2,password_hash) WHERE id=$1",
    )
    .bind(uid).bind(upgrade)
    .execute(&mut *tx)
    .await?;
    login_mfa::begin(&s.db, tx, &h, &user).await
}

pub async fn password_failed<T>(mut tx: Tx, uid: i64, h: Option<&HeaderMap>) -> Result<T> {
    sqlx::query("UPDATE users SET
            failed_logins=CASE WHEN failure_window>now()-interval '15 minutes' THEN failed_logins+1 ELSE 1 END,
            failure_window=CASE WHEN failure_window>now()-interval '15 minutes' THEN failure_window ELSE now() END,
            locked_until=CASE WHEN failure_window>now()-interval '15 minutes' AND failed_logins>=4 THEN now()+interval '15 minutes' END
            WHERE id=$1").bind(uid).execute(&mut *tx).await?;
    if let Some(headers) = h {
        history::login(&mut tx, uid, headers, "login_failed").await?;
    } else {
        audit(&mut tx, uid, "password_check_failed").await?;
    }
    tx.commit().await?;
    Err(Failure::Unauthorized)
}

#[derive(Deserialize,Default)]
#[serde(deny_unknown_fields)]
pub struct Selection {account_id:Option<String>}
pub async fn handle_refresh(State(s): State<AppState>, h: HeaderMap,body:axum::body::Bytes) -> Result<Json<Value>> {
    let selection:Selection=if body.is_empty(){Selection::default()}else{serde_json::from_slice(&body).map_err(|_|Failure::Input)?};
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id=$1")
        .bind(actor.uid)
        .fetch_one(&mut *tx)
        .await?;
    let read_only=sessions::read_only(&mut tx,user.id).await?;
    let trading=match selection.account_id {
        None=>actor.trading,
        Some(id)=>id.parse::<i64>().map_err(|_|Failure::Input)?,
    };
    if trading!=actor.uid && !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND owner_id=$2 AND NOT admin_frozen)")
        .bind(trading).bind(actor.uid).fetch_one(&mut *tx).await? {return Err(Failure::NotFound)}
    let token = user_service::issue_session(&user, actor.sid, actor.absolute,read_only,trading)
        .map_err(|_| Failure::Internal)?;
    audit(&mut tx, actor.uid, "token_refresh").await?;
    tx.commit().await?;
    Ok(Json(json!({"token":token,"account_id":trading.to_string()})))
}
