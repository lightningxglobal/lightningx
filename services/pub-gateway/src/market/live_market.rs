use super::*;

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) struct LiveBucket {
    #[serde(rename = "time")]
    pub(crate) start: i64,
    pub(crate) open: f64,
    pub(crate) high: f64,
    pub(crate) low: f64,
    pub(crate) close: f64,
    pub(crate) volume: f64,
    pub(crate) quote_volume: f64,
    pub(crate) trade_count: u64,
}

impl LiveBucket {
    pub(crate) fn new(start: i64, price: f64, qty: f64) -> Self {
        Self {
            start,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: qty,
            quote_volume: price * qty,
            trade_count: 1,
        }
    }

    pub(crate) fn update(&mut self, price: f64, qty: f64) {
        if price > self.high {
            self.high = price;
        }
        if price < self.low {
            self.low = price;
        }
        self.close = price;
        self.volume += qty;
        self.quote_volume += price * qty;
        self.trade_count += 1;
    }
}

#[derive(Default)]
pub(crate) struct LiveSymbolMarketData {
    /// Minute buckets of the last 24 hours, ascending by start, at most 1440.
    pub(crate) window_24h: VecDeque<LiveBucket>,
    pub(crate) high_24h: f64,
    pub(crate) low_24h: f64,
    pub(crate) volume_24h: f64,
    pub(crate) quote_volume_24h: f64,
    pub(crate) kline_1m: Option<LiveBucket>,
    pub(crate) agg_1s: Option<LiveBucket>,
    pub(crate) agg_5s: Option<LiveBucket>,
}

impl LiveSymbolMarketData {
    pub(crate) fn ingest(
        &mut self,
        ts_secs: i64,
        price: f64,
        qty: f64,
    ) -> (f64, f64, f64, f64, LiveBucket, LiveBucket, LiveBucket) {
        self.prune_24h(ts_secs);
        self.push_24h(ts_secs, price, qty);

        let open_24h = self.window_24h.front().map(|b| b.open).unwrap_or(price);
        let change = if open_24h != 0.0 {
            (price - open_24h) / open_24h * 100.0
        } else {
            0.0
        };

        let kline = update_live_bucket(&mut self.kline_1m, ts_secs - ts_secs % 60, price, qty);
        let agg_1s = update_live_bucket(&mut self.agg_1s, ts_secs, price, qty);
        let agg_5s = update_live_bucket(&mut self.agg_5s, ts_secs - ts_secs % 5, price, qty);

        (
            change,
            self.high_24h,
            self.low_24h,
            self.volume_24h,
            kline,
            agg_1s,
            agg_5s,
        )
    }

    pub(crate) fn prune_24h(&mut self, ts_secs: i64) {
        let cutoff = ts_secs - 86_400;
        let mut recalc = false;
        while let Some(front) = self.window_24h.front() {
            if front.start > cutoff {
                break;
            }
            let old = self.window_24h.pop_front().unwrap();
            self.volume_24h -= old.volume;
            self.quote_volume_24h -= old.quote_volume;
            if old.high == self.high_24h || old.low == self.low_24h {
                recalc = true;
            }
        }
        if recalc {
            self.recalc_extremes();
        }
        if self.window_24h.is_empty() {
            // Drop the float residue left by repeated subtraction.
            self.volume_24h = 0.0;
            self.quote_volume_24h = 0.0;
        }
    }

    pub(crate) fn recalc_extremes(&mut self) {
        self.high_24h = 0.0;
        self.low_24h = 0.0;
        for bucket in &self.window_24h {
            if self.high_24h == 0.0 || bucket.high > self.high_24h {
                self.high_24h = bucket.high;
            }
            if self.low_24h == 0.0 || bucket.low < self.low_24h {
                self.low_24h = bucket.low;
            }
        }
    }

    pub(crate) fn push_24h(&mut self, ts_secs: i64, price: f64, qty: f64) {
        let minute = ts_secs - ts_secs % 60;
        match self.window_24h.back_mut() {
            // A clock step backwards lands in the newest bucket.
            Some(last) if last.start >= minute => last.update(price, qty),
            _ => self
                .window_24h
                .push_back(LiveBucket::new(minute, price, qty)),
        }
        if self.high_24h == 0.0 || price > self.high_24h {
            self.high_24h = price;
        }
        if self.low_24h == 0.0 || price < self.low_24h {
            self.low_24h = price;
        }
        self.volume_24h += qty;
        self.quote_volume_24h += price * qty;
    }

