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
    pub reason: String,
    #[serde(default, rename = "ref")]
    pub ticket: String,
    pub version: i64,
    pub body: Value,
}

#[derive(sqlx::FromRow)]
struct Record {
    target: String,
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
    prefix: &'static str,
    address: std::net::SocketAddr,
    token: String,
    client: reqwest::Client,
}
impl Destination {
    pub fn configured(name: &str, prefix: &'static str) -> anyhow::Result<Option<Self>> {
        let Ok(address) = env::var(format!("{name}_ADDR")) else {
            return Ok(None);
        };
        let token = env::var(format!("{name}_TOKEN"))?;
        anyhow::ensure!(
            !token.trim().is_empty() && (name != "ACCOUNT_ADMIN" || token.len() >= 32),
            "invalid {name} credentials"
        );
        let mut headers = HeaderMap::new();
        if name == "ACCOUNT_ADMIN" {
            let id = env::var("ACCOUNT_ADMIN_PEER_ID")?.parse::<u16>()?;
            let credential = env::var("ACCOUNT_ADMIN_PEER_KEY")?;
            anyhow::ensure!(
                credential.len() == 64
                    && credential.bytes().all(|b| b.is_ascii_hexdigit())
                    && credential != token,
                "invalid account peer credential"
            );
            let mut key = header::HeaderValue::from_str(&credential)?;
            key.set_sensitive(true);
            headers.insert("x-lx-gateway", id.into());
            headers.insert("x-lx-credential", key);
        }
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5))
            .build()?;
        Ok(Some(Self {
            prefix,
            address: lightning_catalog::internal_addr(&address)?,
            token,
            client,
        }))
    }
    pub fn local_controller(&self) -> bool {
        self.address.ip().is_loopback() && self.token.len() >= 32
    }
    pub fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(
                method,
                format!("http://{}/{}/{path}", self.address, self.prefix),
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
        if state == "unknown" && receipt.is_some() {
            sqlx::query("UPDATE admin_operations SET receipt=$2 WHERE operation_id=$1 AND state='unknown' AND receipt IS DISTINCT FROM $2")
                .bind(&record.operation_id).bind(&receipt).execute(&mut *tx).await?;
        }
        *record=sqlx::query_as("SELECT target,operation_id,fingerprint,state,receipt FROM admin_operations WHERE operation_id=$1").bind(&record.operation_id).fetch_one(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn audit(tx: &mut sqlx::PgConnection, id: &str) -> Result<()> {
    sqlx::query("INSERT INTO admin_audit_events(operation_id,operator,business,action,target,result,ticket)
     SELECT operation_id,operator,CASE WHEN target LIKE 'funds/%' THEN 'funds' WHEN target LIKE 'matchers/%' THEN 'matcher' WHEN target LIKE 'admission/%' THEN 'admission' WHEN target LIKE 'iam/%' THEN 'iam' WHEN target LIKE 'assets%' OR target LIKE 'instruments%' THEN 'instrument' ELSE 'account' END,action,target,state,ticket FROM admin_operations WHERE operation_id=$1")
        .bind(id).execute(tx).await?;
    Ok(())
}

pub async fn write(
    State(app): State<App>,
    headers: HeaderMap,
    method: Method,
    Path(path): Path<String>,
    Query(page): Query<account::Page>,
    body: axum::body::Bytes,
) -> Result<Response> {
    let actor = auth::session(&app, &headers, method != Method::GET).await?;
    if method == Method::GET {
        if let ["accounts", id, "positions" | "live" | "transfers"] =
            path.split('/').collect::<Vec<_>>().as_slice()
        {
            return oms::read(&app, &actor, id, &path, page.group).await;
        }
        if path == "admission/instances" {
            return admission::instances(&app, &actor).await;
        }
        if path == "admission" {
            return admission::read(&app, &actor).await;
        }
        return account::read(&app, &actor, &path, page).await;
    }
    let transfer = method == Method::POST && path == "funds/transfers";
    let pair_write = method == Method::POST && path.starts_with("matchers/");
    let is_account = method == Method::POST && account::action(&path).is_some();
    let global = method == Method::POST && path == admission::GLOBAL;
    let (permission, dest, target, cmd) = if transfer {
        actor.require("ledger.adjust")?;
        let cmd: Command = serde_json::from_slice(&body).map_err(|_| Error::Invalid)?;
        ("ledger.adjust", None, oms::transfer_target(&cmd.body)?, cmd)
    } else if pair_write {
        actor.require("matcher.write")?;
        let mut input: Value = serde_json::from_slice(&body).map_err(|_| Error::Invalid)?;
        let epoch = input["version"]
            .as_str()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        input["version"] = json!(epoch);
        let cmd: Command = serde_json::from_value(input).map_err(|_| Error::Invalid)?;
        let target = matcher::target(&path, &cmd)?;
        if !app
            .pairs
            .contains_key(path.split('/').nth(1).ok_or(Error::Invalid)?)
        {
            return Err(Error::Unavailable);
        }
        ("matcher.write", None, target, cmd)
    } else if global {
        actor.require("admission.write")?;
        app.policy.as_ref().ok_or(Error::Unavailable)?;
        (
            "admission.write",
            None,
            path.clone(),
            serde_json::from_slice(&body).map_err(|_| Error::Invalid)?,
        )
    } else if is_account {
        let action = account::action(&path).ok_or(Error::Unavailable)?;
        actor.require(action)?;
        let (target, cmd) = account::command(&path, &body)?;
        (action, app.account.as_ref(), target, cmd)
    } else {
        let action = catalog::permission(&method, &path).ok_or(Error::Unavailable)?;
        actor.require(action)?;
        (
            action,
            app.catalog.as_ref(),
            path.clone(),
            serde_json::from_slice(&body).map_err(|_| Error::Invalid)?,
        )
    };
    if !transfer && !pair_write && !global && dest.is_none() {
        return Err(Error::Unavailable);
    }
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
    let path = if transfer || pair_write {
        target.clone()
    } else {
        path
    };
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
    let previous:Option<Record>=sqlx::query_as("SELECT target,operation_id,fingerprint,state,receipt FROM admin_operations WHERE operator=$1 AND idem_key=$2")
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
            sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,$4,$2,$3,'failed')")
                .bind(&actor.name).bind(permission).bind(&path).bind(if transfer {"funds"} else if pair_write {"matcher"} else if path.starts_with("admission/"){"admission"}else if is_account{"account"}else{"instrument"}).execute(&mut *tx).await?;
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
        target: path,
        operation_id: id,
        fingerprint: hash,
        state: "pending".into(),
        receipt: None,
    };
    if transfer || pair_write {
        let (state, receipt) = execute_local(&app, &record, true).await;
        finish(&app.db, &mut record, state, receipt).await?;
        return Ok(record.reply(false));
    }
    if global {
        let (state, receipt) = admission::apply(
            app.policy.as_ref().ok_or(Error::Unavailable)?,
            cmd,
            &record.operation_id,
        )
        .await?;
        finish(&app.db, &mut record, state, receipt).await?;
        return Ok(record.reply(false));
    }
    let response = dest
        .ok_or(Error::Unavailable)?
        .request(method, &target)
        .header("idempotency-key", &record.operation_id)
        .header("x-operation-id", &record.operation_id)
        .header("x-catalog-version", cmd.version)
        .json(&cmd.body)
        .send()
        .await;
    let (state, receipt) = match response {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) if valid_receipt(&record.target, &v) => ("applied", Some(v)),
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
        sqlx::query_as("SELECT target,operation_id,fingerprint,state,receipt FROM admin_operations WHERE idem_key=$1 AND operator=$2")
            .bind(key).bind(&actor.name).fetch_optional(&app.db).await?
    } else {
        sqlx::query_as("SELECT target,operation_id,fingerprint,state,receipt FROM admin_operations WHERE operation_id=$1 AND (operator=$2 OR $3)")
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
    if record.target.starts_with("matchers/") || record.target.starts_with("funds/") {
        let (state, receipt) = execute_local(app, record, false).await;
        return finish(&app.db, record, state, receipt).await;
    }
    if record.target == admission::GLOBAL {
        if let Some(pool) = &app.policy
            && let Some(v) = sqlx::query_scalar::<_, i64>(
                "SELECT version FROM admission_policies WHERE operation_id=$1",
            )
            .bind(&record.operation_id)
            .fetch_optional(pool)
            .await?
        {
            finish(&app.db, record, "applied", Some(json!({"version":v}))).await?;
        }
        return Ok(());
    }
    let destination = if account::action(&record.target).is_some() {
        &app.account
    } else {
        &app.catalog
    };
    if let Some(dest) = destination
        && let Ok(response) = dest
            .request(Method::GET, &format!("operations/{}", record.operation_id))
            .send()
            .await
        && response.status().is_success()
        && let Ok(value) = response.json::<Value>().await
        && valid_receipt(&record.target, &value)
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
        let records=sqlx::query_as::<_,Record>("SELECT target,operation_id,fingerprint,state,receipt FROM admin_operations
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
        Query(account::Page::default()),
        body,
    )
    .await
}

fn valid_receipt(target: &str, value: &Value) -> bool {
    match account::action(target) {
        Some("user.freeze" | "user.unfreeze") => {
            value["user_id"].as_str() == target.split('/').nth(1)
                && value["admin_frozen"] == target.ends_with("/freeze")
        }
        Some("user.kyc") => {
            value["user_id"].as_str() == target.split('/').nth(1) && value["kyc_level"].is_i64()
        }
        Some("tier.pin") => {
            value["owner_id"].is_string() && value["pinned"] == target.ends_with("/pin")
        }
        Some("admission.account.write") => value["version"].is_i64(),
        Some("system.account.open") => value["account_id"].is_string(),
        Some(_) => false,
        None => value["version"].is_i64(),
    }
}

async fn execute_local(app: &App, record: &Record, submit: bool) -> (&'static str, Option<Value>) {
    if record.target.starts_with("funds/") {
        oms::transfer(app, &record.target, &record.operation_id, submit).await
    } else {
        matcher::execute(app, &record.target, &record.operation_id, submit).await
    }
}
