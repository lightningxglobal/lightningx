//! Development-only credits. The wallet, audit and request outcome commit together.
use super::*;
use axum::response::Response;
use lightning_domain::counter_shard::account_owner;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    amount_atoms: i64,
    window_seconds: i32,
    cooldown_seconds: i32,
    max_requests: i32,
}
pub(super) fn policy(raw: &str) -> Option<Policy> {
    let p: Policy = serde_json::from_str(raw).ok()?;
    (p.amount_atoms > 0
        && p.window_seconds > 0
        && (0..=p.window_seconds).contains(&p.cooldown_seconds)
        && p.max_requests > 0)
        .then_some(p)
}
pub(crate) fn legacy_enabled() -> bool {
    std::env::var("EXCHANGE_ENV").as_deref() != Ok("production")
        && std::env::var_os("OMS_TEST_COINS").is_none()
        && std::env::var("OMS_LEGACY_DEMO_FUNDS").as_deref() == Ok("1")
}

fn access(s: &AppState, h: &HeaderMap) -> Result<(i64, Policy), Response> {
    if std::env::var("EXCHANGE_ENV").as_deref() == Ok("production") {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let raw = std::env::var("OMS_TEST_COINS").map_err(|_| StatusCode::NOT_FOUND.into_response())?;
    let p = policy(&raw).ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let id = auth_user(h).map_err(IntoResponse::into_response)?;
    ensure_user_owned_by_this_desk(id, s.desk_id).map_err(IntoResponse::into_response)?;
    Ok((id, p))
}

async fn history(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: i64,
    key: Option<&str>,
) -> Result<Vec<Value>, sqlx::Error> {
    sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('request_id',id::text,'asset','USDT',
 'amount',to_char(amount_atoms::numeric/100000000,'FM999999999999990.00000000'),
 'created_at',created_at,'status',CASE WHEN failure IS NULL THEN 'applied' ELSE 'failed' END,'reject_reason',failure))
 FROM test_coin_requests WHERE user_id=$1 AND ($2::text IS NULL OR operation_id=$2) ORDER BY id DESC LIMIT 100")
 .bind(owner).bind(key).fetch_all(&mut **tx).await
}
pub(crate) async fn list(State(s): State<AppState>, h: HeaderMap) -> Response {
    let (id, _) = match access(&s, &h) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Ok(mut tx) = s.db.begin().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match history(&mut tx, account_owner(id), None).await {
        Ok(rows) => Json(json!({"requests":rows})).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
pub(crate) async fn claim(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> Response {
    let (id, p) = match access(&s, &h) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(key) = h
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.trim().is_empty() && v.len() <= 64 && body == json!({}))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match apply(&s, id, &p, key).await {
        Ok(response) => response,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
async fn apply(s: &AppState, id: i64, p: &Policy, key: &str) -> Result<Response, sqlx::Error> {
    let uid = account_owner(id);
    let mut tx = s.db.begin().await?;
    let blocked:bool=sqlx::query_scalar("SELECT admin_frozen OR self_frozen OR (verification_required AND email_verified_at IS NULL)
 FROM users WHERE id=$1 AND owner_id IS NULL FOR UPDATE").bind(uid).fetch_one(&mut *tx).await?;
    if let Some(old) = history(&mut tx, uid, Some(key)).await?.pop() {
        return Ok(Json(old).into_response());
    }
    let limit:Option<Value>=sqlx::query_scalar("WITH recent AS (
 SELECT created_at FROM test_coin_requests WHERE user_id=$1 AND failure IS NULL
 AND created_at>clock_timestamp()-make_interval(secs=>$2::int) ORDER BY created_at DESC LIMIT $3::int
 ), cutoff AS (SELECT greatest(max(created_at)+make_interval(secs=>$4::int),
 CASE WHEN count(*)=$3 THEN min(created_at)+make_interval(secs=>$2) END) AS until_at FROM recent)
 SELECT jsonb_build_object('next_allowed_at',until_at,'retry_after_ms',greatest(1,ceil(extract(epoch from until_at-clock_timestamp())*1000)))
 FROM cutoff WHERE until_at>clock_timestamp()").bind(uid).bind(p.window_seconds).bind(p.max_requests).bind(p.cooldown_seconds).fetch_optional(&mut *tx).await?;
    if let Some(value) = limit {
        return Ok((StatusCode::TOO_MANY_REQUESTS, Json(value)).into_response());
    }
    let failure = if blocked {
        Some("deposit_frozen")
    } else {
        let result=sqlx::query("INSERT INTO accounts(user_id,asset,balance_atoms,frozen_atoms) VALUES($1,'USDT',$2,0)
 ON CONFLICT(user_id,asset) DO UPDATE SET balance_atoms=accounts.balance_atoms+excluded.balance_atoms,updated_at=now()
 WHERE accounts.balance_atoms<=9223372036854775807-excluded.balance_atoms")
 .bind(uid).bind(p.amount_atoms).execute(&mut *tx).await?;
        (result.rows_affected() == 0).then_some("not_executed")
    };
    let request: i64 = sqlx::query_scalar(
        "INSERT INTO test_coin_requests(user_id,trading_id,operation_id,amount_atoms,failure)
 VALUES ($1,$2,$3,$4,$5) RETURNING id",
    )
    .bind(uid)
    .bind(id)
    .bind(key)
    .bind(p.amount_atoms)
    .bind(failure)
    .fetch_one(&mut *tx)
    .await?;
    if failure.is_none() {
        sqlx::query("INSERT INTO fund_audit(user_id,asset,kind,amount_atoms,ref_id) VALUES ($1,'USDT','test_coins',$2,$3)")
 .bind(uid).bind(p.amount_atoms).bind(request).execute(&mut *tx).await?;
    }
    let row = history(&mut tx, uid, Some(key))
        .await?
        .pop()
        .ok_or(sqlx::Error::RowNotFound)?;
    tx.commit().await?;
    if failure.is_none() {
        crate::risk::account_push::wallet(&s.user_tx, &s.db, uid, "USDT").await
    }
    Ok(Json(row).into_response())
}
