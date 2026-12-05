//! Token revocation: each request asks Redis whether the user is in the
//! `auth:revoked` set the OMS admin endpoints maintain. One client and
//! one multiplexed connection, made at startup and shared; a failed
//! connection is dropped and the next request reconnects.
use lightning_domain::user::user_service;
use redis::aio::MultiplexedConnection;
use std::sync::Mutex;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(1);

pub(super) struct Revocations {
    client: redis::Client,
    connection: Mutex<Option<MultiplexedConnection>>,
}

impl Revocations {
    /// `None` when `REDIS_URL` is unset or empty: no revocation check.
    /// An unparsable URL is a configuration error.
    pub(super) async fn from_env() -> anyhow::Result<Option<Self>> {
        let url = std::env::var("REDIS_URL").unwrap_or_default();
        if url.is_empty() {
            tracing::warn!("REDIS_URL is unset or empty: revoked tokens are not refused");
            return Ok(None);
        }
        let revocations = Self {
            client: redis::Client::open(url)?,
            connection: Mutex::new(None),
        };
        if let Err(e) = revocations.connection().await {
            tracing::warn!("Redis not reachable at startup ({e}); requests answer 503 until it is");
        }
        Ok(Some(revocations))
    }

    async fn connection(&self) -> anyhow::Result<MultiplexedConnection> {
        if let Some(c) = self.connection.lock().unwrap().as_ref() {
            return Ok(c.clone());
        }
        let c = tokio::time::timeout(TIMEOUT, self.client.get_multiplexed_async_connection()).await??;
        *self.connection.lock().unwrap() = Some(c.clone());
        Ok(c)
    }

    pub(super) async fn is_revoked(&self, user_id: i64) -> anyhow::Result<bool> {
        let mut c = self.connection().await?;
        let mut cmd = redis::cmd("SISMEMBER");
        cmd.arg(user_service::REDIS_REVOKED_KEY).arg(user_id);
        let check = cmd.query_async::<bool>(&mut c);
        match tokio::time::timeout(TIMEOUT, check).await {
            Ok(Ok(revoked)) => Ok(revoked),
            Ok(Err(e)) => {
                self.connection.lock().unwrap().take();
                Err(e.into())
            }
            Err(e) => {
                self.connection.lock().unwrap().take();
                Err(e.into())
            }
        }
    }
}