    /// Replace the part of the window before `live_from_1m` with history.
    /// A minute seen live but missing from history is kept.
    pub(crate) fn apply_history(&mut self, now_secs: i64, live_from_1m: i64, bars_1m: &[LiveBucket]) {
        let cutoff = now_secs - 86_400;
        let mut merged: VecDeque<LiveBucket> = VecDeque::new();
        let mut live = self.window_24h.iter().peekable();
        for bar in bars_1m {
            if bar.start >= live_from_1m || bar.start <= cutoff {
                continue;
            }
            while let Some(b) = live.next_if(|b| b.start < bar.start) {
                merged.push_back(*b);
            }
            live.next_if(|b| b.start == bar.start);
            merged.push_back(*bar);
        }
        merged.extend(live);
        self.window_24h = merged;
        self.volume_24h = self.window_24h.iter().map(|b| b.volume).sum();
        self.quote_volume_24h = self.window_24h.iter().map(|b| b.quote_volume).sum();
        self.recalc_extremes();
        self.prune_24h(now_secs);
    }
}

#[derive(Default)]
pub(crate) struct LiveMarketData {
    pub(crate) by_symbol: HashMap<String, LiveSymbolMarketData>,
}

impl LiveMarketData {
    pub(crate) fn ingest(
        &mut self,
        symbol: &str,
        ts_micros: u64,
        price: f64,
        qty: f64,
    ) -> [Vec<u8>; 4] {
        let ts_secs = (ts_micros / 1_000_000) as i64;
        let state = self.by_symbol.entry(symbol.to_string()).or_default();
        let (change, high, low, volume, kline, agg_1s, agg_5s) = state.ingest(ts_secs, price, qty);
        [
            ws_sbe::encode_ticker_with_quote(
                symbol, price, change, high, low, volume, state.quote_volume_24h,
            ),
            ws_sbe::encode_kline(
                symbol,
                1,
                kline.start as u64,
                kline.open,
                kline.high,
                kline.low,
                kline.close,
                kline.volume,
            ),
            ws_sbe::encode_agg_trade(
                symbol,
                0,
                agg_1s.start as u64,
                agg_1s.open,
                agg_1s.high,
                agg_1s.low,
                agg_1s.close,
                agg_1s.volume,
                agg_1s.trade_count as u32,
            ),
            ws_sbe::encode_agg_trade(
                symbol,
                0,
                agg_5s.start as u64,
                agg_5s.open,
                agg_5s.high,
                agg_5s.low,
                agg_5s.close,
                agg_5s.volume,
                agg_5s.trade_count as u32,
            ),
        ]
    }
}

impl LiveMarketData {
    /// Merge 1m history into a symbol's 24h window and return its ticker
    /// frame. `None` when the window is still empty.
    pub(crate) fn apply_history(
        &mut self,
        symbol: &str,
        now_secs: i64,
        live_from_1m: i64,
        bars_1m: &[LiveBucket],
    ) -> Option<Vec<u8>> {
        let state = self.by_symbol.entry(symbol.to_string()).or_default();
        state.apply_history(now_secs, live_from_1m, bars_1m);
        let open = state.window_24h.front()?.open;
        let last = state.window_24h.back()?.close;
        let change = if open != 0.0 {
            (last - open) / open * 100.0
        } else {
            0.0
        };
        Some(ws_sbe::encode_ticker_with_quote(
            symbol,
            last,
            change,
            state.high_24h,
            state.low_24h,
            state.volume_24h,
            state.quote_volume_24h,
        ))
    }
}

