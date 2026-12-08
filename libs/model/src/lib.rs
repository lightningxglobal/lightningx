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
