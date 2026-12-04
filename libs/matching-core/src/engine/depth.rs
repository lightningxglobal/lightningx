use super::*;

impl MatchingEngine {
    /// 深度采样（检查是否需要发送深度快照）
    pub(super) fn maybe_sample_depth(&mut self) {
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
    pub(super) fn build_depth50_event(&self, now_ns: u64) -> Depth50SnapshotEvent {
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
    pub(super) fn build_level2_event(&self, now_ns: u64) -> Level2SnapshotEvent {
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
