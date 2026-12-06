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
                tracing::warn!(map = name, capacity, len = map.len(), "hot map grew past its boot capacity");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inserting `HOT_MAP_CAPACITY` order ids grows no shard, for this
    /// host's default shard count and for those of other hosts (128 on the
    /// perf host). Bucket counts do not depend on the value type.
    #[test]
    fn capacity_holds_uniform_keys_without_a_resize() {
        let mut maps: Vec<DashMap<u64, u64>> = vec![DashMap::with_capacity(HOT_MAP_CAPACITY)];
        for shards in [4, 16, 64, 128, 256, 1024] {
            maps.push(DashMap::with_capacity_and_shard_amount(HOT_MAP_CAPACITY, shards));
        }
        for map in &maps {
            let before = map.capacity();
            assert!(before >= HOT_MAP_CAPACITY * 3 / 2, "every shard keeps 1.5x headroom");
            // OMS order ids are sequential within a desk's id range.
            let base = 3_000_000_000u64;
            for id in base..base + HOT_MAP_CAPACITY as u64 {
                map.insert(id, id);
            }
            assert_eq!(map.capacity(), before, "no shard resized below capacity");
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
