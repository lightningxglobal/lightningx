use super::*;
use axum::extract::Query;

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
    page(
        s,
        q,
        "WITH history AS (
           SELECT *, (extract(epoch FROM settled_at)*1000000000)::bigint AS ns
           FROM funding_history_readable WHERE symbol=$1
         ), selected AS (
           SELECT id::text, rate_e9::text, ns::text AS time_ns, mark_price_ticks::text,
                  index_price_atoms::text, premium_avg_e9::text, interest_rate_e9::text,
                  interval_secs::text, sample_count::text
           FROM history
           WHERE ns > $2 AND ns <= $3
           ORDER BY ns DESC, history.id DESC LIMIT $4 OFFSET $5
         )
         SELECT jsonb_build_object(
           'first', coalesce(min(ns),0)::text, 'last', coalesce(max(ns),0)::text,
           'items', coalesce((SELECT jsonb_agg(selected) FROM selected),'[]'::jsonb))
         FROM history",
    )
    .await
}

pub(super) async fn samples(
    State(s): State<AppState>,
    Query(q): Query<History>,
) -> axum::response::Response {
    page(s, q,
        "WITH samples AS NOT MATERIALIZED (
           SELECT f.* FROM funding_samples f JOIN symbols s USING (instrument_id)
           WHERE s.symbol=$1
         ), selected AS (
           SELECT (sampled_at_ms*1000000)::text AS time_ns,
                  index_price_atoms::text, impact_bid_atoms::text, impact_ask_atoms::text,
                  impact_notional_atoms::text, premium_e9::text, premium_avg_e9::text,
                  predicted_rate_e9::text
           FROM samples
           WHERE sampled_at_ms > ($2::bigint / 1000000)
             AND sampled_at_ms <= ($3::bigint / 1000000)
           ORDER BY sampled_at_ms DESC LIMIT $4 OFFSET $5
         )
         SELECT jsonb_build_object(
           'first', coalesce((SELECT sampled_at_ms*1000000 FROM samples ORDER BY sampled_at_ms LIMIT 1),0)::text,
           'last', coalesce((SELECT sampled_at_ms*1000000 FROM samples ORDER BY sampled_at_ms DESC LIMIT 1),0)::text,
           'items', coalesce((SELECT jsonb_agg(selected) FROM selected),'[]'::jsonb))",
    ).await
}

async fn page(s: AppState, q: History, sql: &str) -> axum::response::Response {
    let limit = q.limit.unwrap_or(50);
    let offset = q.offset.unwrap_or(0);
    if !(1..=256).contains(&limit) || offset < 0 || offset.checked_add(limit).is_none() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let rows = sqlx::query_scalar::<_, Value>(sql)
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

#[cfg(test)]
mod tests {
    use super::*;

    async fn body(response: axum::response::Response) -> Value {
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn funding_windows_page_backwards_and_keep_exact_rates() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let pg = db::create_pool_sized(&url, 1).await.unwrap();
        db::run_migrations(&pg).await.unwrap();
        sqlx::raw_sql(
            "CREATE TEMP TABLE funding_samples (LIKE public.funding_samples);
             INSERT INTO funding_samples
               (instrument_id,sampled_at_ms,index_price_atoms,impact_bid_atoms,impact_ask_atoms,
                impact_notional_atoms,premium_e9,premium_avg_e9,predicted_rate_e9)
             SELECT instrument_id_of('BTC_USDT'), ms, 9007199254740993, 1, 2, 99, -3, -4, -5
             FROM generate_series(60000,240000,60000) AS ms;
             CREATE TEMP TABLE funding_history_readable (LIKE public.funding_history_readable);
             INSERT INTO funding_history_readable
               (id,instrument_id,symbol,settled_at,rate_e9,mark_price_ticks,long_paid_atoms,
                short_received_atoms,fund_residue_atoms,sample_count)
             VALUES (1,1,'BTC_USDT',to_timestamp(120),-5,123,0,0,0,NULL),
                    (2,1,'BTC_USDT',to_timestamp(180),-6,123,0,0,0,480)",
        )
        .execute(&pg)
        .await
        .unwrap();
        let state = State(AppState {
            db: Arc::new(pg.clone()),
        });
        let query = |limit| {
            Query(History {
                symbol: "BTC_USDT".into(),
                from_ns: Some(60_000_000_000),
                until_ns: Some(180_000_000_000),
                limit: Some(limit),
                offset: None,
            })
        };
        let sample = body(samples(state.clone(), query(1)).await).await;
        assert_eq!(sample["next"], 1);
        assert_eq!(sample["first"], "60000000000");
        assert_eq!(sample["last"], "240000000000");
        assert_eq!(sample["items"][0]["time_ns"], "180000000000");
        assert_eq!(sample["items"][0]["index_price_atoms"], "9007199254740993");
        assert_eq!(sample["items"][0]["predicted_rate_e9"], "-5");
        let settled = body(history(state, query(2)).await).await;
        assert!(settled["next"].is_null());
        assert_eq!(settled["items"][0]["rate_e9"], "-5");
        assert!(settled["items"][0]["sample_count"].is_null());
        assert_eq!(settled["items"][1]["sample_count"], "480");
        pg.close().await;
    }
}
