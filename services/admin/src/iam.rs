use super::*;
#[cfg(test)]
#[path = "iam_tests.rs"]
mod tests;
use axum::{extract::Path, http::Method};
use ipnet::IpNet;
use sqlx::{PgConnection, Row};
use std::net::IpAddr;

pub fn name_ok(name: &str) -> bool {
    addressable(name) && !name.bytes().any(|b| b.is_ascii_uppercase())
}
fn addressable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}
fn sources(raw: &[String]) -> Result<Vec<String>> {
    if raw.is_empty() || raw.len() > 20 {
        return Err(Error::Invalid);
    }
    raw.iter()
        .map(|s| {
            let net = s
                .parse::<IpNet>()
                .or_else(|_| s.parse::<IpAddr>().map(IpNet::from))
                .map_err(|_| Error::Invalid)?;
            if net.prefix_len() == 0 {
                return Err(Error::Invalid);
            }
            Ok(net.trunc().to_string())
        })
        .collect()
}
fn custom(raw: &Value) -> Result<Value> {
    let mut result = json!({"base":"read"});
    for f in raw.as_array().ok_or(Error::Invalid)? {
        let id = f["id"].as_str().ok_or(Error::Invalid)?;
        if f["tier"] == "none" || id == "base" {
            continue;
        }
        if !roles::customizable(id) || result.get(id).is_some() {
            return Err(Error::Invalid);
        }
        result[id] = f["tier"].clone();
    }
    if result.as_object().unwrap().len() < 2 {
        return Err(Error::Invalid);
    }
    roles::effective(std::slice::from_ref(&result)).map_err(|_| Error::Invalid)?;
    Ok(result)
}

#[derive(serde::Deserialize)]
struct Enrollment {
    name: String,
    seed: String,
}

pub async fn enroll(db: &PgPool, key: &[u8]) -> anyhow::Result<()> {
    let input: Enrollment = serde_json::from_reader(std::io::stdin().lock())?;
    let seed = data_encoding::BASE32_NOPAD.decode(input.seed.as_bytes())?;
    anyhow::ensure!(
        name_ok(&input.name) && seed.len() >= 20,
        "invalid operator or seed"
    );
    sqlx::query("INSERT INTO admin_enrollments(name,factor,expires_at) VALUES($1,$2,now()+interval '30 minutes')
        ON CONFLICT(name) DO UPDATE SET factor=excluded.factor,expires_at=excluded.expires_at WHERE admin_enrollments.expires_at<=now()")
        .bind(&input.name).bind(credentials::seal(key,&input.name,&seed)?).execute(db).await?
        .rows_affected().eq(&1).then_some(()).ok_or_else(||anyhow::anyhow!("enrollment already pending"))
}

pub async fn event(
    conn: &mut PgConnection,
    operator: &str,
    action: &str,
    target: &str,
    state: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,'iam',$2,$3,$4)")
        .bind(operator).bind(action).bind(target).bind(state).execute(conn).await?;
    Ok(())
}

