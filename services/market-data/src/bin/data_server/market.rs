use super::*;

// ─── Handlers ─────────────────────────────────────────────────────────────────

pub(super) async fn handle_tickers(State(s): State<AppState>) -> impl IntoResponse {
    let rows = sqlx::query(
        "SELECT s.symbol,
                COALESCE(
                  MAX(t.price) FILTER (WHERE t.created_at > NOW() - INTERVAL '24 hours'),
                  MAX(t.price)
                ) AS high_24h,
                COALESCE(
                  MIN(t.price) FILTER (WHERE t.created_at > NOW() - INTERVAL '24 hours'),
                  MIN(t.price)
                ) AS low_24h,
                COALESCE(
                  SUM(t.quantity) FILTER (WHERE t.created_at > NOW() - INTERVAL '24 hours'),
                  SUM(t.quantity)
                ) AS vol_24h,
                (SELECT price FROM trades t2 WHERE t2.symbol = s.symbol ORDER BY created_at DESC LIMIT 1) AS last_price,
                COALESCE(
                  (SELECT price FROM trades t3 WHERE t3.symbol = s.symbol AND t3.created_at > NOW() - INTERVAL '24 hours' ORDER BY created_at ASC LIMIT 1),
                  (SELECT price FROM trades t4 WHERE t4.symbol = s.symbol ORDER BY created_at ASC LIMIT 1)
                ) AS open_24h
         FROM symbols s
         LEFT JOIN trades t ON t.symbol = s.symbol
         WHERE s.active = TRUE
         GROUP BY s.symbol ORDER BY s.symbol",
    )
    .fetch_all(s.db.as_ref())
    .await;

    match rows {
        Ok(rows) => {
            use sqlx::Row;
            let tickers: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let last: Option<f64> = r.get("last_price");
                    let open: Option<f64> = r.get("open_24h");
                    let change = match (last, open) {
                        (Some(l), Some(o)) if o != 0.0 => (l - o) / o * 100.0,
                        _ => 0.0,
                    };
                    json!({
                        "symbol": r.get::<String, _>("symbol"),
                        "last":   last,
                        "high":   r.get::<Option<f64>, _>("high_24h"),
                        "low":    r.get::<Option<f64>, _>("low_24h"),
                        "volume": r.get::<Option<f64>, _>("vol_24h"),
                        "change": change,
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!(tickers))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct KlinesQuery {
    pub(super) symbol: String,
    pub(super) interval: Option<String>,
    pub(super) limit: Option<i64>,
}

pub(super) async fn handle_klines(
    State(s): State<AppState>,
    Query(params): Query<KlinesQuery>,
) -> impl IntoResponse {
    let interval = params.interval.as_deref().unwrap_or("1m");
    let limit = params.limit.unwrap_or(200).min(1000);

    // Map frontend interval codes to PostgreSQL date_bin durations (whitelist).
    let bin_width = match interval {
        "5m" => "5 minutes",
        "15m" => "15 minutes",
        "1h" => "1 hour",
        "4h" => "4 hours",
        "1d" => "1 day",
        _ => "1 minute",
    };

    let sql = format!(
        "SELECT
           extract(epoch FROM date_bin('{bin}', created_at, TIMESTAMPTZ '2000-01-01'))::bigint AS time,
           (array_agg(price ORDER BY created_at ASC))[1] AS open,
           max(price) AS high,
           min(price) AS low,
           (array_agg(price ORDER BY created_at DESC))[1] AS close,
           sum(quantity) AS volume
         FROM trades
         WHERE symbol = $1
         GROUP BY date_bin('{bin}', created_at, TIMESTAMPTZ '2000-01-01')
         ORDER BY time ASC
         LIMIT $2",
        bin = bin_width
    );

    let rows = sqlx::query(&sql)
        .bind(&params.symbol)
        .bind(limit)
        .fetch_all(s.db.as_ref())
        .await;

    match rows {
        Ok(rows) => {
            use sqlx::Row;
            let candles: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "time":   r.get::<i64, _>("time"),
                        "open":   r.get::<f64, _>("open"),
                        "high":   r.get::<f64, _>("high"),
                        "low":    r.get::<f64, _>("low"),
                        "close":  r.get::<f64, _>("close"),
                        "volume": r.get::<f64, _>("volume"),
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!(candles))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct AggTradesQuery {
    pub(super) symbol: String,
    pub(super) interval: Option<String>,
    pub(super) limit: Option<i64>,
}

pub(super) async fn handle_agg_trades(
    State(s): State<AppState>,
    Query(q): Query<AggTradesQuery>,
) -> impl IntoResponse {
    let interval = q.interval.as_deref().unwrap_or("1s");
    let limit = q.limit.unwrap_or(60).clamp(1, 300);

    // Whitelist the interval — interpolated into SQL, must not be user-controlled.
    let bin_width = match interval {
        "5s" => "5 seconds",
        "30s" => "30 seconds",
        _ => "1 second",
    };

    let sql = format!(
        "SELECT
           extract(epoch FROM date_bin('{bin}', created_at, TIMESTAMPTZ '2000-01-01'))::bigint AS time,
           (array_agg(price ORDER BY created_at ASC))[1]  AS open,
           max(price)                                      AS high,
           min(price)                                      AS low,
           (array_agg(price ORDER BY created_at DESC))[1] AS close,
           sum(quantity)                                   AS volume,
           count(*)::bigint                                AS trade_count
         FROM trades
         WHERE symbol = $1
         GROUP BY date_bin('{bin}', created_at, TIMESTAMPTZ '2000-01-01')
         ORDER BY time DESC
         LIMIT $2",
        bin = bin_width,
    );

    let rows = sqlx::query(&sql)
        .bind(&q.symbol)
        .bind(limit)
        .fetch_all(s.db.as_ref())
        .await;

    match rows {
        Ok(rows) => {
            use sqlx::Row;
            // Returned DESC for the LIMIT; reverse so consumers get ASC.
            let mut bars: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "time":        r.get::<i64, _>("time"),
                        "open":        r.get::<f64, _>("open"),
                        "high":        r.get::<f64, _>("high"),
                        "low":         r.get::<f64, _>("low"),
                        "close":       r.get::<f64, _>("close"),
                        "volume":      r.get::<f64, _>("volume"),
                        "trade_count": r.get::<i64, _>("trade_count"),
                    })
                })
                .collect();
            bars.reverse();
            (StatusCode::OK, Json(json!(bars))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// Returns configured trading symbols from the `symbols` table (seeded by
// exchange-server on startup), falling back to distinct symbols in `orders`.
pub(super) async fn handle_symbols(State(s): State<AppState>) -> impl IntoResponse {
    // Try the canonical symbols table first.
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT symbol FROM symbols WHERE active = TRUE ORDER BY symbol",
    )
    .fetch_all(s.db.as_ref())
    .await;

    let symbols = match rows {
        Ok(v) if !v.is_empty() => v,
        _ => {
            // Fall back to order history for older deployments.
            sqlx::query_scalar::<_, String>("SELECT DISTINCT symbol FROM orders ORDER BY symbol")
                .fetch_all(s.db.as_ref())
                .await
                .unwrap_or_default()
        }
    };

    (StatusCode::OK, Json(json!(symbols))).into_response()
}

pub(super) async fn handle_market_trades(
    State(s): State<AppState>,
    Query(q): Query<TradeQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(50).min(200);
    let rows = sqlx::query(
        "SELECT t.id, t.symbol, t.price, t.quantity,
                (EXTRACT(EPOCH FROM t.created_at)::bigint * 1000000
                 + EXTRACT(MICROSECONDS FROM t.created_at)::bigint % 1000000) AS ts_us,
                CASE
                    WHEN t.buy_order_id IS NULL OR t.sell_order_id IS NULL THEN 'buy'
                    WHEN t.buy_order_id > t.sell_order_id THEN 'buy'
                    ELSE 'sell'
                END AS side
         FROM trades t
         WHERE ($1::text IS NULL OR t.symbol = $1)
         ORDER BY t.created_at DESC, t.id DESC
         LIMIT $2",
    )
    .bind(&q.symbol)
    .bind(limit)
    .fetch_all(s.db.as_ref())
    .await;

    match rows {
        Ok(rows) => {
            use sqlx::Row;
            let out: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "id":    r.get::<i64, _>("id"),
                        "price": r.get::<f64, _>("price"),
                        "qty":   r.get::<f64, _>("quantity"),
                        "side":  r.get::<String, _>("side"),
                        "ts":    r.get::<i64, _>("ts_us"),
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!(out))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}
