use super::*;

impl MatchingEngine {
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
        let first_trade_id = self.trade_sequence + 1;

        // 处理市价单或限价单
        let mut result = if order.is_market {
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

        result.set_first_trade_id(first_trade_id);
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
            let first_trade_id = self.trade_sequence + 1;
            let mut result = if order.is_market {
                self.handle_market_order(order)?
            } else {
                match order.time_in_force {
                    TimeInForce::PostOnly => self.handle_post_only(order)?,
                    TimeInForce::FOK => self.handle_fok(order)?,
                    TimeInForce::IOC => self.handle_ioc(order)?,
                    TimeInForce::GTC => self.handle_gtc(order)?,
                }
            };
            result.set_first_trade_id(first_trade_id);
            results.push(result);
        }

        Ok(results)
    }

    /// 处理市价订单（不入盘，立即成交或拒绝）
    #[inline]
    pub(super) fn handle_market_order(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        let filled_lots = self.match_order(order)?;
        let (status, reason) = ioc_outcome(filled_lots, order.quantity_lots);

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status,
            reason,
            fills: self.fills_buf.clone(),
            first_trade_id: 0,
        })
    }

    /// 处理Post-Only订单
    #[inline]
    pub(super) fn handle_post_only(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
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
                    status: OrderStatus::Canceled,
                    reason: Some(OrderReason::PostOnlyWouldTake),
                    fills: SmallVec::new(),
                    first_trade_id: 0,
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
            status: OrderStatus::Open,
            reason: None,
            fills: SmallVec::new(),
            first_trade_id: 0,
        })
    }

    /// Read-only pre-check: can this order be fully filled at acceptable prices?
    /// Must be called before any state-mutating match_order to avoid FOK book corruption.
    pub(super) fn can_fill_fok(&self, order: &Order) -> bool {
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
    pub(super) fn handle_fok(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        // Pre-check WITHOUT modifying any state. If not fully fillable, reject immediately.
        // This prevents the book corruption bug where makers were consumed before the
        // fillability check, leaving the book in an inconsistent state on rejection.
        if !self.can_fill_fok(&order) {
            return Ok(PlaceOrderResult {
                order_id: order.id,
                filled_lots: 0,
                status: OrderStatus::Canceled,
                reason: Some(OrderReason::FokNotFilled),
                fills: SmallVec::new(),
                first_trade_id: 0,
            });
        }

        // Now we know it's fully fillable — commit the fills.
        let filled_lots = self.match_order(order)?;
        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status: OrderStatus::Filled,
            reason: None,
            fills: self.fills_buf.clone(),
            first_trade_id: 0,
        })
    }

    /// 处理IOC订单
    #[inline]
    pub(super) fn handle_ioc(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
        let filled_lots = self.match_order(order)?;
        let (status, reason) = ioc_outcome(filled_lots, order.quantity_lots);

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status,
            reason,
            fills: self.fills_buf.clone(),
            first_trade_id: 0,
        })
    }

    /// 处理GTC订单
    #[inline]
    pub(super) fn handle_gtc(&mut self, order: Order) -> OrderResult<PlaceOrderResult> {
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
            OrderStatus::Open
        };

        Ok(PlaceOrderResult {
            order_id: order.id,
            filled_lots: filled_lots,
            status,
            reason: None,
            fills: self.fills_buf.clone(),
            first_trade_id: 0,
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
    pub(super) fn publish_event(&self, _event: &MatchingEvent) {
        // 在当前实现中，我们不连接Aeron。
        // 在生产环境中，这里会将事件发送到Aeron。
    }
}

/// Outcome of an order that never rests (IOC or market): fully filled, or
/// canceled with whatever it filled and the remainder dropped.
#[inline(always)]
fn ioc_outcome(
    filled_lots: QuantityLots,
    quantity_lots: QuantityLots,
) -> (OrderStatus, Option<OrderReason>) {
    if filled_lots >= quantity_lots {
        (OrderStatus::Filled, None)
    } else {
        (OrderStatus::Canceled, Some(OrderReason::IocRemainder))
    }
}
