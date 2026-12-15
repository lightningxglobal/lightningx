//! Shared data model: plain types only, no internal crate dependencies.

pub mod account;
pub(crate) mod codes;
pub mod order;
pub mod trade;
pub mod transfer;

pub use account::TradingAccountNo;
pub use order::{
    ClientOrderId, LIVE_STATUS_CODES, MatchingEventKind, OrderFlags, OrderReason, OrderSource,
    OrderStatus, OrderTerms, OrderType, OrderUpdateKind, Side, TimeInForce, TriggerDirection,
};
pub use trade::{FEE_RATE_SCALE, Liquidity};
pub use transfer::{TransferDirection, TransferRejectReason, TransferStatus};

/// Independent persistence sequences. Ledger changes share one order because
/// settlements and ADL consult the preceding account and position state.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistGroup {
    Ledger = 0,
    Orders = 1,
    Trades = 2,
    MatchingEvents = 3,
}

impl PersistGroup {
    pub const SHARD_MASK: u16 = 0x3fff;

    pub fn publisher(self, shard: u16) -> u16 {
        debug_assert!(shard <= Self::SHARD_MASK);
        (self as u16) << 14 | shard
    }
}
