use super::*;

#[derive(Deserialize)]
pub(super) struct KlinesQuery {
    symbol: String,
    interval: Option<String>,
    limit: Option<i64>,
}

fn fallback_unavailable(e: anyhow::Error) -> Response {
    // The data service's error text may contain SQL; do not pass it on.
    tracing::warn!("data service request failed: {e}");
    (
        axum::http::StatusCode::BAD_GATEWAY,
        Json(json!({"error": "market data fallback unavailable"})),
    )
        .into_response()
}

pub(super) async fn handle_trade_history(
    State(s): State<AppState>,
    uri: axum::http::Uri,
) -> Response {
    let Some(fb) = &s.fallback else {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let endpoint = match uri.path() {
        "/agg-trades" => "agg-trades",
        "/funding-history" => "funding-history",
        "/funding-samples" => "funding-samples",
        "/market-trades" => "market-trades",
        _ => return axum::http::StatusCode::NOT_FOUND.into_response(),
    };
    match fb
        .trade_history(endpoint, uri.query().unwrap_or_default())
        .await
    {
        Ok(body) => Json(body).into_response(),
        Err(err) => fallback_unavailable(err),
    }
}

/// 24h ticker of every symbol, from memory. Until history is loaded the
/// memory window only covers trades since startup, so the data service
/// answers while it can.
pub(super) async fn handle_tickers(State(s): State<AppState>) -> Response {
    let mut fallback_error = None;
    if let Some(fb) = s.fallback.as_ref().filter(|_| !s.klines.history_loaded()) {
        match fb.tickers().await {
            Ok(body) if body.as_array().is_some_and(|a| !a.is_empty()) => {
                return Json(body).into_response();
            }
            Ok(_) => {}
            Err(e) => fallback_error = Some(e),
        }
    }
    let mut tickers: Vec<serde_json::Value> = s
        .last_ticker
        .iter()
        .filter_map(|e| ws_sbe::decode_ticker_for_rest(e.value()))
        .collect();
    if !tickers.is_empty() {
        tickers.sort_by(|a, b| a["symbol"].as_str().cmp(&b["symbol"].as_str()));
        return Json(tickers).into_response();
    }
    match fallback_error {
        Some(e) => fallback_unavailable(e),
        None => Json(json!([])).into_response(),
    }
}

/// Most recent klines, ascending. From memory once the symbol's history has
/// been loaded; until then the data service answers.
pub(super) async fn handle_klines(
    State(s): State<AppState>,
    q: Result<Query<KlinesQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(q) = match q {
        Ok(q) => q,
        Err(rejection) => {
            return (
                rejection.status(),
                Json(json!({"error": rejection.body_text()})),
            )
                .into_response();
        }
    };
    let interval = q.interval.as_deref().unwrap_or("1m");
    let Some(idx) = interval_index(interval) else {
        return Json(json!([])).into_response();
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as usize;
    if let Some(bars) = s.klines.recent(&q.symbol, idx, limit) {
        return Json(bars).into_response();
    }
    match &s.fallback {
        None => Json(json!([])).into_response(),
        Some(fb) => match fb.klines(&q.symbol, interval, limit).await {
            Ok(bars) => Json(bars).into_response(),
            Err(e) => fallback_unavailable(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::mock::*;

    const LIVE_START: i64 = 600_000;

    fn state(fallback: Option<Fallback>) -> AppState {
        let read_pool = Arc::new(PublicReadActorPool::new());
        AppState {
            prices: Default::default(),
            market_fanout: Arc::new(MarketFanout::new_with_actors(read_pool.market_senders())),
            last_depth: Arc::new(DashMap::new()),
            last_ticker: Arc::new(DashMap::new()),
            write_pool: Arc::new(WriteActorPool::new()),
            read_pool,
            klines: Arc::new(KlineCache::new(LIVE_START)),
            fallback: fallback.map(Arc::new),
        }
    }

    fn history(s: &AppState, n: i64) {
        let bars: Vec<Bar> = (0..n)
            .map(|i| Bar {
                time: i * 60,
                open: 1.0,
                high: 2.0,
                low: 0.5,
                close: 1.5,
                volume: 3.0,
            })
            .collect();
        s.klines.apply_history("BTC_USDT", 0, &bars);
    }

    async fn body(r: Response) -> (u16, serde_json::Value) {
        let status = r.status().as_u16();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn klines(
        s: &AppState,
        symbol: &str,
        interval: Option<&str>,
        limit: Option<i64>,
    ) -> (u16, serde_json::Value) {
        let q = KlinesQuery {
            symbol: symbol.to_string(),
            interval: interval.map(str::to_string),
            limit,
        };
        body(handle_klines(State(s.clone()), Ok(Query(q))).await).await
    }

    fn put_ticker(s: &AppState, symbol: &str, last: f64) {
        let frame = ws_sbe::encode_ticker(symbol, last, 0.0, last, last, 1.0);
        s.last_ticker
            .insert(symbol.to_string(), Arc::from(frame.as_slice()));
    }

    #[tokio::test]
    async fn funding_uses_only_the_selected_cached_quote() {
        let s = state(None);
        let quote = risk_feed::proto::FundingQuote {
            predicted_rate_e9: Some(-25),
            sample_count: 3,
            ..Default::default()
        };
        s.prices.insert("ETH_USDT".into(), (1, 1, quote));
        s.prices.insert("BTC_USDT".into(), Default::default());
        let q = prices::FundingQuery {
            symbol: Some("ETH_USDT".into()),
        };
        let (status, v) = body(prices::funding(State(s), Query(q)).await).await;
        assert_eq!(status, 200);
        let rows = v["funding"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["predicted_rate_e9"], "-25");
        assert_eq!(rows[0]["sample_count"], 3);
        assert!(rows[0]["last_rate_e9"].is_null());
    }

    #[tokio::test]
    async fn tickers_from_memory_sorted_by_symbol() {
        let s = state(None);
        put_ticker(&s, "ETH_USDT", 2.0);
        put_ticker(&s, "BTC_USDT", 1.0);
        let (status, v) = body(handle_tickers(State(s)).await).await;
        assert_eq!(status, 200);
        assert_eq!(v[0]["symbol"], "BTC_USDT");
        assert_eq!(v[1]["symbol"], "ETH_USDT");
        assert_eq!(v[1]["last"], 2.0);
    }

    #[tokio::test]
    async fn tickers_use_fallback_until_history_is_loaded() {
        let m = Mock::default();
        *m.tickers.lock().unwrap() = json!([{"symbol": "BTC_USDT", "last": 9.0}]);
        let s = state(Some(Fallback::new(&serve(m).await)));
        put_ticker(&s, "BTC_USDT", 1.0);
        let (_, v) = body(handle_tickers(State(s.clone())).await).await;
        assert_eq!(v[0]["last"], 9.0);
        s.klines.set_history_loaded();
        let (_, v) = body(handle_tickers(State(s)).await).await;
        assert_eq!(v[0]["last"], 1.0);
    }

    #[tokio::test]
    async fn tickers_from_memory_when_data_service_has_none() {
        let s = state(Some(Fallback::new(&serve(Mock::default()).await)));
        put_ticker(&s, "BTC_USDT", 1.0);
        let (_, v) = body(handle_tickers(State(s)).await).await;
        assert_eq!(v[0]["last"], 1.0);
    }

    #[tokio::test]
    async fn tickers_fall_back_to_memory_when_data_service_is_down() {
        let m = Mock::default();
        *m.fail_all.lock().unwrap() = Some("boom".into());
        let s = state(Some(Fallback::new(&serve(m).await)));
        put_ticker(&s, "BTC_USDT", 1.0);
        let (status, v) = body(handle_tickers(State(s)).await).await;
        assert_eq!(status, 200);
        assert_eq!(v[0]["last"], 1.0);
    }

    #[tokio::test]
    async fn tickers_empty_without_fallback_is_empty_array() {
        let (status, v) = body(handle_tickers(State(state(None))).await).await;
        assert_eq!((status, v), (200, json!([])));
    }

    #[tokio::test]
    async fn tickers_empty_uses_fallback() {
        let m = Mock::default();
        *m.tickers.lock().unwrap() = json!([{"symbol": "BTC_USDT", "last": 9.0}]);
        let s = state(Some(Fallback::new(&serve(m).await)));
        let (status, v) = body(handle_tickers(State(s)).await).await;
        assert_eq!(
            (status, v),
            (200, json!([{"symbol": "BTC_USDT", "last": 9.0}]))
        );
    }

    #[tokio::test]
    async fn klines_from_memory() {
        let s = state(None);
        history(&s, 3);
        let (status, v) = klines(&s, "BTC_USDT", Some("1m"), Some(2)).await;
        assert_eq!(status, 200);
        assert_eq!(
            v,
            json!([
                {"time": 60, "open": 1.0, "high": 2.0, "low": 0.5, "close": 1.5, "volume": 3.0},
                {"time": 120, "open": 1.0, "high": 2.0, "low": 0.5, "close": 1.5, "volume": 3.0},
            ])
        );
    }

    #[tokio::test]
    async fn klines_defaults() {
        let s = state(None);
        history(&s, 250);
        let (_, v) = klines(&s, "BTC_USDT", None, None).await;
        assert_eq!(v.as_array().unwrap().len(), 200);
    }

    #[tokio::test]
    async fn klines_limit_is_clamped() {
        let s = state(None);
        history(&s, 1_200);
        for (limit, want) in [(0, 1), (-1, 1), (5_000, 1_000)] {
            let (_, v) = klines(&s, "BTC_USDT", None, Some(limit)).await;
            assert_eq!(v.as_array().unwrap().len(), want);
        }
    }

    #[tokio::test]
    async fn klines_unsupported_interval_is_empty_and_skips_fallback() {
        let m = Mock::default();
        let s = state(Some(Fallback::new(&serve(m.clone()).await)));
        let (status, v) = klines(&s, "BTC_USDT", Some("4h"), None).await;
        assert_eq!((status, v), (200, json!([])));
        assert!(m.kline_queries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn klines_unseeded_uses_fallback_with_clamped_limit() {
        let m = Mock::default();
        let bar = Bar {
            time: 300,
            open: 1.0,
            high: 1.0,
            low: 1.0,
            close: 1.0,
            volume: 1.0,
        };
        m.klines.lock().unwrap().insert("5m".into(), vec![bar]);
        let s = state(Some(Fallback::new(&serve(m.clone()).await)));
        let (status, v) = klines(&s, "BTC_USDT", Some("5m"), Some(5_000)).await;
        assert_eq!(status, 200);
        assert_eq!(v[0]["time"], 300);
        assert_eq!(
            *m.kline_queries.lock().unwrap(),
            vec!["symbol=BTC_USDT&interval=5m&limit=1000"]
        );
    }

    #[tokio::test]
    async fn klines_unseeded_without_fallback_is_empty() {
        let (status, v) = klines(&state(None), "BTC_USDT", None, None).await;
        assert_eq!((status, v), (200, json!([])));
    }

    #[tokio::test]
    async fn fallback_down_is_502_without_leaking_its_error() {
        let m = Mock::default();
        *m.fail_all.lock().unwrap() = Some("secret sql".into());
        let s = state(Some(Fallback::new(&serve(m).await)));
        let (status, v) = klines(&s, "BTC_USDT", None, None).await;
        assert_eq!(status, 502);
        assert_eq!(v, json!({"error": "market data fallback unavailable"}));
        let (status, v) = body(handle_tickers(State(s)).await).await;
        assert_eq!(status, 502);
        assert!(!v.to_string().contains("secret"));
    }
}
