use crate::book::orderbook::OrderBook;
use crate::book::orderbook_impl::OrderBookWrapper;
use crate::book::pools::Pools;
use crate::book::skiplist::{SkipList, SortOrder};
use crate::error::{MatchingEngineError, OrderResult};
use crate::event::MatchingEvent;
use crate::market_data::{
    Depth50SnapshotEvent, DepthSnapshotEvent, Level2SnapshotEvent, MarketDataConfig, TradeEvent,
};
use crate::order::{Order, PriceTicks, QuantityLots, Side, TimeInForce};
use crate::time_provider;
use crate::trade::Trade;
use lightning_model::{OrderReason, OrderStatus};
use rtrb::Producer;
use smallvec::SmallVec;
use std::collections::HashMap;

/// A logical snapshot of the matching engine's resting state (T4) — the
/// set of resting orders plus the sequence counters. Serialized to PG so
/// a restart restores from here instead of replaying the journal from
/// genesis. Order book structure is rebuilt from the orders, not stored.
#[derive(Debug, Clone, Default)]
pub struct EngineSnapshot {
    pub orders: Vec<Order>,
    pub next_order_id: u64,
    pub trade_sequence: u64,
}

/// Complete resting state for local DR, including historical fills.
#[derive(Debug, Clone)]
pub struct FifoSnapshot {
    pub orders: Vec<Order>,
    pub next_order_id: u64,
    pub trade_sequence: u64,
}

impl FifoSnapshot {
    pub fn validate(&self) -> Result<(), String> {
        let mut best_bid = None::<i64>;
        let mut best_ask = None::<i64>;
        let mut ids = std::collections::HashSet::with_capacity(self.orders.len());
        for order in &self.orders {
            if !ids.insert(order.id) || order.price_ticks <= 0 || order.is_market
                || order.filled_lots < 0 || order.filled_lots >= order.quantity_lots
                || !matches!(order.time_in_force, TimeInForce::GTC | TimeInForce::PostOnly)
            {
                return Err(format!("invalid resting order {}", order.id));
            }
            let crosses = match order.side {
                Side::Buy => best_ask.is_some_and(|ask| order.price_ticks >= ask),
                Side::Sell => best_bid.is_some_and(|bid| order.price_ticks <= bid),
            };
            if crosses {
                return Err(format!("crossed snapshot at order {}", order.id));
            }
            match order.side {
                Side::Buy => best_bid = Some(best_bid.unwrap_or(order.price_ticks).max(order.price_ticks)),
                Side::Sell => best_ask = Some(best_ask.unwrap_or(order.price_ticks).min(order.price_ticks)),
            }
        }
        Ok(())
    }
}

pub struct MatchingEngine {
    buy_book: OrderBookWrapper,
    sell_book: OrderBookWrapper,
    orders: HashMap<u64, OrderLocation>,
    pools: Pools,
    next_order_id: u64,
    snapshot_sequence: u64,
    trade_event_sender: Option<Producer<TradeEvent>>,
    trade_sequence: u64,

    // 深度采样相关字段
    depth_snapshot_sender: Option<Producer<DepthSnapshotEvent>>,
    depth50_sender: Option<Producer<Depth50SnapshotEvent>>,
    level2_sender: Option<Producer<Level2SnapshotEvent>>,
    market_data_config: MarketDataConfig,
    depth_sampling_initialized: bool,
    last_shallow_sample_ns: u64,
    last_depth50_sample_ns: u64,
    last_level2_sample_ns: u64,
    depth_snapshot_seq: u64,
    depth50_seq: u64,
    level2_seq: u64,

    // 内部缓冲区：记录每次撮合影响的maker订单ID，避免参数传递开销
    affected_makers_buf: SmallVec<[u64; 64]>,
    // 每次撮合产生的逐笔成交记录 (maker_order_id, price, qty)，供调用方做结算
    fills_buf: SmallVec<[(u64, PriceTicks, QuantityLots); 16]>,
}

#[derive(Clone, Copy)]
struct OrderLocation {
    order_pool_idx: usize,
    list_node_idx: usize,
}

impl MatchingEngine {
    /// 创建新的撮合引擎
    pub fn new(pool_config: PoolConfig) -> OrderResult<Self> {
        Ok(Self {
            buy_book: SkipList::new_with_pool(SortOrder::Descending, pool_config.queue_capacity),
            sell_book: SkipList::new_with_pool(SortOrder::Ascending, pool_config.queue_capacity),
            orders: HashMap::with_capacity(pool_config.order_capacity),
            pools: Pools::new(pool_config.order_capacity, pool_config.queue_capacity),
            next_order_id: 1,
            snapshot_sequence: 0,
            trade_event_sender: None,
            trade_sequence: 0,
            depth_snapshot_sender: None,
            depth50_sender: None,
            level2_sender: None,
            market_data_config: MarketDataConfig::default(),
            depth_sampling_initialized: false,
            last_shallow_sample_ns: 0,
            last_depth50_sample_ns: 0,
            last_level2_sample_ns: 0,
            depth_snapshot_seq: 0,
            depth50_seq: 0,
            level2_seq: 0,
            affected_makers_buf: SmallVec::new(),
            fills_buf: SmallVec::new(),
        })
    }

