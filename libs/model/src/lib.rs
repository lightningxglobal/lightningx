//! Shared data model: plain types only, no internal crate dependencies.

/// Ordinary trading modes. The same instrument can have one net position in each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Ord, PartialOrd, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum MarginKind {
    Cross = 1,
    Isolated = 2,
}

impl MarginKind {
    pub const ALL: [Self; 2] = [Self::Cross, Self::Isolated];

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Cross),
            2 => Some(Self::Isolated),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cross => "cross",
            Self::Isolated => "isolated",
        }
    }
}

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
