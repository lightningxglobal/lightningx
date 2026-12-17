use super::*;
use chrono::{DateTime, Utc};

#[derive(Deserialize)]
pub(super) struct Period {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

pub(super) async fn pnl(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(period): Query<Period>,
) -> Response {
    let uid = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    if period.end <= period.start {
        return bad_request("Invalid period");
    }
    let result = sqlx::query_as::<_, (String, String, String, String)>(analytics::DAILY_FILLS)
        .bind(uid)
        .bind(period.start)
        .bind(period.end)
        .fetch_all(s.db.as_ref())
        .await;
    match result {
        Ok(rows) => Json(
            rows.into_iter()
                .map(|(date, symbol, pnl, fee)| {
                    json!({
                        "date":date,"symbol":symbol,"realized_pnl":analytics::decimal(&pnl),
                        "fees":analytics::decimal(&fee)
                    })
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => db_error(e),
    }
}

#[derive(Deserialize)]
pub(super) struct Activity {
    start_ms: Option<i64>,
    #[serde(flatten)]
    paging: PageParams,
}

/// Changes to the trading wallet only. Transfers and fills do not constitute
/// a complete journal. Do not derive an account balance from these rows.
pub(super) async fn ledger(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Activity>,
) -> Response {
    let uid = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let p = match Paging::parse(&q.paging) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let Some(start) = DateTime::<Utc>::from_timestamp_millis(q.start_ms.unwrap_or(0)) else {
        return bad_request("Invalid start");
    };
    let result = sqlx::query_as::<_, (DateTime<Utc>, String, String, String, String)>(
        "SELECT * FROM (
         SELECT created_at, 'trade' AS kind, order_id::text AS seq, trade_id::text AS idx,
                (realized_pnl_atoms::numeric-fee_atoms)::text AS amount
         FROM fills WHERE user_id=$1 AND created_at >= $2
         UNION ALL
         SELECT finished_at,'transfer',id::text,'0',
                (CASE direction WHEN 1 THEN amount_atoms ELSE -amount_atoms END)::text
         FROM transfers WHERE user_id=$1 AND status=2 AND finished_at >= $2 AND asset='USDT'
         ) events ORDER BY 1 DESC,2,3 DESC,4 DESC LIMIT $3 OFFSET $4",
    )
    .bind(uid)
    .bind(start)
    .bind(p.page_size + 1)
    .bind(p.offset())
    .fetch_all(s.db.as_ref())
    .await;
    match result {
        Ok(rows) => {
            let more = rows.len() as i64 > p.page_size;
            let items:Vec<_>=rows.into_iter().take(p.page_size as usize)
                .map(|(time,kind,seq,idx,amount)|json!({"time":time,"type":kind,"seq":seq,"idx":idx,"amount":analytics::decimal(&amount)})).collect();
            Json(json!({"items":items,"more":more,"complete":false})).into_response()
        }
        Err(e) => db_error(e),
    }
}

#[derive(Deserialize)]
pub(super) struct Payments {
    symbol: Option<String>,
    #[serde(flatten)]
    paging: PageParams,
}

pub(super) async fn payments(
    State(s): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<Payments>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let uid = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let Query(q) = match params {
        Ok(q) => q,
        Err(e) => return bad_request(e.body_text()),
    };
    let p = match Paging::parse(&q.paging) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&capped_count_sql(
            "SELECT 1 FROM funding_payments p JOIN symbols s USING (instrument_id)
             WHERE p.user_id=$1 AND ($2::text IS NULL OR s.symbol=$2)",
        ))
        .bind(uid)
        .bind(&q.symbol)
        .fetch_one(&mut *tx)
        .await?;
        let items = sqlx::query_scalar::<_, Value>(
            "SELECT jsonb_build_object(
               'symbol', s.symbol, 'settled_at', p.settled_at, 'side', p.side,
               'margin_mode', CASE p.margin_mode WHEN 1 THEN 'cross' WHEN 2 THEN 'isolated' END,
               'qty_lots', p.qty_lots::text, 'amount_atoms', p.amount_atoms::text,
               'rate_e9', h.rate_e9::text, 'mark_price_ticks', h.mark_price_ticks::text)
             FROM funding_payments p JOIN symbols s USING (instrument_id)
             JOIN funding_history h USING (instrument_id, settled_at)
             WHERE p.user_id=$1 AND ($2::text IS NULL OR s.symbol=$2)
             ORDER BY p.settled_at DESC, p.instrument_id DESC, p.margin_mode LIMIT $3 OFFSET $4",
        )
        .bind(uid)
        .bind(&q.symbol)
        .bind(p.read_limit())
        .bind(p.offset())
        .fetch_all(&mut *tx)
        .await?;
        Ok::<_, sqlx::Error>(page_body(items, p, counted))
    };
    match read.await {
        Ok(body) => Json(body).into_response(),
        Err(e) => db_error(e),
    }
}
