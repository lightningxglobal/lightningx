use super::*;

impl MarketDataEngine {
    /// 根据交易事件更新BBO状态
    ///
    /// 基于交易方向更新最优买卖价格和数量：
    /// - 买方成交（taker is buyer）：最低卖价可能下降
    /// - 卖方成交（taker is seller）：最高买价可能上升
    ///
    /// # 参数
    /// - `event`: 交易事件
    ///
    /// # 返回
    /// 如果BBO状态发生变化返回true，否则返回false
    #[inline]
    pub(super) fn update_bbo_from_trade(&mut self, event: TradeEvent) -> bool {
        let mut changed = false;

        match event.side {
            Side::Buy => {
                // 买方成交（taker is buyer）：卖方流动性被消耗
                // 成交价格成为可能的最低卖价（ask）
                if self.bbo_snapshot.best_ask_price == 0.0 {
                    // 初始状态：设置初始ask价格和数量
                    self.bbo_snapshot.best_ask_price = event.price;
                    self.bbo_snapshot.best_ask_qty = event.quantity;
                    changed = true;
                } else if event.price < self.bbo_snapshot.best_ask_price {
                    // Ask价格下降（ask improved）
                    self.bbo_snapshot.best_ask_price = event.price;
                    self.bbo_snapshot.best_ask_qty = event.quantity;
                    changed = true;
                } else if event.price == self.bbo_snapshot.best_ask_price {
                    // Ask价格相同：成交数量消耗了该档的流动性
                    self.bbo_snapshot.best_ask_qty -= event.quantity;
                    if self.bbo_snapshot.best_ask_qty < 0.0 {
                        self.bbo_snapshot.best_ask_qty = 0.0;
                    }
                    changed = true;
                }
            }
            Side::Sell => {
                // 卖方成交（taker is seller）：买方流动性被消耗
                // 成交价格成为可能的最高买价（bid）
                if self.bbo_snapshot.best_bid_price == 0.0 {
                    // 初始状态：设置初始bid价格和数量
                    self.bbo_snapshot.best_bid_price = event.price;
                    self.bbo_snapshot.best_bid_qty = event.quantity;
                    changed = true;
                } else if event.price > self.bbo_snapshot.best_bid_price {
                    // Bid价格上升（bid improved）
                    self.bbo_snapshot.best_bid_price = event.price;
                    self.bbo_snapshot.best_bid_qty = event.quantity;
                    changed = true;
                } else if event.price == self.bbo_snapshot.best_bid_price {
                    // Bid价格相同：成交数量消耗了该档的流动性
                    self.bbo_snapshot.best_bid_qty -= event.quantity;
                    if self.bbo_snapshot.best_bid_qty < 0.0 {
                        self.bbo_snapshot.best_bid_qty = 0.0;
                    }
                    changed = true;
                }
            }
        }

        changed
    }

    /// 生成BBO快照
    ///
    /// 基于当前的BBO状态创建快照，包括时间戳、序列号和档位数。
    /// 此方法应在每次交易事件后调用以生成最新的快照。
    ///
    /// # 返回
    /// 当前状态的BBOSnapshot
    #[allow(dead_code)]
    #[inline]
    pub(super) fn generate_bbo_snapshot(&self) -> BBOSnapshot {
        BBOSnapshot {
            timestamp: self.bbo_snapshot.timestamp,
            sequence: self.bbo_snapshot.sequence,
            best_bid_price: self.bbo_snapshot.best_bid_price,
            best_bid_qty: self.bbo_snapshot.best_bid_qty,
            best_ask_price: self.bbo_snapshot.best_ask_price,
            best_ask_qty: self.bbo_snapshot.best_ask_qty,
            bid_level_count: self.bbo_snapshot.bid_level_count,
            ask_level_count: self.bbo_snapshot.ask_level_count,
            _padding: [0; 12],
        }
    }

