use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{collections::BTreeMap, future::Future, path::PathBuf};

use serde::Deserialize;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

pub mod proto {
    tonic::include_proto!("riskfeed.v1");
}

use proto::{
    GetMarkPricesRequest, GetMarkPricesResponse, MarkPrice,
    mark_feed_server::{MarkFeed, MarkFeedServer},
};

#[derive(Deserialize, PartialEq, Eq)]
struct FixtureMark {
    symbol: String,
    price_atoms: i64,
    source: Option<String>,
    source_sequence: Option<u64>,
    as_of_unix_ms: Option<u64>,
}

struct FixtureFeed {
    path: PathBuf,
    history: tokio::sync::Mutex<FixtureHistory>,
}

struct FixtureHistory {
    epoch: u64,
    marks: Vec<(FixtureMark, u64)>,
}

#[tonic::async_trait]
impl MarkFeed for FixtureFeed {
    async fn get_mark_prices(
        &self,
        request: Request<GetMarkPricesRequest>,
    ) -> Result<Response<GetMarkPricesResponse>, Status> {
        let mut history = self.history.lock().await;
        let mut file = tokio::fs::File::open(&self.path)
            .await
            .map_err(fixture_unavailable)?;
        let mut bytes = Vec::new();
        use tokio::io::AsyncReadExt;
        file.read_to_end(&mut bytes)
            .await
            .map_err(fixture_unavailable)?;
        let modified = file
            .metadata()
            .await
            .map_err(fixture_unavailable)?
            .modified()
            .map_err(fixture_unavailable)?;
        let as_of = unix_ms(modified);
        let fixture: Vec<FixtureMark> = serde_json::from_slice(&bytes)
            .map_err(|error| Status::unavailable(format!("invalid test mark fixture: {error}")))?;
        if fixture
            .iter()
            .any(|mark| mark.symbol.is_empty() || mark.price_atoms < 0)
        {
            return Err(Status::unavailable(
                "invalid symbol or negative price in fixture",
            ));
        }

        if fixture.len() < history.marks.len()
            || !history
                .marks
                .iter()
                .zip(&fixture)
                .all(|((previous, _), current)| previous == current)
        {
            history.marks.clear();
            history.epoch = history.epoch.wrapping_add(1).max(1);
        }
        let cached = history.marks.len();
        history
            .marks
            .extend(fixture.into_iter().skip(cached).map(|mark| {
                let observed = mark.as_of_unix_ms.unwrap_or(as_of);
                (mark, observed)
            }));
        let sequence = history.marks.len() as u64;
        let req = request.into_inner();
        let after = req.after_sequence;
        let snapshot = after == 0
            || after > sequence
            || (req.instance_epoch != 0 && req.instance_epoch != history.epoch);
        let updates = history
            .marks
            .iter()
            .enumerate()
            .skip(if snapshot { 0 } else { after as usize })
            .map(|(index, (mark, as_of))| MarkPrice {
                sequence: index as u64 + 1,
                symbol: mark.symbol.clone(),
                price_atoms: mark.price_atoms,
                source: mark.source.clone().unwrap_or_else(|| "risk-feed".into()),
                source_sequence: mark.source_sequence.unwrap_or(index as u64 + 1),
                as_of_unix_ms: *as_of,
            });
        let marks = if snapshot {
            let mut latest = BTreeMap::new();
            for mark in updates {
                latest.insert(mark.symbol.clone(), mark);
            }
            let mut marks: Vec<_> = latest.into_values().collect();
            marks.sort_unstable_by_key(|mark| mark.sequence);
            marks
        } else {
            updates.collect()
        };
        Ok(Response::new(GetMarkPricesResponse {
            snapshot,
            sequence,
            marks,
            instance_epoch: history.epoch,
        }))
    }
}

fn fixture_unavailable(error: std::io::Error) -> Status {
    Status::unavailable(format!("cannot read test mark fixture: {error}"))
}

pub fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Convert a provider observation to the consumer's monotonic clock.
pub fn observed_at(received: Instant, now_unix_ms: u64, as_of: u64) -> Option<Instant> {
    if as_of == 0 {
        return None;
    }
    received.checked_sub(Duration::from_millis(now_unix_ms.checked_sub(as_of)?))
}

/// Serves deterministic test fixtures over gRPC until `shutdown` completes.
pub async fn serve_fixture(
    listener: TcpListener,
    path: PathBuf,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), tonic::transport::Error> {
    Server::builder()
        .add_service(MarkFeedServer::new(FixtureFeed {
            path,
            history: tokio::sync::Mutex::new(FixtureHistory {
                epoch: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos() as u64
                    | 1,
                marks: Vec::new(),
            }),
        }))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await
}

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_millis(500);

pub use tonic::transport::Endpoint;

/// Each caller owns its connection and cursor. A failed pull discards the
/// cursor and tells the caller to invalidate its current quote set.
pub async fn poll_prices(
    endpoint: Endpoint,
    snapshot_needed: &std::sync::atomic::AtomicBool,
    mut receive: impl FnMut(std::time::Instant, Option<GetMarkPricesResponse>) -> bool,
) {
    use std::sync::atomic::Ordering;

    let timeout = std::env::var("RISK_FEED_RPC_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|ms| *ms > 0)
        .map_or(DEFAULT_RPC_TIMEOUT, Duration::from_millis);
    let channel = endpoint
        .timeout(timeout)
        .connect_timeout(timeout)
        .connect_lazy();
    let mut client = proto::mark_feed_client::MarkFeedClient::new(channel);
    let mut sequence = 0;
    let mut instance_epoch = 0;
    loop {
        if snapshot_needed.swap(false, Ordering::AcqRel) {
            sequence = 0;
        }
        let response = client
            .get_mark_prices(GetMarkPricesRequest {
                after_sequence: sequence,
                instance_epoch,
            })
            .await;
        let response = response
            .ok()
            .map(|response| response.into_inner())
            .filter(|response| {
                response.instance_epoch != 0
                    && (instance_epoch == response.instance_epoch || response.snapshot)
            });
        sequence = response.as_ref().map_or(0, |response| response.sequence);
        if let Some(response) = &response {
            instance_epoch = response.instance_epoch;
        }
        if !receive(Instant::now(), response) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
