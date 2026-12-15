//! Public price snapshots and paired WebSocket updates. One background RPC
//! per gateway, independent of the number of web clients.
use super::*;
use risk_feed::proto::{
    FundingQuote, GetPricesRequest, reference_prices_client::ReferencePricesClient,
};
use std::time::Duration;
use tokio::sync::watch;

pub const TAG: u8 = 25;
pub const FUNDING_TAG: u8 = 26;
pub type Cache = Arc<DashMap<String, (i64, i64, FundingQuote)>>;

// Rates use signed billionths. MIN is outside the rate domain and denotes absence.
pub fn encode_funding(symbol: &str, quote: &FundingQuote) -> Vec<u8> {
    let mut frame = Vec::with_capacity(65);
    frame.push(FUNDING_TAG);
    frame.extend_from_slice(symbol.as_bytes());
    frame.resize(17, 0);
    frame.extend_from_slice(&quote.predicted_rate_e9.unwrap_or(i64::MIN).to_le_bytes());
    frame.extend_from_slice(&quote.last_rate_e9.unwrap_or(i64::MIN).to_le_bytes());
    frame.extend_from_slice(&quote.next_settlement_at_ms.to_le_bytes());
    frame.extend_from_slice(&quote.settled_at_ms.to_le_bytes());
    frame.extend_from_slice(&quote.sampled_at_ms.to_le_bytes());
    frame.extend_from_slice(&quote.interval_secs.to_le_bytes());
    frame.extend_from_slice(&quote.sample_count.to_le_bytes());
    frame
}

pub fn encode(symbol: &str, index: i64, mark: i64) -> Vec<u8> {
    let mut frame = vec![0; 33];
    frame[0] = TAG;
    frame[1..1 + symbol.len()].copy_from_slice(symbol.as_bytes());
    frame[17..25].copy_from_slice(&index.to_le_bytes());
    frame[25..33].copy_from_slice(&mark.to_le_bytes());
    frame
}

pub fn channel(frame: &[u8]) -> Option<String> {
    let prefix = match (frame.first().copied()?, frame.len()) {
        (TAG, 33) => "prices",
        (FUNDING_TAG, 65) => "funding",
        _ => return None,
    };
    let symbol = std::str::from_utf8(&frame[1..17])
        .ok()?
        .trim_end_matches('\0');
    Some(format!("{prefix}.{symbol}"))
}

fn decimal(atoms: i64) -> String {
    format!("{}.{:08}", atoms / 100_000_000, atoms % 100_000_000)
}

#[derive(Deserialize)]
pub struct PriceQuery {
    symbol: String,
}

pub async fn snapshot(State(state): State<AppState>, Query(query): Query<PriceQuery>) -> Response {
    let Some(value) = state.prices.get(&query.symbol) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let (index, mark, _) = *value;
    Json(json!({"symbol":query.symbol,"index_price":decimal(index),"mark_price":decimal(mark)}))
        .into_response()
}

fn funding_row(symbol: &str, f: &FundingQuote) -> serde_json::Value {
    json!({
        "symbol": symbol,
        "predicted_rate_e9": f.predicted_rate_e9.map(|n| n.to_string()),
        "last_rate_e9": f.last_rate_e9.map(|n| n.to_string()),
        "next_settlement_at_ms": f.next_settlement_at_ms,
        "settled_at_ms": f.settled_at_ms,
        "sampled_at_ms": f.sampled_at_ms,
        "interval_secs": f.interval_secs,
        "sample_count": f.sample_count
    })
}

#[derive(Deserialize)]
pub struct FundingQuery {
    pub symbol: Option<String>,
}

pub async fn funding(State(state): State<AppState>, Query(query): Query<FundingQuery>) -> Response {
    let rows: Vec<_> = match query.symbol {
        Some(symbol) => state
            .prices
            .get(&symbol)
            .map(|v| funding_row(&symbol, &v.2))
            .into_iter()
            .collect(),
        None => state
            .prices
            .iter()
            .map(|v| funding_row(v.key(), &v.2))
            .collect(),
    };
    Json(json!({"funding": rows})).into_response()
}

pub fn spawn(
    url: String,
    mut listed: watch::Receiver<Vec<String>>,
    state: AppState,
) -> anyhow::Result<()> {
    let endpoint = risk_feed::Endpoint::from_shared(url)?
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_millis(500));
    tokio::spawn(async move {
        let mut client = ReferencePricesClient::new(endpoint.connect_lazy());
        let mut timer = tokio::time::interval(Duration::from_millis(100));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = tokio::time::Instant::now();
        loop {
            timer.tick().await;
            let mut values = HashMap::new();
            if let Ok(response) = client.get_prices(GetPricesRequest {}).await {
                let response = response.into_inner();
                for p in response.prices {
                    values.insert(
                        p.symbol,
                        (p.index_atoms, p.mark_atoms, FundingQuote::default()),
                    );
                }
                for quote in response.funding {
                    let key = quote.symbol.clone();
                    values.entry(key).or_default().2 = quote;
                }
            }
            let heartbeat = last.elapsed() >= Duration::from_secs(1);
            if heartbeat {
                last = tokio::time::Instant::now();
            }
            if listed.has_changed().unwrap_or(false) {
                let visible: HashSet<_> = listed.borrow_and_update().iter().cloned().collect();
                state.prices.retain(|symbol, _| {
                    if visible.contains(symbol) {
                        return true;
                    }
                    state.market_fanout.send_owned(encode(symbol, 0, 0));
                    state
                        .market_fanout
                        .send_owned(encode_funding(symbol, &FundingQuote::default()));
                    false
                });
            }
            for symbol in listed.borrow().iter() {
                let pair = values.remove(symbol).unwrap_or_default();
                let mut cached = state.prices.entry(symbol.clone()).or_default();
                if state.market_fanout.subscriber_count() != 0 {
                    if heartbeat || (cached.0, cached.1) != (pair.0, pair.1) {
                        state
                            .market_fanout
                            .send_owned(encode(symbol, pair.0, pair.1));
                    }
                    if heartbeat || cached.2 != pair.2 {
                        state
                            .market_fanout
                            .send_owned(encode_funding(symbol, &pair.2));
                    }
                }
                *cached = pair;
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn funding_preserves_zero_negative_and_absent_rates() {
        let quote = FundingQuote {
            last_rate_e9: Some(-21),
            predicted_rate_e9: Some(0),
            sample_count: 8,
            ..Default::default()
        };
        let frame = encode_funding("LONGTOKEN_USDT", &quote);
        assert_eq!(
            market_channel(&frame).as_deref(),
            Some("funding.LONGTOKEN_USDT")
        );
        assert_eq!(&frame[17..25], &0_i64.to_le_bytes());
        assert_eq!(&frame[25..33], &(-21_i64).to_le_bytes());
        assert_eq!(&frame[61..65], &8_u32.to_le_bytes());
        let empty = encode_funding("BTC_USDT", &FundingQuote::default());
        assert_eq!(&empty[17..25], &i64::MIN.to_le_bytes());
        assert!(market_channel(&frame[..64]).is_none());
    }
}
