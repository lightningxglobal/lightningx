//! Wallet <-> trading-account transfers: the database step (transfer row,
//! wallet debit or refund) and the in-memory risk-engine step, joined by
//! the transfer row id.
//!
//! Money invariant: one transfer id has exactly one final outcome; the
//! in-memory account changes at most once per id within a process; the
//! wallet is refunded (`reject`) only for a transfer the engine refused.

mod dedup;
mod service;
pub(crate) mod sweep;

pub use dedup::{Dedup, Outcome};
pub(crate) use service::{Executor, record_refusal};
pub use service::{TransferReply, TransferService};
