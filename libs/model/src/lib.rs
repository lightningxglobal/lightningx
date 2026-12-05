//! Shared data model: plain types only, no internal crate dependencies.

pub mod account;
pub(crate) mod codes;
pub mod order;
pub mod transfer;

pub use account::TradingAccountNo;
pub use transfer::{TransferDirection, TransferRejectReason, TransferStatus};
pub use order::{
    ClientOrderId, MatchingEventKind, OrderFlags, OrderReason, OrderSource, OrderStatus, OrderTerms, OrderType,
    OrderUpdateKind, Side, TimeInForce, TriggerDirection, LIVE_STATUS_CODES,
};
