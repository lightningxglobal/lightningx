use super::*;

/// 1m history of one symbol, sent to the receive thread for its 24h window.
pub(crate) type HistoryMsg = (String, Vec<LiveBucket>);

/// OHLCV alone cannot recover the actual trade turnover.
async fn seed_ticker(
    fb: &Fallback,
    tx: &std::sync::mpsc::Sender<HistoryMsg>,
    symbol: &str,
) -> anyhow::Result<()> {
    let minutes = fb.ticker_minutes(symbol).await?;
    let _ = tx.send((symbol.to_string(), minutes));
    Ok(())
}

async fn seed_series(
    fb: &Fallback,
    cache: &KlineCache,
    symbol: &str,
    idx: usize,
) -> anyhow::Result<()> {
    let bars = fb
        .klines(symbol, KLINE_INTERVALS[idx].0, KLINE_CAPACITY)
        .await?;
    cache.apply_history(symbol, idx, &bars);
    Ok(())
}

/// Seed newly listed symbols in the background until successful. After that, watch each symbol
/// and interval for its first live bar: the trade that opens it is also the
/// one that makes kline-service persist the bars before it, including the
/// bar that was open when this process started. One poll later, load that
/// series again to pick them up.
pub(crate) fn spawn_seeder(
    fb: Arc<Fallback>,
    cache: Arc<KlineCache>,
    tx: std::sync::mpsc::Sender<HistoryMsg>,
    poll: std::time::Duration,
    mut listed: tokio::sync::watch::Receiver<Vec<String>>,
) {
    tokio::spawn(async move {
        let mut loaded = HashSet::new();
        let mut ticker_refresh = HashSet::new();
        let mut pending: Vec<(String, usize, bool)> = Vec::new();
        loop {
            let symbols: HashSet<_> = listed.borrow_and_update().iter().cloned().collect();
            loaded.retain(|name| symbols.contains(name));
            ticker_refresh.retain(|name| loaded.contains(name));
            pending.retain(|(name, _, _)| loaded.contains(name));
            for name in &symbols {
                if loaded.contains(name) {
                    continue;
                }
                let mut complete = true;
                for idx in 0..KLINE_INTERVALS.len() {
                    if let Err(e) = seed_series(&fb, &cache, name, idx).await {
                        tracing::warn!("market history load failed for {name}: {e}");
                        complete = false;
                        break;
                    }
                }
                if complete {
                    if let Err(e) = seed_ticker(&fb, &tx, name).await {
                        tracing::warn!("ticker history load failed for {name}: {e}");
                        continue;
                    }
                    ticker_refresh.insert(name.clone());
                    loaded.insert(name.clone());
                    pending
                        .extend((0..KLINE_INTERVALS.len()).map(|idx| (name.clone(), idx, false)));
                }
            }
            let retry = loaded.len() != symbols.len();
            if !retry {
                cache.set_history_loaded();
            }
            tokio::select! {
                result = listed.changed() => {
                    if result.is_err() { return; }
                    continue;
                }
                _ = tokio::time::sleep(poll), if retry || !pending.is_empty() || !ticker_refresh.is_empty() => {}
            }
            // The startup minute closes by time, even on a quiet book.
            if unix_now_secs() > cache.live_from(0) {
                for symbol in std::mem::take(&mut ticker_refresh) {
                    if let Err(e) = seed_ticker(&fb, &tx, &symbol).await {
                        tracing::warn!("ticker refresh failed for {symbol}: {e}");
                        ticker_refresh.insert(symbol);
                    }
                }
            }
            let mut still = Vec::with_capacity(pending.len());
            for (symbol, idx, seen) in pending {
                if !seen {
                    let seen = cache.has_live_bar(&symbol, idx);
                    still.push((symbol, idx, seen));
                } else if let Err(e) = seed_series(&fb, &cache, &symbol, idx).await {
                    tracing::warn!("market history refresh failed for {symbol}: {e}");
                    still.push((symbol, idx, true));
                }
            }
            pending = still;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::fallback::mock::*;
    use super::*;

    const POLL: std::time::Duration = std::time::Duration::from_millis(20);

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
        m.klines
            .lock()
            .unwrap()
            .insert("1m".into(), vec![bar(60), bar(120)]);
        m
    }

    async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !check() {
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn seed_series_fills_cache_and_sends_1m() {
        let m = mock_with_btc();
        let fb = Fallback::new(&serve(m.clone()).await);
        let cache = KlineCache::new(10_000);
        let (tx, rx) = std::sync::mpsc::channel();
        for idx in 0..KLINE_INTERVALS.len() {
            seed_series(&fb, &cache, "BTC_USDT", idx)
                .await
                .unwrap();
        }

        seed_ticker(&fb, &tx, "BTC_USDT").await.unwrap();
        assert_eq!(
            cache.recent("BTC_USDT", 0, 10).unwrap(),
            vec![bar(60), bar(120)]
        );
        for idx in 1..4 {
            assert_eq!(cache.recent("BTC_USDT", idx, 10).unwrap(), vec![]);
        }
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            vec![("BTC_USDT".to_string(), vec![LiveBucket::new(60, 2.0, 3.0)])]
        );
        let queries = m.kline_queries.lock().unwrap();
        assert_eq!(queries.len(), 4);
        assert!(queries.iter().all(|q| q.ends_with("limit=1500")));
    }

    #[tokio::test]
    async fn seeder_retries_until_fallback_is_up() {
        let m = mock_with_btc();
        m.fail_klines.store(1, Ordering::SeqCst);
        let fb = Arc::new(Fallback::new(&serve(m).await));
        let cache = Arc::new(KlineCache::new(10_000));
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_publisher, listed) = tokio::sync::watch::channel(vec!["BTC_USDT".to_owned()]);
        spawn_seeder(fb, cache.clone(), tx, POLL, listed);

        assert!(!cache.history_loaded());
        eventually("seeded", || cache.recent("BTC_USDT", 0, 10).is_some()).await;
        eventually("flagged", || cache.history_loaded()).await;
    }

    #[tokio::test]
    async fn ticker_refreshes_after_startup_minute_even_without_live_trades() {
        let m = mock_with_btc();
        let fb = Arc::new(Fallback::new(&serve(m.clone()).await));
        let cache = Arc::new(KlineCache::new(10_000));
        let (tx, rx) = std::sync::mpsc::channel();
        let (_publisher, listed) = tokio::sync::watch::channel(vec!["BTC_USDT".to_owned()]);
        spawn_seeder(fb, cache.clone(), tx, POLL, listed);
        eventually("seeded", || cache.history_loaded()).await;
        let mut received = 0;
        eventually("startup minute refreshed", || {
            received += rx.try_iter().count();
            received == 2
        })
        .await;
        assert_eq!(m.kline_queries.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn seeder_picks_up_the_bar_open_at_start_after_the_first_live_bar() {
        // Receiving starts at 10_000: the 1m bar open at start is 9_960.
        let m = mock_with_btc();
        m.klines
            .lock()
            .unwrap()
            .insert("1m".into(), vec![bar(9_900)]);
        let fb = Arc::new(Fallback::new(&serve(m.clone()).await));
        let cache = Arc::new(KlineCache::new(10_000));
        let (tx, rx) = std::sync::mpsc::channel();
        let (_publisher, listed) = tokio::sync::watch::channel(vec!["BTC_USDT".to_owned()]);
        spawn_seeder(fb, cache.clone(), tx, POLL, listed);
        eventually("seeded", || cache.history_loaded()).await;

        // No live bar yet: the series is not loaded again.
        tokio::time::sleep(POLL * 5).await;
        assert_eq!(m.kline_queries.lock().unwrap().len(), 4);

        // kline-service persists 9_960 when the trade that opens 10_020 arrives.
        m.klines
            .lock()
            .unwrap()
            .insert("1m".into(), vec![bar(9_900), bar(9_960)]);
        cache.ingest("BTC_USDT", 10_025, 2.0, 1.0);
        eventually("start bar loaded", || {
            cache
                .recent("BTC_USDT", 0, 10)
                .unwrap()
                .iter()
                .map(|b| b.time)
                .collect::<Vec<_>>()
                == vec![9_900, 9_960, 10_020]
        })
        .await;
        // The kline reload must not trigger another ticker refresh.
        tokio::time::sleep(POLL * 5).await;
        assert_eq!(m.kline_queries.lock().unwrap().len(), 5);
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[tokio::test]
    async fn new_listings_load_without_reloading_existing_symbols() {
        let m = Mock::default();
        let fb = Arc::new(Fallback::new(&serve(m.clone()).await));
        let cache = Arc::new(KlineCache::new(unix_now_secs() + 60));
        let (tx, rx) = std::sync::mpsc::channel();
        let (publish, symbols) = tokio::sync::watch::channel(Vec::new());
        spawn_seeder(fb, cache, tx, std::time::Duration::from_millis(10), symbols);
        for (list, want) in [(vec!["BTC"], "BTC"), (vec!["BTC", "ETH"], "ETH")] {
            publish
                .send(list.into_iter().map(String::from).collect())
                .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    if let Ok((name, _)) = rx.try_recv() {
                        assert_eq!(name, want);
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
    }
}