    /// 设置交易事件发送器
    pub fn set_trade_event_sender(&mut self, sender: Producer<TradeEvent>) {
        self.trade_event_sender = Some(sender);
    }

    /// 设置深度快照发送器
    pub fn set_depth_snapshot_sender(&mut self, sender: Producer<DepthSnapshotEvent>) {
        self.depth_snapshot_sender = Some(sender);
    }

    /// 设置Depth-50发送器
    pub fn set_depth50_sender(&mut self, sender: Producer<Depth50SnapshotEvent>) {
        self.depth50_sender = Some(sender);
    }

    /// 设置Level2发送器
    pub fn set_level2_sender(&mut self, sender: Producer<Level2SnapshotEvent>) {
        self.level2_sender = Some(sender);
    }

    /// 设置行情配置
    pub fn set_market_data_config(&mut self, config: MarketDataConfig) {
        self.market_data_config = config;
    }

    /// 获取最后一次撮合影响的maker订单ID列表
    pub fn last_affected_makers(&self) -> &[u64] {
        &self.affected_makers_buf
    }

    /// 获取指定数量的顶层价位（用于性能测试）
    #[doc(hidden)]
    pub fn get_top_levels(&self, limit: usize, is_buy: bool) -> Vec<(PriceTicks, QuantityLots)> {
        if is_buy {
            self.buy_book.get_top_levels(limit)
        } else {
            self.sell_book.get_top_levels(limit)
        }
    }

    #[doc(hidden)]
    pub fn fill_top_levels(&self, is_buy: bool, out: &mut [(PriceTicks, QuantityLots)]) -> usize {
        if is_buy {
            self.buy_book.fill_top_levels(out)
        } else {
            self.sell_book.fill_top_levels(out)
        }
    }

    #[inline]
    pub fn best_price_ticks(&self, is_buy: bool) -> Option<PriceTicks> {
        if is_buy {
            self.buy_book.best().map(|node| node.price_ticks)
        } else {
            self.sell_book.best().map(|node| node.price_ticks)
        }
    }

    /// O(1) liveness check: is this order id still resting in the book?
    /// Used by the engine front-end to garbage-collect per-order metadata
    /// (participant routing, open-order counters) after maker fills.
    #[inline]
    pub fn contains_order(&self, order_id: u64) -> bool {
        self.orders.contains_key(&order_id)
    }

    /// T4 snapshot: every RESTING order with its remaining quantity,
    /// plus the sequence counters needed to resume identically. A resting
    /// book never holds crossing orders, so restoring them (in
    /// price-time order) into a fresh engine reproduces the book without
    /// any matching. The returned orders carry their original id and
    /// timestamp so price-time priority is preserved on restore.
    pub fn snapshot_resting(&self) -> EngineSnapshot {
        let mut snapshot = self.snapshot_fifo();
        for order in &mut snapshot.orders {
            order.quantity_lots = order.remaining_lots();
            order.filled_lots = 0;
        }
        EngineSnapshot { orders: snapshot.orders, next_order_id: snapshot.next_order_id, trade_sequence: snapshot.trade_sequence }
    }

    /// Export original quantities and cumulative fills in price-level FIFO order.
    pub fn snapshot_fifo(&self) -> FifoSnapshot {
        let mut orders = Vec::with_capacity(self.orders.len());
        for book in [&self.buy_book, &self.sell_book] {
            book.visit_resting_ids(|id| {
                orders.push(self.get_order(id).expect("resting order in index"));
            });
        }
        FifoSnapshot {
            orders,
            next_order_id: self.next_order_id,
            trade_sequence: self.trade_sequence,
        }
    }

    /// Construct a silent book and expose it only after all rows have been restored.
    pub fn from_fifo(config: PoolConfig, snap: &FifoSnapshot) -> Result<Self, String> {
        let mut book = Self::new(config).map_err(|e| e.to_string())?;
        snap.validate()?;
        for order in &snap.orders {
            book.add_to_book(*order).map_err(|e| e.to_string())?;
        }
        book.next_order_id = snap.next_order_id;
        book.trade_sequence = snap.trade_sequence;
        Ok(book)
    }

