use crate::error::{MatchingEngineError, OrderResult};
use crate::event::MatchingEvent;
use crate::market_data::{
    Depth50SnapshotEvent, DepthSnapshotEvent, Level2SnapshotEvent, MarketDataConfig, TradeEvent,
};
use crate::order::{Order, PriceTicks, QuantityLots, Side, TimeInForce};
use crate::book::orderbook::OrderBook;
use crate::book::orderbook_impl::OrderBookWrapper;
use crate::book::pools::Pools;
use crate::book::skiplist::{SkipList, SortOrder};
use crate::time_provider;
use crate::trade::Trade;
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
        let mut orders: Vec<Order> = self
            .orders
            .values()
            .filter_map(|location| self.pools.orders.get(location.order_pool_idx).copied())
            .map(|mut o| {
                // Persist the LIVE remaining as the quantity; filled is
                // folded in so a restored order is a fresh resting order
                // of size = remaining.
                let remaining = o.remaining_lots();
                o.quantity_lots = remaining;
                o.filled_lots = 0;
                o
            })
            .filter(|o| o.quantity_lots > 0)
            .collect();
        // Canonical order: timestamp then id — FIFO within a price level
        // is reproduced when these are re-inserted in this order.
        orders.sort_unstable_by_key(|o| (o.timestamp, o.id));
        EngineSnapshot {
            orders,
            next_order_id: self.next_order_id,
            trade_sequence: self.trade_sequence,
        }
    }

    /// Rebuild a fresh engine from a snapshot. Orders are inserted in the
    /// snapshot's canonical (timestamp, id) order via the normal resting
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

    /// 深度采样（检查是否需要发送深度快照）
    fn maybe_sample_depth(&mut self) {
        let now_ns = time_provider::monotonic_nanos();
        let cfg = self.market_data_config;

        // Initialize sampling timestamps on first call
        if !self.depth_sampling_initialized {
            self.depth_sampling_initialized = true;
            self.last_shallow_sample_ns = now_ns;
            if cfg.enable_depth_increments {
                self.last_depth50_sample_ns = now_ns;
                self.last_level2_sample_ns = now_ns;
            }

            // Trigger first sample immediately
            if let Some(ref mut sender) = self.depth_snapshot_sender {
                let mut event = DepthSnapshotEvent::new(now_ns, self.depth_snapshot_seq);
                let mut bids = [(0, 0); 20];
                let mut asks = [(0, 0); 20];
                let num_bids = self.buy_book.fill_top_levels(&mut bids);
                let num_asks = self.sell_book.fill_top_levels(&mut asks);
                for (i, (p, q)) in bids.iter().take(num_bids).enumerate() {
                    event.bids[i] = (*p as f64, *q as f64);
                    event.num_bids = (i + 1) as u8;
                }
                for (i, (p, q)) in asks.iter().take(num_asks).enumerate() {
                    event.asks[i] = (*p as f64, *q as f64);
                    event.num_asks = (i + 1) as u8;
                }
                let _ = sender.push(event);
                self.depth_snapshot_seq += 1;
            }
            if cfg.enable_depth_increments {
                let depth50_event = self.build_depth50_event(now_ns);
                if let Some(ref mut sender) = self.depth50_sender {
                    let _ = sender.push(depth50_event);
                    self.depth50_seq += 1;
                }
                let level2_event = self.build_level2_event(now_ns);
                if let Some(ref mut sender) = self.level2_sender {
                    let _ = sender.push(level2_event);
                    self.level2_seq += 1;
                }
            }
            return;
        }

        // BBO + Depth-20 快照
        let threshold = self
            .last_shallow_sample_ns
            .saturating_add(cfg.shallow_sample_interval_ns);
        if now_ns >= threshold {
            if let Some(ref mut sender) = self.depth_snapshot_sender {
                let mut event = DepthSnapshotEvent::new(now_ns, self.depth_snapshot_seq);

                let mut bids = [(0, 0); 20];
                let mut asks = [(0, 0); 20];
                let num_bids = self.buy_book.fill_top_levels(&mut bids);
                let num_asks = self.sell_book.fill_top_levels(&mut asks);

                for (i, (p, q)) in bids.iter().take(num_bids).enumerate() {
                    event.bids[i] = (*p as f64, *q as f64);
                    event.num_bids = (i + 1) as u8;
                }

                for (i, (p, q)) in asks.iter().take(num_asks).enumerate() {
                    event.asks[i] = (*p as f64, *q as f64);
                    event.num_asks = (i + 1) as u8;
                }

                let _ = sender.push(event);
                self.depth_snapshot_seq += 1;
            }
            self.last_shallow_sample_ns = now_ns;
        }

        // 增量模式（仅在启用时）
        if cfg.enable_depth_increments {
            // Depth-50（每50ms）
            if now_ns >= self.last_depth50_sample_ns + cfg.depth50_interval_ns {
                let event = self.build_depth50_event(now_ns);
                if let Some(ref mut sender) = self.depth50_sender {
                    let _ = sender.push(event);
                    self.depth50_seq += 1;
                }
                self.last_depth50_sample_ns = now_ns;
            }

            // Level2-400（每100ms）
            if now_ns >= self.last_level2_sample_ns + cfg.level2_interval_ns {
                let event = self.build_level2_event(now_ns);
                if let Some(ref mut sender) = self.level2_sender {
                    let _ = sender.push(event);
                    self.level2_seq += 1;
                }
                self.last_level2_sample_ns = now_ns;
            }
        }
    }

    /// 构建Depth-50快照事件
    #[inline]
    fn build_depth50_event(&self, now_ns: u64) -> Depth50SnapshotEvent {
        let mut event = Depth50SnapshotEvent::new(now_ns, self.depth50_seq);

        let mut bids = [(0, 0); 50];
        let mut asks = [(0, 0); 50];
        let num_bids = self.buy_book.fill_top_levels(&mut bids);
        let num_asks = self.sell_book.fill_top_levels(&mut asks);

        for (i, (p, q)) in bids.iter().take(num_bids).enumerate() {
            event.bids[i] = (*p as f64, *q as f64);
            event.num_bids = (i + 1) as u8;
        }

        for (i, (p, q)) in asks.iter().take(num_asks).enumerate() {
            event.asks[i] = (*p as f64, *q as f64);
            event.num_asks = (i + 1) as u8;
        }

        event
    }

    /// 构建Level2-400快照事件
    #[inline]
    fn build_level2_event(&self, now_ns: u64) -> Level2SnapshotEvent {
        let mut event = Level2SnapshotEvent::new(now_ns, self.level2_seq);

        let mut bids = [(0, 0); 400];
        let mut asks = [(0, 0); 400];
        let num_bids = self.buy_book.fill_top_levels(&mut bids);
        let num_asks = self.sell_book.fill_top_levels(&mut asks);

        for (i, (p, q)) in bids.iter().take(num_bids).enumerate() {
            event.bids[i] = (*p as f64, *q as f64);
            event.num_bids = (i + 1) as u16;
        }

        for (i, (p, q)) in asks.iter().take(num_asks).enumerate() {
            event.asks[i] = (*p as f64, *q as f64);
            event.num_asks = (i + 1) as u16;
        }

        event
    }

    // ===== Task 8: Place Order Methods =====

    /// 下单（热路径）
    #[inline]
    pub fn place_order(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        // 验证订单
        self.validate_order(&order)?;

        if self.orders.contains_key(&order.id) {
            return Err(MatchingEngineError::DuplicateOrderId(order.id));
        }

        self.affected_makers_buf.clear();

        // 处理市价单或限价单
        let result = if order.is_market {
            self.handle_market_order(order)?
        } else {
            // 处理限价单：按不同的委托类型
            match order.time_in_force {
                TimeInForce::PostOnly => self.handle_post_only(order)?,
                TimeInForce::FOK => self.handle_fok(order)?,
                TimeInForce::IOC => self.handle_ioc(order)?,
                TimeInForce::GTC => self.handle_gtc(order)?,
            }
        };

        self.maybe_sample_depth();
        Ok(result)
    }

    /// 批量下单（支持最多40笔订单，避免堆分配）
    #[inline]
    pub fn place_orders(
        &mut self,
        orders: SmallVec<[Order; 40]>,
    ) -> OrderResult<SmallVec<[PlaceOrderResult; 40]>> {
        let mut results = SmallVec::new();

        // 预分配订单ID并验证
        for i in 0..orders.len() {
            let order = &orders[i];
            self.validate_order(order)?;
            if self.orders.contains_key(&order.id) {
                return Err(MatchingEngineError::DuplicateOrderId(order.id));
            }
            if orders.iter().take(i).any(|prev| prev.id == order.id) {
                return Err(MatchingEngineError::DuplicateOrderId(order.id));
            }
        }

        // 批量处理订单，使用内部affected_makers缓冲区
        for order in orders.into_iter() {
            self.affected_makers_buf.clear();
            let result = if order.is_market {
                self.handle_market_order(order)?
            } else {
                match order.time_in_force {
                    TimeInForce::PostOnly => self.handle_post_only(order)?,
                    TimeInForce::FOK => self.handle_fok(order)?,
                    TimeInForce::IOC => self.handle_ioc(order)?,
                    TimeInForce::GTC => self.handle_gtc(order)?,
                }
            };
            results.push(result);
        }

        Ok(results)
    }

    /// 处理市价订单（不入盘，立即成交或拒绝）
    #[inline]
    fn handle_market_order(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        let filled_lots = self.match_order(order)?;

        let status = if filled_lots >= order.quantity_lots {
            OrderStatus::Filled
        } else if filled_lots > 0 {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Rejected
        };

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status,
            fills: self.fills_buf.clone(),
        })
    }

    /// 处理Post-Only订单
    #[inline]
    fn handle_post_only(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        // 检查是否会立即成交
        let opposite_book = match order.side {
            Side::Buy => &self.sell_book,
            Side::Sell => &self.buy_book,
        };

        if let Some(best) = opposite_book.best() {
            let would_match = match order.side {
                Side::Buy => order.price_ticks >= best.price_ticks,
                Side::Sell => order.price_ticks <= best.price_ticks,
            };

            if would_match {
                return Ok(PlaceOrderResult {
                    order_id: order.id,
                    filled_lots: 0,
                    status: OrderStatus::Rejected,
                    fills: SmallVec::new(),
                });
            }
        }

        // 加入订单簿
        self.add_to_book(order)?;
        self.publish_event(&MatchingEvent::OrderPlaced {
            order_id: order.id,
            side: order.side,
            price_ticks: order.price_ticks,
            quantity_lots: order.quantity_lots,
            timestamp: order.timestamp,
        });

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: 0,
            status: OrderStatus::Accepted,
            fills: SmallVec::new(),
        })
    }

    /// Read-only pre-check: can this order be fully filled at acceptable prices?
    /// Must be called before any state-mutating match_order to avoid FOK book corruption.
    fn can_fill_fok(&self, order: &Order) -> bool {
        let opposite_book = match order.side {
            Side::Buy => &self.sell_book,
            Side::Sell => &self.buy_book,
        };
        opposite_book.has_cumulative_quantity_until(
            order.quantity_lots,
            order.price_ticks,
            order.is_market,
            order.side == Side::Buy,
        )
    }

    /// 处理FOK订单
    #[inline]
    fn handle_fok(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        // Pre-check WITHOUT modifying any state. If not fully fillable, reject immediately.
        // This prevents the book corruption bug where makers were consumed before the
        // fillability check, leaving the book in an inconsistent state on rejection.
        if !self.can_fill_fok(&order) {
            return Ok(PlaceOrderResult {
                order_id: order.id,
                filled_lots: 0,
                status: OrderStatus::Rejected,
                fills: SmallVec::new(),
            });
        }

        // Now we know it's fully fillable — commit the fills.
        let filled_lots = self.match_order(order)?;
        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status: OrderStatus::Filled,
            fills: self.fills_buf.clone(),
        })
    }

    /// 处理IOC订单
    #[inline]
    fn handle_ioc(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        let filled_lots = self.match_order(order)?;

        let status = if filled_lots >= order.quantity_lots {
            OrderStatus::Filled
        } else if filled_lots > 0 {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Rejected
        };

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status,
            fills: self.fills_buf.clone(),
        })
    }

    /// 处理GTC订单
    #[inline]
    fn handle_gtc(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        let filled_lots = self.match_order(order)?;

        // 如果有剩余，加入订单簿
        if filled_lots < order.quantity_lots {
            let mut remaining_order = order;
            remaining_order.filled_lots = filled_lots;
            self.add_to_book(remaining_order)?;
        }

        let status = if filled_lots >= order.quantity_lots {
            OrderStatus::Filled
        } else if filled_lots > 0 {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Accepted
        };

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status,
            fills: self.fills_buf.clone(),
        })
    }

    /// 将订单加入订单簿
    pub fn add_to_book(&mut self, order: Order) -> OrderResult<()> {
        if self.orders.contains_key(&order.id) {
            return Err(MatchingEngineError::DuplicateOrderId(order.id));
        }

        // 从对象池获取Order（减少allocation）
        let pool_idx = self.pools.orders.acquire();

        // 初始化Order到池中
        if let Some(pooled_order) = self.pools.orders.get_mut(pool_idx) {
            *pooled_order = order;
        }

        let book = match order.side {
            Side::Buy => &mut self.buy_book,
            Side::Sell => &mut self.sell_book,
        };

        // 一次价格查找完成档位创建和 FIFO 入队。
        let list_node_idx =
            match book.add_order_at_level(order.price_ticks, order.id, order.remaining_lots()) {
                Ok(idx) => idx,
                Err(_) => {
                    self.pools.orders.release(pool_idx);
                    return Err(MatchingEngineError::NodePoolExhausted);
                }
            };

        // 储存池索引
        self.orders.insert(
            order.id,
            OrderLocation {
                order_pool_idx: pool_idx,
                list_node_idx,
            },
        );

        // Invalidate the best-price cache for this book side.  Without this,
        // a new order at a BETTER price (lower ask / higher bid) than the
        // currently cached value would be invisible to the next match_order
        // call: get_best_price_cached() would see the old cached price still
        // has orders and return it unchanged, skipping the cheaper order.
        match order.side {
            Side::Buy => self.buy_book.invalidate_best_price(),
            Side::Sell => self.sell_book.invalidate_best_price(),
        }

        Ok(())
    }

    /// 发布事件到Aeron
    #[inline(always)]
    fn publish_event(&self, _event: &MatchingEvent) {
        // 在当前实现中，我们不连接Aeron。
        // 在生产环境中，这里会将事件发送到Aeron。
    }

    // ===== Task 9: Match Order Logic =====

    /// 撮合订单（关键热路径，使用持久化缓存优化最优价格查询）
    #[inline]
    fn match_order(&mut self, order: Order) -> OrderResult<QuantityLots> {
        let mut filled: QuantityLots = 0;
        self.affected_makers_buf.clear();
        self.fills_buf.clear();

        // 使用本地变量而非大结构体字段(缓存友好)
        let mut trade_indices: SmallVec<[usize; 64]> = SmallVec::new();
        // Only build TradeEvents when a consumer is wired up. The engine works in
        // integer tick/lot space and has no SymbolRules reference, so price/quantity
        // here would be raw integers (e.g. 7_589_360) not actual values (75893.60).
        let has_trade_sender = self.trade_event_sender.is_some();
        let mut trade_events: SmallVec<[TradeEvent; 128]> = SmallVec::new();

        // 外层循环：获取最优对手价
        loop {
            if filled >= order.quantity_lots {
                break;
            }

            // 获取缓存的最优价格（如果无效则自动查询下一个最优价）
            let best_price = {
                let opposite_book = match order.side {
                    Side::Buy => &mut self.sell_book,
                    Side::Sell => &mut self.buy_book,
                };

                match opposite_book.get_best_price() {
                    Some(price) => {
                        // 验证价格级别存在且检查价格是否匹配
                        if opposite_book.get_node_at_price(price).is_some() {
                            // 市价单直接吃穿所有价位，限价单检查价格匹配
                            let price_matches = order.is_market
                                || match order.side {
                                    Side::Buy => order.price_ticks >= price,
                                    Side::Sell => order.price_ticks <= price,
                                };

                            if !price_matches {
                                break;
                            }

                            Some(price)
                        } else {
                            None
                        }
                    }
                    None => None,
                }
            };

            let best_price = match best_price {
                Some(p) => p,
                None => break,
            };

            // 内层循环：在同一价格级别内批量成交，减少 best_with_orders() 调用
            loop {
                if filled >= order.quantity_lots {
                    break;
                }

                // 从对手订单簿获取最优价格级别的第一个订单ID
                let (counter_list_node_idx, counter_order_id) = {
                    let opposite_book = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };

                    match opposite_book.get_node_mut(best_price) {
                        Some(node) => {
                            if let Some(node_idx) = node.orders.front() {
                                let list_pool = opposite_book.get_list_pool();
                                if let Some(list_node) = list_pool.get(node_idx) {
                                    (node_idx, list_node.order_id)
                                } else {
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                        None => break,
                    }
                };

                let counter_order = match self.orders.get(&counter_order_id) {
                    Some(&location) => {
                        match self.pools.orders.get(location.order_pool_idx) {
                            Some(o) => *o,
                            None => {
                                // Pool slot invalid: stale entry. Clean up and try next.
                                let opp = match order.side {
                                    Side::Buy => &mut self.sell_book,
                                    Side::Sell => &mut self.buy_book,
                                };
                                let _ = opp.remove_order_and_empty_level(
                                    best_price,
                                    counter_order_id,
                                    counter_list_node_idx,
                                );
                                self.orders.remove(&counter_order_id);
                                continue;
                            }
                        }
                    }
                    None => {
                        // ID in price-level list but not in self.orders (zombie from failed cancel).
                        // Remove the stale list entry and continue to the next order.
                        let opp = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };
                        let _ = opp.remove_order_and_empty_level(
                            best_price,
                            counter_order_id,
                            counter_list_node_idx,
                        );
                        continue;
                    }
                };

                // 计算成交数量
                let order_remaining = order.quantity_lots - filled;
                let counter_remaining = counter_order.remaining_lots();

                // Defensive guard: remaining_lots() is pure integer arithmetic
                // (quantity_lots - filled_lots), so this can only trip if a bug
                // elsewhere left filled_lots >= quantity_lots while the order is
                // still resting in the book. Remove the inconsistent entry
                // rather than matching against a zero/negative quantity.
                if counter_remaining <= 0 {
                    let opp = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };
                    let _ = opp.remove_order_and_empty_level(
                        best_price,
                        counter_order_id,
                        counter_list_node_idx,
                    );
                    if let Some(location) = self.orders.remove(&counter_order_id) {
                        self.pools.orders.release(location.order_pool_idx);
                    }
                    continue;
                }

                let trade_lots = order_remaining.min(counter_remaining);

                // 收集被修改的 maker ID 及成交明细
                self.affected_makers_buf.push(counter_order_id);
                self.fills_buf
                    .push((counter_order_id, best_price, trade_lots));

                // 更新订单状态
                {
                    if let Some(location) = self.orders.get(&order.id) {
                        if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                            o.filled_lots += trade_lots;
                        }
                    }
                    if let Some(location) = self.orders.get(&counter_order_id) {
                        if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                            o.filled_lots += trade_lots;
                        }
                    }
                }
                {
                    let opposite_book = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };
                    let _ = opposite_book.reduce_order_quantity_at_level(
                        best_price,
                        counter_order_id,
                        counter_list_node_idx,
                        trade_lots,
                    );
                }

                filled += trade_lots;

                // 从对象池获取Trade（减少allocation churn）
                let trade_idx = self.pools.trades.acquire();

                // 初始化Trade内容
                {
                    if let Some(trade) = self.pools.trades.get_mut(trade_idx) {
                        trade.taker_id = order.id;
                        trade.maker_id = counter_order_id;
                        trade.price_ticks = best_price;
                        trade.quantity_lots = trade_lots;
                    }
                }

                // 存储Trade索引
                trade_indices.push(trade_idx);

                self.publish_event(&MatchingEvent::Trade {
                    taker_order_id: order.id,
                    maker_order_id: counter_order_id,
                    price_ticks: best_price,
                    quantity_lots: trade_lots,
                    timestamp: order.timestamp,
                });

                self.trade_sequence += 1;
                if has_trade_sender {
                    trade_events.push(TradeEvent::new(
                        self.trade_sequence,
                        order.id,
                        counter_order_id,
                        order.timestamp,
                        best_price as f64, // raw ticks — caller must convert via SymbolRules
                        trade_lots as f64, // raw lots — caller must convert via SymbolRules
                        order.side,
                        order.id,
                        counter_order_id,
                    ));
                }

                // 检查对手订单是否完全成交
                if let Some(&location) = self.orders.get(&counter_order_id) {
                    if let Some(counter) = self.pools.orders.get(location.order_pool_idx) {
                        if counter.is_filled() {
                            let opposite_book = match order.side {
                                Side::Buy => &mut self.sell_book,
                                Side::Sell => &mut self.buy_book,
                            };
                            let _ = opposite_book.remove_order_and_empty_level(
                                best_price,
                                counter_order_id,
                                location.list_node_idx,
                            );
                            // 从orders HashMap中移除并释放池索引
                            if let Some(location) = self.orders.remove(&counter_order_id) {
                                self.pools.orders.release(location.order_pool_idx);
                            }
                        }
                    }
                }
            }

            // 内层循环退出后，下次调用get_best_price()会自动检测缓存的价格级别是否仍有订单
        }

        // 撮合完成后，批量发送所有交易事件到ring buffer
        if let Some(ref mut sender) = self.trade_event_sender {
            for trade_event in trade_events.iter() {
                let _ = sender.push(*trade_event);
            }
        }

        // 释放Trade对象回池
        for trade_idx in trade_indices.iter() {
            self.pools.trades.release(*trade_idx);
        }

        Ok(filled)
    }

    /// 批量撮合多个订单（最多40个），共享TradeEvent批处理以提升性能
    /// 所有订单的TradeEvent被收集到一个batch中，最后一次性发送
    #[inline]
    pub fn match_orders_batch(
        &mut self,
        orders: SmallVec<[Order; 40]>,
    ) -> OrderResult<SmallVec<[(QuantityLots, Vec<Trade>); 40]>> {
        let mut results: SmallVec<[(QuantityLots, Vec<Trade>); 40]> = SmallVec::new();
        let has_trade_sender = self.trade_event_sender.is_some();
        let mut all_trade_events: SmallVec<[TradeEvent; 256]> = SmallVec::new();

        // 处理每个订单，收集所有TradeEvent到共享的batch中
        for order in orders.into_iter() {
            let (mut filled, mut trade_indices): (QuantityLots, SmallVec<[usize; 64]>) =
                (0, SmallVec::new());

            // 外层循环：获取最优对手价
            loop {
                if filled >= order.quantity_lots {
                    break;
                }

                // 获取最优价格
                let best_price = {
                    let opposite_book = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };

                    match opposite_book.get_best_price() {
                        Some(price) => {
                            if opposite_book.get_node_at_price(price).is_some() {
                                let price_matches = order.is_market
                                    || match order.side {
                                        Side::Buy => order.price_ticks >= price,
                                        Side::Sell => order.price_ticks <= price,
                                    };
                                if !price_matches {
                                    break;
                                }
                                Some(price)
                            } else {
                                None
                            }
                        }
                        None => None,
                    }
                };

                let best_price = match best_price {
                    Some(p) => p,
                    None => break,
                };

                // 内层循环：在同一价格级别内成交
                loop {
                    if filled >= order.quantity_lots {
                        break;
                    }

                    let (counter_list_node_idx, counter_order_id) = {
                        let opposite_book = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };

                        match opposite_book.get_node_mut(best_price) {
                            Some(node) => {
                                if let Some(node_idx) = node.orders.front() {
                                    let list_pool = opposite_book.get_list_pool();
                                    if let Some(list_node) = list_pool.get(node_idx) {
                                        (node_idx, list_node.order_id)
                                    } else {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                            None => break,
                        }
                    };

                    let counter_order = match self.orders.get(&counter_order_id) {
                        Some(&location) => match self.pools.orders.get(location.order_pool_idx) {
                            Some(o) => *o,
                            None => {
                                let opp = match order.side {
                                    Side::Buy => &mut self.sell_book,
                                    Side::Sell => &mut self.buy_book,
                                };
                                let _ = opp.remove_order_and_empty_level(
                                    best_price,
                                    counter_order_id,
                                    counter_list_node_idx,
                                );
                                self.orders.remove(&counter_order_id);
                                continue;
                            }
                        },
                        None => {
                            let opp = match order.side {
                                Side::Buy => &mut self.sell_book,
                                Side::Sell => &mut self.buy_book,
                            };
                            let _ = opp.remove_order_and_empty_level(
                                best_price,
                                counter_order_id,
                                counter_list_node_idx,
                            );
                            continue;
                        }
                    };

                    let order_remaining = order.quantity_lots - filled;
                    let counter_remaining = counter_order.remaining_lots();

                    if counter_remaining <= 0 {
                        let opp = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };
                        let _ = opp.remove_order_and_empty_level(
                            best_price,
                            counter_order_id,
                            counter_list_node_idx,
                        );
                        if let Some(location) = self.orders.remove(&counter_order_id) {
                            self.pools.orders.release(location.order_pool_idx);
                        }
                        continue;
                    }

                    let trade_lots = order_remaining.min(counter_remaining);

                    // 更新订单状态
                    {
                        if let Some(location) = self.orders.get(&order.id) {
                            if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                                o.filled_lots += trade_lots;
                            }
                        }
                        if let Some(location) = self.orders.get(&counter_order_id) {
                            if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                                o.filled_lots += trade_lots;
                            }
                        }
                    }
                    {
                        let opposite_book = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };
                        let _ = opposite_book.reduce_order_quantity_at_level(
                            best_price,
                            counter_order_id,
                            counter_list_node_idx,
                            trade_lots,
                        );
                    }

                    filled += trade_lots;

                    let trade_idx = self.pools.trades.acquire();

                    {
                        if let Some(trade) = self.pools.trades.get_mut(trade_idx) {
                            trade.taker_id = order.id;
                            trade.maker_id = counter_order_id;
                            trade.price_ticks = best_price;
                            trade.quantity_lots = trade_lots;
                        }
                    }

                    trade_indices.push(trade_idx);

                    self.trade_sequence += 1;
                    if has_trade_sender {
                        all_trade_events.push(TradeEvent::new(
                            self.trade_sequence,
                            order.id,
                            counter_order_id,
                            order.timestamp,
                            best_price as f64, // raw ticks — caller must convert via SymbolRules
                            trade_lots as f64, // raw lots — caller must convert via SymbolRules
                            order.side,
                            order.id,
                            counter_order_id,
                        ));
                    }

                    if let Some(&location) = self.orders.get(&counter_order_id) {
                        if let Some(counter) = self.pools.orders.get(location.order_pool_idx) {
                            if counter.is_filled() {
                                let opposite_book = match order.side {
                                    Side::Buy => &mut self.sell_book,
                                    Side::Sell => &mut self.buy_book,
                                };
                                let _ = opposite_book.remove_order_and_empty_level(
                                    best_price,
                                    counter_order_id,
                                    location.list_node_idx,
                                );
                                // 从orders HashMap中移除并释放池索引
                                if let Some(location) = self.orders.remove(&counter_order_id) {
                                    self.pools.orders.release(location.order_pool_idx);
                                }
                            }
                        }
                    }
                }
            }

            // 构造该订单的trade结果
            let mut result_trades = Vec::with_capacity(trade_indices.len());
            for trade_idx in trade_indices.iter() {
                if let Some(trade) = self.pools.trades.get(*trade_idx) {
                    result_trades.push(*trade);
                }
                self.pools.trades.release(*trade_idx);
            }

            // 关键：如果有剩余，加入订单簿（允许批次内后续订单与其匹配）
            if filled < order.quantity_lots {
                let mut remaining_order = order;
                remaining_order.filled_lots = filled;

                // Acquire and initialize the order slot before linking the order
                // into its price-level list.
                let pool_idx = self.pools.orders.acquire();

                if let Some(o) = self.pools.orders.get_mut(pool_idx) {
                    *o = remaining_order;
                }

                let book = match remaining_order.side {
                    Side::Buy => &mut self.buy_book,
                    Side::Sell => &mut self.sell_book,
                };

                let list_node_idx = match book.add_order_at_level(
                    remaining_order.price_ticks,
                    remaining_order.id,
                    remaining_order.quantity_lots - remaining_order.filled_lots,
                ) {
                    Ok(idx) => idx,
                    Err(_) => {
                        self.pools.orders.release(pool_idx);
                        return Err(MatchingEngineError::NodePoolExhausted);
                    }
                };

                self.orders.insert(
                    remaining_order.id,
                    OrderLocation {
                        order_pool_idx: pool_idx,
                        list_node_idx,
                    },
                );
            }

            results.push((filled, result_trades));
        }

        // 所有订单处理完毕，批量发送所有TradeEvent到ring buffer
        if let Some(ref mut sender) = self.trade_event_sender {
            let num_events = all_trade_events.len();

            // 优先使用write_chunk()批量写入
            let should_fallback = if let Ok(mut chunk) = sender.write_chunk(num_events) {
                // 批量写入所有events到ring buffer
                let (s1, s2) = chunk.as_mut_slices();
                let mut idx = 0;

                // 写入第一段
                for slot in s1.iter_mut() {
                    if idx < num_events {
                        *slot = all_trade_events[idx];
                        idx += 1;
                    }
                }

                // 写入第二段（环形缓冲区的环绕部分）
                for slot in s2.iter_mut() {
                    if idx < num_events {
                        *slot = all_trade_events[idx];
                        idx += 1;
                    }
                }
                chunk.commit(num_events); // 提交所有写入的slots
                false
            } else {
                true
            };

            // 如果批量写入失败，逐个push
            if should_fallback {
                for event in all_trade_events.iter() {
                    let _ = sender.push(*event);
                }
            }
        }

        self.maybe_sample_depth();
        Ok(results)
    }

    // ===== Task 10: Cancel Order =====

    /// 撤销订单（热路径 - 使用List实现，真正删除）
    #[inline]
    pub fn cancel_order(&mut self, order_id: u64) -> OrderResult<CancelOrderResult> {
        self.cancel_order_inner(order_id, true)
    }

    #[inline]
    fn cancel_order_inner(
        &mut self,
        order_id: u64,
        sample_depth: bool,
    ) -> OrderResult<CancelOrderResult> {
        // 查询订单池索引
        let location = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(MatchingEngineError::OrderNotFound)?;

        // 从池中读取订单
        let order = self
            .pools
            .orders
            .get(location.order_pool_idx)
            .copied()
            .ok_or(MatchingEngineError::OrderNotFound)?;

        // 检查是否已成交
        if order.is_filled() {
            return Err(MatchingEngineError::AlreadyFilled);
        }

        // 获取剩余数量和时间戳
        let remaining = order.remaining_lots();
        let timestamp = order.timestamp;

        // 从订单簿中真正移除订单
        self.remove_from_book(order_id)?;

        // 从orders HashMap中移除并release到池
        if let Some(location) = self.orders.remove(&order_id) {
            self.pools.orders.release(location.order_pool_idx);
        }

        // 发布撤单事件
        self.publish_event(&MatchingEvent::OrderCancelled {
            order_id,
            timestamp,
        });

        if sample_depth {
            self.maybe_sample_depth();
        }
        Ok(CancelOrderResult {
            order_id,
            cancelled_quantity: remaining,
        })
    }

    /// Cancel multiple orders in one pass. Returns (order_id, cancelled_lots) for each
    /// successfully cancelled order; silently skips orders not found or already filled.
    pub fn cancel_orders_batch(
        &mut self,
        order_ids: &[u64],
    ) -> smallvec::SmallVec<[(u64, QuantityLots); 64]> {
        let mut results = smallvec::SmallVec::new();
        for &id in order_ids {
            if let Ok(r) = self.cancel_order_inner(id, false) {
                results.push((id, r.cancelled_quantity));
            }
        }
        if !results.is_empty() {
            self.maybe_sample_depth();
        }
        results
    }

    /// 从订单簿移除未成交订单（取消订单时调用）
    fn remove_from_book(&mut self, order_id: u64) -> OrderResult<()> {
        let location = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(MatchingEngineError::OrderNotFound)?;

        let order = self
            .pools
            .orders
            .get(location.order_pool_idx)
            .copied()
            .ok_or(MatchingEngineError::OrderNotFound)?;

        let book = match order.side {
            Side::Buy => &mut self.buy_book,
            Side::Sell => &mut self.sell_book,
        };

        book.remove_order_and_empty_level(order.price_ticks, order_id, location.list_node_idx)
            .map_err(|_| MatchingEngineError::OrderNotFound)?;

        Ok(())
    }

    /// 生成市场深度快照
    pub fn generate_depth_snapshot(&self) -> crate::snapshot::DepthSnapshot {
        let timestamp = time_provider::wall_clock_nanos();

        let mut snapshot = crate::snapshot::DepthSnapshot::new(timestamp, self.snapshot_sequence);

        // 添加买盘价格档位（最多20档）- 降序排列
        let buy_levels = self.buy_book.get_top_levels(20);
        for (price, _) in buy_levels {
            // 计算该价格档位的总剩余数量
            let mut total_remaining: QuantityLots = 0;
            if let Some(node) = self.buy_book.get_node_at_price(price) {
                // 遍历链表中的订单
                let mut node_idx_opt = node.orders.front();
                let list_pool = &self.buy_book.list_pool;
                while let Some(node_idx) = node_idx_opt {
                    if let Some(list_node) = list_pool.get(node_idx) {
                        if let Some(location) = self.orders.get(&list_node.order_id) {
                            if let Some(order) = self.pools.orders.get(location.order_pool_idx) {
                                total_remaining += order.remaining_lots();
                            }
                        }
                        node_idx_opt = list_node.next;
                    } else {
                        break;
                    }
                }
            }

            if total_remaining > 0 {
                snapshot.add_bid(price as f64, total_remaining as f64).ok();
            }
        }

        // 添加卖盘价格档位（最多20档）- 升序排列
        let sell_levels = self.sell_book.get_top_levels(20);
        for (price, _) in sell_levels {
            // 计算该价格档位的总剩余数量
            let mut total_remaining: QuantityLots = 0;
            if let Some(node) = self.sell_book.get_node_at_price(price) {
                // 遍历链表中的订单
                let mut node_idx_opt = node.orders.front();
                let list_pool = &self.sell_book.list_pool;
                while let Some(node_idx) = node_idx_opt {
                    if let Some(list_node) = list_pool.get(node_idx) {
                        if let Some(location) = self.orders.get(&list_node.order_id) {
                            if let Some(order) = self.pools.orders.get(location.order_pool_idx) {
                                total_remaining += order.remaining_lots();
                            }
                        }
                        node_idx_opt = list_node.next;
                    } else {
                        break;
                    }
                }
            }

            if total_remaining > 0 {
                snapshot.add_ask(price as f64, total_remaining as f64).ok();
            }
        }

        snapshot
    }

    /// 发布快照到Aeron
    pub fn publish_depth_snapshot(&mut self) -> OrderResult<()> {
        let _snapshot = self.generate_depth_snapshot();

        // 在当前实现中，快照已生成但未发送到Aeron
        // 完整实现需要配置Aeron publisher

        self.snapshot_sequence += 1;
        Ok(())
    }

    /// 定时发布快照（在定时器中调用）
    pub fn tick_snapshot(&mut self, _interval_ns: u64) -> OrderResult<()> {
        // 简化实现：每次调用都尝试发布一次快照
        self.publish_depth_snapshot()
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
    /// Individual fills produced by this order: (maker_order_id, fill_price, fill_qty).
    pub fills: SmallVec<[(u64, PriceTicks, QuantityLots); 16]>,
}

/// 订单状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderStatus {
    Accepted,
    PartiallyFilled,
    Filled,
    Rejected,
    Cancelled,
}

/// 成交记录

/// 撤单结果
#[derive(Debug, Clone)]
pub struct CancelOrderResult {
    pub order_id: u64,
    pub cancelled_quantity: QuantityLots,
}

#[cfg(test)]
mod tests;
