use axum::extract::Query;
use super::*;

#[derive(Deserialize)]
pub(super) struct History {
    symbol: String,
    from_ns: Option<i64>,
    until_ns: Option<i64>,
    limit: Option<i64>,
    offset: Option<i64>,
}

/// A bare request probes the most recent settlement. Windows use (from, until].
pub(super) async fn history(
    State(s): State<AppState>,
    Query(q): Query<History>,
) -> axum::response::Response {
    let limit = q.limit.unwrap_or(50);
    let offset = q.offset.unwrap_or(0);
    if !(1..=256).contains(&limit) || offset < 0 || offset.checked_add(limit).is_none() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let rows = sqlx::query_scalar::<_, Value>(
        "WITH history AS (
           SELECT id, rate_e9, (extract(epoch FROM settled_at)*1000000000)::bigint AS ns
           FROM funding_history_readable WHERE symbol=$1
         ), selected AS (
           SELECT id::text, rate_e9::text, ns::text AS time_ns
           FROM history
           WHERE ns > $2 AND ns <= $3
           ORDER BY ns DESC, history.id DESC LIMIT $4 OFFSET $5
         )
         SELECT jsonb_build_object(
           'first', coalesce(min(ns),0)::text, 'last', coalesce(max(ns),0)::text,
           'items', coalesce((SELECT jsonb_agg(selected) FROM selected),'[]'::jsonb))
         FROM history",
    )
    .bind(q.symbol)
    .bind(q.from_ns.unwrap_or(0))
    .bind(q.until_ns.unwrap_or(i64::MAX))
    .bind(limit + 1)
    .bind(offset)
    .fetch_one(s.db.as_ref())
    .await;
    let Ok(mut page) = rows else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(items) = page["items"].as_array_mut() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    items.reverse();
    page["next"] = json!(more.then_some(offset + limit));
    Json(page).into_response()
}
