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

#[derive(Deserialize)]
struct FixtureMark {
    symbol: String,
    price_atoms: i64,
    source: Option<String>,
    source_sequence: Option<u64>,
}

struct FixtureFeed {
    path: PathBuf,
}

#[tonic::async_trait]
impl MarkFeed for FixtureFeed {
    async fn get_mark_prices(
        &self,
        request: Request<GetMarkPricesRequest>,
    ) -> Result<Response<GetMarkPricesResponse>, Status> {
        let bytes = tokio::fs::read(&self.path).await.map_err(|error| {
            Status::unavailable(format!("cannot read test mark fixture: {error}"))
        })?;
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

        let sequence = fixture.len() as u64;
        let after = request.into_inner().after_sequence;
        let snapshot = after == 0 || after > sequence;
        let updates = fixture
            .into_iter()
            .enumerate()
            .map(|(index, mark)| MarkPrice {
                sequence: index as u64 + 1,
                symbol: mark.symbol,
                price_atoms: mark.price_atoms,
                source: mark.source.unwrap_or_else(|| "risk-feed".into()),
                source_sequence: mark.source_sequence.unwrap_or(index as u64 + 1),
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
            updates.skip(after as usize).collect()
        };
        Ok(Response::new(GetMarkPricesResponse {
            snapshot,
            sequence,
            marks,
        }))
    }
}

/// Serves deterministic test fixtures over gRPC until `shutdown` completes.
pub async fn serve_fixture(
    listener: TcpListener,
    path: PathBuf,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), tonic::transport::Error> {
    Server::builder()
        .add_service(MarkFeedServer::new(FixtureFeed { path }))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await
}

/// The quote lease is renewed by a successful read of the fixture. This
/// is also carried on unchanged reads so consumers can age their local views.
pub const QUOTE_LEASE: std::time::Duration = std::time::Duration::from_millis(500);

pub use tonic::transport::Endpoint;

/// Each caller owns its connection and cursor. A failed pull discards the
/// cursor and tells the caller to invalidate its current quote set.
pub async fn poll_prices(
    endpoint: Endpoint,
    snapshot_needed: &std::sync::atomic::AtomicBool,
    mut receive: impl FnMut(std::time::Instant, Option<GetMarkPricesResponse>) -> bool,
) {
    use std::{
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };

    let channel = endpoint
        .timeout(QUOTE_LEASE)
        .connect_timeout(QUOTE_LEASE)
        .connect_lazy();
    let mut client = proto::mark_feed_client::MarkFeedClient::new(channel);
    let mut sequence = 0;
    loop {
        if snapshot_needed.swap(false, Ordering::AcqRel) {
            sequence = 0;
        }
        let response = client
            .get_mark_prices(GetMarkPricesRequest {
                after_sequence: sequence,
            })
            .await;
        let response = response.ok().map(|response| response.into_inner());
        sequence = response.as_ref().map_or(0, |response| response.sequence);
        if !receive(Instant::now(), response) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
