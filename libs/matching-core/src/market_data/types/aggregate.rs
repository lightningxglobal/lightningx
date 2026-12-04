/// 聚合成交数据 - 时间段内的OHLCV数据
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct AggregateTrade {
    pub start_time: u64,         // 开始时间（纳秒）
    pub end_time: u64,           // 结束时间（纳秒）
    pub sequence: u64,           // 序列号范围（起始）
    pub open: f64,               // 开盘价
    pub close: f64,              // 收盘价
    pub high: f64,               // 最高价
    pub low: f64,                // 最低价
    pub volume: f64,             // 总交易量
    pub quote_asset_volume: f64, // 总交易额（成交量*价格）
    pub trade_count: u64,        // 成交笔数
}

impl AggregateTrade {
    /// 创建新的聚合成交
    pub fn new(start_time: u64, end_time: u64, sequence: u64) -> Self {
        Self {
            start_time,
            end_time,
            sequence,
            open: 0.0,
            close: 0.0,
            high: 0.0,
            low: 0.0,
            volume: 0.0,
            quote_asset_volume: 0.0,
            trade_count: 0,
        }
    }

    /// 初始化第一笔成交的OHLC
    pub fn init_with_first_trade(&mut self, price: f64, quantity: f64) {
        self.open = price;
        self.close = price;
        self.high = price;
        self.low = price;
        self.volume = quantity;
        self.quote_asset_volume = price * quantity;
        self.trade_count = 1;
    }

    /// 更新成交数据
    pub fn update_with_trade(&mut self, price: f64, quantity: f64) {
        self.close = price;
        self.high = self.high.max(price);
        self.low = self.low.min(price);
        self.volume += quantity;
        self.quote_asset_volume += price * quantity;
        self.trade_count += 1;
    }

    /// 获取成交均价
    #[inline(always)]
    pub fn vwap(&self) -> f64 {
        if self.volume > 0.0 {
            self.quote_asset_volume / self.volume
        } else {
            0.0
        }
    }
}

impl Default for AggregateTrade {
    fn default() -> Self {
        Self::new(0, 0, 0)
    }
}

/// 时间桶类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketType {
    OneSecond,   // 1秒桶
    FiveSeconds, // 5秒桶
    OneMinute,   // 1分钟桶
}

impl BucketType {
    /// 获取桶的时间窗口（纳秒）
    pub fn window_nanos(&self) -> u64 {
        match self {
            BucketType::OneSecond => 1_000_000_000,   // 1秒 = 1e9纳秒
            BucketType::FiveSeconds => 5_000_000_000, // 5秒 = 5e9纳秒
            BucketType::OneMinute => 60_000_000_000,  // 1分钟 = 6e10纳秒
        }
    }
}

/// 时间桶窗口 - 跟踪活跃的时间窗口
#[derive(Debug, Clone, Copy)]
pub struct AggregateTradeWindow {
    pub bucket_type: BucketType,
    pub start_time: u64,
    pub end_time: u64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub quote_asset_volume: f64,
    pub trade_count: u32,
    pub sequence: u64,
    pub has_trades: bool, // 是否有成交
}

impl AggregateTradeWindow {
    /// 创建新的时间桶窗口
    pub fn new(bucket_type: BucketType, start_time: u64, sequence: u64) -> Self {
        let window_size = bucket_type.window_nanos();
        Self {
            bucket_type,
            start_time,
            end_time: start_time + window_size,
            open: 0.0,
            high: 0.0,
            low: 0.0,
            close: 0.0,
            volume: 0.0,
            quote_asset_volume: 0.0,
            trade_count: 0,
            sequence,
            has_trades: false,
        }
    }

    /// 检查时间是否在这个桶的窗口内
    #[inline]
    pub fn contains_time(&self, timestamp: u64) -> bool {
        timestamp < self.end_time
    }

    /// 用第一笔成交初始化OHLC
    #[inline]
    pub fn init_with_first_trade(&mut self, price: f64, quantity: f64) {
        self.open = price;
        self.close = price;
        self.high = price;
        self.low = price;
        self.volume = quantity;
        self.quote_asset_volume = price * quantity;
        self.trade_count = 1;
        self.has_trades = true;
    }

    /// 用成交更新此窗口
    #[inline]
    pub fn update_with_trade(&mut self, price: f64, quantity: f64) {
        self.close = price;
        self.high = self.high.max(price);
        self.low = self.low.min(price);
        self.volume += quantity;
        self.quote_asset_volume += price * quantity;
        self.trade_count += 1;
    }

    /// 将此窗口转换为AggregateTrade
    pub fn to_aggregate_trade(&self) -> AggregateTrade {
        AggregateTrade {
            start_time: self.start_time,
            end_time: self.end_time,
            sequence: self.sequence,
            open: self.open,
            close: self.close,
            high: self.high,
            low: self.low,
            volume: self.volume,
            quote_asset_volume: self.quote_asset_volume,
            trade_count: self.trade_count as u64,
        }
    }
}

/// 24小时统计数据
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct Statistics24h {
    pub timestamp: u64,              // 统计时间戳（纳秒）
    pub price_24h_high: f64,         // 24小时最高价
    pub price_24h_low: f64,          // 24小时最低价
    pub price_change_percent: f64,   // 24小时价格变化百分比
    pub weighted_avg_price: f64,     // 加权平均价格
    pub volume_24h: f64,             // 24小时成交量
    pub quote_asset_volume_24h: f64, // 24小时成交额
    pub bid_price: f64,              // 当前买价
    pub bid_qty: f64,                // 当前买价数量
    pub ask_price: f64,              // 当前卖价
    pub ask_qty: f64,                // 当前卖价数量
    pub open_time: u64,              // 开盘时间
    pub close_time: u64,             // 收盘时间
    pub first_trade_id: u64,         // 第一笔成交ID
    pub last_trade_id: u64,          // 最后一笔成交ID
    pub trade_count: u64,            // 成交笔数
}

impl Statistics24h {
    /// 创建新的24小时统计
    pub fn new(timestamp: u64) -> Self {
        Self {
            timestamp,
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
            open_time: 0,
            close_time: 0,
            first_trade_id: 0,
            last_trade_id: 0,
            trade_count: 0,
        }
    }

    /// 更新最高/最低价
    pub fn update_price_range(&mut self, price: f64) {
        if self.price_24h_high == 0.0 || price > self.price_24h_high {
            self.price_24h_high = price;
        }
        if self.price_24h_low == 0.0 || price < self.price_24h_low {
            self.price_24h_low = price;
        }
    }

    /// 更新价格变化百分比
    pub fn update_price_change(&mut self, open_price: f64) {
        if open_price > 0.0 {
            let last_price = if self.quote_asset_volume_24h > 0.0 {
                self.quote_asset_volume_24h / self.volume_24h
            } else {
                0.0
            };
            self.price_change_percent = ((last_price - open_price) / open_price) * 100.0;
        }
    }

    /// 计算加权平均价格
    #[inline(always)]
    pub fn calculate_weighted_avg_price(&self) -> f64 {
        if self.volume_24h > 0.0 {
            self.quote_asset_volume_24h / self.volume_24h
        } else {
            0.0
        }
    }
}

impl Default for Statistics24h {
    fn default() -> Self {
        Self::new(0)
    }
}
