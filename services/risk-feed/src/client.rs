use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::proto::{self, GetMarkPricesRequest, GetMarkPricesResponse};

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
