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

/// Open orders one OMS process holds in its runtime meta map
/// (`OMS_OPEN_ORDER_CAP`, default 2^20, the per-worker admission window).
pub(super) fn open_order_capacity() -> usize {
    std::env::var("OMS_OPEN_ORDER_CAP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1 << 20)
}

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
    use crate::runtime::OrderRuntimeMeta;

    /// Inserting `capacity` order ids into a map built with that capacity
    /// grows no shard, for the default shard count of this host and for
    /// the shard counts of other hosts (4 x CPUs, rounded to a power of 2;
    /// 128 on the perf host).
    #[test]
    fn presized_maps_do_not_grow_up_to_capacity() {
        let capacity = 1 << 16;
        let default: DashMap<u64, OrderRuntimeMeta> = DashMap::with_capacity(capacity);
        let mut maps = vec![default];
        for shards in [4, 16, 64, 128, 256] {
            maps.push(DashMap::with_capacity_and_shard_amount(capacity, shards));
        }
        let probe = sample_meta();
        for map in &maps {
            let before = map.capacity();
            assert!(before >= capacity);
            // OMS order ids are sequential within a desk's id range.
            let base = 3_000_000_000u64;
            for id in base..base + capacity as u64 {
                map.insert(id, probe);
            }
            assert_eq!(map.capacity(), before, "no shard rehashed below capacity");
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

    fn sample_meta() -> OrderRuntimeMeta {
        OrderRuntimeMeta {
            user_id: 7,
            freeze_price: 100.0,
            quantity: 1.0,
            filled: 0.0,
            last_maker_trade_seq: None,
            side: lightning_model::Side::Buy,
            symbol: [0; 16],
            liq_price_ticks: 0,
            remaining_margin_atoms: 0,
            cancel_reason: None,
            time_in_force: lightning_model::TimeInForce::GTC,
            client_order_id: None,
        }
    }
}
