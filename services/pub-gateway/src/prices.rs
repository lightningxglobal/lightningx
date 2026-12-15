//! Public price snapshots and paired WebSocket updates. One background RPC
//! per gateway, independent of the number of web clients.
use super::*;
use risk_feed::proto::{GetPricesRequest, reference_prices_client::ReferencePricesClient};
use std::time::Duration;
use tokio::sync::watch;

pub const TAG: u8 = 25;
pub type Cache = Arc<DashMap<String, (i64, i64)>>;

pub fn encode(symbol: &str, index: i64, mark: i64) -> Vec<u8> {
    let mut frame = vec![0; 33];
    frame[0] = TAG;
    frame[1..1 + symbol.len()].copy_from_slice(symbol.as_bytes());
    frame[17..25].copy_from_slice(&index.to_le_bytes());
    frame[25..33].copy_from_slice(&mark.to_le_bytes());
    frame
}

pub fn channel(frame: &[u8]) -> Option<String> {
    if frame.len() != 33 {
        return None;
    }
    let symbol = std::str::from_utf8(&frame[1..17])
        .ok()?
        .trim_end_matches('\0');
    Some(format!("prices.{symbol}"))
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
    let (index, mark) = *value;
    Json(json!({"symbol":query.symbol,"index_price":decimal(index),"mark_price":decimal(mark)}))
        .into_response()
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
                for p in response.into_inner().prices {
                    values.insert(p.symbol, (p.index_atoms, p.mark_atoms));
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
                    false
                });
            }
            for symbol in listed.borrow().iter() {
                let pair = values.get(symbol).copied().unwrap_or_default();
                let old = state.prices.insert(symbol.clone(), pair);
                if (heartbeat || old != Some(pair)) && state.market_fanout.subscriber_count() != 0 {
                    state
                        .market_fanout
                        .send_owned(encode(symbol, pair.0, pair.1));
                }
            }
        }
    });
    Ok(())
}
