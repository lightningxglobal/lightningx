use super::*;

/// Kline intervals served from memory: (name, length in seconds).
pub(crate) const KLINE_INTERVALS: [(&str, i64); 4] =
    [("1m", 60), ("5m", 300), ("15m", 900), ("1h", 3600)];
/// Bars kept per symbol and interval. 24 hours of 1m bars is 1440.
pub(crate) const KLINE_CAPACITY: usize = 1500;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bar {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

pub(crate) fn interval_index(s: &str) -> Option<usize> {
    KLINE_INTERVALS.iter().position(|(name, _)| *name == s)
}

#[derive(Default)]
struct Series {
    /// Ascending by time: history (time < live_from) followed by live bars.
    bars: VecDeque<Bar>,
    seeded: bool,
}

/// Klines per symbol and interval. History comes from the data service and
/// covers bars that opened before this process started receiving trades;
/// live trades cover bars that opened after. The bar that was open at start
/// belongs to history, so it is absent until the data service has it.
pub(crate) struct KlineCache {
    live_from: [i64; 4],
    by_symbol: DashMap<String, [Series; 4]>,
    history_loaded: std::sync::atomic::AtomicBool,
}

impl KlineCache {
    pub(crate) fn new(live_start_secs: i64) -> Self {
        let mut live_from = [0i64; 4];
        for (i, (_, iv)) in KLINE_INTERVALS.iter().enumerate() {
            live_from[i] = live_start_secs - live_start_secs % iv + iv;
        }
        Self {
            live_from,
            by_symbol: DashMap::new(),
            history_loaded: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// True once history has been loaded from the data service at least once.
    pub(crate) fn history_loaded(&self) -> bool {
        self.history_loaded.load(Ordering::Relaxed)
    }

    pub(crate) fn set_history_loaded(&self) {
        self.history_loaded.store(true, Ordering::Relaxed);
    }

    /// True once a live bar exists for this symbol and interval, which is
    /// also when kline-service persists the bars before it.
    pub(crate) fn has_live_bar(&self, symbol: &str, idx: usize) -> bool {
        self.by_symbol.get(symbol).is_some_and(|all| {
            all[idx]
                .bars
                .back()
                .is_some_and(|b| b.time >= self.live_from[idx])
        })
    }

    /// Open time of the first bar this process observes in full.
    pub(crate) fn live_from(&self, idx: usize) -> i64 {
        self.live_from[idx]
    }

    pub(crate) fn ingest(&self, symbol: &str, ts_secs: i64, price: f64, qty: f64) {
        let mut all = match self.by_symbol.get_mut(symbol) {
            Some(all) => all,
            None => self.by_symbol.entry(symbol.to_string()).or_default(),
        };
        for (i, (_, iv)) in KLINE_INTERVALS.iter().enumerate() {
            let time = ts_secs - ts_secs % iv;
            if time < self.live_from[i] {
                continue;
            }
            let bars = &mut all[i].bars;
            match bars.back_mut() {
                Some(last) if last.time == time => {
                    if price > last.high {
                        last.high = price;
                    }
                    if price < last.low {
                        last.low = price;
                    }
                    last.close = price;
                    last.volume += qty;
                }
                Some(last) if last.time > time => {}
                _ => {
                    bars.push_back(Bar {
                        time,
                        open: price,
                        high: price,
                        low: price,
                        close: price,
                        volume: qty,
                    });
                    if bars.len() > KLINE_CAPACITY {
                        bars.pop_front();
                    }
                }
            }
        }
    }

    pub(crate) fn apply_history(&self, symbol: &str, idx: usize, bars: &[Bar]) {
        let live_from = self.live_from[idx];
        let mut merged: VecDeque<Bar> = bars
            .iter()
            .filter(|b| b.time < live_from)
            .copied()
            .collect();
        let mut all = self.by_symbol.entry(symbol.to_string()).or_default();
        let series = &mut all[idx];
        merged.extend(series.bars.iter().filter(|b| b.time >= live_from));
        while merged.len() > KLINE_CAPACITY {
            merged.pop_front();
        }
        series.bars = merged;
        series.seeded = true;
    }

    pub(crate) fn recent(&self, symbol: &str, idx: usize, limit: usize) -> Option<Vec<Bar>> {
        let all = self.by_symbol.get(symbol)?;
        let series = &all[idx];
        if !series.seeded {
            return None;
        }
        let skip = series.bars.len().saturating_sub(limit);
        Some(series.bars.iter().skip(skip).copied().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(time: i64, p: f64, v: f64) -> Bar {
        Bar {
            time,
            open: p,
            high: p,
            low: p,
            close: p,
            volume: v,
        }
    }

    fn times(bars: &[Bar]) -> Vec<i64> {
        bars.iter().map(|b| b.time).collect()
    }

    #[test]
    fn live_from_is_the_bucket_after_start() {
        let c = KlineCache::new(10_000);
        assert_eq!(
            [
                c.live_from(0),
                c.live_from(1),
                c.live_from(2),
                c.live_from(3)
            ],
            [10_020, 10_200, 10_800, 10_800]
        );
    }

    #[test]
    fn ingest_ignores_the_bucket_open_at_start() {
        let c = KlineCache::new(10_000);
        c.ingest("BTC_USDT", 10_010, 5.0, 1.0);
        c.apply_history("BTC_USDT", 0, &[]);
        assert_eq!(c.recent("BTC_USDT", 0, 10).unwrap(), vec![]);
    }

    #[test]
    fn ingest_builds_live_bars() {
        let c = KlineCache::new(10_000);
        c.ingest("BTC_USDT", 10_025, 10.0, 2.0);
        c.ingest("BTC_USDT", 10_030, 12.0, 1.0);
        c.apply_history("BTC_USDT", 0, &[]);
        assert_eq!(
            c.recent("BTC_USDT", 0, 10).unwrap(),
            vec![Bar {
                time: 10_020,
                open: 10.0,
                high: 12.0,
                low: 10.0,
                close: 12.0,
                volume: 3.0
            }]
        );
    }

    #[test]
    fn history_and_live_are_disjoint() {
        let c = KlineCache::new(10_000);
        c.ingest("BTC_USDT", 10_025, 10.0, 2.0);
        c.apply_history(
            "BTC_USDT",
            0,
            &[
                bar(9_900, 1.0, 1.0),
                bar(9_960, 2.0, 1.0),
                bar(10_020, 99.0, 99.0),
            ],
        );
        let got = c.recent("BTC_USDT", 0, 10).unwrap();
        assert_eq!(times(&got), vec![9_900, 9_960, 10_020]);
        assert_eq!(got[2].close, 10.0);
        c.apply_history("BTC_USDT", 0, &[bar(9_960, 7.0, 1.0)]);
        let got = c.recent("BTC_USDT", 0, 10).unwrap();
        assert_eq!(times(&got), vec![9_960, 10_020]);
        assert_eq!(got[0].close, 7.0);
    }

    #[test]
    fn unseeded_is_none_even_with_live_bars() {
        let c = KlineCache::new(10_000);
        c.ingest("BTC_USDT", 10_025, 10.0, 2.0);
        assert!(c.recent("BTC_USDT", 0, 10).is_none());
        assert!(c.recent("ETH_USDT", 0, 10).is_none());
    }

    #[test]
    fn empty_history_marks_seeded() {
        let c = KlineCache::new(10_000);
        c.apply_history("NEW_USDT", 0, &[]);
        assert_eq!(c.recent("NEW_USDT", 0, 10).unwrap(), vec![]);
        c.ingest("NEW_USDT", 10_025, 1.0, 1.0);
        assert_eq!(c.recent("NEW_USDT", 0, 10).unwrap().len(), 1);
        assert!(c.recent("NEW_USDT", 1, 10).is_none());
    }

    #[test]
    fn recent_returns_last_n_ascending() {
        let c = KlineCache::new(10_000);
        let hist: Vec<Bar> = (0..5).map(|i| bar(9_000 + i * 60, i as f64, 1.0)).collect();
        c.apply_history("BTC_USDT", 0, &hist);
        assert_eq!(
            times(&c.recent("BTC_USDT", 0, 2).unwrap()),
            vec![9_180, 9_240]
        );
    }

    #[test]
    fn capacity_is_bounded() {
        let c = KlineCache::new(600_000);
        let hist: Vec<Bar> = (0..1_000).map(|i| bar(i * 60, 1.0, 1.0)).collect();
        c.apply_history("BTC_USDT", 0, &hist);
        for i in 0..600 {
            c.ingest("BTC_USDT", 600_060 + i * 60, 1.0, 1.0);
        }
        let got = c.recent("BTC_USDT", 0, 5_000).unwrap();
        assert_eq!(got.len(), KLINE_CAPACITY);
        assert_eq!(got[0].time, 100 * 60);
        assert_eq!(got.last().unwrap().time, 600_060 + 599 * 60);
    }

    #[test]
    fn older_live_trade_than_last_bar_is_ignored() {
        let c = KlineCache::new(10_000);
        c.ingest("BTC_USDT", 10_100, 10.0, 1.0);
        c.ingest("BTC_USDT", 10_030, 99.0, 9.0);
        c.apply_history("BTC_USDT", 0, &[]);
        assert_eq!(
            c.recent("BTC_USDT", 0, 10).unwrap(),
            vec![bar(10_080, 10.0, 1.0)]
        );
    }

    #[test]
    fn interval_index_rejects_unknown() {
        assert_eq!(interval_index("15m"), Some(2));
        assert_eq!(interval_index("4h"), None);
    }
}
