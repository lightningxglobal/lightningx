//! 市场数据结构 - 用于市场数据引擎和快照发送
//!
//! 本模块定义了高频交易系统中使用的所有市场数据结构。
//! 所有结构都采用64字节对齐，以优化缓存性能。

use crate::order::Side;
use rtrb::Producer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

mod trade_event;
mod book_snapshot;
mod aggregate;
mod snapshot_events;
mod config;

pub use trade_event::*;
pub use book_snapshot::*;
pub use aggregate::*;
pub use snapshot_events::*;
pub use config::*;

/// 市场数据引擎 - 聚合和维护市场数据状态
///
/// 从匹配引擎接收TradeEvent，维护以下状态：
/// - BBO（最优买卖价）
/// - Level2深度（前10档）
/// - 聚合成交数据（时间桶）
/// - 24小时统计数据
///
/// 线程安全：接收方由Crossbeam channel提供线程安全保证
pub struct MarketDataEngine {
    /// 当前BBO快照
    bbo_snapshot: BBOSnapshot,
    /// 当前Level2快照
    level2_snapshot: Level2Snapshot,
    /// 24小时统计数据
    statistics_24h: Statistics24h,
    /// 活跃的1秒时间桶
    active_1s_bucket: AggregateTradeWindow,
    /// 活跃的5秒时间桶
    active_5s_bucket: AggregateTradeWindow,
    /// 活跃的1分钟时间桶
    active_1m_bucket: AggregateTradeWindow,
    /// 完成的聚合成交历史（滚动窗口，保留最新10个）
    completed_1s_trades: Vec<AggregateTrade>,
    completed_5s_trades: Vec<AggregateTrade>,
    completed_1m_trades: Vec<AggregateTrade>,
    /// 最大历史记录数
    max_history: usize,
    /// Depth-50前快照 - 用于计算增量
    prev_depth50_bids: [(f64, f64); 50],
    prev_depth50_asks: [(f64, f64); 50],
    prev_depth50_num_bids: u8,
    prev_depth50_num_asks: u8,
    /// Level2-400前快照 - 用于计算增量
    prev_level2_bids: [(f64, f64); 400],
    prev_level2_asks: [(f64, f64); 400],
    prev_level2_num_bids: u16,
    prev_level2_num_asks: u16,
}

