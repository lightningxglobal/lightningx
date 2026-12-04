use super::*;

pub(super) async fn refresh_revocations() {
    let Ok(url) = std::env::var("REDIS_URL") else {
        return;
    };
    if url.is_empty() {
        return;
    }
    let Ok(redis) = redis::Client::open(url) else {
        tracing::warn!(target: LOG_TARGET, "Gateway revocation cache has an invalid Redis URL");
        return;
    };
    let period = std::env::var("GATEWAY_REVOCATION_REFRESH_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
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
    tokio::spawn(async move {
        let mut connection = connection;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(period)).await;
            if let Some(current) = connection.as_mut() {
                if let Err(error) = user_service::refresh_revocations(current).await {
                    tracing::warn!(target: LOG_TARGET, %error, "Gateway revocation refresh failed");
                    connection = None;
                }
            } else {
                connection = refresh(redis.clone()).await.ok();
            }
        }
    });
}
