//! Postgres apply path for `PersistFrame`s — used by the `pg-writer` binary
//! to drain the Aeron persist stream into PG asynchronously, off the
//! desk-server hot path.
//!
//! Design notes:
//! - Idempotent: every write uses INSERT…ON CONFLICT or value-based UPDATEs
//!   so re-applying the same frame is a no-op. Safe to run alongside the
//!   existing desk-server DB worker (dual-write window).
//! - Batched: frames accumulate in `PgWriteBatch` and are flushed grouped
//!   by kind (one SQL per kind, multi-row VALUES) — the same shape the
//!   desk-server DB worker uses.
//! - No fabricated data: missing/incoherent payloads (e.g. empty asset,
//!   negative timestamp) are skipped with a warn; we never insert
//!   sentinel rows just to keep counters happy.
//!
//! Order frames (`OrderUpsertV2`, `OrderFillV2`) carry `lightning_model`
//! codes, stored as they are in the SMALLINT columns:
//! - `price_atoms == 0` → `orders.price_atoms = NULL` (market order sent
//!   without a cap); `parent_order_id == 0` and `reason == 0` → NULL.
//! - `client_order_id_len == 0` → NULL; an id `ClientOrderId::parse`
//!   refuses → NULL, counted.
//! - The retired kinds 1, 2 and 5 are counted as unknown and skipped.
//!
//! Trade frames: `TradeInsertV2` (17) → `trades` keyed by
//! `(symbol, trade_id)`; `FillInsert` (18) → `fills`, one row per side.
//! The retired kinds 4 (trade insert) and 12 (trade side PnL) are counted
//! as unknown and skipped.

use chrono::{DateTime, TimeZone, Utc};
use lightning_model::{
    ClientOrderId, Liquidity, OrderSource, OrderStatus, OrderType, Side, TimeInForce,
};
use lightning_transport::aeron::journal::JOURNAL_RESTART_JUMP;
use lightning_transport::wire::persist_event::{
    FillInsertPayload, MatchingEventPayload, OrderFillV2Payload, OrderUpsertV2Payload,
    PersistFrame, PersistKind, TradeInsertV2Payload, unpack_str,
};
use sqlx::{PgConnection, PgPool};

mod backfill;
mod checkpoints;
mod lanes;
mod write;

pub use backfill::*;
pub use checkpoints::*;
pub use lanes::*;
pub use write::*;

#[cfg(test)]
mod tests;
