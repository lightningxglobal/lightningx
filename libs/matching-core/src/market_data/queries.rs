use super::*;

impl MarketDataEngine {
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
}
