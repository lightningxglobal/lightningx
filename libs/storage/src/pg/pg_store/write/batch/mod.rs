use super::*;

mod push;

#[derive(Default)]
pub struct PgWriteBatch {
    /// At most ONE funding settlement per batch, and it must be the only
    /// margin-relevant content: the caller flushes the running batch
    /// BEFORE pushing a FundingSettled frame so the settlement sees
    /// exactly the positions as of its sequence point (S3.3 ordering).
    pub(crate) pending_funding:
        Option<lightning_transport::wire::persist_event::FundingSettledPayload>,
    pub(crate) upserts: Vec<UpsertRow>,
    /// Status / reason / fill changes (`OrderFillV2` frames).
    pub(crate) fills: Vec<FillRow>,
    pub(crate) accounts: Vec<AccountRow>,
    pub(crate) trades: Vec<TradeRow>,
    /// One side of one trade (`FillInsert` frames).
    pub(crate) trade_fills: Vec<TradeFillRow>,
    pub(crate) matching_events: Vec<MatchingEventRow>,
    pub(crate) external_order_ids: Vec<i64>,
    pub(crate) position_ops: Vec<PositionOp>,
    pub(crate) risk_accounts: Vec<RiskAccountRow>,
    /// Transfers to mark Done; a transfer's account snapshot is written
    /// only when its row moves.
    pub(crate) transfers: Vec<TransferAppliedRow>,
    pub(crate) adl_preparations: Vec<lightning_transport::wire::persist_event::AdlPreparePayload>,
    pub(crate) insurance_settlements: Vec<(u64, i64)>,
    pub(crate) insurance_fund_delta_atoms: i128,
    pub(crate) skipped: u64,
    pub(crate) skip_counts: SkipCounts,
    /// Which of the parallel writers this batch belongs to; part of its
    /// checkpoint key.
    pub(crate) lane: u16,
    /// Checkpoint floor per publisher: frames with seq <= floor were
    /// already applied in a committed transaction and are dropped as
    /// duplicates (exactly-once across restarts and Aeron replays).
    pub(crate) applied_seq: std::collections::HashMap<u16, u64>,
    /// Max seq per publisher accumulated in the CURRENT batch; written to
    /// persist_checkpoints inside the same flush transaction, promoted to
    /// applied_seq only after COMMIT succeeds.
    pub(crate) pending_max_seq: std::collections::HashMap<u16, u64>,
    /// Duplicate frames discarded by the checkpoint (replay/restart).
    pub duplicate_seq_frames: u64,
    /// Sequence holes observed (frames lost upstream of this consumer).
    pub seq_gap_frames: u64,
    /// Huge forward jumps (publisher restarted with a fresh clock-seeded
    /// sequence) — informational, not data loss.
    pub publisher_restarts: u64,
    /// Fill frames whose fill passed the order's quantity, stored clamped
    /// to the quantity (committed flushes only). Nonzero = a publisher bug.
    pub fill_clamps: u64,
    /// Trade frames whose (symbol, trade_id) already held a trade with
    /// other orders, price or quantity; the stored row is kept (committed
    /// flushes only). Nonzero = a trade id was reused upstream.
    pub trade_id_collisions: u64,
}

