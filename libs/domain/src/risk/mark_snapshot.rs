use std::time::Instant;
use std::{
    collections::{BTreeMap, HashMap},
    sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    time::Duration,
};

const TIME_MASK: u64 = (1 << 48) - 1;
const ELIGIBLE: u64 = 1 << 56;

/// Keeps quote ages monotonic after converting the producer observation
/// to a local Instant at receipt. The epoch supplies a common offset.
#[derive(Clone, Copy)]
pub struct MarkClock {
    start: Instant,
    epoch_ms: u64,
}

impl MarkClock {
    pub fn new(start: Instant, epoch_ms: u64) -> Self {
        Self { start, epoch_ms }
    }

    pub fn timestamp(self, observed: Instant) -> u64 {
        if let Some(elapsed) = observed.checked_duration_since(self.start) {
            self.epoch_ms.saturating_add(elapsed.as_millis() as u64)
        } else {
            self.epoch_ms
                .saturating_sub(self.start.duration_since(observed).as_millis() as u64)
        }
    }

    pub fn instant(self, observed_ms: u64) -> Option<Instant> {
        if observed_ms >= self.epoch_ms {
            self.start
                .checked_add(Duration::from_millis(observed_ms - self.epoch_ms))
        } else {
            self.start
                .checked_sub(Duration::from_millis(self.epoch_ms - observed_ms))
        }
    }
}

/// Immutable instrument lookup shared by split OMS quote consumers.
pub struct FeedMarks {
    by_symbol: HashMap<[u8; 16], u16>,
    pub snapshots: MarkSnapshots,
    pub clock: MarkClock,
}

impl FeedMarks {
    pub fn new(ids: impl IntoIterator<Item = (u16, [u8; 16])>, clock: MarkClock) -> Self {
        let by_symbol: HashMap<_, _> = ids.into_iter().map(|(id, symbol)| (symbol, id)).collect();
        let snapshots = MarkSnapshots::new(by_symbol.values().copied());
        Self {
            by_symbol,
            snapshots,
            clock,
        }
    }

    pub fn id(&self, symbol: &[u8; 16]) -> Option<u16> {
        self.by_symbol.get(symbol).copied()
    }

    pub fn quote(&self, symbol: &[u8; 16]) -> Option<MarkSnapshot> {
        self.snapshots.read(self.id(symbol)?)
    }

    pub fn eligible_price(&self, symbol: &[u8; 16], max_age_ms: u64) -> Option<i64> {
        self.quote(symbol)?
            .eligible_price(self.clock.timestamp(Instant::now()), max_age_ms)
    }
}

#[derive(Default)]
struct Slot {
    price_ticks: AtomicI64,
    meta: AtomicU64,
}

struct DirtyWord {
    index: usize,
    known: u64,
    pending: AtomicU64,
}

/// Price is at least as recent as the returned eligibility metadata.
/// It can already be a newer accepted price. The epoch is diagnostic.
#[derive(Clone, Copy, Debug)]
pub struct MarkSnapshot {
    pub price_ticks: Option<i64>,
    pub observed_ms: u64,
    pub epoch: u8,
    eligible: bool,
}

impl MarkSnapshot {
    pub fn eligible_price(self, now_ms: u64, max_age_ms: u64) -> Option<i64> {
        // A reader whose clock was read just before a publication sees an observation from its
        // future: within this skew that is age 0, not "no quote". A larger step back is a
        // clock that moved, and the quote does not count.
        const CLOCK_READ_SKEW_MS: u64 = 100;
        let fresh = match now_ms.checked_sub(self.observed_ms) {
            Some(age) => age <= max_age_ms,
            None => self.observed_ms - now_ms <= CLOCK_READ_SKEW_MS,
        };
        if self.eligible && fresh {
            self.price_ticks
        } else {
            None
        }
    }
}

/// Preallocated per-instrument slots. Publication has one writer. Any
/// reader can load a slot and only one consumer drains the change bits.
pub struct MarkSnapshots {
    slots: Box<[Slot]>,
    dirty: Box<[DirtyWord]>,
    changed: AtomicBool,
    online: AtomicBool,
    /// Bumped by every accepted publication; readers that cache a decision made from the
    /// slots compare it to know whether any slot moved.
    version: AtomicU64,
}

impl MarkSnapshots {
    pub fn new(ids: impl IntoIterator<Item = u16>) -> Self {
        let mut masks = BTreeMap::<usize, u64>::new();
        let mut max_id = 0;
        for id in ids.into_iter().filter(|&id| id != 0) {
            max_id = max_id.max(id);
            let index = usize::from(id);
            *masks.entry(index / 64).or_default() |= 1 << (index % 64);
        }
        Self {
            slots: (0..=usize::from(max_id)).map(|_| Slot::default()).collect(),
            dirty: masks
                .into_iter()
                .map(|(index, known)| DirtyWord {
                    index,
                    known,
                    pending: AtomicU64::new(0),
                })
                .collect(),
            changed: AtomicBool::new(false),
            online: AtomicBool::new(false),
            version: AtomicU64::new(0),
        }
    }

    pub fn set_online(&self, online: bool) {
        self.online.store(online, Ordering::Release);
    }

    pub fn online(&self) -> bool {
        self.online.load(Ordering::Acquire)
    }

