use super::*;
use lightning_infra::extract::QueryParams;

// ─── Handlers ─────────────────────────────────────────────────────────────────

pub(super) async fn handle_tickers(State(s): State<AppState>) -> impl IntoResponse {
    let rows = sqlx::query(
        "SELECT s.symbol,
                COALESCE(
                  MAX(t.price) FILTER (WHERE t.created_at >= date_trunc('minute', NOW()) - INTERVAL '1439 minutes'),
                  MAX(t.price)
                ) AS high_24h,
                COALESCE(
                  MIN(t.price) FILTER (WHERE t.created_at >= date_trunc('minute', NOW()) - INTERVAL '1439 minutes'),
                  MIN(t.price)
                ) AS low_24h,
                COALESCE(
                  SUM(t.quantity) FILTER (WHERE t.created_at >= date_trunc('minute', NOW()) - INTERVAL '1439 minutes'),
                  0
                ) AS vol_24h,
                COALESCE(
                  SUM(t.price * t.quantity) FILTER (WHERE t.created_at >= date_trunc('minute', NOW()) - INTERVAL '1439 minutes'),
                  0
                ) AS quote_volume,
                (SELECT price FROM trades t2 WHERE t2.instrument_id = s.instrument_id ORDER BY created_at DESC LIMIT 1) AS last_price,
                COALESCE(
                  (SELECT price FROM trades t3 WHERE t3.instrument_id = s.instrument_id AND t3.created_at >= date_trunc('minute', NOW()) - INTERVAL '1439 minutes' ORDER BY created_at ASC LIMIT 1),
                  (SELECT price FROM trades t4 WHERE t4.instrument_id = s.instrument_id ORDER BY created_at ASC LIMIT 1)
                ) AS open_24h
         FROM symbols s
         LEFT JOIN trades t ON t.instrument_id = s.instrument_id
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
                        "quote_volume": r.get::<f64, _>("quote_volume"),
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
    QueryParams(params): QueryParams<KlinesQuery>,
) -> impl IntoResponse {
    let interval = params.interval.as_deref().unwrap_or("1m");
    // 1500 covers 24 hours of 1m bars, which the public gateway asks for at startup.
    let limit = params.limit.unwrap_or(200).clamp(1, 1500);
    if !matches!(interval, "1m" | "5m" | "15m" | "1h") {
        return (StatusCode::OK, Json(json!([]))).into_response();
    }

    // Read from the klines table (written by kline_service). Return the most
    // recent N bars in ascending time order.
    let rows = sqlx::query(
        "SELECT open_time AS time, open, high, low, close, volume
         FROM (
           SELECT open_time, open, high, low, close, volume
           FROM klines
           WHERE instrument_id = (SELECT instrument_id FROM symbols WHERE symbol = $1) AND interval = $2
           ORDER BY open_time DESC
           LIMIT $3
         ) sub
         ORDER BY time ASC",
    )
    .bind(&params.symbol)
    .bind(interval)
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
    QueryParams(q): QueryParams<AggTradesQuery>,
) -> impl IntoResponse {
    let interval = q.interval.as_deref().unwrap_or("1s");
    let limit = q.limit.unwrap_or(60).clamp(1, 300);

    // Whitelist the interval — interpolated into SQL, must not be user-controlled.
    let bin_width = match interval {
        "5s" => "5 seconds",
        "30s" => "30 seconds",
        _ => "1 second",
    };

    aggregate_trades(&s, &q.symbol, bin_width, limit, "").await
}

// Only complete minutes are authoritative. The gateway refreshes the startup
// minute after the clock crosses the live boundary.
pub(super) async fn handle_ticker_minutes(
    State(s): State<AppState>,
    QueryParams(q): QueryParams<AggTradesQuery>,
) -> impl IntoResponse {
    aggregate_trades(
        &s,
        &q.symbol,
        "1 minute",
        1440,
        "AND created_at >= date_trunc('minute', NOW()) - INTERVAL '24 hours'
         AND created_at < date_trunc('minute', NOW())",
    )
    .await
}

async fn aggregate_trades(
    s: &AppState,
    symbol: &str,
    bin_width: &'static str,
    limit: i64,
    time_filter: &'static str,
) -> axum::response::Response {
    let sql = format!(
        "SELECT
           extract(epoch FROM date_bin('{bin}', created_at, TIMESTAMPTZ '2000-01-01'))::bigint AS time,
           (array_agg(price ORDER BY created_at ASC, trade_id ASC))[1]  AS open,
           max(price)                                      AS high,
           min(price)                                      AS low,
           (array_agg(price ORDER BY created_at DESC, trade_id DESC))[1] AS close,
           sum(quantity)                                   AS volume,
           sum(price * quantity)                           AS quote_volume,
           count(*)::bigint                                AS trade_count
         FROM trades
         WHERE instrument_id = (SELECT instrument_id FROM symbols WHERE symbol = $1)
           {time_filter}
         GROUP BY date_bin('{bin}', created_at, TIMESTAMPTZ '2000-01-01')
         ORDER BY time DESC
         LIMIT $2",
        bin = bin_width,
    );

    let rows = sqlx::query(&sql)
        .bind(symbol)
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
                        "quote_volume": r.get::<f64, _>("quote_volume"),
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
        Ok(v) => v,
        _ => {
            // Fall back to order history for older deployments.
            sqlx::query_scalar::<_, String>("SELECT DISTINCT symbol FROM orders_readable ORDER BY symbol")
                .fetch_all(s.db.as_ref())
                .await
                .unwrap_or_default()
        }
    };

    (StatusCode::OK, Json(json!(symbols))).into_response()
}

