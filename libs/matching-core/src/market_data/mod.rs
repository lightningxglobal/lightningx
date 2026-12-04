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

mod depth_diff;
mod queries;
mod trades;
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
}

#[cfg(test)]
mod tests;
