//! Shared data model: plain types only, no internal crate dependencies.

pub mod account;
pub mod transfer;

pub use account::TradingAccountNo;
pub use transfer::{TransferDirection, TransferRejectReason, TransferStatus};
