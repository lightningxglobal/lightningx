use super::*;
use lightning_domain::user::models::User;
use serde_json::Value;
use std::sync::OnceLock;
use webauthn_rs::prelude::*;

static RP: OnceLock<Webauthn> = OnceLock::new();

pub fn initialize() -> anyhow::Result<()> {
    let Some(origin) = std::env::var_os("ACCOUNT_WEBAUTHN_ORIGIN") else {
        return Ok(());
    };
    let origin = Url::parse(&origin.to_string_lossy())?;
    let host = origin
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("missing WebAuthn host"))?;
    anyhow::ensure!(
        origin.scheme() == "https" || (origin.scheme() == "http" && host == "localhost"),
        "WebAuthn requires HTTPS or localhost"
    );
    let rp = WebauthnBuilder::new(host, &origin)?
        .rp_name("LightningX")
        .build()?;
    RP.set(rp)
        .map_err(|_| anyhow::anyhow!("WebAuthn already configured"))
}

fn rp() -> Result<&'static Webauthn> {
    RP.get().ok_or(Failure::NotFound)
}

async fn challenge(
    tx: &mut Tx,
    h: &HeaderMap,
    binding: Option<(&str, i64, Uuid)>,
    state: impl serde::Serialize,
    options: impl serde::Serialize,
) -> Result<Json<Value>> {
    let ticket = Uuid::new_v4();

    sqlx::query("INSERT INTO account_webauthn(ticket,registration_sid,security_version,handle,source,summary,state)
                 VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(ticket).bind(binding.map(|b| b.0)).bind(binding.map(|b| b.1)).bind(binding.map(|b| b.2))
        .bind(sessions::source(h)).bind(sessions::summary(h)).bind(json!(state)).execute(&mut **tx).await?;
    Ok(Json(json!({"ticket":ticket,"options":options})))
}

pub async fn list(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let keys: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id::text,'created_at',created_at,
        'name',display_name,'last_used',last_used) FROM account_passkeys WHERE user_id=$1 ORDER BY id DESC",
    )
    .bind(a.uid)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"enabled":RP.get().is_some(),"keys":keys})))
}

async fn owner(tx: &mut Tx, uid: i64) -> Result<(String, i64)> {
    sqlx::query_as("SELECT email,security_version FROM users WHERE id=$1 AND email_verified_at IS NOT NULL
        AND (password_hash<>'!google' OR google_sub IS NOT NULL) AND (locked_until IS NULL OR locked_until<=now())")
        .bind(uid).fetch_optional(&mut **tx).await?.ok_or(Failure::Unauthorized)
}

pub async fn register_start(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let (email, version) = owner(&mut tx, a.uid).await?;
    let rows: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT handle,credential_id FROM account_passkeys WHERE user_id=$1")
            .bind(a.uid)
            .fetch_all(&mut *tx)
            .await?;
    let handle = rows.first().map(|r| r.0).unwrap_or_else(Uuid::new_v4);
    let exclude = rows.into_iter().map(|r| r.1.into()).collect();
    let (options, state) = rp()?
        .start_passkey_registration(handle, &email, &email, Some(exclude))
        .map_err(|_| Failure::Input)?;
    let mut options = json!(options);
    let selection = &mut options["publicKey"]["authenticatorSelection"];
    selection["residentKey"] = json!("required");
    selection["requireResidentKey"] = json!(true);
    let result = challenge(&mut tx, &h, Some((&a.sid, version, handle)), state, options).await?;
    tx.commit().await?;
    Ok(result)
}

#[derive(Deserialize)]
pub struct Registration {
    ticket: Uuid,
    credential: RegisterPublicKeyCredential,
    #[serde(default)]
    name: String,
    code: String,
}

pub async fn register_finish(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Registration>,
) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let name = label(&req.name)?;
    let (_, version) = owner(&mut tx, a.uid).await?;
    let (state, handle): (sqlx::types::Json<PasskeyRegistration>, Uuid) = sqlx::query_as(
        "DELETE FROM account_webauthn WHERE ticket=$1 AND registration_sid=$2 AND security_version=$3
         AND source=$4 AND summary=$5 AND expires_at>now() RETURNING state,handle")
        .bind(req.ticket).bind(&a.sid).bind(version).bind(sessions::source(&h)).bind(sessions::summary(&h))
        .fetch_optional(&mut *tx).await?.ok_or(Failure::Unauthorized)?;
    let key = rp()?
        .finish_passkey_registration(&req.credential, &state.0)
        .map_err(|_| Failure::Unauthorized)?;
    let mut tx = Action::AddPasskey
        .check(tx, a.uid, None, &req.code, &req.code)
        .await?;
    sqlx::query(
        "INSERT INTO account_passkeys(user_id,handle,credential_id,credential,display_name) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(a.uid)
    .bind(handle)
    .bind(key.cred_id().as_slice())
    .bind(json!(key))
    .bind(name)
    .execute(&mut *tx)
    .await?;
    sessions::security_changed(&mut tx, &a, "passkey_added").await?;
    tx.commit().await?;
    Ok(Json(json!({"added":true})))
}

#[derive(Deserialize)]
pub struct Remove {
    id: String,
    code: String,
}

pub async fn remove(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Remove>,
) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    owner(&mut tx, a.uid).await?;
    let mut tx = Action::RemovePasskey
        .check(tx, a.uid, None, &req.code, &req.code)
        .await?;
    if sqlx::query("DELETE FROM account_passkeys WHERE user_id=$1 AND id=$2")
        .bind(a.uid)
        .bind(req.id.parse::<i64>().map_err(|_| Failure::Input)?)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        != 1
    {
        return Err(Failure::NotFound);
    }
    sessions::security_changed(&mut tx, &a, "passkey_removed").await?;
    tx.commit().await?;
    Ok(Json(json!({"removed":true})))
}

fn label(value: &str) -> Result<&str> {
    let name = value.trim();
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Failure::Input);
    }
    Ok(name)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rename {
    id: String,
    name: String,
}

