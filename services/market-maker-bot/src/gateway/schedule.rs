use std::time::Duration;
use tokio::time::Instant;

/// One deadline per configured pair, retained across WebSocket reconnects.
pub(super) struct Schedule {
    deadlines: Vec<Option<Instant>>,
}

impl Schedule {
    pub fn new(pairs: usize) -> Self {
        Self {
            deadlines: vec![None; pairs],
        }
    }

    pub fn record(&mut self, index: usize, sent: Instant, interval_ms: u64) {
        self.deadlines[index] = Some(sent + Duration::from_millis(interval_ms));
    }

    pub fn waiting(&self, index: usize, now: Instant, has_prices: bool) -> bool {
        has_prices && self.deadlines[index].is_some_and(|due| now < due)
    }

    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.deadlines
            .iter()
            .flatten()
            .copied()
            .filter(|due| *due > now)
            .min()
    }
}
