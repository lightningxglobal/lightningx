use super::*;

mod push;

#[derive(Default)]
pub struct PgWriteBatch {
    /// At most ONE funding settlement per batch, and it must be the only
    /// margin-relevant content: the caller flushes the running batch
    /// BEFORE pushing a FundingSettled frame so the settlement sees
    /// exactly the positions as of its sequence point (S3.3 ordering).
    pub(crate) pending_funding: Option<lightning_transport::wire::persist_event::FundingSettledPayload>,
    pub(crate) upserts: Vec<UpsertRow>,
    /// Status / reason / fill changes (`OrderFillV2` frames).
    pub(crate) fills: Vec<FillRow>,
    pub(crate) accounts: Vec<AccountRow>,
    pub(crate) trades: Vec<TradeRow>,
    pub(crate) trade_side_pnl: Vec<lightning_transport::wire::persist_event::TradeSidePnlPayload>,
    pub(crate) matching_events: Vec<MatchingEventRow>,
    pub(crate) position_ops: Vec<PositionOp>,
    pub(crate) risk_accounts: Vec<RiskAccountRow>,
    /// Transfers to mark Done; a transfer's account snapshot is written
    /// only when its row moves.
    pub(crate) transfers: Vec<TransferAppliedRow>,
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
    /// Orders stored without their client order id because another order
    /// already held it (committed flushes only).
    pub coid_conflicts: u64,
    /// Fill frames whose fill passed the order's quantity, stored clamped
    /// to the quantity (committed flushes only). Nonzero = a publisher bug.
    pub fill_clamps: u64,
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

    pub fn len(&self) -> usize {
        self.upserts.len()
            + self.fills.len()
            + self.accounts.len()
            + self.trades.len()
            + self.trade_side_pnl.len()
            + self.matching_events.len()
            + self.position_ops.len()
            + self.risk_accounts.len()
            + self.transfers.len()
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
        let mut tx = pool.begin().await?;
        let mut total = 0;

        let mut coid_conflicts = 0;
        let mut fill_clamps = 0;
        if !self.upserts.is_empty() {
            let (rows, conflicts, clamped) = flush_upserts(&mut *tx, &self.upserts).await?;
            total += rows;
            coid_conflicts = conflicts;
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
        // Side rows before trades: see the UPDATE below.
        if !self.trade_side_pnl.is_empty() {
            let buys: Vec<_> = self.trade_side_pnl.iter().map(|p| p.buy_order_id).collect();
            let sells: Vec<_> = self.trade_side_pnl.iter().map(|p| p.sell_order_id).collect();
            let orders: Vec<_> = self.trade_side_pnl.iter().map(|p| p.order_id).collect();
            let pnl: Vec<_> = self.trade_side_pnl.iter().map(|p| p.realized_pnl_atoms).collect();
            let fees: Vec<_> = self.trade_side_pnl.iter().map(|p| p.fee_atoms).collect();
            total += sqlx::query(
                "INSERT INTO trade_side_pnl (buy_order_id, sell_order_id, order_id, realized_pnl_atoms, fee_atoms)
                 SELECT * FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[], $5::bigint[])
                 ON CONFLICT (buy_order_id, sell_order_id, order_id) DO NOTHING",
            )
            .bind(&buys).bind(&sells).bind(&orders).bind(pnl).bind(&fees)
            .execute(&mut *tx).await?.rows_affected() as usize;
            // Trade rows stored by an earlier flush take each side's fee;
            // this batch's trade rows (inserted below) and later ones read
            // it in flush_trades, so the common case writes each row once.
            // Unchanged fees (a replay) write nothing.
            sqlx::query(
                "UPDATE trades t
                    SET buy_fee_atoms  = COALESCE(s.buy_fee, t.buy_fee_atoms),
                        sell_fee_atoms = COALESCE(s.sell_fee, t.sell_fee_atoms)
                   FROM (SELECT b, s,
                                MAX(fee) FILTER (WHERE o = b) AS buy_fee,
                                MAX(fee) FILTER (WHERE o = s) AS sell_fee
                           FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[])
                                AS u(b, s, o, fee)
                          GROUP BY b, s) s
                  WHERE t.buy_order_id = s.b AND t.sell_order_id = s.s
                    AND (t.buy_fee_atoms, t.sell_fee_atoms) IS DISTINCT FROM
                        (COALESCE(s.buy_fee, t.buy_fee_atoms), COALESCE(s.sell_fee, t.sell_fee_atoms))",
            )
            .bind(buys).bind(sells).bind(orders).bind(fees)
            .execute(&mut *tx).await?;
        }
        if !self.trades.is_empty() {
            total += flush_trades(&mut *tx, &self.trades).await?;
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
        if !self.pending_max_seq.is_empty() {
            flush_checkpoints(&mut tx, &self.pending_max_seq, self.lane).await?;
        }
        tx.commit().await?;
        if coid_conflicts > 0 {
            self.coid_conflicts += coid_conflicts;
            warn_coid_conflicts(self.coid_conflicts);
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
        self.trade_side_pnl.clear();
        self.matching_events.clear();
        self.position_ops.clear();
        self.risk_accounts.clear();
        self.transfers.clear();
        self.insurance_fund_delta_atoms = 0;
        self.pending_funding = None;

        Ok(total)
    }
}

/// At most one warning per 10 s for client order id conflicts.
fn warn_coid_conflicts(total: u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let last = LAST.load(Ordering::Relaxed);
    if now >= last + 10 && LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        tracing::warn!(
            total,
            "orders stored without their client order id: another order already holds it"
        );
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
        (is_terminal_code(status), filled_atoms, status != i16::from(OrderStatus::Pending.code()))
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
