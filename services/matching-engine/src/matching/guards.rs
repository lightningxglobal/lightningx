use super::*;

// Self-trade prevention is intentionally NOT done in the matching hot path.
// Compliance runs its own offline, non-realtime surveillance; the engine's
// job is to attach sufficient metadata to every trade (both user ids are
// recorded on the fills table, one row per side of every trade). A realtime
// book scan per inbound order would be O(crossing orders) — unacceptable.

/// Reference price for the band check, O(1):
/// prefer the book mid when both sides are present and sane, otherwise fall
/// back to the last trade price so an empty/one-sided book (open, liquidity
/// drought — exactly when protection matters most) is still covered.
pub(crate) fn band_reference_ticks(engine: &MatchingEngine, last_trade_ticks: i64) -> Option<i128> {
    if let (Some(best_bid), Some(best_ask)) = (
        engine.best_price_ticks(true),
        engine.best_price_ticks(false),
    ) {
        if best_bid > 0 && best_ask > 0 && best_bid <= best_ask {
            return Some((best_bid as i128 + best_ask as i128) / 2);
        }
    }
    if last_trade_ticks > 0 {
        return Some(last_trade_ticks as i128);
    }
    None
}

pub(crate) fn outside_price_band(
    engine: &MatchingEngine,
    side: Side,
    price_ticks: i64,
    band_bps: u32,
    last_trade_ticks: i64,
) -> bool {
    if price_ticks <= 0 || band_bps == 0 {
        return false;
    }
    let Some(reference) = band_reference_ticks(engine, last_trade_ticks) else {
        return false;
    };
    let band = reference * band_bps as i128 / 10_000;
    match side {
        Side::Buy => (price_ticks as i128) > reference + band,
        Side::Sell => (price_ticks as i128) < reference - band,
    }
}

/// Trading-halt circuit breaker, O(1) per trade and per order.
///
/// Tracks the first trade price of a rolling window; if any trade within
/// the window deviates more than `threshold_bps` from the window-open
/// price, the symbol enters cancel-only mode for `cooldown_ns`. New orders
/// are rejected (`circuit_breaker`, wire reject code 10) while halted; cancels always pass so
/// participants can pull quotes. `threshold_bps == 0` disables.
pub(crate) struct CircuitBreaker {
    pub(crate) threshold_bps: u32,
    pub(crate) window_ns: u64,
    pub(crate) cooldown_ns: u64,
    pub(crate) window_start_ns: u64,
    pub(crate) window_open_ticks: i64,
    pub(crate) halted_until_ns: u64,
}

impl CircuitBreaker {
    pub(crate) fn new(threshold_bps: u32, window_ns: u64, cooldown_ns: u64) -> Self {
        Self {
            threshold_bps,
            window_ns,
            cooldown_ns,
            window_start_ns: 0,
            window_open_ticks: 0,
            halted_until_ns: 0,
        }
    }

    #[inline]
    pub(crate) fn is_halted(&self, now_ns: u64) -> bool {
        now_ns < self.halted_until_ns
    }

    /// Record a trade. Returns true when this trade newly trips the breaker.
    pub(crate) fn on_trade(&mut self, now_ns: u64, price_ticks: i64) -> bool {
        if self.threshold_bps == 0 || price_ticks <= 0 {
            return false;
        }
        if self.window_open_ticks <= 0
            || now_ns.saturating_sub(self.window_start_ns) > self.window_ns
        {
            self.window_start_ns = now_ns;
            self.window_open_ticks = price_ticks;
            return false;
        }
        let open = self.window_open_ticks as i128;
        let dev = (price_ticks as i128 - open).abs() * 10_000;
        if dev > open * self.threshold_bps as i128 {
            self.halted_until_ns = now_ns + self.cooldown_ns;
            // Re-anchor so post-halt trading measures from the halt price,
            // not the pre-crash level (which would re-trip instantly).
            self.window_start_ns = now_ns;
            self.window_open_ticks = price_ticks;
            return true;
        }
        false
    }
}

/// Per-order size limits, O(1). `max_lots`/`max_notional` of 0 disable the
/// respective check. Notional is in ticks×lots units (i128, overflow-free).
/// Market orders (price 0) are only bounded by lots.
pub(crate) fn exceeds_order_limits(
    price_ticks: i64,
    quantity_lots: i64,
    max_lots: i64,
    max_notional: i128,
) -> bool {
    if max_lots > 0 && quantity_lots > max_lots {
        return true;
    }
    if max_notional > 0 && price_ticks > 0 {
        let notional = price_ticks as i128 * quantity_lots as i128;
        if notional > max_notional {
            return true;
        }
    }
    false
}

/// Per-participant open-order accounting, O(1) per transition. Counts are
/// kept exactly in sync with uid_map insert/remove so a cap can be enforced
/// without scanning anything.
#[inline]
pub(crate) fn open_count_inc(counts: &mut HashMap<u64, u32>, participant_id: u64) {
    if participant_id != 0 {
        *counts.entry(participant_id).or_insert(0) += 1;
    }
}

#[inline]
pub(crate) fn open_count_dec(counts: &mut HashMap<u64, u32>, participant_id: u64) {
    if participant_id == 0 {
        return;
    }
    if let Some(c) = counts.get_mut(&participant_id) {
        *c = c.saturating_sub(1);
        if *c == 0 {
            counts.remove(&participant_id);
        }
    }
}