pub(super) async fn handle_instruments(State(s): State<AppState>) -> impl IntoResponse {
    let instruments = sqlx::query_as::<_, (i32, String)>(
        "SELECT instrument_id, symbol FROM symbols WHERE instrument_id IS NOT NULL ORDER BY instrument_id",
    ).fetch_all(s.db.as_ref()).await;
    match instruments {
        Ok(instruments) => {
            let instruments: Vec<_> = instruments.into_iter().map(|(instrument_id, symbol)|
                json!({ "instrument_id": instrument_id, "symbol": symbol })).collect();
            (StatusCode::OK, Json(json!(instruments))).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "could not read the instrument catalog");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "instrument catalog unavailable"}))).into_response()
        }
    }
}

#[derive(Deserialize)]
pub(super) struct TradeQuery {
    pub(super) symbol: Option<String>,
    pub(super) limit: Option<i64>,
}

/// One public trade in the customer shape (D2): `trade_id` as a string, the
/// symbol, price and quantity as decimal strings, the taker's side by name,
/// `time` in Unix milliseconds.
fn market_trade_json(
    trade_id: i64,
    symbol: &str,
    price_atoms: i64,
    quantity_atoms: i64,
    taker_side: i16,
    time_ms: i64,
) -> Value {
    use lightning_domain::money::AmountAtoms;
    let side = u8::try_from(taker_side)
        .ok()
        .and_then(lightning_model::Side::from_code);
    json!({
        "trade_id": trade_id.to_string(),
        "symbol": symbol,
        "price": AmountAtoms::from_atoms(price_atoms).to_decimal_string(),
        "quantity": AmountAtoms::from_atoms(quantity_atoms).to_decimal_string(),
        "side": side.map(lightning_model::Side::name),
        "time": time_ms,
    })
}

pub(super) async fn handle_market_trades(
    State(s): State<AppState>,
    QueryParams(q): QueryParams<TradeQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(50).min(200);
    let rows = sqlx::query(
        "SELECT t.trade_id, s.symbol, t.price_atoms, t.quantity_atoms, t.taker_side,
                (EXTRACT(EPOCH FROM t.created_at) * 1000)::bigint AS time_ms
         FROM trades t JOIN symbols s ON s.instrument_id = t.instrument_id
         WHERE ($1::text IS NULL OR s.symbol = $1)
         ORDER BY t.created_at DESC, t.trade_id DESC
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
                    market_trade_json(
                        r.get("trade_id"),
                        r.get("symbol"),
                        r.get("price_atoms"),
                        r.get("quantity_atoms"),
                        r.get("taker_side"),
                        r.get("time_ms"),
                    )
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A public trade as customers see it: string trade id, the symbol,
    /// decimal-string price and quantity, side by name, Unix ms time.
    #[test]
    fn market_trade_json_is_the_customer_shape() {
        let v = market_trade_json(
            7,
            "BTC_USDT",
            5_000_050_000_000,
            1_000_000,
            2,
            1_700_000_000_123,
        );
        assert_eq!(
            v,
            json!({
                "trade_id": "7",
                "symbol": "BTC_USDT",
                "price": "50000.5",
                "quantity": "0.01",
                "side": "sell",
                "time": 1_700_000_000_123_i64,
            })
        );
        assert_eq!(
            market_trade_json(8, "ETH_USDT", 100_000_000, 100_000_000, 1, 0)["side"],
            "buy"
        );
    }
}