    pub fn publish(&self, id: u16, price_ticks: Option<i64>, observed_ms: u64, epoch: u64) {
        let index = usize::from(id);
        let Some(slot) = self.slots.get(index).filter(|_| id != 0) else {
            return;
        };
        let Ok(word_index) = self
            .dirty
            .binary_search_by_key(&(index / 64), |word| word.index)
        else {
            return;
        };
        let word = &self.dirty[word_index];
        let bit = 1 << (index % 64);
        if (word.known & bit) == 0 {
            return;
        }
        let previous = slot.meta.load(Ordering::Relaxed);
        let as_of = previous & TIME_MASK;
        let epoch_bits = (epoch & 255) << 48;
        let next = if let Some(price) = price_ticks {
            if price <= 0 || observed_ms == 0 || observed_ms > TIME_MASK || observed_ms < as_of {
                return;
            }
            let meta = epoch_bits | observed_ms | ELIGIBLE;
            if meta == previous && slot.price_ticks.load(Ordering::Relaxed) == price {
                return;
            }
            slot.price_ticks.store(price, Ordering::Relaxed);
            meta
        } else {
            let meta = epoch_bits | as_of;
            if meta == previous {
                return;
            }
            meta
        };
        slot.meta.store(next, Ordering::Release);
        self.version.fetch_add(1, Ordering::Release);
        word.pending.fetch_or(bit, Ordering::Release);
        self.changed.store(true, Ordering::Release);
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn read(&self, id: u16) -> Option<MarkSnapshot> {
        let slot = self.slots.get(usize::from(id)).filter(|_| id != 0)?;
        let meta = slot.meta.load(Ordering::Acquire);
        let price = slot.price_ticks.load(Ordering::Relaxed);
        Some(MarkSnapshot {
            price_ticks: (price > 0).then_some(price),
            observed_ms: meta & TIME_MASK,
            epoch: ((meta >> 48) & 255) as u8,
            eligible: (meta & ELIGIBLE) != 0,
        })
    }

    pub fn drain_changes(&self, mut visit: impl FnMut(u16)) {
        if !self.changed.load(Ordering::Acquire) || !self.changed.swap(false, Ordering::AcqRel) {
            return;
        }
        for word in &self.dirty {
            let mut pending = word.pending.swap(0, Ordering::AcqRel);
            while pending != 0 {
                visit((word.index * 64 + pending.trailing_zeros() as usize) as u16);
                pending &= pending - 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn quote_expiry_uses_monotonic_time_after_the_feed_observation() {
        let start = Instant::now();
        let clock = MarkClock::new(start, 50_000);
        let table = MarkSnapshots::new([1]);
        table.publish(1, Some(90), clock.timestamp(start), 1);
        let quote = table.read(1).unwrap();
        assert_eq!(
            quote.eligible_price(clock.timestamp(start + Duration::from_millis(80)), 100),
            Some(90)
        );
        // A wall-clock sample may now be below the original observation.
        assert_eq!(quote.eligible_price(49_000, 100), None);
        assert_eq!(
            quote.eligible_price(clock.timestamp(start + Duration::from_millis(120)), 100),
            None
        );
        assert_eq!(quote.price_ticks, Some(90));
    }

    #[test]
    fn latest_price_and_flags_share_the_same_dirty_slot() {
        let table = MarkSnapshots::new([1, u16::MAX]);
        assert_eq!(table.dirty.len(), 2);
        table.publish(2, Some(75), 900, 11);
        table.publish(32768, Some(75), 900, 11);
        assert!(table.read(2).unwrap().price_ticks.is_none());
        assert!(table.read(32768).unwrap().price_ticks.is_none());
        table.publish(1, Some(90), 900, 11);
        table.publish(1, Some(120), 1000, 11);
        table.publish(u16::MAX, Some(80), 1000, 11);
        assert_eq!(table.read(1).unwrap().eligible_price(1000, 50), Some(120));
        assert_eq!(table.read(1).unwrap().eligible_price(1051, 50), None);
        let mut ids = Vec::new();
        table.drain_changes(|id| ids.push(id));
        assert_eq!(ids, [1, u16::MAX]);
        table.drain_changes(|_| panic!("empty dirty set"));
        table.publish(1, None, 0, 12);
        table.publish(1, Some(10), 999, 12);
        let retained = table.read(1).unwrap();
        assert_eq!((retained.price_ticks, retained.epoch), (Some(120), 12));
        assert_eq!(retained.eligible_price(1000, 50), None);
        table.drain_changes(|id| assert_eq!(id, 1));
    }

    #[test]
    fn concurrent_reader_sees_an_accepted_price_no_older_than_acquired_metadata() {
        let table = MarkSnapshots::new([1, 2]);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for time in 1..=20_000 {
                    table.publish(1, Some(time as i64), time, 1);
                }
            });
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut last = 0;
                    for _ in 0..20_000 {
                        let snapshot = table.read(1).unwrap();
                        assert!(snapshot.observed_ms >= last);
                        if let Some(price) = snapshot.price_ticks {
                            assert!((snapshot.observed_ms..=20_000).contains(&(price as u64)));
                        }
                        last = snapshot.observed_ms;
                    }
                });
            }
        });
        let mut seen = None;
        table.drain_changes(|id| seen = table.read(id).unwrap().price_ticks);
        assert_eq!(seen, Some(20_000));
    }

    #[test]
    fn a_publication_during_drain_remains_visible() {
        let table = MarkSnapshots::new([1, 65]);
        table.publish(1, Some(90), 1000, 1);
        let mut seen = Vec::new();
        table.drain_changes(|id| {
            seen.push(id);
            table.publish(1, Some(91), 1001, 1);
        });
        assert_eq!(seen, [1]);
        table.drain_changes(|id| {
            assert_eq!(id, 1);
            assert_eq!(table.read(id).unwrap().price_ticks, Some(91));
        });
    }
}
