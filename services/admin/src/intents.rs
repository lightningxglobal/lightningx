use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_receipt_stays_visible_as_uncertain() {
        assert_eq!(display("unknown"), ("pending", true));
        assert_eq!(display("pending"), ("pending", false));
        assert_eq!(display("applied"), ("applied", false));
        assert_eq!(display("failed"), ("failed", false));
    }
}

use axum::extract::Query;
use chrono::{DateTime, Utc};
use sqlx::Row;

fn display(state: &str) -> (&str, bool) {
    if state == "unknown" {
        ("pending", true)
    } else {
        (state, false)
    }
}

#[derive(Default, serde::Deserialize)]
pub struct Filter {
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    intent_id: Option<String>,
    derived_request_id: Option<String>,
    idempotency_key: Option<String>,
    operator: Option<String>,
    resource: Option<String>,
    state: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
    #[serde(rename = "ref")]
    ticket: Option<String>,
}

pub async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filter): Query<Filter>,
) -> Result<Json<Value>> {
    auth::session(&app, &headers, false)
        .await?
        .require("audit.read")?;
    Ok(Json(fetch(&app.db, filter).await?))
}

pub async fn pending(db: &PgPool, actor: &auth::Actor) -> Result<Value> {
    if actor.require("audit.read").is_err() {
        return Ok(json!([]));
    }
    let mut page = fetch(
        db,
        Filter {
            state: Some("pending".into()),
            limit: Some(200),
            ..Default::default()
        },
    )
    .await?;
    Ok(page["items"].take())
}

async fn fetch(db: &PgPool, f: Filter) -> Result<Value> {
    let limit = f.limit.unwrap_or(50).clamp(1, 200);
    let rows=sqlx::query("SELECT operation_id,operator,action,target,reason,ticket,state,created_at,completed_at
        FROM admin_operations WHERE ($1::timestamptz IS NULL OR created_at >= $1)
        AND ($2::timestamptz IS NULL OR created_at < $2)
        AND ($3::text IS NULL OR operation_id=$3) AND ($4::text IS NULL OR operation_id=$4)
        AND ($5::text IS NULL OR idem_key=$5) AND ($6::text IS NULL OR operator=$6)
        AND ($7::text IS NULL OR target=$7)
        AND ($8::text IS NULL OR state=$8 OR ($8='pending' AND state='unknown'))
        AND ($9::text IS NULL OR ticket=$9)
        AND ($10::text IS NULL OR (created_at,operation_id) < (SELECT created_at,operation_id FROM admin_operations WHERE operation_id=$10))
        ORDER BY created_at DESC, operation_id DESC LIMIT $11")
        .bind(f.from).bind(f.to).bind(f.intent_id).bind(f.derived_request_id).bind(f.idempotency_key)
        .bind(f.operator).bind(f.resource).bind(f.state).bind(f.ticket).bind(f.cursor).bind(limit+1).fetch_all(db).await?;
    let mut items = vec![];
    let mut cursor = "";
    for r in rows.iter().take(limit as usize) {
        let text = |k: &str| r.get::<&str, _>(k);
        let (state, uncertain) = display(text("state"));
        cursor = text("operation_id");
        items.push(json!({"intent_id":cursor,"derived_request_id":cursor,"group":"","kind":text("action"),
            "resource":text("target"),"operator":text("operator"),"permission":text("action"),"state":state,
            "uncertain":uncertain,"attempts":"","last_error":if uncertain {"Receipt unavailable"}else{""},
            "created_at":r.get::<DateTime<Utc>,_>("created_at"),
            "final_at":r.get::<Option<DateTime<Utc>>,_>("completed_at").map(|t|t.to_rfc3339()).unwrap_or_default(),
            "late":"","ref":text("ticket"),"reason":text("reason"),"source":"admin"}));
    }
    Ok(
        json!({"items":items,"next_cursor":if rows.len()>items.len(){cursor}else{""},"audit_degraded":false}),
    )
}
