mod trading;
pub use trading::{LotRange, TradingConfig, TradingGrid, leverage_tiers, trading_compatible, trading_rules};
mod snapshot;
mod workers;
pub use snapshot::Snapshot;
pub use workers::{Handler, Worker, WorkerGroup};
mod client;
mod stream;
use anyhow::{Result, ensure};
pub use client::{CatalogClient, CatalogStatus};
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedpandaConfig {
    pub brokers: Vec<String>,
    pub topic: String,
}

impl RedpandaConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.brokers.is_empty() && self.brokers.iter().all(|s| !s.trim().is_empty()),
            "missing brokers"
        );
        ensure!(!self.topic.trim().is_empty(), "missing catalog topic");
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogConfig {
    pub grpc_endpoints: Vec<String>,
    pub redpanda: RedpandaConfig,
    #[serde(default = "retry_ms")]
    pub reconnect_interval_ms: u64,
    #[serde(default = "check_ms")]
    pub version_check_interval_ms: u64,
}
fn retry_ms() -> u64 {
    1000
}
fn check_ms() -> u64 {
    30000
}

impl CatalogConfig {
    pub fn validate(&self) -> Result<()> {
        self.redpanda.validate()?;
        ensure!(!self.grpc_endpoints.is_empty(), "missing gRPC endpoints");
        for url in &self.grpc_endpoints {
            tonic::transport::Endpoint::from_shared(url.clone())?;
        }
        ensure!(
            self.reconnect_interval_ms > 0 && self.version_check_interval_ms > 0,
            "invalid catalog intervals"
        );
        Ok(())
    }
    fn retry(&self) -> Duration {
        Duration::from_millis(self.reconnect_interval_ms)
    }
}
