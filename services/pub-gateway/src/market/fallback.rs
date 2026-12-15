use super::*;

/// HTTP client for the data service (PostgreSQL-backed history).
pub(crate) struct Fallback {
    base_url: String,
    funding_base: String,
    client: reqwest::Client,
}

/// `MARKET_DATA_FALLBACK_URL`: unset means the local data service, empty disables.
pub(crate) fn fallback_url(var: Option<&str>) -> Option<String> {
    match var {
        None => Some("http://127.0.0.1:4002".to_string()),
        Some("") => None,
        Some(url) => Some(url.trim_end_matches('/').to_string()),
    }
}

impl Fallback {
    pub(crate) fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_string(),
            funding_base: std::env::var("PRIVATE_GATEWAY_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:4003".to_owned()),
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                .no_proxy()
                .build()
                .expect("reqwest client"),
        }
    }

    pub(crate) fn from_env() -> Option<Self> {
        let var = std::env::var("MARKET_DATA_FALLBACK_URL").ok();
        fallback_url(var.as_deref()).map(|url| Self::new(&url))
    }

    pub(crate) async fn symbols(&self) -> anyhow::Result<Vec<String>> {
        let r = self
            .client
            .get(format!("{}/api/symbols", self.base_url))
            .send()
            .await?
            .error_for_status()?;
        Ok(r.json().await?)
    }

    pub(crate) async fn klines(
        &self,
        symbol: &str,
        interval: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<Bar>> {
        let limit = limit.to_string();
        let r = self
            .client
            .get(format!("{}/api/klines", self.base_url))
            .query(&[
                ("symbol", symbol),
                ("interval", interval),
                ("limit", &limit),
            ])
            .send()
            .await?
            .error_for_status()?;
        Ok(r.json().await?)
    }

    pub(crate) async fn trade_history(
        &self,
        path: &str,
        query: &str,
    ) -> anyhow::Result<serde_json::Value> {
        let endpoint = if path == "funding" {
            format!("{}/internal/v1/funding", self.funding_base.trim_end_matches('/'))
        } else {
            format!("{}/api/{path}", self.base_url)
        };
        let mut url = reqwest::Url::parse(&endpoint)?;
        url.set_query(Some(query));
        Ok(self
            .client
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub(crate) async fn tickers(&self) -> anyhow::Result<serde_json::Value> {
        let r = self
            .client
            .get(format!("{}/api/tickers", self.base_url))
            .send()
            .await?
            .error_for_status()?;
        Ok(r.json().await?)
    }
}

/// A stand-in for the data service, for tests in this crate.
#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use axum::extract::RawQuery;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    pub(crate) struct Mock {
        /// Symbols returned by /api/symbols.
        pub symbols: Arc<Mutex<Vec<String>>>,
        /// Bars returned by /api/klines, keyed by interval.
        pub klines: Arc<Mutex<HashMap<String, Vec<Bar>>>>,
        /// Body returned by /api/tickers.
        pub tickers: Arc<Mutex<serde_json::Value>>,
        /// Number of leading /api/symbols requests answered with 500.
        pub fail_symbols: Arc<AtomicUsize>,
        /// Answer everything with 500 and this body.
        pub fail_all: Arc<Mutex<Option<String>>>,
        /// Query strings received by /api/klines.
        pub kline_queries: Arc<Mutex<Vec<String>>>,
    }

    fn err(body: &str) -> Response {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            body.to_string(),
        )
            .into_response()
    }

    async fn symbols(State(m): State<Mock>) -> Response {
        if let Some(body) = m.fail_all.lock().unwrap().as_deref() {
            return err(body);
        }
        let left = m.fail_symbols.load(Ordering::SeqCst);
        if left > 0 {
            m.fail_symbols.store(left - 1, Ordering::SeqCst);
            return err("down");
        }
        Json(m.symbols.lock().unwrap().clone()).into_response()
    }

    async fn klines(State(m): State<Mock>, RawQuery(q): RawQuery) -> Response {
        if let Some(body) = m.fail_all.lock().unwrap().as_deref() {
            return err(body);
        }
        let q = q.unwrap_or_default();
        let interval = q
            .split('&')
            .find_map(|kv| kv.strip_prefix("interval="))
            .unwrap_or("1m")
            .to_string();
        m.kline_queries.lock().unwrap().push(q);
        let bars = m
            .klines
            .lock()
            .unwrap()
            .get(&interval)
            .cloned()
            .unwrap_or_default();
        Json(bars).into_response()
    }

    async fn tickers(State(m): State<Mock>) -> Response {
        if let Some(body) = m.fail_all.lock().unwrap().as_deref() {
            return err(body);
        }
        Json(m.tickers.lock().unwrap().clone()).into_response()
    }

    /// Start the mock on a free port and return its base URL.
    pub(crate) async fn serve(m: Mock) -> String {
        let app = Router::new()
            .route("/api/symbols", get(symbols))
            .route("/api/klines", get(klines))
            .route("/api/tickers", get(tickers))
            .with_state(m);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }
}

#[cfg(test)]
mod tests {
    use super::mock::*;
    use super::*;

    #[tokio::test]
    async fn klines_sends_query_and_parses_bars() {
        let m = Mock::default();
        let bar = Bar {
            time: 60,
            open: 1.0,
            high: 2.0,
            low: 0.5,
            close: 1.5,
            volume: 3.0,
        };
        m.klines.lock().unwrap().insert("5m".into(), vec![bar]);
        let fb = Fallback::new(&serve(m.clone()).await);
        assert_eq!(fb.klines("BTC_USDT", "5m", 7).await.unwrap(), vec![bar]);
        assert_eq!(
            *m.kline_queries.lock().unwrap(),
            vec!["symbol=BTC_USDT&interval=5m&limit=7"]
        );
    }

    #[tokio::test]
    async fn symbols_parses_string_array() {
        let m = Mock::default();
        *m.symbols.lock().unwrap() = vec!["BTC_USDT".into(), "ETH_USDT".into()];
        let fb = Fallback::new(&serve(m).await);
        assert_eq!(fb.symbols().await.unwrap(), vec!["BTC_USDT", "ETH_USDT"]);
    }

    #[tokio::test]
    async fn http_500_is_error() {
        let m = Mock::default();
        *m.fail_all.lock().unwrap() = Some("boom".into());
        let fb = Fallback::new(&serve(m).await);
        assert!(fb.symbols().await.is_err());
        assert!(fb.klines("BTC_USDT", "1m", 1).await.is_err());
        assert!(fb.tickers().await.is_err());
    }

    #[tokio::test]
    async fn unreachable_is_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let fb = Fallback::new(&format!("http://{addr}"));
        assert!(fb.symbols().await.is_err());
    }

    #[test]
    fn fallback_url_rules() {
        assert_eq!(fallback_url(None).as_deref(), Some("http://127.0.0.1:4002"));
        assert_eq!(fallback_url(Some("")), None);
        assert_eq!(
            fallback_url(Some("http://d:9/")).as_deref(),
            Some("http://d:9")
        );
    }
}
