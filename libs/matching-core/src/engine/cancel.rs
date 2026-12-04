use super::*;

impl MatchingEngine {
    // ===== Task 10: Cancel Order =====

    /// 撤销订单（热路径 - 使用List实现，真正删除）
    #[inline]
    pub fn cancel_order(&mut self, order_id: u64) -> OrderResult<CancelOrderResult> {
        self.cancel_order_inner(order_id, true)
    }

    #[inline]
    pub(super) fn cancel_order_inner(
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
    pub(super) fn remove_from_book(&mut self, order_id: u64) -> OrderResult<()> {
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
}