async fn admins(conn: &mut PgConnection, name: Option<&str>) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('name',o.name,'status',CASE WHEN enabled THEN 'enabled' ELSE 'disabled' END,
        'source','iam','roles',ARRAY(SELECT role FROM admin_memberships WHERE operator=o.name ORDER BY role),
        'allowed_sources',allowed_sources,'note',note,'created_at',created_at,'last_active_at',coalesce(last_active_at::text,''))
        FROM admin_operators o WHERE ($1::text IS NULL OR o.name=$1) ORDER BY o.name").bind(name).fetch_all(conn).await?)
}
async fn role_list(conn: &mut PgConnection, name: Option<&str>) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT name,builtin,grants,created_at,(SELECT count(*) FROM admin_memberships WHERE role=r.name) AS members
        FROM admin_roles r WHERE ($1::text IS NULL OR name=$1) ORDER BY name").bind(name).fetch_all(conn).await?;
    rows.into_iter().map(|row|{
        let grants=roles::effective(&[row.get("grants")])?;
        Ok(json!({"name":row.get::<String,_>("name"),"kind":if row.get("builtin"){"builtin"}else{"custom"},
            "status":"active","features":grants.features,"permissions":grants.permissions,
            "created_at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),"user_count":row.get::<i64,_>("members").to_string()}))
    }).collect()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(default)]
    name: String,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    allowed_sources: Vec<String>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    reset_password: bool,
    #[serde(default)]
    features: Value,
    #[serde(rename = "ref", default)]
    ticket: String,
    reason: String,
}

async fn modify_role(
    conn: &mut PgConnection,
    actor: &str,
    change: &Change,
    create: bool,
) -> Result<Value> {
    let grants = custom(&change.features)?;
    let result = if create {
        sqlx::query("INSERT INTO admin_roles(name,grants) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(&change.name)
            .bind(grants)
            .execute(&mut *conn)
            .await?
    } else {
        sqlx::query(
            "UPDATE admin_roles SET grants=$2 WHERE name=$1 AND NOT builtin AND NOT EXISTS
            (SELECT FROM admin_memberships WHERE operator=$3 AND role=$1)",
        )
        .bind(&change.name)
        .bind(grants)
        .bind(actor)
        .execute(&mut *conn)
        .await?
    };
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    role_list(conn, Some(&change.name))
        .await?
        .pop()
        .ok_or(Error::Invalid)
}

async fn modify_admin(
    conn: &mut PgConnection,
    change: &Change,
    target: &str,
    action: &str,
    hash: Option<String>,
) -> Result<Value> {
    if matches!(action, "enable" | "disable") {
        if sqlx::query("UPDATE admin_operators SET enabled=$2 WHERE name=$1")
            .bind(target)
            .bind(action == "enable")
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 0
        {
            return Err(Error::Invalid);
        }
    } else {
        let nets = sources(&change.allowed_sources)?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM admin_roles WHERE name=ANY($1)")
            .bind(&change.roles)
            .fetch_one(&mut *conn)
            .await?;
        if count == 0 || count as usize != change.roles.len() {
            return Err(Error::Invalid);
        }
        let result = if action == "create" {
            sqlx::query("WITH factor AS (DELETE FROM admin_enrollments WHERE name=$1 AND expires_at>now() RETURNING factor)
              INSERT INTO admin_operators(name,password_hash,factor,note,allowed_sources)
              SELECT $1,$2,factor,$3,$4 FROM factor ON CONFLICT DO NOTHING")
              .bind(target).bind(hash).bind(&change.note).bind(nets).execute(&mut *conn).await?
        } else {
            sqlx::query("UPDATE admin_operators SET allowed_sources=$2,password_hash=coalesce($3,password_hash) WHERE name=$1")
                .bind(target).bind(nets).bind(hash).execute(&mut *conn).await?
        };
        if result.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        sqlx::query("DELETE FROM admin_memberships WHERE operator=$1")
            .bind(target)
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO admin_memberships(operator,role) SELECT $1,unnest($2::text[])")
            .bind(target)
            .bind(&change.roles)
            .execute(&mut *conn)
            .await?;
    }
    admins(conn, Some(target))
        .await?
        .pop()
        .ok_or(Error::Invalid)
}

pub async fn handle(
    State(app): State<App>,
    headers: HeaderMap,
    method: Method,
    Path(path): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<Value>> {
    let writing = method != Method::GET;
    let actor = auth::session(&app, &headers, writing).await?;
    if !writing {
        actor.require("iam.read")?;
        let mut conn = app.db.acquire().await?;
        event(&mut conn, &actor.name, "iam.read", &path, "applied").await?;
        return Ok(Json(match path.as_str() {
            "catalog" => json!({"conflict_pairs":[]}),
            "admins" => json!({"items":admins(&mut conn,None).await?}),
            "roles" => json!({"items":role_list(&mut conn,None).await?}),
            _ => return Err(Error::Invalid),
        }));
    }
    actor.require("iam.write")?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| Error::Invalid)?;
    let change: Change = serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
    let parts: Vec<_> = path.split('/').collect();
    let (kind, target, action) = match (&method, parts.as_slice()) {
        (&Method::POST, ["admins"]) => ("admin", change.name.as_str(), "create"),
        (&Method::PUT, ["admins", name]) => ("admin", *name, "edit"),
        (&Method::POST, ["admins", name, action @ ("enable" | "disable")]) => {
            ("admin", *name, *action)
        }
        (&Method::POST, ["roles"]) => ("role", change.name.as_str(), "create"),
        (&Method::PUT, ["roles", name]) if *name == change.name => ("role", *name, "edit"),
        _ => return Err(Error::Invalid),
    };
    if !addressable(target)
        || (action == "create" && !name_ok(target))
        || change.reason.trim().is_empty()
        || change.reason.len() > 512
        || change.ticket.len() > 128
        || change.note.len() > 512
    {
        return Err(Error::Invalid);
    }
    if kind == "admin" && target == actor.name {
        return Err(Error::Denied);
    }
    let key = headers
        .get("idempotency-key")
        .and_then(|s| s.to_str().ok())
        .filter(|s| !s.trim().is_empty() && s.len() <= 128)
        .ok_or(Error::Invalid)?;
    let hash = operations::fingerprint(method.as_str(), &format!("iam/{path}"), &value);
    let mut tx = app.db.begin().await?;
    sqlx::query("LOCK TABLE admin_memberships IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT name FROM admin_operators WHERE name=$1 FOR UPDATE")
        .bind(&actor.name)
        .fetch_one(&mut *tx)
        .await?;
    if let Some((previous, receipt)) = sqlx::query_as::<_, (Vec<u8>, Option<Value>)>(
        "SELECT fingerprint,receipt FROM admin_operations WHERE operator=$1 AND idem_key=$2",
    )
    .bind(&actor.name)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?
    {
        if hash != previous {
            return Err(Error::Conflict);
        }
        let mut replay = receipt.ok_or(Error::Busy)?;
        replay["replayed"] = json!(true);
        replay["password_shown_before"] = replay["password_issued"].clone();
        return Ok(Json(replay));
    }
    if let Err(e) = auth::step_up(&app, &actor, &headers, &mut tx).await {
        if matches!(e, Error::Denied) {
            event(&mut tx, &actor.name, "iam.write", target, "failed").await?;
            tx.commit().await?;
        }
        return Err(e);
    }
    let id = credentials::token()?;
    let label = format!("{kind}.{action}");
    sqlx::query("INSERT INTO admin_operations(operation_id,operator,idem_key,fingerprint,action,target,reason,ticket,state)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,'pending')")
        .bind(&id).bind(&actor.name).bind(key).bind(hash).bind(&label).bind(format!("iam/{kind}/{target}"))
        .bind(&change.reason).bind(&change.ticket).execute(&mut *tx).await?;
    operations::audit(&mut tx, &id).await?;
    let mut password = None;
    let row = if kind == "role" {
        modify_role(&mut tx, &actor.name, &change, action == "create").await?
    } else {
        let hash = if action == "create" || action == "edit" && change.reset_password {
            let raw = credentials::token()?;
            password = Some(raw.clone());
            Some(
                tokio::task::spawn_blocking(move || credentials::hash(&raw))
                    .await
                    .map_err(|_| Error::Busy)??,
            )
        } else {
            None
        };
        modify_admin(&mut tx, &change, target, action, hash).await?
    };
    let mut result = json!({"operation_id":id,"replayed":false,"ref":change.ticket,"audit_degraded":false,"high_risk":true,
        "token_issued":false,"token_shown_before":false,"password_issued":password.is_some(),"password_shown_before":false,(kind):row});
    sqlx::query("UPDATE admin_operations SET state='applied',completed_at=now(),receipt=$2 WHERE operation_id=$1").bind(&id).bind(&result).execute(&mut *tx).await?;
    operations::audit(&mut tx, &id).await?;
    tx.commit().await?;
    if let Some(raw) = password {
        result["password"] = json!(raw)
    }
    Ok(Json(result))
}
