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
        iam::name_ok(&input.name)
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
        .bind(&input.name)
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
    let name = input.name.clone();
    let result = authenticate(&app, &headers, input).await;
    if matches!(result, Err(Error::Auth)) {
        let mut conn = app.db.acquire().await?;
        iam::event(&mut conn, &name, "login", source_ip(&headers)?, "failed").await?;
    }
    result
}
async fn authenticate(app: &App, headers: &HeaderMap, input: Login) -> Result<Response> {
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
    let checked_hash = hash.clone();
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
    if sqlx::query("UPDATE admin_operators SET last_step=$2,last_active_at=now(),attempts=0 WHERE name=$1 AND enabled AND last_step<$2 AND factor=$3 AND password_hash=$4
        AND (cardinality(allowed_sources)=0 OR $5::text::inet <<= ANY(allowed_sources::cidr[]))")
        .bind(&input.name).bind(step).bind(factor).bind(checked_hash).bind(source_ip(headers)?).execute(&mut *tx).await?.rows_affected()!=1{return Err(Error::Auth)}
    sqlx::query("DELETE FROM admin_sessions WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO admin_sessions(token_hash,operator,expires_at) VALUES($1,$2,now()+interval '15 minutes')")
        .bind(digest(&token)).bind(&input.name).execute(&mut *tx).await?;
    iam::event(
        &mut tx,
        &input.name,
        "login",
        source_ip(headers)?,
        "applied",
    )
    .await?;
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
    restricted: bool,
    grants: roles::Grants,
    token_hash: Vec<u8>,
}
impl Actor {
    pub fn feature(&self, name: &str) -> bool {
        self.grants.features.iter().any(|f| f["id"] == name)
    }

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
    let rows=sqlx::query_as::<_,(String,String,Value,bool)>(
        "SELECT o.name,r.name,r.grants,cardinality(o.allowed_sources)>0 FROM admin_sessions s JOIN admin_operators o ON o.name=s.operator
         JOIN admin_memberships m ON m.operator=o.name JOIN admin_roles r ON r.name=m.role
         WHERE s.token_hash=$1 AND s.expires_at>now() AND o.enabled AND (cardinality(o.allowed_sources)=0 OR $2::text::inet <<= ANY(o.allowed_sources::cidr[])) ORDER BY r.name")
        .bind(&token_hash).bind(source_ip(headers)?).fetch_all(&app.db).await?;
    let name = rows.first().ok_or(Error::Auth)?.0.clone();
    let restricted = rows[0].3;
    let (roles, grants): (Vec<_>, Vec<_>) =
        rows.into_iter().map(|(_, role, g, _)| (role, g)).unzip();
    Ok(Actor {
        name,
        roles,
        restricted,
        grants: roles::effective(&grants)?,
        token_hash,
    })
}

pub async fn whoami(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    let actor = session(&app, &headers, false).await?;
    Ok(Json(
        json!({"operator":actor.name,"roles":actor.roles,"permissions":actor.grants.permissions,"features":actor.grants.features,"source":"iam","source_restricted":actor.restricted,"step_up":true}),
    ))
}

pub async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    let actor = session(&app, &headers, true).await?;
    let mut tx = app.db.begin().await?;
    sqlx::query("DELETE FROM admin_sessions WHERE token_hash=$1")
        .bind(actor.token_hash)
        .execute(&mut *tx)
        .await?;
    iam::event(
        &mut tx,
        &actor.name,
        "logout",
        source_ip(&headers)?,
        "applied",
    )
    .await?;
    tx.commit().await?;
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

pub async fn source(
    State(app): State<App>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<Response> {
    let ip = if app.trusted_proxy == Some(peer.ip()) {
        if req.headers().get_all("x-real-ip").iter().count() != 1 {
            return Err(Error::Denied);
        }
        req.headers()
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Denied)?
    } else {
        peer.ip()
    };
    req.headers_mut().insert(
        "x-admin-source",
        ip.to_string().parse().map_err(|_| Error::Denied)?,
    );
    let mut response = next.run(req).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}
fn source_ip(h: &HeaderMap) -> Result<&str> {
    h.get("x-admin-source")
        .and_then(|v| v.to_str().ok())
        .ok_or(Error::Denied)
}
