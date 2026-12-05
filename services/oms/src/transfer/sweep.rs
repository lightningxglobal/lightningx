//! Finishes transfers left Pending: a reply lost to a timeout, a crash
//! between the wallet step and the engine step, or a refusal whose refund
//! failed. Each pass re-delivers this shard's rows Pending for more than
//! [`PENDING_FOR_SECS`]; Dedup turns a repeat into the recorded outcome.
//!
//! Why re-delivery is safe across a restart (Dedup starts empty): the
//! first pass runs only after the risk engine was hydrated from PG.
//! pg-writer stores a `TransferApplied` frame's account snapshot and turns
//! the row Done in one transaction, and every later snapshot of that
//! account follows the frame on the same per-user lane. So an account read
//! by hydration contains the transfer only if the row was already Done
//! when it was read, and a row this sweep (reading later) still sees
//! Pending was not in the hydrated account: applying it once is right.

use std::time::Duration;

use lightning_storage::pg::transfer_repository::TransferRepository;
use sqlx::PgPool;

use super::{Executor, TransferService};

const PENDING_FOR_SECS: i64 = 5;
const EVERY: Duration = Duration::from_secs(30);

/// Re-delivers every Pending row of `shard` older than the threshold.
/// Call only after the risk engine has been hydrated.
pub(crate) async fn run(
    transfers: &TransferService,
    db: &PgPool,
    exec: &Executor<'_>,
    (shard, shard_count): (u16, u16),
) {
    let repo = TransferRepository::new(db);
    loop {
        match repo
            .pending_for_shard(u32::from(shard), u32::from(shard_count), PENDING_FOR_SECS)
            .await
        {
            Ok(rows) => {
                for row in &rows {
                    if let Err((status, error)) = transfers.execute(&repo, exec, row).await {
                        tracing::warn!(transfer_id = row.id, %status, %error, "transfer sweep: retry next pass");
                    }
                }
                if !rows.is_empty() {
                    tracing::info!(rows = rows.len(), "transfer sweep re-delivered Pending rows");
                }
            }
            Err(error) => tracing::warn!(%error, "transfer sweep: reading Pending rows failed"),
        }
        tokio::time::sleep(EVERY).await;
    }
}