    /// 从交易事件更新Level2深度档位
    ///
    /// 基于交易事件的价格和数量，更新维护的Level2档位列表。
    /// 对于每笔交易：
    /// - 如果是买方成交：找到对应卖价档位并减少数量
    /// - 如果是卖方成交：找到对应买价档位并减少数量
    /// - 如果该档位数量降至0，则从列表中移除
    /// - 保持买档（降序）和卖档（升序）的排序
    ///
    /// # 参数
    /// - `event`: 交易事件
    ///
    /// # 返回
    /// 如果Level2状态发生变化返回true，否则返回false
    #[inline]
    pub(super) fn update_level2_from_trade(&mut self, event: TradeEvent) -> bool {
        let mut changed = false;

        match event.side {
            Side::Buy => {
                // 买方成交：更新卖方档位
                // 在asks中查找event.price的档位
                for i in 0..self.level2_snapshot.num_asks as usize {
                    if (self.level2_snapshot.asks[i].price - event.price).abs() < 1e-10 {
                        // 找到相同价格的档位，减少数量
                        self.level2_snapshot.asks[i].quantity -= event.quantity;
                        if self.level2_snapshot.asks[i].quantity < 1e-10 {
                            // 数量降至0，从列表中移除
                            for j in i..self.level2_snapshot.num_asks as usize - 1 {
                                self.level2_snapshot.asks[j] = self.level2_snapshot.asks[j + 1];
                            }
                            // 清除最后一个元素
                            self.level2_snapshot.asks[self.level2_snapshot.num_asks as usize - 1] =
                                PriceLevel::default();
                            self.level2_snapshot.num_asks -= 1;
                        }
                        changed = true;
                        break;
                    }
                }

                // 如果在现有档位中没有找到该价格，则添加为新档位
                if !changed && self.level2_snapshot.num_asks < 10 {
                    // 在保持升序的情况下，找到插入位置
                    let mut insert_pos = self.level2_snapshot.num_asks as usize;
                    for i in 0..self.level2_snapshot.num_asks as usize {
                        if event.price < self.level2_snapshot.asks[i].price {
                            insert_pos = i;
                            break;
                        }
                    }

                    // 向后移动元素
                    for i in (insert_pos..self.level2_snapshot.num_asks as usize).rev() {
                        self.level2_snapshot.asks[i + 1] = self.level2_snapshot.asks[i];
                    }

                    // 插入新档位
                    self.level2_snapshot.asks[insert_pos] =
                        PriceLevel::new(event.price, event.quantity);
                    self.level2_snapshot.num_asks += 1;
                    changed = true;
                }
            }
            Side::Sell => {
                // 卖方成交：更新买方档位
                // 在bids中查找event.price的档位
                for i in 0..self.level2_snapshot.num_bids as usize {
                    if (self.level2_snapshot.bids[i].price - event.price).abs() < 1e-10 {
                        // 找到相同价格的档位，减少数量
                        self.level2_snapshot.bids[i].quantity -= event.quantity;
                        if self.level2_snapshot.bids[i].quantity < 1e-10 {
                            // 数量降至0，从列表中移除
                            for j in i..self.level2_snapshot.num_bids as usize - 1 {
                                self.level2_snapshot.bids[j] = self.level2_snapshot.bids[j + 1];
                            }
                            // 清除最后一个元素
                            self.level2_snapshot.bids[self.level2_snapshot.num_bids as usize - 1] =
                                PriceLevel::default();
                            self.level2_snapshot.num_bids -= 1;
                        }
                        changed = true;
                        break;
                    }
                }

                // 如果在现有档位中没有找到该价格，则添加为新档位
                if !changed && self.level2_snapshot.num_bids < 10 {
                    // 在保持降序的情况下，找到插入位置
                    let mut insert_pos = self.level2_snapshot.num_bids as usize;
                    for i in 0..self.level2_snapshot.num_bids as usize {
                        if event.price > self.level2_snapshot.bids[i].price {
                            insert_pos = i;
                            break;
                        }
                    }

                    // 向后移动元素
                    for i in (insert_pos..self.level2_snapshot.num_bids as usize).rev() {
                        self.level2_snapshot.bids[i + 1] = self.level2_snapshot.bids[i];
                    }

                    // 插入新档位
                    self.level2_snapshot.bids[insert_pos] =
                        PriceLevel::new(event.price, event.quantity);
                    self.level2_snapshot.num_bids += 1;
                    changed = true;
                }
            }
        }

        changed
    }

    /// 生成Level2快照
    ///
    /// 基于当前的Level2状态创建快照副本。
    /// 此方法应在每次Level2更新后调用以生成最新的快照。
    ///
    /// # 返回
    /// 当前状态的Level2Snapshot副本
    #[allow(dead_code)]
    #[inline]
    pub(super) fn generate_level2_snapshot(&self) -> Level2Snapshot {
        Level2Snapshot {
            timestamp: self.level2_snapshot.timestamp,
            sequence: self.level2_snapshot.sequence,
            bids: self.level2_snapshot.bids,
            asks: self.level2_snapshot.asks,
            num_bids: self.level2_snapshot.num_bids,
            num_asks: self.level2_snapshot.num_asks,
            _padding: [0; 12],
        }
    }

