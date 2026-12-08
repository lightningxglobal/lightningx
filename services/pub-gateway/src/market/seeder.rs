use super::*;

/// 1m history of one symbol, sent to the receive thread for its 24h window.
pub(crate) type HistoryMsg = (String, Vec<Bar>);

/// Load one symbol and interval from the data service into the kline cache;
/// 1m bars also go to the receive thread.
async fn seed_series(
    fb: &Fallback,
    cache: &KlineCache,
    tx: &std::sync::mpsc::Sender<HistoryMsg>,
    symbol: &str,
    idx: usize,
) -> anyhow::Result<()> {
    let bars = fb
        .klines(symbol, KLINE_INTERVALS[idx].0, KLINE_CAPACITY)
        .await?;
    cache.apply_history(symbol, idx, &bars);
    if idx == 0 {
        let _ = tx.send((symbol.to_string(), bars));
    }
    Ok(())
}

/// Load history for every symbol and interval. Stops at the first failed
/// request (what was applied before it stays). An empty symbol list is a
/// failure: the data service answers `[]` when its database is unavailable.
pub(crate) async fn seed_once(
    fb: &Fallback,
    cache: &KlineCache,
    tx: &std::sync::mpsc::Sender<HistoryMsg>,
) -> anyhow::Result<Vec<String>> {
    let symbols = fb.symbols().await?;
    anyhow::ensure!(!symbols.is_empty(), "data service returned no symbols");
    for symbol in &symbols {
        for idx in 0..KLINE_INTERVALS.len() {
            seed_series(fb, cache, tx, symbol, idx).await?;
        }
    }
    Ok(symbols)
}

/// Seed in the background until it succeeds. After that, watch each symbol
/// and interval for its first live bar: the trade that opens it is also the
/// one that makes kline-service persist the bars before it, including the
/// bar that was open when this process started. One poll later, load that
/// series again to pick them up.
pub(crate) fn spawn_seeder(
    fb: Arc<Fallback>,
    cache: Arc<KlineCache>,
    tx: std::sync::mpsc::Sender<HistoryMsg>,
    poll: std::time::Duration,
) {
    tokio::spawn(async move {
        let mut wait_secs = 1;
        let symbols = loop {
            match seed_once(&fb, &cache, &tx).await {
                Ok(symbols) => break symbols,
                Err(e) => {
                    tracing::warn!("market history not loaded yet, retrying in {wait_secs}s: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(wait_secs)).await;
                    wait_secs = (wait_secs * 2).min(30);
                }
            }
        };
        cache.set_history_loaded();
        tracing::info!("market history loaded for {} symbols", symbols.len());

        // (symbol, interval index, live bar seen on an earlier poll)
        let mut pending: Vec<(String, usize, bool)> = symbols
            .iter()
            .flat_map(|s| (0..KLINE_INTERVALS.len()).map(move |idx| (s.clone(), idx, false)))
            .collect();
        while !pending.is_empty() {
            tokio::time::sleep(poll).await;
            let mut still = Vec::with_capacity(pending.len());
            for (symbol, idx, seen) in pending {
                if !seen {
                    let seen = cache.has_live_bar(&symbol, idx);
                    still.push((symbol, idx, seen));
                } else if let Err(e) = seed_series(&fb, &cache, &tx, &symbol, idx).await {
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
        *m.symbols.lock().unwrap() = vec!["BTC_USDT".into()];
        m.klines
            .lock()
            .unwrap()
            .insert("1m".into(), vec![bar(60), bar(120)]);
        m
    }

    async fn eventually(what: &str, check: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !check() {
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn seed_once_fills_cache_and_sends_1m() {
        let m = mock_with_btc();
        let fb = Fallback::new(&serve(m.clone()).await);
        let cache = KlineCache::new(10_000);
        let (tx, rx) = std::sync::mpsc::channel();
        assert_eq!(seed_once(&fb, &cache, &tx).await.unwrap(), vec!["BTC_USDT"]);

        assert_eq!(
            cache.recent("BTC_USDT", 0, 10).unwrap(),
            vec![bar(60), bar(120)]
        );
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
    async fn seed_once_error_when_no_symbols() {
        let fb = Fallback::new(&serve(Mock::default()).await);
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
        spawn_seeder(fb, cache.clone(), tx, POLL);

        assert!(!cache.history_loaded());
        eventually("seeded", || cache.recent("BTC_USDT", 0, 10).is_some()).await;
        eventually("flagged", || cache.history_loaded()).await;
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
        spawn_seeder(fb, cache.clone(), tx, POLL);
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
        // Loaded once more for 1m only, and the 24h window was told both times.
        tokio::time::sleep(POLL * 5).await;
        assert_eq!(m.kline_queries.lock().unwrap().len(), 5);
        assert_eq!(rx.try_iter().count(), 2);
    }
}
