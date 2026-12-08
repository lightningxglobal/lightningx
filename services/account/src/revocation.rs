use lightning_domain::user::user_service;

/// Load the token revocation list from Redis once (bounded to 1 s), then
/// keep refreshing it in the background, reconnecting after a failure.
/// The list is written by the OMS admin endpoints; this service only reads.
///
/// `REDIS_URL` unset means the local default, like the OMS; empty disables.
pub(super) async fn start() {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    if url.is_empty() {
        tracing::warn!("REDIS_URL is empty: token revocations made elsewhere are not seen here");
        return;
    }
    let Ok(redis) = redis::Client::open(url) else {
        tracing::warn!("invalid REDIS_URL: token revocations are not loaded");
        return;
    };
    let period = std::env::var("ACCOUNT_REVOCATION_REFRESH_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30)
        .max(1);
    let refresh = move |redis: redis::Client| async move {
        let mut connection = redis.get_multiplexed_async_connection().await?;
        user_service::refresh_revocations(&mut connection).await?;
        Ok::<_, anyhow::Error>(connection)
    };
    let connection =
        tokio::time::timeout(std::time::Duration::from_secs(1), refresh(redis.clone()))
            .await
            .ok()
            .and_then(Result::ok);
    if connection.is_none() {
        tracing::warn!("revocation list not loaded at startup; retrying every {period}s");
    }
    tokio::spawn(async move {
        let mut connection = connection;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(period)).await;
            match connection.as_mut() {
                Some(current) => {
                    if let Err(e) = user_service::refresh_revocations(current).await {
                        tracing::warn!("revocation refresh failed: {e}");
                        connection = None;
                    }
                }
                None => connection = refresh(redis.clone()).await.ok(),
            }
        }
    });
}