impl PgWriteBatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed a test batch with read-only checkpoints from an earlier writer.
    #[cfg(feature = "test-support")]
    pub fn set_applied_floors(&mut self, floors: std::collections::HashMap<u16, u64>) {
        self.applied_seq = floors;
    }

    /// Frame admission control: returns false if the frame is a duplicate
    /// (seq at or below the committed checkpoint / already pending).
    /// Sequence accounting for gap/restart diagnostics happens here too.
    /// Unsequenced frames (seq == 0) always pass.
    pub(crate) fn admit_seq(&mut self, publisher_id: u16, seq: u64) -> bool {
        if seq == 0 {
            tracing::warn!(
                "seq=0 frame from publisher {} -- applying without dedup",
                publisher_id
            );
            return true;
        }
        let floor = self.applied_seq.get(&publisher_id).copied().unwrap_or(0);
        let pending = self
            .pending_max_seq
            .get(&publisher_id)
            .copied()
            .unwrap_or(floor);
        if seq <= pending {
            self.duplicate_seq_frames += 1;
            return false;
        }
        let jump = seq - pending;
        if pending > 0 && jump > 1 {
            // Clock-seeded restart sequences jump by ~nanoseconds-of-downtime;
            // anything that large is a restart, not frame loss.
            if jump > JOURNAL_RESTART_JUMP {
                self.publisher_restarts += 1;
            } else {
                self.seq_gap_frames += jump - 1;
            }
        }
        self.pending_max_seq.insert(publisher_id, seq);
        true
    }

    pub(crate) fn push_routed(&mut self, frame: &PersistFrame, external_order: Option<i64>) -> bool {
        if let Some(id) = external_order {
            self.external_order_ids.push(id);
            return true;
        }
        self.push_admitted(frame)
    }

    pub fn len(&self) -> usize {
        self.upserts.len()
            + self.fills.len()
            + self.accounts.len()
            + self.trades.len()
            + self.trade_fills.len()
            + self.matching_events.len()
            + self.external_order_ids.len()
            + self.position_ops.len()
            + self.risk_accounts.len()
            + self.transfers.len()
            + self.adl_preparations.len()
            + self.insurance_settlements.len()
            + usize::from(self.insurance_fund_delta_atoms != 0)
            + usize::from(self.pending_funding.is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    pub fn skip_counts(&self) -> SkipCounts {
        self.skip_counts
    }

    /// Apply everything to PG inside one transaction. Returns total rows
    /// written (sum of affected per kind). Rows are removed from the batch
    /// only after the transaction commits, so a failed flush can be retried
    /// without losing accepted frames or landing half a settlement.
    pub async fn flush(&mut self, pool: &PgPool) -> anyhow::Result<usize> {
        anyhow::ensure!(self.adl_preparations.is_empty() || self.len() == self.adl_preparations.len(),
            "ADL preparations require their own writer batch");
        anyhow::ensure!(self.pending_funding.is_none() || self.len() == 1,
            "funding settlement requires its own writer batch");
        let mut tx = pool.begin().await?;
        let mut total = 0;

        let mut fill_clamps = 0;
        if !self.upserts.is_empty() {
            let (rows, clamped) = flush_upserts(&mut *tx, &self.upserts).await?;
            total += rows;
            fill_clamps += clamped;
        }
        if !self.fills.is_empty() {
            let (rows, clamped) = flush_order_fills(&mut *tx, &self.fills).await?;
            total += rows;
            fill_clamps += clamped;
        }
        if !self.accounts.is_empty() {
            total += flush_accounts(&mut *tx, &self.accounts).await?;
        }
        let mut trade_id_collisions = 0;
        if !self.trades.is_empty() {
            let (rows, collisions) = flush_trades(&mut *tx, &self.trades).await?;
            total += rows;
            trade_id_collisions = collisions;
        }
        if !self.trade_fills.is_empty() {
            total += flush_trade_fills(&mut *tx, &self.trade_fills).await?;
        }
        if !self.external_order_ids.is_empty() {
            // A trigger child is committed before the matcher can receive it.
            sqlx::query(
                "UPDATE orders_active SET trigger_match_seen = true
                 WHERE source = 3 AND status = 1 AND NOT trigger_match_seen AND id = ANY($1)",
            )
            .bind(&self.external_order_ids)
            .execute(&mut *tx)
            .await?;
        }
        if !self.matching_events.is_empty() {
            total += flush_matching_events(&mut *tx, &self.matching_events).await?;
        }
        if !self.position_ops.is_empty() {
            total += flush_positions(&mut *tx, &self.position_ops).await?;
        }
        // Transfers before account snapshots: a TransferApplied frame's
        // snapshot is written only if that frame moved its row to Done, and
        // then through the same version-guarded merge as plain snapshots.
        let mut moved = Vec::new();
        if !self.transfers.is_empty() {
            let (rows, moved_idx) = apply_transfers(&mut tx, &self.transfers).await?;
            total += rows;
            moved = moved_idx;
        }
        let risk_accounts = with_moved_snapshots(&self.risk_accounts, &self.transfers, &moved);
        if !risk_accounts.is_empty() {
            total += flush_risk_accounts(&mut *tx, &risk_accounts).await?;
        }
        for &(order, delta) in &self.insurance_settlements {
            crate::pg::insurance::settle(&mut tx, order, delta).await?;
            total += 1;
        }
        if self.insurance_fund_delta_atoms != 0 {
            let delta = i64::try_from(self.insurance_fund_delta_atoms)?;
            sqlx::query(
                "UPDATE insurance_fund SET balance_atoms = balance_atoms + $1, updated_at = NOW() WHERE id = 1",
            )
            .bind(delta)
            .execute(&mut *tx)
            .await?;
            total += 1;
        }
        if let Some(f) = self.pending_funding {
            total += apply_funding_settlement(&mut tx, &f).await?;
        }
        if !self.adl_preparations.is_empty() {
            total += crate::pg::adl::record_preparations(&mut tx, &self.adl_preparations).await?;
        }
        if !self.pending_max_seq.is_empty() {
            flush_checkpoints(&mut tx, &self.pending_max_seq, self.lane).await?;
        }
        tx.commit().await?;
        if trade_id_collisions > 0 {
            self.trade_id_collisions += trade_id_collisions;
            tracing::error!(
                collisions = trade_id_collisions,
                total = self.trade_id_collisions,
                "trade frames for a (symbol, trade_id) that already holds another trade: stored row kept"
            );
        }
        if fill_clamps > 0 {
            self.fill_clamps += fill_clamps;
            tracing::error!(
                clamped = fill_clamps,
                total = self.fill_clamps,
                "order fills past the order quantity stored clamped to the quantity"
            );
        }

        // COMMIT succeeded → promote the batch's checkpoint into the floor.
        for (publisher_id, seq) in self.pending_max_seq.drain() {
            let floor = self.applied_seq.entry(publisher_id).or_insert(0);
            if seq > *floor {
                *floor = seq;
            }
        }

        self.upserts.clear();
        self.fills.clear();
        self.accounts.clear();
        self.trades.clear();
        self.trade_fills.clear();
        self.matching_events.clear();
        self.external_order_ids.clear();
        self.position_ops.clear();
        self.risk_accounts.clear();
        self.transfers.clear();
        self.adl_preparations.clear();
        self.insurance_settlements.clear();
        self.insurance_fund_delta_atoms = 0;
        self.pending_funding = None;

        Ok(total)
    }
}

/// In-place "keep last by key" dedup. Preserves order of the surviving rows
/// (the position of the LAST occurrence). Used because PG's ON CONFLICT DO
/// UPDATE refuses batches where the same target row appears twice.
#[cfg(test)]
pub(crate) fn dedup_keep_last_by_id<T, F: Fn(&T) -> i64>(rows: Vec<T>, key: F) -> Vec<T> {
    use std::collections::HashMap;
    let mut keep: HashMap<i64, usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        keep.insert(key(r), i);
    }
    let mut keep_idx: Vec<usize> = keep.into_values().collect();
    keep_idx.sort_unstable();
    let mut out = Vec::with_capacity(keep_idx.len());
    for (i, r) in rows.into_iter().enumerate() {
        if keep_idx.binary_search(&i).is_ok() {
            out.push(r);
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn dedup_accounts_keep_last(rows: Vec<AccountRow>) -> Vec<AccountRow> {
    use std::collections::HashMap;
    let mut keep: HashMap<(i64, String), usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        keep.insert((r.user_id, r.asset.clone()), i);
    }
    let mut keep_idx: Vec<usize> = keep.into_values().collect();
    keep_idx.sort_unstable();
    let mut out = Vec::with_capacity(keep_idx.len());
    for (i, r) in rows.into_iter().enumerate() {
        if keep_idx.binary_search(&i).is_ok() {
            out.push(r);
        }
    }
    out
}

/// One row per order id, the most advanced state of those in the batch:
/// a terminal status beats a live one, then the larger filled quantity
/// wins, then any status beats `pending`, then the later frame. Frames can
/// arrive out of order (several publisher threads share the persist
/// queue), so "last" alone could pick an older state. Returned indices are
/// ascending.
pub(crate) fn dedup_most_advanced_indices<T, F>(rows: &[T], key: F) -> Vec<usize>
where
    F: Fn(&T) -> (i64, i16, i64),
{
    use std::collections::HashMap;
    let rank = |i: usize| {
        let (_, status, filled_atoms) = key(&rows[i]);
        (
            is_terminal_code(status),
            filled_atoms,
            status != i16::from(OrderStatus::Pending.code()),
        )
    };
    let mut keep: HashMap<i64, usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        let id = key(r).0;
        match keep.get(&id) {
            Some(&j) if rank(j) > rank(i) => {}
            _ => {
                keep.insert(id, i);
            }
        }
    }
    let mut keep_idx: Vec<usize> = keep.into_values().collect();
    keep_idx.sort_unstable();
    keep_idx
}

pub(crate) fn dedup_account_indices_keep_last(rows: &[AccountRow]) -> Vec<usize> {
    use std::collections::HashMap;
    let mut keep: HashMap<(i64, &str), usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        keep.insert((r.user_id, r.asset.as_str()), i);
    }
    let mut keep_idx: Vec<usize> = keep.into_values().collect();
    keep_idx.sort_unstable();
    keep_idx
}

/// Whether the batch holds a funding settlement (callers flush before
/// AND after pushing one — see PgWriteBatch::pending_funding ordering).
impl PgWriteBatch {
    pub fn has_pending_funding(&self) -> bool {
        self.pending_funding.is_some()
    }
}
