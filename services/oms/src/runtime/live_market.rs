use super::*;

#[derive(Clone, Copy)]
pub(super) struct LiveTradePoint {
    pub(super) ts_secs: i64,
    pub(super) price: f64,
    pub(super) qty: f64,
}

#[derive(Clone, Copy)]
pub(super) struct LiveBucket {
    pub(super) start: i64,
    pub(super) open: f64,
    pub(super) high: f64,
    pub(super) low: f64,
    pub(super) close: f64,
    pub(super) volume: f64,
    pub(super) trade_count: u64,
}

impl LiveBucket {
    pub(super) fn new(start: i64, price: f64, qty: f64) -> Self {
        Self {
            start,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: qty,
            trade_count: 1,
        }
    }

    pub(super) fn update(&mut self, price: f64, qty: f64) {
        if price > self.high {
            self.high = price;
        }
        if price < self.low {
            self.low = price;
        }
        self.close = price;
        self.volume += qty;
        self.trade_count += 1;
    }
}

#[derive(Default)]
pub(super) struct LiveSymbolMarketData {
    pub(super) trades_24h: VecDeque<LiveTradePoint>,
    pub(super) high_24h: f64,
    pub(super) low_24h: f64,
    pub(super) volume_24h: f64,
    pub(super) kline_1m: Option<LiveBucket>,
    pub(super) agg_1s: Option<LiveBucket>,
    pub(super) agg_5s: Option<LiveBucket>,
}

impl LiveSymbolMarketData {
    /// Returns (change, high, low, volume, kline_bucket, agg_1s, agg_5s)
    pub(super) fn ingest(
        &mut self,
        ts_secs: i64,
        price: f64,
        qty: f64,
    ) -> (f64, f64, f64, f64, LiveBucket, LiveBucket, LiveBucket) {
        self.prune_24h(ts_secs);
        self.push_24h(ts_secs, price, qty);

        let open_24h = self.trades_24h.front().map(|t| t.price).unwrap_or(price);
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

    pub(super) fn prune_24h(&mut self, ts_secs: i64) {
        let cutoff = ts_secs - 86_400;
        let mut recalc = false;
        while let Some(front) = self.trades_24h.front() {
            if front.ts_secs >= cutoff {
                break;
            }
            let old = self.trades_24h.pop_front().unwrap();
            self.volume_24h -= old.qty;
            if old.price == self.high_24h || old.price == self.low_24h {
                recalc = true;
            }
        }
        if recalc {
            self.high_24h = 0.0;
            self.low_24h = 0.0;
            for trade in &self.trades_24h {
                if self.high_24h == 0.0 || trade.price > self.high_24h {
                    self.high_24h = trade.price;
                }
                if self.low_24h == 0.0 || trade.price < self.low_24h {
                    self.low_24h = trade.price;
                }
            }
        }
    }

    pub(super) fn push_24h(&mut self, ts_secs: i64, price: f64, qty: f64) {
        self.trades_24h.push_back(LiveTradePoint {
            ts_secs,
            price,
            qty,
        });
        if self.high_24h == 0.0 || price > self.high_24h {
            self.high_24h = price;
        }
        if self.low_24h == 0.0 || price < self.low_24h {
            self.low_24h = price;
        }
        self.volume_24h += qty;
    }
}

#[derive(Default)]
pub(super) struct LiveMarketData {
    pub(super) by_symbol: HashMap<String, LiveSymbolMarketData>,
}

impl LiveMarketData {
    /// Returns [ticker_sbe, kline_sbe, agg1s_sbe, agg5s_sbe]. All SBE — REST decodes on demand.
    pub(super) fn ingest(
        &mut self,
        symbol: &str,
        ts_micros: u64,
        price: f64,
        qty: f64,
    ) -> [Vec<u8>; 4] {
        use lightning_transport::wire::ws_sbe;
        let ts_secs = (ts_micros / 1_000_000) as i64;
        let state = self.by_symbol.entry(symbol.to_string()).or_default();
        let (change, high, low, volume, kline, agg_1s, agg_5s) = state.ingest(ts_secs, price, qty);
        let interval_1m: u8 = 1;
        let interval_1s: u8 = 0;
        let interval_5s: u8 = 0;
        [
            ws_sbe::encode_ticker(symbol, price, change, high, low, volume),
            ws_sbe::encode_kline(
                symbol,
                interval_1m,
                kline.start as u64,
                kline.open,
                kline.high,
                kline.low,
                kline.close,
                kline.volume,
            ),
            ws_sbe::encode_agg_trade(
                symbol,
                interval_1s,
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
                interval_5s,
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

pub(super) fn update_live_bucket(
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
            let next = LiveBucket::new(start, price, qty);
            *bucket = Some(next);
            next
        }
    }
}
