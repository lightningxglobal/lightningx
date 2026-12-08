use super::*;

/// 交易事件 - 实时成交数据（64字节对齐）
/// 用于匹配引擎和市场数据引擎之间的通信
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TradeEvent {
    pub sequence: u64,            // 全局交易序列号
    pub order_id: u64,            // 订单ID
    pub maker_order_id: u64,      // 挂单ID
    pub timestamp: u64,           // 纳秒时间戳
    pub price: f64,               // 成交价格
    pub quantity: f64,            // 成交数量
    pub taker_id: u64,            // 吃单者ID
    pub maker_id: u64,            // 挂单者ID
    pub side: Side,               // 吃单方向 (Buy/Sell)
    pub(crate) _padding: [u8; 7], // 填充至64字节
}

impl TradeEvent {
    /// 创建新的交易事件
    pub fn new(
        sequence: u64,
        order_id: u64,
        maker_order_id: u64,
        timestamp: u64,
        price: f64,
        quantity: f64,
        side: Side,
        taker_id: u64,
        maker_id: u64,
    ) -> Self {
        Self {
            sequence,
            order_id,
            maker_order_id,
            timestamp,
            price,
            quantity,
            taker_id,
            maker_id,
            side,
            _padding: [0; 7],
        }
    }
}

impl Default for TradeEvent {
    fn default() -> Self {
        Self {
            sequence: 0,
            order_id: 0,
            maker_order_id: 0,
            timestamp: 0,
            price: 0.0,
            quantity: 0.0,
            taker_id: 0,
            maker_id: 0,
            side: Side::Buy,
            _padding: [0; 7],
        }
    }
}