    /// Rebuild a fresh engine from a snapshot. Orders are inserted in the
    /// snapshot's price-level FIFO order via the normal resting
    /// path; because the set is non-crossing by construction, no trades
    /// occur. Returns the count restored.
    pub fn restore_resting(&mut self, snap: &EngineSnapshot) -> usize {
        let mut n = 0;
        for o in &snap.orders {
            let mut order = *o;
            order.is_market = false; // resting orders are limits
            if self.place_order(order).is_ok() {
                n += 1;
            }
        }
        self.next_order_id = snap.next_order_id;
        self.trade_sequence = snap.trade_sequence;
        n
    }

    /// Id of the last trade this engine produced (0 before the first).
    #[inline]
    pub fn last_trade_id(&self) -> u64 {
        self.trade_sequence
    }

    /// Continue trade ids after `last_trade_id` (the highest id already
    /// stored for this symbol). Used at boot when no snapshot or journal
    /// carries the sequence; the next fill gets `last_trade_id + 1`.
    pub fn seed_trade_sequence(&mut self, last_trade_id: u64) {
        self.trade_sequence = last_trade_id;
    }

    /// 验证订单有效性
    #[inline(always)]
    fn validate_order(&self, order: &Order) -> OrderResult<()> {
        // 市价单不检查 price，限价单检查
        if !order.is_market && order.price_ticks <= 0 {
            return Err(MatchingEngineError::InvalidPrice(order.price_ticks));
        }

        if order.quantity_lots <= 0 {
            return Err(MatchingEngineError::InvalidQuantity(order.quantity_lots));
        }

        Ok(())
    }

    /// 获取订单
    #[inline(always)]
    pub fn get_order(&self, order_id: u64) -> Option<Order> {
        self.orders
            .get(&order_id)
            .and_then(|location| self.pools.orders.get(location.order_pool_idx))
            .copied()
    }

    /// 获取订单填充状态（filled 和 remaining）
    #[inline(always)]
    pub fn get_order_fill_status(&self, order_id: u64) -> Option<(QuantityLots, QuantityLots)> {
        self.orders
            .get(&order_id)
            .and_then(|location| self.pools.orders.get(location.order_pool_idx))
            .map(|order| (order.filled_lots, order.remaining_lots()))
    }

    /// 获取统计信息
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            total_orders: self.orders.len(),
            buy_book_levels: self.buy_book.count(),
            sell_book_levels: self.sell_book.count(),
            next_order_id: self.next_order_id,
            pools: self.pools.stats(),
        }
    }
}

/// 撮合引擎配置
#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub order_capacity: usize,
    pub queue_capacity: usize,
}

impl Default for PoolConfig {
    fn default() -> Self {
        // POOL_CAPACITY env var allows smaller pre-allocation on memory-constrained hosts.
        // Default 2M is tuned for high-throughput benchmarks; set to e.g. 200000 on t3.small.
        let cap = std::env::var("POOL_CAPACITY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(2_000_000);
        Self {
            order_capacity: cap,
            queue_capacity: cap,
        }
    }
}

/// 引擎统计信息
#[derive(Debug, Clone)]
pub struct EngineStats {
    pub total_orders: usize,
    pub buy_book_levels: usize,
    pub sell_book_levels: usize,
    pub next_order_id: u64,
    pub pools: crate::book::pools::PoolStats,
}

/// 下单结果
#[derive(Debug, Clone)]
pub struct PlaceOrderResult {
    pub order_id: u64,
    pub filled_lots: QuantityLots,
    pub status: OrderStatus,
    /// Why the order ended `Canceled` (IOC/market remainder, FOK, PostOnly);
    /// `None` for `Open`, `PartiallyFilled` and `Filled`.
    pub reason: Option<OrderReason>,
    /// Individual fills produced by this order: (maker_order_id, fill_price, fill_qty).
    pub fills: SmallVec<[(u64, PriceTicks, QuantityLots); 16]>,
    /// Trade id of `fills[0]`; fill `i` has id `first_trade_id + i`. 0 when
    /// there are no fills. Trade ids are the engine's `trade_sequence`:
    /// per symbol, from 1, +1 per fill, carried by snapshots.
    pub first_trade_id: u64,
}

impl PlaceOrderResult {
    /// `first` is `trade_sequence + 1` captured before matching.
    #[inline(always)]
    pub(crate) fn set_first_trade_id(&mut self, first: u64) {
        self.first_trade_id = if self.fills.is_empty() { 0 } else { first };
    }
}

/// 成交记录

/// 撤单结果
#[derive(Debug, Clone)]
pub struct CancelOrderResult {
    pub order_id: u64,
    pub cancelled_quantity: QuantityLots,
}

mod cancel;
mod depth;
mod matching;
mod placement;
#[cfg(test)]
mod tests;