// Renaming changes display metadata only, never credentials or privileges.
pub async fn rename(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Rename>,
) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    let name = label(&req.name)?;
    let id = req.id.parse::<i64>().map_err(|_| Failure::Input)?;
    if sqlx::query("UPDATE account_passkeys SET display_name=$1 WHERE user_id=$2 AND id=$3")
        .bind(name)
        .bind(actor.uid)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        != 1
    {
        return Err(Failure::NotFound);
    }
    audit(&mut tx, actor.uid, "passkey_renamed").await?;
    tx.commit().await?;
    Ok(Json(json!({"id":req.id,"name":name})))
}
#[test]
fn labels_are_short_and_single_line() {
    assert_eq!(label(" Laptop ").unwrap(), "Laptop");
    assert!(label("first\nsecond").is_err());
    assert!(label(&"A".repeat(65)).is_err());
}

pub async fn login_start(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (options, state) = rp()?
        .start_discoverable_authentication()
        .map_err(|_| Failure::Busy)?;
    let mut tx = s.db.begin().await?;
    let result = challenge(&mut tx, &h, None, state, options).await?;
    tx.commit().await?;
    Ok(result)
}

#[derive(Deserialize)]
pub struct Assertion {
    ticket: Uuid,
    credential: PublicKeyCredential,
}

pub async fn login_finish(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Assertion>,
) -> Result<Json<Value>> {
    let state: sqlx::types::Json<DiscoverableAuthentication> = sqlx::query_scalar(
        "DELETE FROM account_webauthn WHERE ticket=$1 AND registration_sid IS NULL
         AND source=$2 AND summary=$3 AND expires_at>now() RETURNING state",
    )
    .bind(req.ticket)
    .bind(sessions::source(&h))
    .bind(sessions::summary(&h))
    .fetch_optional(&*s.db)
    .await?
    .ok_or(Failure::Unauthorized)?;
    let (handle, id) = rp()?
        .identify_discoverable_authentication(&req.credential)
        .map_err(|_| Failure::Unauthorized)?;
    let uid: i64 = sqlx::query_scalar(
        "SELECT user_id FROM account_passkeys WHERE handle=$1 AND credential_id=$2",
    )
    .bind(handle)
    .bind(id)
    .fetch_optional(&*s.db)
    .await?
    .ok_or(Failure::Unauthorized)?;
    if user_service::is_revoked(uid) {
        return Err(Failure::Unauthorized);
    }
    let mut tx = s.db.begin().await?;
    lock(&mut tx, uid).await?;
    let user: User = sqlx::query_as(
        "SELECT * FROM users WHERE id=$1 AND (locked_until IS NULL OR locked_until<=now())",
    )
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Failure::Unauthorized)?;
    let (mut key, last): (sqlx::types::Json<Passkey>, i64) = sqlx::query_as(
        "SELECT credential,sign_count FROM account_passkeys WHERE user_id=$1 AND handle=$2 AND credential_id=$3")
        .bind(uid).bind(handle).bind(id).fetch_optional(&mut *tx).await?.ok_or(Failure::Unauthorized)?;
    let result = rp()?
        .finish_discoverable_authentication(
            &req.credential,
            state.0,
            &[DiscoverableKey::from(&key.0)],
        )
        .map_err(|_| Failure::Unauthorized)?;
    let count = i64::from(result.counter());
    if !result.user_verified() || (last > 0 && count <= last) {
        return Err(Failure::Unauthorized);
    }
    key.update_credential(&result)
        .ok_or(Failure::Unauthorized)?;
    sqlx::query("UPDATE account_passkeys SET credential=$2,last_used=now(),sign_count=$3 WHERE credential_id=$1")
        .bind(id).bind(key).bind(count).execute(&mut *tx).await?;
    login_mfa::begin(&s.db, tx, &h, &user).await
}
