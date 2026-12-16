use super::*;
use lightning_domain::counter_shard::{child_id, counter_shard_count};
use serde_json::Value;

pub async fn accounts(tx: &mut Tx, owner: i64) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('account_id',id::text,'is_main',owner_id IS NULL,
 'label',trading_label,'created_at',created_at)
 FROM users WHERE id=$1 OR owner_id=$1 ORDER BY trading_slot NULLS FIRST",
    )
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?)
}
pub async fn list(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let rows = accounts(&mut tx, a.uid).await?;
    tx.commit().await?;
    Ok(Json(json!({"accounts":rows})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    #[serde(default)]
    label: String,
}

pub async fn create(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Create>,
) -> Result<Json<Value>> {
    let label = r.label.trim();
    if label.chars().count() > 32 || !keys::valid_label(&r.label) {
        return Err(Failure::Input);
    }
    let op = settings::operation(&h)?;
    let (a, mut tx) = authorize(&s.db, &h).await?;
    if sessions::read_only(&mut tx, a.uid).await? {
        return Err(Failure::Unauthorized);
    }
    let fp = user_service::operation_fingerprint(label.as_bytes());
    let kind = "subaccount_created";
    let id = if let Some(id) = settings::previous(&mut tx, a.uid, kind, op, &fp).await? {
        id
    } else {
        let slot: i64 = sqlx::query_scalar("SELECT count(*)+1 FROM users WHERE owner_id=$1")
            .bind(a.uid)
            .fetch_one(&mut *tx)
            .await?;
        let id = child_id(a.uid, slot, i64::from(counter_shard_count())).ok_or(Failure::Limited)?;
        sqlx::query("INSERT INTO users(id,owner_id,trading_slot,trading_label,password_hash,security_version) VALUES($1,$2,$3,$4,'!',1)")
 .bind(id).bind(a.uid).bind(slot as i16).bind(label).execute(&mut *tx).await?;
        settings::record(&mut tx, a.uid, kind, op, &fp, &id.to_string()).await?;
        id.to_string()
    };
    let row = accounts(&mut tx, a.uid)
        .await?
        .into_iter()
        .find(|r| r["account_id"] == id)
        .ok_or(Failure::Internal)?;
    tx.commit().await?;
    Ok(Json(row))
}
