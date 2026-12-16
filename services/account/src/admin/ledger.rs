use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    before: Option<i64>,
    limit: Option<i64>,
    kind: Option<String>,
    pending: Option<bool>,
}
impl Page {
    fn range(&self) -> Result<(i64, i64)> {
        let limit = self.limit.unwrap_or(50);
        let before = self.before.unwrap_or(i64::MAX);
        if !(1..=200).contains(&limit) || before <= 0 {
            return Err(Failure::Input);
        }
        Ok((before, limit))
    }
}
pub(super) async fn insurance(
    State(s): State<AppState>,
    Query(p): Query<Page>,
) -> Result<Json<Value>> {
    if p.kind.is_some() || p.pending.is_some() {
        return Err(Failure::Input);
    }
    let (before, limit) = p.range()?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id::text,'kind',kind,'delta_atoms',delta_atoms::text,'balance_atoms',balance_atoms::text,'created_at',created_at)
 FROM insurance_balance_log WHERE id<$1 ORDER BY id DESC LIMIT $2").bind(before).bind(limit).fetch_all(&*s.db).await?;
    Ok(Json(
        json!({"asset":"USDT","decimals":8,"source":"insurance_fund","items":rows}),
    ))
}

pub(super) async fn commission(State(s): State<AppState>) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='5s'")
        .execute(&mut *tx)
        .await?;
    let row:Value=sqlx::query_scalar("SELECT jsonb_build_object('source','fills','asset','USDT','decimals',8,
 'as_of',now(),'from',min(created_at),'through',max(created_at),'recorded_net_fees_atoms',coalesce(sum(fee_atoms),0)::text,
 'balance_atoms',NULL,'balance_available',false) FROM fills")
 .fetch_one(&mut *tx).await.map_err(|_|Failure::Busy)?;
    tx.commit().await?;
    Ok(Json(row))
}

pub(super) async fn requests(
    State(s): State<AppState>,
    Query(p): Query<Page>,
) -> Result<Json<Value>> {
    let (before, limit) = p.range()?;
    let pending = p.pending.unwrap_or(false);
    let query=match p.kind.as_deref(){
 Some("deposit") if pending=>return Err(Failure::Busy),
 Some("deposit")=>"SELECT jsonb_build_object('id',id::text,'account_id',user_id::text,'asset',asset,'amount_atoms',amount_atoms::text,'status','credited',
 'reference',tx_hash,'chain',chain,'log_index',log_index,'created_at',credited_at,'blocks_close',false) FROM chain_deposits WHERE id<$1 AND NOT $3 ORDER BY id DESC LIMIT $2",
 Some("withdrawal")=>"SELECT jsonb_build_object('id',id::text,'account_id',user_id::text,'asset',asset,'amount_atoms',amount_atoms::text,'status',status,
 'reference',tx_hash,'reason',fail_reason,'created_at',requested_at,'blocks_close',status IN ('pending','approved','broadcast'))
 FROM withdrawals WHERE id<$1 AND (NOT $3 OR status IN ('pending','approved','broadcast')) ORDER BY id DESC LIMIT $2",
 Some("transfer")=>"SELECT jsonb_build_object('id',id::text,'account_id',user_id::text,'asset',asset,'amount_atoms',amount_atoms::text,'direction',direction,
 'status',CASE status WHEN 1 THEN 'pending' WHEN 2 THEN 'done' WHEN 3 THEN 'rejected' END,'reference',client_transfer_id,'reason',reject_reason,
 'created_at',created_at,'blocks_close',status=1) FROM transfers WHERE id<$1 AND (NOT $3 OR status=1) ORDER BY id DESC LIMIT $2",
 _=>return Err(Failure::Input)
 };
    let rows: Vec<Value> = sqlx::query_scalar(query)
        .bind(before)
        .bind(limit)
        .bind(pending)
        .fetch_all(&*s.db)
        .await?;
    Ok(Json(json!({"kind":p.kind,"items":rows})))
}
