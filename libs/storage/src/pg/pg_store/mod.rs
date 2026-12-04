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
//! Wire-format conventions inherited from `redis_store`:
//! - `OrderUpsertPayload.price == 0.0` → `orders.price = NULL` (market order).
//! - `client_order_id` empty string → NULL.
//! - `status` byte → `'PENDING' | 'TRADING' | 'COMPLETED' | 'CANCELED' | 'REJECTED'`.

use lightning_domain::money::AmountAtoms;
use lightning_transport::aeron::journal::JOURNAL_RESTART_JUMP;
use lightning_transport::wire::persist_event::{
    AccountSetPayload, MatchingEventPayload, OrderDeletePayload, OrderFillUpdatePayload,
    OrderUpsertPayload, PersistFrame, PersistKind, TradeInsertPayload, unpack_str,
};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::{PgConnection, PgPool};

mod backfill;
mod checkpoints;
mod lanes;
mod write;

pub use checkpoints::*;
pub use lanes::*;
pub use backfill::*;
pub use write::*;

#[cfg(test)]
mod tests;
