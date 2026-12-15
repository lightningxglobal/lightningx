//! Shared internal instrument catalog. No request is made on the order path.
use anyhow::{Result, ensure};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
tonic::include_proto!("catalog.v1");

pub fn internal_addr(addr: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = addr.parse()?;
    let internal = match addr.ip() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    };
    ensure!(
        internal,
        "catalog listeners require a loopback or private IP"
    );
    Ok(addr)
}

pub async fn download(url: String, version: u64) -> Result<Catalog> {
    let endpoint = tonic::transport::Endpoint::from_shared(url)?
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15));
    let mut client = catalog_service_client::CatalogServiceClient::connect(endpoint)
        .await?
        .max_decoding_message_size(u32::MAX as usize);
    let data = client.get_catalog(Version { version }).await?.into_inner();
    ensure!(
        data.version > 0 && (version == 0 || data.version == version),
        "catalog version mismatch"
    );
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_cannot_bind_public_or_wildcard_addresses() {
        for ip in [
            "0.0.0.0:4002",
            "[::]:4002",
            "8.8.8.8:4002",
            "[::ffff:8.8.8.8]:4002",
        ] {
            assert!(internal_addr(ip).is_err());
        }
        for ip in [
            "127.0.0.1:4002",
            "[::1]:4002",
            "10.0.0.1:4002",
            "192.168.2.3:4002",
        ] {
            assert!(internal_addr(ip).is_ok());
        }
    }
}

#[cfg(feature = "live")]
mod live;
#[cfg(feature = "live")]
pub use live::*;
#[cfg(all(test, feature = "live"))]
mod tests_live;
#[cfg(feature = "live")]
pub mod validate;
