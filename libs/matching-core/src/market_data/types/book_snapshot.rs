use super::*;

/// 最优买卖价快照 - 最高频率更新
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBOSnapshot {
    pub timestamp: u64,            // 纳秒时间戳
    pub sequence: u64,             // 序列号
    pub best_bid_price: f64,       // 最高买价
    pub best_bid_qty: f64,         // 最高买价数量
    pub best_ask_price: f64,       // 最低卖价
    pub best_ask_qty: f64,         // 最低卖价数量
    pub bid_level_count: u16,      // 买方档位数
    pub ask_level_count: u16,      // 卖方档位数
    pub(crate) _padding: [u8; 12], // 填充至64字节
}

impl BBOSnapshot {
    /// 创建新的BBO快照
    pub fn new(
        timestamp: u64,
        sequence: u64,
        best_bid_price: f64,
        best_bid_qty: f64,
        best_ask_price: f64,
        best_ask_qty: f64,
        bid_level_count: u16,
        ask_level_count: u16,
    ) -> Self {
        Self {
            timestamp,
            sequence,
            best_bid_price,
            best_bid_qty,
            best_ask_price,
            best_ask_qty,
            bid_level_count,
            ask_level_count,
            _padding: [0; 12],
        }
    }

    /// 获取中间价格（两端价格的平均值）
    #[inline(always)]
    pub fn mid_price(&self) -> f64 {
        (self.best_bid_price + self.best_ask_price) / 2.0
    }

    /// 获取买卖价差
    #[inline(always)]
    pub fn spread(&self) -> f64 {
        self.best_ask_price - self.best_bid_price
    }
}

impl Default for BBOSnapshot {
    fn default() -> Self {
        Self {
            timestamp: 0,
            sequence: 0,
            best_bid_price: 0.0,
            best_bid_qty: 0.0,
            best_ask_price: 0.0,
            best_ask_qty: 0.0,
            bid_level_count: 0,
            ask_level_count: 0,
            _padding: [0; 12],
        }
    }
}

/// 价格档位
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceLevel {
    pub price: f64,
    pub quantity: f64,
}

impl PriceLevel {
    /// 创建新的价格档位
    pub fn new(price: f64, quantity: f64) -> Self {
        Self { price, quantity }
    }
}

impl Default for PriceLevel {
    fn default() -> Self {
        Self {
            price: 0.0,
            quantity: 0.0,
        }
    }
}

/// Level 2 深度快照 - 包含前10档行情
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct Level2Snapshot {
    pub timestamp: u64,            // 纳秒时间戳
    pub sequence: u64,             // 序列号
    pub bids: [PriceLevel; 10],    // 买方前10档
    pub asks: [PriceLevel; 10],    // 卖方前10档
    pub num_bids: u16,             // 实际买方档位数
    pub num_asks: u16,             // 实际卖方档位数
    pub(crate) _padding: [u8; 12], // 填充至64字节
}

impl Level2Snapshot {
    /// 创建新的Level2快照
    pub fn new(timestamp: u64, sequence: u64) -> Self {
        Self {
            timestamp,
            sequence,
            bids: [PriceLevel::default(); 10],
            asks: [PriceLevel::default(); 10],
            num_bids: 0,
            num_asks: 0,
            _padding: [0; 12],
        }
    }

    /// 添加买单档位（从高到低排序）
    pub fn add_bid(&mut self, price: f64, quantity: f64) -> bool {
        if self.num_bids >= 10 {
            return false;
        }
        self.bids[self.num_bids as usize] = PriceLevel::new(price, quantity);
        self.num_bids += 1;
        true
    }

    /// 添加卖单档位（从低到高排序）
    pub fn add_ask(&mut self, price: f64, quantity: f64) -> bool {
        if self.num_asks >= 10 {
            return false;
        }
        self.asks[self.num_asks as usize] = PriceLevel::new(price, quantity);
        self.num_asks += 1;
        true
    }

    /// 清空快照
    pub fn clear(&mut self) {
        self.bids = [PriceLevel::default(); 10];
        self.asks = [PriceLevel::default(); 10];
        self.num_bids = 0;
        self.num_asks = 0;
    }

    /// 获取最高买价
    #[inline(always)]
    pub fn best_bid(&self) -> Option<PriceLevel> {
        if self.num_bids > 0 {
            Some(self.bids[0])
        } else {
            None
        }
    }

    /// 获取最低卖价
    #[inline(always)]
    pub fn best_ask(&self) -> Option<PriceLevel> {
        if self.num_asks > 0 {
            Some(self.asks[0])
        } else {
            None
        }
    }
}

impl Default for Level2Snapshot {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

/// 已发布快照 - 定时器生成的市场数据快照
///
/// 包含在1ms定时器间隔处生成的所有市场数据类型：
/// - BBO（最优买卖价）
/// - Level2深度（前10档）
/// - 聚合成交数据（当前活跃的时间桶）
/// - 24小时统计数据
///
/// 用于定期向Aeron通道发布市场数据（Phase 3.2）
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct PublishedSnapshot {
    pub timestamp: u64,                 // 快照时间戳（纳秒）
    pub sequence: u64,                  // 快照序列号
    pub bbo: BBOSnapshot,               // 最优买卖价快照
    pub level2: Level2Snapshot,         // Level2深度快照
    pub current_agg_1s: AggregateTrade, // 当前活跃的1秒聚合成交
    pub current_agg_5s: AggregateTrade, // 当前活跃的5秒聚合成交
    pub current_agg_1m: AggregateTrade, // 当前活跃的1分钟聚合成交
    pub stats_24h: Statistics24h,       // 24小时统计数据
}

impl PublishedSnapshot {
    /// 创建新的已发布快照
    pub fn new(
        timestamp: u64,
        sequence: u64,
        bbo: BBOSnapshot,
        level2: Level2Snapshot,
        current_agg_1s: AggregateTrade,
        current_agg_5s: AggregateTrade,
        current_agg_1m: AggregateTrade,
        stats_24h: Statistics24h,
    ) -> Self {
        Self {
            timestamp,
            sequence,
            bbo,
            level2,
            current_agg_1s,
            current_agg_5s,
            current_agg_1m,
            stats_24h,
        }
    }
}

impl Default for PublishedSnapshot {
    fn default() -> Self {
        Self {
            timestamp: 0,
            sequence: 0,
            bbo: BBOSnapshot::default(),
            level2: Level2Snapshot::default(),
            current_agg_1s: AggregateTrade::default(),
            current_agg_5s: AggregateTrade::default(),
            current_agg_1m: AggregateTrade::default(),
            stats_24h: Statistics24h::default(),
        }
    }
}