    /// 消费交易事件，更新所有内部状态
    ///
    /// 此方法在接收到TradeEvent时被调用，用于：
    /// 1. 更新BBO（最优买卖价）
    /// 2. 更新Level2深度
    /// 3. 更新聚合成交数据
    /// 4. 更新24小时统计
    ///
    /// # 参数
    /// - `event`: 交易事件
    ///
    /// # 返回
    /// 如果所有更新成功返回true，否则返回false
    pub fn consume_trade_event(&mut self, event: TradeEvent) -> bool {
        // 更新时间戳和序列号
        self.bbo_snapshot.timestamp = event.timestamp;
        self.bbo_snapshot.sequence = event.sequence;
        self.level2_snapshot.timestamp = event.timestamp;
        self.level2_snapshot.sequence = event.sequence;
        self.statistics_24h.timestamp = event.timestamp;

        // 更新24小时统计数据中的BBO信息
        if event.side == Side::Buy {
            // 买方成交意味着卖方流动性被消耗
            self.statistics_24h.ask_price = event.price;
            // 卖方数量信息可从后续的BBO更新获取
        } else {
            // 卖方成交意味着买方流动性被消耗
            self.statistics_24h.bid_price = event.price;
            // 买方数量信息可从后续的BBO更新获取
        }

        // 更新24小时统计的交易相关数据
        self.statistics_24h.volume_24h += event.quantity;
        self.statistics_24h.quote_asset_volume_24h += event.price * event.quantity;
        if self.statistics_24h.trade_count == 0 {
            self.statistics_24h.first_trade_id = event.order_id;
        }
        self.statistics_24h.last_trade_id = event.order_id;
        self.statistics_24h.trade_count += 1;

        // 更新价格范围
        self.statistics_24h.update_price_range(event.price);

        // 更新BBO状态 - Task 2.2
        let _ = self.update_bbo_from_trade(event);

        // 更新Level2状态 - Task 2.3
        let _ = self.update_level2_from_trade(event);

        // 更新聚合成交数据 - Task 2.4
        self.update_aggregate_trades_from_event(event);

        true
    }

    /// 从交易事件更新聚合成交数据
    ///
    /// 更新所有活跃的时间桶（1s, 5s, 1m）。如果成交时间超过桶的结束时间，
    /// 则完成该桶并创建新桶。
    #[inline]
    pub(super) fn update_aggregate_trades_from_event(&mut self, event: TradeEvent) {
        // 更新1秒桶
        if self.active_1s_bucket.contains_time(event.timestamp) {
            if !self.active_1s_bucket.has_trades {
                self.active_1s_bucket
                    .init_with_first_trade(event.price, event.quantity);
            } else {
                self.active_1s_bucket
                    .update_with_trade(event.price, event.quantity);
            }
        } else {
            if self.active_1s_bucket.has_trades {
                self.completed_1s_trades
                    .push(self.active_1s_bucket.to_aggregate_trade());
                if self.completed_1s_trades.len() > self.max_history {
                    self.completed_1s_trades.remove(0);
                }
            }
            self.active_1s_bucket =
                AggregateTradeWindow::new(BucketType::OneSecond, event.timestamp, event.sequence);
            self.active_1s_bucket
                .init_with_first_trade(event.price, event.quantity);
        }

        // 更新5秒桶
        if self.active_5s_bucket.contains_time(event.timestamp) {
            if !self.active_5s_bucket.has_trades {
                self.active_5s_bucket
                    .init_with_first_trade(event.price, event.quantity);
            } else {
                self.active_5s_bucket
                    .update_with_trade(event.price, event.quantity);
            }
        } else {
            if self.active_5s_bucket.has_trades {
                self.completed_5s_trades
                    .push(self.active_5s_bucket.to_aggregate_trade());
                if self.completed_5s_trades.len() > self.max_history {
                    self.completed_5s_trades.remove(0);
                }
            }
            self.active_5s_bucket =
                AggregateTradeWindow::new(BucketType::FiveSeconds, event.timestamp, event.sequence);
            self.active_5s_bucket
                .init_with_first_trade(event.price, event.quantity);
        }

        // 更新1分钟桶
        if self.active_1m_bucket.contains_time(event.timestamp) {
            if !self.active_1m_bucket.has_trades {
                self.active_1m_bucket
                    .init_with_first_trade(event.price, event.quantity);
            } else {
                self.active_1m_bucket
                    .update_with_trade(event.price, event.quantity);
            }
        } else {
            if self.active_1m_bucket.has_trades {
                self.completed_1m_trades
                    .push(self.active_1m_bucket.to_aggregate_trade());
                if self.completed_1m_trades.len() > self.max_history {
                    self.completed_1m_trades.remove(0);
                }
            }
            self.active_1m_bucket =
                AggregateTradeWindow::new(BucketType::OneMinute, event.timestamp, event.sequence);
            self.active_1m_bucket
                .init_with_first_trade(event.price, event.quantity);
        }
    }
}
