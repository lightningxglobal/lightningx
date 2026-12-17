use super::*;
#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
use axum::extract::{Path, Query};
use axum::http::Method;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::Row;

pub fn fingerprint(method: &str, target: &str, request: &Value) -> Vec<u8> {
    credentials::digest(&json!([method, target, request]).to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    reason: String,
    #[serde(default, rename = "ref")]
    ticket: String,
    version: i64,
    body: Value,
}

#[derive(sqlx::FromRow)]
struct Record {
    operation_id: String,
    fingerprint: Vec<u8>,
    state: String,
    receipt: Option<Value>,
}
impl Record {
    fn reply(&self, replayed: bool) -> Response {
        let status = match self.state.as_str() {
            "applied" => StatusCode::OK,
            "failed" => StatusCode::CONFLICT,
            _ => StatusCode::ACCEPTED,
        };
        (status,Json(json!({"operation_id":self.operation_id,"result":self.state,"receipt":self.receipt,"replayed":replayed}))).into_response()
    }
}

pub struct Destination {
    address: std::net::SocketAddr,
    token: String,
    client: reqwest::Client,
}
impl Destination {
    pub fn configured() -> anyhow::Result<Option<Self>> {
        let Ok(address) = env::var("DATA_MGMT_ADDR") else {
            return Ok(None);
        };
        let token = env::var("DATA_MGMT_TOKEN")?;
        anyhow::ensure!(!token.trim().is_empty(), "missing catalog credentials");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5))
            .build()?;
        Ok(Some(Self {
            address: lightning_catalog::internal_addr(&address)?,
            token,
            client,
        }))
    }
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(
                method,
                format!("http://{}/api/pri/v1/admin/{path}", self.address),
            )
            .bearer_auth(&self.token)
    }
}

async fn finish(
    db: &PgPool,
    record: &mut Record,
    state: &str,
    receipt: Option<Value>,
) -> Result<()> {
    let mut tx = db.begin().await?;
    let updated=sqlx::query("UPDATE admin_operations SET state=$2,receipt=$3,completed_at=CASE WHEN $2 IN ('applied','failed') THEN now() END
      WHERE operation_id=$1 AND state IN ('pending','unknown') AND state<>$2")
        .bind(&record.operation_id).bind(state).bind(&receipt).execute(&mut *tx).await?;
    if updated.rows_affected() > 0 {
        audit(&mut tx, &record.operation_id).await?;
        record.state = state.into();
        record.receipt = receipt;
    } else {
        *record=sqlx::query_as("SELECT operation_id,fingerprint,state,receipt FROM admin_operations WHERE operation_id=$1").bind(&record.operation_id).fetch_one(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn audit(tx: &mut sqlx::PgConnection, id: &str) -> Result<()> {
    sqlx::query("INSERT INTO admin_audit_events(operation_id,operator,business,action,target,result,ticket)
     SELECT operation_id,operator,CASE WHEN target LIKE 'iam/%' THEN 'iam' ELSE 'instrument' END,action,target,state,ticket FROM admin_operations WHERE operation_id=$1")
        .bind(id).execute(tx).await?;
    Ok(())
}

pub async fn write(
    State(app): State<App>,
    headers: HeaderMap,
    method: Method,
    Path(path): Path<String>,
    body: axum::body::Bytes,
) -> Result<Response> {
    let actor = auth::session(&app, &headers, method != Method::GET).await?;
    let Some(permission) = catalog::permission(&method, &path) else {
        return Err(Error::Unavailable);
    };
    actor.require(permission)?;
    let dest = app.catalog.as_ref().ok_or(Error::Unavailable)?;
    let cmd: Command = serde_json::from_slice(&body).map_err(|_| Error::Invalid)?;
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .ok_or(Error::Invalid)?;
    if key.trim().is_empty()
        || key.len() > 128
        || cmd.reason.trim().is_empty()
        || cmd.reason.len() > 512
        || cmd.ticket.len() > 128
        || cmd.version < 0
    {
        return Err(Error::Invalid);
    }
    let hash = fingerprint(
        method.as_str(),
        &path,
        &json!([cmd.reason, cmd.ticket, cmd.version, cmd.body]),
    );
    let id = credentials::token()?;
    let mut tx = app.db.begin().await?;
    // Serialize only this operator's writes, including TOTP attempts and duplicate keys.
    sqlx::query("SELECT name FROM admin_operators WHERE name=$1 FOR UPDATE")
        .bind(&actor.name)
        .fetch_one(&mut *tx)
        .await?;
    let previous:Option<Record>=sqlx::query_as("SELECT operation_id,fingerprint,state,receipt FROM admin_operations WHERE operator=$1 AND idem_key=$2")
        .bind(&actor.name).bind(key).fetch_optional(&mut *tx).await?;
    if let Some(record) = previous {
        if record.fingerprint != hash {
            return Err(Error::Conflict);
        }
        return Ok(record.reply(true));
    }
    match auth::step_up(&app, &actor, &headers, &mut tx).await {
        Ok(()) => {}
        Err(Error::Denied) => {
            sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,'instrument',$2,$3,'failed')")
                .bind(&actor.name).bind(permission).bind(&path).execute(&mut *tx).await?;
            tx.commit().await?;
            return Err(Error::Denied);
        }
        Err(e) => return Err(e),
    }
    sqlx::query("INSERT INTO admin_operations(operation_id,operator,idem_key,fingerprint,action,target,reason,ticket,state)
      VALUES($1,$2,$3,$4,$5,$6,$7,$8,'pending')")
        .bind(&id).bind(&actor.name).bind(key).bind(&hash).bind(permission).bind(&path)
        .bind(&cmd.reason).bind(&cmd.ticket).execute(&mut *tx).await?;
    audit(&mut tx, &id).await?;
    tx.commit().await?;
    let mut record = Record {
        operation_id: id,
        fingerprint: hash,
        state: "pending".into(),
        receipt: None,
    };
    let response = dest
        .request(method, &path)
        .header("x-operation-id", &record.operation_id)
        .header("x-catalog-version", cmd.version)
        .json(&cmd.body)
        .send()
        .await;
    let (state, receipt) = match response {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) if v["version"].is_i64() => ("applied", Some(v)),
            _ => ("unknown", None),
        },
        Ok(r) if r.status().is_client_error() => {
            ("failed", Some(json!({"status":r.status().as_u16()})))
        }
        _ => ("unknown", None),
    };
    finish(&app.db, &mut record, state, receipt).await?;
    Ok(record.reply(false))
}

pub async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let actor = auth::session(&app, &headers, false).await?;
    let record: Option<Record> = if id == "by-key" {
        let key = headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .ok_or(Error::Invalid)?;
        sqlx::query_as("SELECT operation_id,fingerprint,state,receipt FROM admin_operations WHERE idem_key=$1 AND operator=$2")
            .bind(key).bind(&actor.name).fetch_optional(&app.db).await?
    } else {
        sqlx::query_as("SELECT operation_id,fingerprint,state,receipt FROM admin_operations WHERE operation_id=$1 AND (operator=$2 OR $3)")
        .bind(id).bind(&actor.name).bind(actor.require("audit.read").is_ok()).fetch_optional(&app.db).await?
    };
    let Some(mut record) = record else {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({"result":"unknown","operation_id":""})),
        )
            .into_response());
    };
    if matches!(record.state.as_str(), "pending" | "unknown") {
        reconcile(&app, &mut record).await?;
    }
    Ok(record.reply(true))
}

