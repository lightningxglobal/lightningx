use super::*;

// ─── Tickers ──────────────────────────────────────────────────────────────────

pub(super) async fn handle_tickers(State(s): State<AppState>) -> impl IntoResponse {
    // Fast path: serve from in-memory `last_ticker` DashMap, populated by
    // live trade-event aggregation. Each entry is the already-stringified WS
    // ticker payload,
    // so we just collect-and-strip the WS envelope to match the REST
    // response shape. p50 here used to be 243ms (PG aggregate over the
    // trades table) — this path is sub-ms.
    //
    // Cold-start fallback: if last_ticker is empty (process just booted
    // and no trade has fired the broadcast yet), run the old PG query so
    // the first call after startup still returns something useful.
    if !s.last_ticker.is_empty() {
        let mut tickers: Vec<Value> = Vec::with_capacity(s.last_ticker.len());
        for entry in s.last_ticker.iter() {
            // Each cached value is SBE TICKER_MSG bytes. Decode on demand for REST.
            let Some(json) =
                lightning_transport::wire::ws_sbe::decode_ticker_for_rest(entry.value())
            else {
                continue;
            };
            tickers.push(json);
        }
        tickers.sort_by(|a, b| {
            let ks = a.get("symbol").and_then(|v| v.as_str()).unwrap_or("");
            let kt = b.get("symbol").and_then(|v| v.as_str()).unwrap_or("");
            ks.cmp(kt)
        });
        return (StatusCode::OK, Json(json!(tickers))).into_response();
    }

    let rows = sqlx::query(
        "SELECT s.symbol,
                MAX(t.price) FILTER (WHERE t.created_at > NOW() - INTERVAL '24 hours') AS high_24h,
                MIN(t.price) FILTER (WHERE t.created_at > NOW() - INTERVAL '24 hours') AS low_24h,
                SUM(t.quantity) FILTER (WHERE t.created_at > NOW() - INTERVAL '24 hours') AS vol_24h,
                (SELECT price FROM trades t2 WHERE t2.instrument_id = t.instrument_id ORDER BY created_at DESC LIMIT 1) AS last_price,
                (SELECT price FROM trades t3 WHERE t3.instrument_id = t.instrument_id AND t3.created_at > NOW() - INTERVAL '24 hours' ORDER BY created_at ASC LIMIT 1) AS open_24h
         FROM trades t JOIN symbols s ON s.instrument_id = t.instrument_id GROUP BY s.symbol, t.instrument_id ORDER BY s.symbol",
    )
    .fetch_all(s.db.as_ref()).await;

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

// ─── K-lines ──────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(super) struct KlinesQuery {
    symbol: String,
    interval: Option<String>,
    limit: Option<i64>,
}

pub(super) async fn handle_klines(
    State(s): State<AppState>,
    QueryParams(params): QueryParams<KlinesQuery>,
) -> impl IntoResponse {
    let interval = params.interval.unwrap_or_else(|| "1m".to_string());
    let limit = params.limit.unwrap_or(200).min(1000);
    // Read from klines table (written by kline_service). Return the most recent
    // N bars in ascending time order so the frontend always sees current data.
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
    .bind(&interval)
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
