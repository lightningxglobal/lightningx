use super::within_deviation;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

// Each midpoint is twice its atom value, retaining half-atoms until division.
pub fn spot_index(quotes: &[(u16, i128)], deviation: u16) -> Option<i64> {
    if quotes
        .iter()
        .any(|&(w, p)| w == 0 || p <= 0 || p > 2 * i128::from(i64::MAX))
    {
        return None;
    }
    match quotes {
        [] => None,
        [(_, a)] => i64::try_from((a + 1) / 2).ok(),
        [(_, a), (_, b)] => within_deviation(*a, *b, deviation).then(|| ((a + b + 2) / 4) as i64),
        _ => {
            let mut sorted: Vec<_> = quotes.iter().map(|q| q.1).collect();
            sorted.sort_unstable();
            let median = |v: &[i128]| (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2;
            let center = median(&sorted);
            sorted.retain(|mid| within_deviation(*mid, center, deviation));
            // A split market has no reliable replacement price. Never use
            // rejected observations when correcting other venues.
            if sorted.len() <= quotes.len() / 2
                || !within_deviation(sorted[0], *sorted.last()?, deviation)
            {
                return None;
            }
            let replacement = median(&sorted);
            let mut sum = 0;
            let mut weights = 0;
            for &(weight, mid) in quotes {
                let value = if within_deviation(mid, center, deviation) {
                    mid
                } else {
                    replacement
                };
                sum += value * i128::from(weight);
                weights += i128::from(weight);
            }
            i64::try_from((sum + weights) / (2 * weights)).ok()
        }
    }
}

pub(super) struct Basis {
    slots: u32,
    period: Duration,
    start: Option<Instant>,
    samples: VecDeque<(u128, i128)>,
    last: Option<u128>,
    sum: i128,
}

impl Basis {
    pub fn new(slots: u32, period_ms: u64) -> Self {
        Self {
            slots,
            period: Duration::from_millis(period_ms),
            start: None,
            samples: VecDeque::new(),
            last: None,
            sum: 0,
        }
    }
    pub fn clear(&mut self) {
        self.samples.clear();
        self.sum = 0;
        self.start = None;
        self.last = None;
    }
    // Use a fixed denominator to fade in on startup and fade out missing
    // samples. Never fill a scheduling gap with copies of the newest quote.
    pub fn update(&mut self, now: Instant, index: i64, book_twice: Option<i128>, tick: i64) -> i64 {
        let slot = now
            .duration_since(*self.start.get_or_insert(now))
            .as_millis()
            / self.period.as_millis();
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| slot - *at >= u128::from(self.slots))
        {
            self.sum -= self.samples.pop_front().unwrap().1;
        }
        if self.last != Some(slot)
            && let Some(mid) = book_twice
        {
            let delta = mid - 2 * i128::from(index);
            self.samples.push_back((slot, delta));
            self.sum += delta;
            self.last = Some(slot);
        }
        let denominator = 2 * i128::from(self.slots);
        let raw = i128::from(index) * denominator + self.sum;
        let grid = i128::from(tick) * denominator;
        i64::try_from((raw + grid / 2) / grid * i128::from(tick))
            .unwrap_or_default()
            .max(0)
    }
}
