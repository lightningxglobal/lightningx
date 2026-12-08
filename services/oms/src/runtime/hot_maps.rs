//! Boot-time capacities of the maps the OMS order path writes per order on
//! its dedicated threads (order workers, order-send, return-N).
//!
//! A DashMap created empty doubles each shard table as it fills; with
//! glibc that is a fresh mmap for the new table and a munmap of the old,
//! and every munmap sends TLB-shootdown IPIs to all spinning OMS cores
//! (docs/perf/2026-12-06-open-tail-cause.md). Sized here at boot, these
//! maps do not rehash or grow up to their capacity. Past it they still
//! grow (no order is refused); `watch_growth` counts that in
//! `oms_hot_map_grow_total`.

use dashmap::DashMap;
use std::hash::Hash;
use std::sync::Arc;

/// Boot capacity of every hot map: owner decision of 2026-12-06, a total
/// that is practically never reached. DashMap splits it evenly across its
/// shards (4 x CPUs, a power of two) and hashbrown rounds each shard up to
/// a power-of-two bucket count at 7/8 load, so every shard can hold at
/// least 1.5 x its share for any shard count from 2 to 1024 (e.g. 128
/// shards: 9,375 each -> 16,384 buckets -> 14,336 usable). Uniformly
/// spread keys therefore resize no shard up to this total; tested in
/// `capacity_holds_uniform_keys_without_a_resize`.
pub(super) const HOT_MAP_CAPACITY: usize = 1_200_000;

/// Boot capacity of `pending_meta` and `pending_orders`, which hold only
/// orders between entry and the engine's answer: owner decision of
/// 2026-12-07, at least 500k usable (the largest in-flight count seen on
/// 88 was 88,778). At 1.2M these two maps cost ~354 MiB RSS and low-load
/// p50, as order-id churn touches every page
/// (docs/perf/2026-12-07-oms-presize-remeasure.md). A requested capacity
/// is a guaranteed minimum; hashbrown rounds 500k x 8/7 up to 2^20
/// buckets in total, so 917,504 slots are usable (1.83x) for any shard
/// count from 2 to 1024. Any value from 458,753 up to 917,504 gives the
/// same 2^20-bucket table; 500k is the one that guarantees the owner's
/// floor without depending on that rounding.
pub(super) const PENDING_MAP_CAPACITY: usize = 500_000;

/// The capacity a map had at boot; `grew` reports a growth past it once.
pub(super) struct GrowthWatch {
    last: usize,
}

impl GrowthWatch {
    pub(super) fn new(capacity: usize) -> Self {
        Self { last: capacity }
    }

    /// True when `capacity` is above every capacity seen before.
    pub(super) fn grew(&mut self, capacity: usize) -> bool {
        let grew = capacity > self.last;
        self.last = self.last.max(capacity);
        grew
    }
}

/// Samples `map`'s capacity once a second on the Tokio runtime (never on
/// an order thread) and counts each growth in `oms_hot_map_grow_total`.
pub(super) fn watch_growth<K, V>(name: &'static str, map: Arc<DashMap<K, V>>)
where
    K: Eq + Hash + Send + Sync + 'static,
    V: Send + Sync + 'static,
{
    let grows = lightning_infra::metrics::counter("oms_hot_map_grow_total");
    let mut watch = GrowthWatch::new(map.capacity());
    tracing::info!(map = name, capacity = map.capacity(), "hot map pre-sized");
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let capacity = map.capacity();
            if watch.grew(capacity) {
                grows.inc();
                tracing::warn!(
                    map = name,
                    capacity,
                    len = map.len(),
                    "hot map grew past its boot capacity"
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inserting `capacity` order ids grows no shard, for each boot
    /// capacity, for this host's default shard count and for those of
    /// other hosts (128 on the perf host). Bucket counts do not depend on
    /// the value type.
    #[test]
    fn capacity_holds_uniform_keys_without_a_resize() {
        for (capacity, headroom_pct) in [(HOT_MAP_CAPACITY, 150), (PENDING_MAP_CAPACITY, 180)] {
            let mut maps: Vec<DashMap<u64, u64>> = vec![DashMap::with_capacity(capacity)];
            for shards in [4, 16, 64, 128, 256, 1024] {
                maps.push(DashMap::with_capacity_and_shard_amount(capacity, shards));
            }
            for map in &maps {
                let before = map.capacity();
                assert!(
                    before >= capacity * headroom_pct / 100,
                    "every shard keeps its headroom"
                );
                // OMS order ids are sequential within a desk's id range.
                let base = 3_000_000_000u64;
                for id in base..base + capacity as u64 {
                    map.insert(id, id);
                }
                assert_eq!(map.capacity(), before, "no shard resized below capacity");
            }
        }
    }

    /// The owner's floor: at least 500k usable slots in the pending maps.
    #[test]
    fn pending_maps_have_at_least_500k_usable_slots() {
        for shards in [2, 4, 16, 64, 128, 256, 1024] {
            let map: DashMap<u64, u64> =
                DashMap::with_capacity_and_shard_amount(PENDING_MAP_CAPACITY, shards);
            assert_eq!(map.capacity(), 917_504, "{shards} shards");
        }
    }

    #[test]
    fn growth_is_reported_once_per_new_capacity() {
        let map: Arc<DashMap<u64, u64>> = Arc::new(DashMap::with_capacity_and_shard_amount(64, 4));
        let mut watch = GrowthWatch::new(map.capacity());
        assert!(!watch.grew(map.capacity()));
        for id in 0..10_000 {
            map.insert(id, id);
        }
        assert!(watch.grew(map.capacity()), "growth past capacity is seen");
        assert!(!watch.grew(map.capacity()), "and counted once");
    }
}
