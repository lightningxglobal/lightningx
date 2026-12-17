use super::*;
use credentials::{digest, matching_step};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Login {
    name: String,
    password: String,
    code: String,
}

pub async fn bootstrap(db: &PgPool, key: &[u8]) -> anyhow::Result<()> {
    let input: Login = serde_json::from_reader(std::io::stdin().lock())?;
    let seed = data_encoding::BASE32_NOPAD.decode(input.code.as_bytes())?;
    anyhow::ensure!(
        !input.name.is_empty()
            && input.name.len() <= 64
            && input
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            && seed.len() >= 20
            && input.password.len() >= 12
            && input.password.len() <= 256,
        "invalid operator, password or seed"
    );
    let hash = credentials::hash(&input.password)?;
    let sealed = credentials::seal(key, &input.name, &seed)?;
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE admin_operators IN EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    anyhow::ensure!(
        !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM admin_operators)")
            .fetch_one(&mut *tx)
            .await?,
        "already initialized"
    );
    for (role, grants) in &roles::CATALOG.roles {
        sqlx::query("INSERT INTO admin_roles(name,grants,builtin) VALUES($1,$2,true)")
            .bind(role)
            .bind(grants)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO admin_operators(name,password_hash,factor) VALUES($1,$2,$3)")
        .bind(&input.name)
        .bind(hash)
        .bind(sealed)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO admin_memberships(operator,role) VALUES($1,'super-admin')")
        .bind(input.name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

fn check_origin(app: &App, h: &HeaderMap) -> Result<()> {
    if h.get(header::ORIGIN)
        .is_none_or(|v| v.as_bytes() != app.origin.as_bytes())
    {
        return Err(Error::Denied);
    }
    Ok(())
}

pub async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Result<Response> {
    check_origin(&app, &headers)?;
    if input.name.len() > 64 || input.password.len() > 256 || input.code.len() != 6 {
        return Err(Error::Auth);
    }
    let permit = app
        .hashing
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    let (hash,factor,last)=sqlx::query_as::<_,(String,Vec<u8>,i64)>(
        "UPDATE admin_operators SET
         attempts=CASE WHEN window_start<=now()-interval '1 minute' THEN 1 ELSE attempts+1 END,
         window_start=CASE WHEN window_start<=now()-interval '1 minute' THEN now() ELSE window_start END
         WHERE name=$1 AND enabled AND (attempts<5 OR window_start<=now()-interval '1 minute')
         RETURNING password_hash,factor,last_step")
        .bind(&input.name).fetch_optional(&app.db).await?.ok_or(Error::Auth)?;
    let valid = tokio::task::spawn_blocking(move || {
        let _guard = permit;
        credentials::verify(&input.password, &hash)
    })
    .await
    .map_err(|_| Error::Busy)?;
    if !valid {
        return Err(Error::Auth);
    }
    let seed = credentials::open(&app.key, &input.name, &factor)?;
    let step = matching_step(
        &seed,
        &input.code,
        chrono::Utc::now().timestamp() / 30,
        last,
    )
    .ok_or(Error::Auth)?;
    let token = credentials::token()?;
    let mut tx = app.db.begin().await?;
    if sqlx::query("UPDATE admin_operators SET last_step=$2,last_active_at=now(),attempts=0 WHERE name=$1 AND enabled AND last_step<$2 AND factor=$3")
        .bind(&input.name).bind(step).bind(factor).execute(&mut *tx).await?.rows_affected()!=1{return Err(Error::Auth)}
    sqlx::query("DELETE FROM admin_sessions WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO admin_sessions(token_hash,operator,expires_at) VALUES($1,$2,now()+interval '15 minutes')")
        .bind(digest(&token)).bind(input.name).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(cookies(&token, 900))
}

fn cookies(token: &str, seconds: u32) -> Response {
    let mut response = Json(json!({"ok":true})).into_response();
    let csrf = if token.is_empty() {
        String::new()
    } else {
        HEXLOWER.encode(&digest(token))
    };
    for cookie in [
        format!("__Host-admin={token}; HttpOnly"),
        format!("__Host-admin-csrf={csrf}"),
    ] {
        response.headers_mut().append(
            header::SET_COOKIE,
            format!("{cookie}; Secure; SameSite=Strict; Path=/; Max-Age={seconds}")
                .parse()
                .unwrap(),
        );
    }
    response
}

pub struct Actor {
    pub name: String,
    roles: Vec<String>,
    grants: roles::Grants,
    token_hash: Vec<u8>,
}
impl Actor {
    pub fn require(&self, permission: &str) -> Result<()> {
        if !self.grants.permissions.contains(permission) {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

pub async fn session(app: &App, headers: &HeaderMap, write: bool) -> Result<Actor> {
    let token = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(';')
                .find_map(|s| s.trim().strip_prefix("__Host-admin="))
        })
        .filter(|t| t.len() == 64)
        .ok_or(Error::Auth)?;
    let token_hash = digest(token);
    if write {
        check_origin(app, headers)?;
        if headers
            .get("x-csrf-token")
            .is_none_or(|v| v.as_bytes() != HEXLOWER.encode(&token_hash).as_bytes())
        {
            return Err(Error::Denied);
        }
    }
    let rows=sqlx::query_as::<_,(String,String,Value)>(
        "SELECT o.name,r.name,r.grants FROM admin_sessions s JOIN admin_operators o ON o.name=s.operator
         JOIN admin_memberships m ON m.operator=o.name JOIN admin_roles r ON r.name=m.role
         WHERE s.token_hash=$1 AND s.expires_at>now() AND o.enabled ORDER BY r.name")
        .bind(&token_hash).fetch_all(&app.db).await?;
    let name = rows.first().ok_or(Error::Auth)?.0.clone();
    let (roles, grants): (Vec<_>, Vec<_>) = rows.into_iter().map(|(_, role, g)| (role, g)).unzip();
    Ok(Actor {
        name,
        roles,
        grants: roles::effective(&grants)?,
        token_hash,
    })
}

pub async fn whoami(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    let actor = session(&app, &headers, false).await?;
    Ok(Json(
        json!({"operator":actor.name,"roles":actor.roles,"permissions":actor.grants.permissions,"features":actor.grants.features,"source":"iam","source_restricted":false}),
    ))
}

pub async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    let actor = session(&app, &headers, true).await?;
    sqlx::query("DELETE FROM admin_sessions WHERE token_hash=$1")
        .bind(actor.token_hash)
        .execute(&app.db)
        .await?;
    Ok(cookies("", 0))
}

pub async fn step_up(
    app: &App,
    actor: &Actor,
    headers: &HeaderMap,
    tx: &mut sqlx::PgConnection,
) -> Result<()> {
    let code = headers
        .get("x-admin-totp")
        .and_then(|v| v.to_str().ok())
        .ok_or(Error::Denied)?;
    let (factor,last)=sqlx::query_as::<_,(Vec<u8>,i64)>("UPDATE admin_operators SET
        attempts=CASE WHEN window_start<=now()-interval '1 minute' THEN 1 ELSE attempts+1 END,
        window_start=CASE WHEN window_start<=now()-interval '1 minute' THEN now() ELSE window_start END
        WHERE name=$1 AND enabled AND (attempts<5 OR window_start<=now()-interval '1 minute')
        RETURNING factor,last_step")
        .bind(&actor.name).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
    let seed = credentials::open(&app.key, &actor.name, &factor)?;
    let step = matching_step(&seed, code, chrono::Utc::now().timestamp() / 30, last)
        .ok_or(Error::Denied)?;
    if sqlx::query("UPDATE admin_operators SET last_step=$1, attempts=0 WHERE name=$2 AND last_step<$1 AND factor=$3 AND enabled
        AND EXISTS(SELECT FROM admin_sessions WHERE token_hash=$4 AND expires_at>now())")
        .bind(step).bind(&actor.name).bind(factor).bind(&actor.token_hash).execute(tx).await?.rows_affected()!=1{return Err(Error::Denied)}
    Ok(())
}
