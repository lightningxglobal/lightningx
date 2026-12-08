//! Token revocation: each request asks Redis whether the user is in the
//! `auth:revoked` set the OMS admin endpoints maintain. One client and
//! one multiplexed connection, made at startup and shared; a failed
//! connection is dropped and the next request reconnects.
use lightning_domain::user::user_service;
use redis::aio::MultiplexedConnection;
use std::sync::Mutex;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(1);
const DEFAULT_REDIS_URL: &str = "redis://127.0.0.1:6379/0";

pub(super) struct Revocations {
    client: redis::Client,
    connection: Mutex<Option<MultiplexedConnection>>,
}

impl Revocations {
    /// `REDIS_URL` unset means the local default, like the OMS and the
    /// account service; an explicitly empty value turns the check off
    /// (`None`). An unparsable URL is a configuration error.
    pub(super) async fn from_env() -> anyhow::Result<Option<Self>> {
        let url = std::env::var("REDIS_URL").unwrap_or_else(|_| DEFAULT_REDIS_URL.to_string());
        if url.is_empty() {
            tracing::warn!("REDIS_URL is empty: revoked tokens are not refused");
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
        let c =
            tokio::time::timeout(TIMEOUT, self.client.get_multiplexed_async_connection()).await??;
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