async fn reconcile(app: &App, record: &mut Record) -> Result<()> {
    if let Some(dest) = &app.catalog
        && let Ok(response) = dest
            .request(Method::GET, &format!("operations/{}", record.operation_id))
            .send()
            .await
        && response.status().is_success()
        && let Ok(value) = response.json::<Value>().await
        && value["version"].is_i64()
    {
        finish(&app.db, record, "applied", Some(value)).await?;
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Filter {
    operator: Option<String>,
    business: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    cursor: Option<i64>,
    limit: Option<i64>,
}
pub async fn history(
    State(app): State<App>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let actor = auth::session(&app, &headers, false).await?;
    let operator = if uri.path().ends_with("/me/history") {
        Some(actor.name)
    } else {
        actor.require("audit.read")?;
        q.operator
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows=sqlx::query("SELECT * FROM admin_audit_events WHERE ($1::text IS NULL OR operator=$1) AND ($2::text IS NULL OR business=$2)
       AND ($3::timestamptz IS NULL OR at>=$3) AND ($4::timestamptz IS NULL OR at<$4)
       AND ($5::bigint IS NULL OR event_id<$5) ORDER BY event_id DESC LIMIT $6")
       .bind(operator).bind(q.business).bind(q.from).bind(q.to).bind(q.cursor).bind(limit+1).fetch_all(&app.db).await?;
    let more = rows.len() > limit as usize;
    let mut cursor = String::new();
    let mut items = vec![];
    for row in rows.iter().take(limit as usize) {
        cursor = row.get::<i64, _>("event_id").to_string();
        let text = |key: &str| row.get::<String, _>(key);
        items.push(json!({"at":row.get::<DateTime<Utc>,_>("at"),"operator":text("operator"),"business":text("business"),
            "action":text("action"),"target":text("target"),"ref":text("ticket"),"result":text("result"),
            "high_risk":true,"derived_request_id":row.get::<Option<String>,_>("operation_id")}));
    }
    Ok(Json(
        json!({"items":items,"has_more":more,"next_cursor":if more{cursor}else{String::new()},"audit_degraded":false}),
    ))
}

pub async fn recover(app: App) {
    let mut cursor = String::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let records=sqlx::query_as::<_,Record>("SELECT operation_id,fingerprint,state,receipt FROM admin_operations
          WHERE state IN ('pending','unknown') AND created_at<now()-interval '10 seconds' AND operation_id>$1
          ORDER BY operation_id LIMIT 50").bind(&cursor).fetch_all(&app.db).await;
        if let Ok(rows) = records {
            if rows.is_empty() {
                cursor.clear();
            }
            for mut row in rows {
                cursor.clone_from(&row.operation_id);
                let _ = reconcile(&app, &mut row).await;
            }
        }
    }
}

pub async fn create_instrument(
    State(app): State<App>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response> {
    write(
        State(app),
        headers,
        Method::POST,
        Path("instruments".into()),
        body,
    )
    .await
}
