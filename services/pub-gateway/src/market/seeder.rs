use super::*;

/// 1m history of one symbol, sent to the receive thread for its 24h window.
pub(crate) type HistoryMsg = (String, Vec<Bar>);

/// Fetch history for every symbol and interval from the data service into
/// the kline cache; 1m bars also go to the receive thread. Stops at the
/// first failed request (what was applied before it stays).
pub(crate) async fn seed_once(
    fb: &Fallback,
    cache: &KlineCache,
    tx: &std::sync::mpsc::Sender<HistoryMsg>,
) -> anyhow::Result<()> {
    for symbol in fb.symbols().await? {
        for (idx, (interval, _)) in KLINE_INTERVALS.iter().enumerate() {
            let bars = fb.klines(&symbol, interval, KLINE_CAPACITY).await?;
            cache.apply_history(&symbol, idx, &bars);
            if idx == 0 {
                let _ = tx.send((symbol.clone(), bars));
            }
        }
    }
    Ok(())
}

/// Seed in the background until it succeeds. Then, for each interval, seed
/// again shortly after the bar that was open at start has closed, to pick
/// it up once kline-service has written it.
pub(crate) fn spawn_seeder(
    fb: Arc<Fallback>,
    cache: Arc<KlineCache>,
    tx: std::sync::mpsc::Sender<HistoryMsg>,
) {
    tokio::spawn(async move {
        let mut wait_secs = 1;
        while let Err(e) = seed_once(&fb, &cache, &tx).await {
            tracing::warn!("market history not loaded yet, retrying in {wait_secs}s: {e}");
            tokio::time::sleep(std::time::Duration::from_secs(wait_secs)).await;
            wait_secs = (wait_secs * 2).min(30);
        }
        tracing::info!("market history loaded from the data service");

        let mut refresh_at: Vec<i64> = (0..KLINE_INTERVALS.len())
            .map(|idx| cache.live_from(idx) + 10)
            .collect();
        refresh_at.sort_unstable();
        refresh_at.dedup();
        for at in refresh_at {
            let wait = (at - unix_now_secs()).max(0) as u64;
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            if let Err(e) = seed_once(&fb, &cache, &tx).await {
                tracing::warn!("market history refresh failed: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::fallback::mock::*;
    use super::*;

    fn bar(time: i64) -> Bar {
        Bar {
            time,
            open: 1.0,
            high: 1.0,
            low: 1.0,
            close: 1.0,
            volume: 1.0,
        }
    }

    fn mock_with_btc() -> Mock {
        let m = Mock::default();
        *m.symbols.lock().unwrap() = vec!["BTC_USDT".into()];
        m.klines.lock().unwrap().insert("1m".into(), vec![bar(60), bar(120)]);
        m
    }

    #[tokio::test]
    async fn seed_once_fills_cache_and_sends_1m() {
        let m = mock_with_btc();
        let fb = Fallback::new(&serve(m.clone()).await);
        let cache = KlineCache::new(10_000);
        let (tx, rx) = std::sync::mpsc::channel();
        seed_once(&fb, &cache, &tx).await.unwrap();

        assert_eq!(cache.recent("BTC_USDT", 0, 10).unwrap(), vec![bar(60), bar(120)]);
        for idx in 1..4 {
            assert_eq!(cache.recent("BTC_USDT", idx, 10).unwrap(), vec![]);
        }
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            vec![("BTC_USDT".to_string(), vec![bar(60), bar(120)])]
        );
        let queries = m.kline_queries.lock().unwrap();
        assert_eq!(queries.len(), 4);
        assert!(queries.iter().all(|q| q.ends_with("limit=1500")));
    }

    #[tokio::test]
    async fn seed_once_error_when_symbols_fail() {
        let m = mock_with_btc();
        *m.fail_all.lock().unwrap() = Some("boom".into());
        let fb = Fallback::new(&serve(m).await);
        let (tx, _rx) = std::sync::mpsc::channel();
        assert!(seed_once(&fb, &KlineCache::new(10_000), &tx).await.is_err());
    }

    #[tokio::test]
    async fn seeder_retries_until_fallback_is_up() {
        let m = mock_with_btc();
        m.fail_symbols.store(1, Ordering::SeqCst);
        let fb = Arc::new(Fallback::new(&serve(m).await));
        let cache = Arc::new(KlineCache::new(10_000));
        let (tx, _rx) = std::sync::mpsc::channel();
        spawn_seeder(fb, cache.clone(), tx);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while cache.recent("BTC_USDT", 0, 10).is_none() {
            assert!(std::time::Instant::now() < deadline, "never seeded");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}