pub(crate) fn update_live_bucket(
    bucket: &mut Option<LiveBucket>,
    start: i64,
    price: f64,
    qty: f64,
) -> LiveBucket {
    match bucket {
        Some(existing) if existing.start == start => {
            existing.update(price, qty);
            *existing
        }
        _ => {
            let b = LiveBucket::new(start, price, qty);
            *bucket = Some(b);
            b
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYM: &str = "BTC_USDT";
    const T0: i64 = 60_000_000;

    fn bar(time: i64, open: f64, high: f64, low: f64, close: f64, volume: f64) -> LiveBucket {
        LiveBucket {
            start: time,
            trade_count: 2,
            quote_volume: 49.0,
            open,
            high,
            low,
            close,
            volume,
        }
    }

    fn ingest(m: &mut LiveMarketData, ts_secs: i64, price: f64, qty: f64) -> serde_json::Value {
        let frames = m.ingest(SYM, ts_secs as u64 * 1_000_000, price, qty);
        ws_sbe::decode_ticker_for_rest(&frames[0]).unwrap()
    }

    fn history(m: &mut LiveMarketData, bars: &[LiveBucket]) -> Option<serde_json::Value> {
        m.apply_history(SYM, T0, T0, bars)
            .map(|f| ws_sbe::decode_ticker_for_rest(&f).unwrap())
    }

    fn stats(v: &serde_json::Value) -> [f64; 5] {
        ["last", "high", "low", "volume", "change"].map(|k| v[k].as_f64().unwrap())
    }

    #[test]
    fn ingest_reports_24h_stats() {
        let mut m = LiveMarketData::default();
        ingest(&mut m, T0, 100.0, 1.0);
        let t = ingest(&mut m, T0 + 90, 150.0, 2.0);
        assert_eq!(stats(&t), [150.0, 150.0, 100.0, 3.0, 50.0]);
    }

    #[test]
    fn ticker_sums_trade_notional_and_expires_it_with_volume() {
        let mut m = LiveMarketData::default();
        ingest(&mut m, T0, 100.0, 1.0);
        let t = ingest(&mut m, T0 + 1, 140.0, 3.0);
        assert_eq!(t["quote_volume"], 520.0);
        let t = ingest(&mut m, T0 + 86400, 120.0, 2.0);
        assert_eq!(t["volume"], 2.0);
        assert_eq!(t["quote_volume"], 240.0);
    }

    #[test]
    fn history_restores_24h_stats() {
        let mut m = LiveMarketData::default();
        let t = history(
            &mut m,
            &[
                bar(T0 - 120, 50.0, 60.0, 40.0, 55.0, 7.0),
                bar(T0 - 60, 55.0, 58.0, 54.0, 75.0, 3.0),
            ],
        )
        .unwrap();
        assert_eq!(stats(&t), [75.0, 60.0, 40.0, 10.0, 50.0]);
    }

    #[test]
    fn history_overrides_live_for_the_same_minute() {
        let mut m = LiveMarketData::default();
        ingest(&mut m, T0 - 30, 10.0, 1.0);
        let t = history(&mut m, &[bar(T0 - 60, 8.0, 12.0, 8.0, 10.0, 5.0)]).unwrap();
        assert_eq!(stats(&t), [10.0, 12.0, 8.0, 5.0, 25.0]);
        assert_eq!(t["quote_volume"], 49.0);
        assert_eq!(m.by_symbol[SYM].window_24h.len(), 1);
    }

    #[test]
    fn history_keeps_live_minute_missing_from_history() {
        let mut m = LiveMarketData::default();
        ingest(&mut m, T0 - 30, 10.0, 1.0);
        let t = history(&mut m, &[]).unwrap();
        assert_eq!(stats(&t), [10.0, 10.0, 10.0, 1.0, 0.0]);
    }

    #[test]
    fn history_ignores_bars_at_or_after_live_from() {
        let mut m = LiveMarketData::default();
        ingest(&mut m, T0 + 5, 20.0, 1.0);
        let t = history(&mut m, &[bar(T0, 999.0, 999.0, 999.0, 999.0, 999.0)]).unwrap();
        assert_eq!(stats(&t), [20.0, 20.0, 20.0, 1.0, 0.0]);
    }

    #[test]
    fn history_drops_bars_older_than_24h() {
        let mut m = LiveMarketData::default();
        let t = history(
            &mut m,
            &[
                bar(T0 - 86_400 - 60, 999.0, 999.0, 999.0, 999.0, 9.0),
                bar(T0 - 60, 10.0, 10.0, 10.0, 10.0, 1.0),
            ],
        )
        .unwrap();
        assert_eq!(stats(&t), [10.0, 10.0, 10.0, 1.0, 0.0]);
    }

    #[test]
    fn history_then_live_trades_extend_the_window() {
        let mut m = LiveMarketData::default();
        history(&mut m, &[bar(T0 - 60, 50.0, 60.0, 40.0, 50.0, 7.0)]);
        let t = ingest(&mut m, T0 + 5, 75.0, 1.0);
        assert_eq!(stats(&t), [75.0, 75.0, 40.0, 8.0, 50.0]);
    }

    #[test]
    fn empty_window_is_none() {
        let mut m = LiveMarketData::default();
        assert!(history(&mut m, &[]).is_none());
    }

    #[test]
    fn prune_recomputes_extremes() {
        let mut m = LiveMarketData::default();
        ingest(&mut m, T0, 500.0, 1.0);
        let t = ingest(&mut m, T0 + 86_400 + 60, 100.0, 1.0);
        assert_eq!(stats(&t), [100.0, 100.0, 100.0, 1.0, 0.0]);
    }

    #[test]
    fn window_is_bounded_to_1440_minutes() {
        let mut m = LiveMarketData::default();
        for i in 0..1_500 {
            ingest(&mut m, T0 + i * 60, 1.0, 1.0);
        }
        assert_eq!(m.by_symbol[SYM].window_24h.len(), 1_440);
    }
}