impl MarketDataEngine {
    /// 创建新的市场数据引擎
    ///
    /// # 返回
    /// 初始化完毕的MarketDataEngine实例
    pub fn new() -> Self {
        let initial_time = 0u64;
        Self {
            bbo_snapshot: BBOSnapshot::default(),
            level2_snapshot: Level2Snapshot::default(),
            statistics_24h: Statistics24h::default(),
            active_1s_bucket: AggregateTradeWindow::new(BucketType::OneSecond, initial_time, 0),
            active_5s_bucket: AggregateTradeWindow::new(BucketType::FiveSeconds, initial_time, 0),
            active_1m_bucket: AggregateTradeWindow::new(BucketType::OneMinute, initial_time, 0),
            completed_1s_trades: Vec::new(),
            completed_5s_trades: Vec::new(),
            completed_1m_trades: Vec::new(),
            max_history: 10,
            prev_depth50_bids: [(0.0, 0.0); 50],
            prev_depth50_asks: [(0.0, 0.0); 50],
            prev_depth50_num_bids: 0,
            prev_depth50_num_asks: 0,
            prev_level2_bids: [(0.0, 0.0); 400],
            prev_level2_asks: [(0.0, 0.0); 400],
            prev_level2_num_bids: 0,
            prev_level2_num_asks: 0,
        }
    }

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
    fn update_bbo_from_trade(&mut self, event: TradeEvent) -> bool {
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
    fn generate_bbo_snapshot(&self) -> BBOSnapshot {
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
    fn update_level2_from_trade(&mut self, event: TradeEvent) -> bool {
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
    fn generate_level2_snapshot(&self) -> Level2Snapshot {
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
    fn update_aggregate_trades_from_event(&mut self, event: TradeEvent) {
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

    /// 获取当前BBO快照
    ///
    /// # 返回
    /// 当前的BBOSnapshot副本
    #[inline]
    pub fn get_bbo_snapshot(&self) -> BBOSnapshot {
        self.bbo_snapshot
    }

    /// 获取当前Level2快照
    ///
    /// # 返回
    /// 当前的Level2Snapshot副本
    #[inline]
    pub fn get_level2_snapshot(&self) -> Level2Snapshot {
        self.level2_snapshot
    }

    /// 获取24小时统计数据
    ///
    /// # 返回
    /// 当前的Statistics24h副本
    #[inline]
    pub fn get_24h_statistics(&self) -> Statistics24h {
        self.statistics_24h
    }

    /// 重置24小时统计数据
    ///
    /// 将所有24小时统计数据重置为初始状态。在正式环境中，
    /// 应该在UTC午夜自动调用此方法（在Phase 3中通过定时器实现）。
    /// 对于MVP版本，此方法可由外部代码在适当的时间点调用。
    ///
    /// # 参数
    /// - `timestamp`: 新的开始时间戳（纳秒），通常是重置时刻的时间
    ///
    /// # 示例
    /// ```ignore
    /// engine.reset_24h_statistics(current_timestamp);
    /// ```
    pub fn reset_24h_statistics(&mut self, timestamp: u64) {
        self.statistics_24h = Statistics24h {
            timestamp,
            open_time: timestamp,
            close_time: timestamp,
            price_24h_high: 0.0,
            price_24h_low: 0.0,
            price_change_percent: 0.0,
            weighted_avg_price: 0.0,
            volume_24h: 0.0,
            quote_asset_volume_24h: 0.0,
            bid_price: 0.0,
            bid_qty: 0.0,
            ask_price: 0.0,
            ask_qty: 0.0,
            first_trade_id: 0,
            last_trade_id: 0,
            trade_count: 0,
        };
    }

    /// 获取当前活跃的1秒聚合成交
    ///
    /// # 返回
    /// 当前活跃的1秒时间桶转换为AggregateTrade
    #[inline]
    pub fn get_current_1s_aggregate(&self) -> AggregateTrade {
        self.active_1s_bucket.to_aggregate_trade()
    }

    /// 获取当前活跃的5秒聚合成交
    ///
    /// # 返回
    /// 当前活跃的5秒时间桶转换为AggregateTrade
    #[inline]
    pub fn get_current_5s_aggregate(&self) -> AggregateTrade {
        self.active_5s_bucket.to_aggregate_trade()
    }

    /// 获取当前活跃的1分钟聚合成交
    ///
    /// # 返回
    /// 当前活跃的1分钟时间桶转换为AggregateTrade
    #[inline]
    pub fn get_current_1m_aggregate(&self) -> AggregateTrade {
        self.active_1m_bucket.to_aggregate_trade()
    }

    /// 获取1秒聚合成交历史
    ///
    /// # 返回
    /// 最近完成的1秒聚合成交列表（滚动窗口）
    #[inline]
    pub fn get_1s_aggregate_history(&self) -> Vec<AggregateTrade> {
        self.completed_1s_trades.clone()
    }

    /// 获取5秒聚合成交历史
    ///
    /// # 返回
    /// 最近完成的5秒聚合成交列表（滚动窗口）
    #[inline]
    pub fn get_5s_aggregate_history(&self) -> Vec<AggregateTrade> {
        self.completed_5s_trades.clone()
    }

    /// 获取1分钟聚合成交历史
    ///
    /// # 返回
    /// 最近完成的1分钟聚合成交列表（滚动窗口）
    #[inline]
    pub fn get_1m_aggregate_history(&self) -> Vec<AggregateTrade> {
        self.completed_1m_trades.clone()
    }

    /// 生成已发布快照
    ///
    /// 根据当前的引擎状态生成一个PublishedSnapshot，包含：
    /// - BBO快照
    /// - Level2快照
    /// - 所有活跃时间桶的聚合成交数据
    /// - 24小时统计数据
    ///
    /// # 参数
    /// - `timestamp`: 快照时间戳（纳秒），通常由定时器提供
    /// - `sequence`: 快照序列号
    ///
    /// # 返回
    /// 新生成的PublishedSnapshot
    #[inline]
    pub fn generate_published_snapshot(&self, timestamp: u64, sequence: u64) -> PublishedSnapshot {
        PublishedSnapshot::new(
            timestamp,
            sequence,
            self.bbo_snapshot,
            self.level2_snapshot,
            self.active_1s_bucket.to_aggregate_trade(),
            self.active_5s_bucket.to_aggregate_trade(),
            self.active_1m_bucket.to_aggregate_trade(),
            self.statistics_24h,
        )
    }

    /// 消费深度快照事件 - 提取BBO和更新Depth-20
    /// 从撮合引擎的DepthSnapshotEvent直接更新BBO和20档深度
    pub fn consume_depth_snapshot(&mut self, event: &DepthSnapshotEvent) {
        let now = event.timestamp;

        // BBO - 从第一档提取
        if event.num_bids > 0 {
            self.bbo_snapshot.best_bid_price = event.bids[0].0;
            self.bbo_snapshot.best_bid_qty = event.bids[0].1;
        }
        if event.num_asks > 0 {
            self.bbo_snapshot.best_ask_price = event.asks[0].0;
            self.bbo_snapshot.best_ask_qty = event.asks[0].1;
        }
        self.bbo_snapshot.timestamp = now;
        self.bbo_snapshot.sequence = event.sequence;

        // Depth-20（更新到level2_snapshot）
        self.level2_snapshot.clear();
        for i in 0..event.num_bids as usize {
            self.level2_snapshot
                .add_bid(event.bids[i].0, event.bids[i].1);
        }
        for i in 0..event.num_asks as usize {
            self.level2_snapshot
                .add_ask(event.asks[i].0, event.asks[i].1);
        }
        self.level2_snapshot.timestamp = now;
        self.level2_snapshot.sequence = event.sequence;
    }

    /// 计算两个深度快照的差异 - 内部辅助函数
    /// 返回变化的档位列表（仅包含有变化的档位）
    #[inline]
    fn compute_depth_diff(
        prev_prices: &[(f64, f64); 50],
        prev_count: u8,
        curr_prices: &[(f64, f64); 50],
        curr_count: u8,
        out_changes: &mut [(f64, f64); 50],
    ) -> u8 {
        let mut out_count = 0u8;

        // 检查prev中有但curr中没有的价位（删除）
        for i in 0..prev_count as usize {
            let prev_price = prev_prices[i].0;
            let mut found = false;

            for j in 0..curr_count as usize {
                if (curr_prices[j].0 - prev_price).abs() < 1e-10 {
                    found = true;
                    // 检查数量是否改变
                    if (curr_prices[j].1 - prev_prices[i].1).abs() > 1e-10 {
                        out_changes[out_count as usize] = (prev_price, curr_prices[j].1);
                        out_count += 1;
                    }
                    break;
                }
            }

            if !found {
                // 价位删除（数量置0）
                out_changes[out_count as usize] = (prev_price, 0.0);
                out_count += 1;
            }
        }

        // 检查curr中有但prev中没有的价位（新增）
        for j in 0..curr_count as usize {
            let curr_price = curr_prices[j].0;
            let mut found = false;

            for i in 0..prev_count as usize {
                if (prev_prices[i].0 - curr_price).abs() < 1e-10 {
                    found = true;
                    break;
                }
            }

            if !found {
                // 新增价位
                out_changes[out_count as usize] = (curr_price, curr_prices[j].1);
                out_count += 1;
            }
        }

        out_count
    }

    /// 消费Depth-50快照 - 计算增量
    pub fn consume_depth50_snapshot(
        &mut self,
        event: &Depth50SnapshotEvent,
    ) -> Depth50SnapshotEvent {
        let mut out = Depth50SnapshotEvent::new(event.timestamp, event.sequence);

        // 计算bid差异
        let bid_changes = Self::compute_depth_diff(
            &self.prev_depth50_bids,
            self.prev_depth50_num_bids,
            &event.bids,
            event.num_bids,
            &mut out.bids,
        );
        out.num_bids = bid_changes;

        // 计算ask差异
        let ask_changes = Self::compute_depth_diff(
            &self.prev_depth50_asks,
            self.prev_depth50_num_asks,
            &event.asks,
            event.num_asks,
            &mut out.asks,
        );
        out.num_asks = ask_changes;

        // 更新prev状态
        for i in 0..event.num_bids as usize {
            self.prev_depth50_bids[i] = event.bids[i];
        }
        self.prev_depth50_num_bids = event.num_bids;

        for i in 0..event.num_asks as usize {
            self.prev_depth50_asks[i] = event.asks[i];
        }
        self.prev_depth50_num_asks = event.num_asks;

        out
    }

    /// 计算两个深度快照的差异 - Level2版本
    #[inline]
    fn compute_level2_diff(
        prev_prices: &[(f64, f64); 400],
        prev_count: u16,
        curr_prices: &[(f64, f64); 400],
        curr_count: u16,
        out_changes: &mut [(f64, f64); 400],
    ) -> u16 {
        let mut out_count = 0u16;

        // 检查prev中有但curr中没有的价位（删除）
        for i in 0..prev_count as usize {
            let prev_price = prev_prices[i].0;
            let mut found = false;

            for j in 0..curr_count as usize {
                if (curr_prices[j].0 - prev_price).abs() < 1e-10 {
                    found = true;
                    // 检查数量是否改变
                    if (curr_prices[j].1 - prev_prices[i].1).abs() > 1e-10 {
                        out_changes[out_count as usize] = (prev_price, curr_prices[j].1);
                        out_count += 1;
                    }
                    break;
                }
            }

            if !found {
                // 价位删除（数量置0）
                out_changes[out_count as usize] = (prev_price, 0.0);
                out_count += 1;
            }
        }

        // 检查curr中有但prev中没有的价位（新增）
        for j in 0..curr_count as usize {
            let curr_price = curr_prices[j].0;
            let mut found = false;

            for i in 0..prev_count as usize {
                if (prev_prices[i].0 - curr_price).abs() < 1e-10 {
                    found = true;
                    break;
                }
            }

            if !found {
                // 新增价位
                out_changes[out_count as usize] = (curr_price, curr_prices[j].1);
                out_count += 1;
            }
        }

        out_count
    }

    /// 消费Level2-400快照 - 计算增量
    pub fn consume_level2_snapshot(&mut self, event: &Level2SnapshotEvent) -> Level2SnapshotEvent {
        let mut out = Level2SnapshotEvent::new(event.timestamp, event.sequence);

        // 计算bid差异
        let bid_changes = Self::compute_level2_diff(
            &self.prev_level2_bids,
            self.prev_level2_num_bids,
            &event.bids,
            event.num_bids,
            &mut out.bids,
        );
        out.num_bids = bid_changes;

        // 计算ask差异
        let ask_changes = Self::compute_level2_diff(
            &self.prev_level2_asks,
            self.prev_level2_num_asks,
            &event.asks,
            event.num_asks,
            &mut out.asks,
        );
        out.num_asks = ask_changes;

        // 更新prev状态
        for i in 0..event.num_bids as usize {
            self.prev_level2_bids[i] = event.bids[i];
        }
        self.prev_level2_num_bids = event.num_bids;

        for i in 0..event.num_asks as usize {
            self.prev_level2_asks[i] = event.asks[i];
        }
        self.prev_level2_num_asks = event.num_asks;

        out
    }
}

#[cfg(test)]
mod tests;
