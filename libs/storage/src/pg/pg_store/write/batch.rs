use super::*;

#[derive(Default)]
pub struct PgWriteBatch {
    /// At most ONE funding settlement per batch, and it must be the only
    /// margin-relevant content: the caller flushes the running batch
    /// BEFORE pushing a FundingSettled frame so the settlement sees
    /// exactly the positions as of its sequence point (S3.3 ordering).
    pub(crate) pending_funding: Option<lightning_transport::wire::persist_event::FundingSettledPayload>,
    pub(crate) upserts: Vec<UpsertRow>,
    pub(crate) deletes: Vec<i64>,
    pub(crate) fills: Vec<FillRow>,
    pub(crate) accounts: Vec<AccountRow>,
    pub(crate) trades: Vec<TradeRow>,
    pub(crate) trade_side_pnl: Vec<lightning_transport::wire::persist_event::TradeSidePnlPayload>,
    pub(crate) matching_events: Vec<MatchingEventRow>,
    pub(crate) position_ops: Vec<PositionOp>,
    pub(crate) risk_accounts: Vec<RiskAccountRow>,
    /// Absolute fund balance — last one in the batch wins.
    pub(crate) insurance_fund_atoms: Option<i64>,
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
            + self.deletes.len()
            + self.fills.len()
            + self.accounts.len()
            + self.trades.len()
            + self.trade_side_pnl.len()
            + self.matching_events.len()
            + self.position_ops.len()
            + self.risk_accounts.len()
            + usize::from(self.insurance_fund_atoms.is_some())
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

    /// Drop any buffered rows but preserve the `skipped` counter. Used by
    /// the writer loop after a flush error: we discard the in-flight batch
    /// (to avoid an infinite retry loop on a poison frame) without losing
    /// the lifetime stats.
    pub fn clear_payloads(&mut self) {
        self.upserts.clear();
        self.deletes.clear();
        self.fills.clear();
        self.accounts.clear();
        self.trades.clear();
        self.trade_side_pnl.clear();
        self.matching_events.clear();
        // Dropped frames were never applied — the checkpoint must not
        // advance past them (redelivery will re-admit; at-least-once on
        // the explicit poison-drop path).
        self.pending_max_seq.clear();
    }

    /// Accept one frame into the batch. Returns false when the frame is
    /// malformed and was skipped (still safe to keep batching).
    pub fn push(&mut self, frame: &PersistFrame) -> bool {
        if !self.admit_seq(frame.publisher_id, frame.seq) {
            return false;
        }
        self.push_admitted(frame)
    }

    /// Decode one frame that already passed sequence admission.
    pub(crate) fn push_admitted(&mut self, frame: &PersistFrame) -> bool {
        match frame.kind() {
            Some(PersistKind::OrderUpsert) => match frame.as_order_upsert() {
                Some(p) => self.push_upsert(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::OrderDelete) => match frame.as_order_delete() {
                Some(p) => {
                    self.push_delete(&p);
                    true
                }
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::OrderFillUpdate) => match frame.as_order_fill_update() {
                Some(p) => self.push_fill(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::AccountSet) => match frame.as_account_set() {
                Some(p) => self.push_account(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::TradeInsert) => match frame.as_trade_insert() {
                Some(p) => self.push_trade(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::MatchingEvent) => match frame.as_matching_event() {
                Some(p) => self.push_matching_event(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::PositionUpsert) => match frame.as_position_upsert() {
                Some(p) => {
                    let side = match lightning_domain::risk::PositionSide::from_u8(p.side) {
                        Some(s) => s.as_db_str(),
                        None => {
                            self.skipped += 1;
                            self.skip_counts.payload_decode_failed += 1;
                            return false;
                        }
                    };
                    self.position_ops.push(PositionOp::Upsert {
                        user_id: p.user_id,
                        symbol: lightning_transport::wire::persist_event::unpack_str(&p.symbol)
                            .to_string(),
                        side,
                        qty_lots: p.qty_lots,
                        entry_price_ticks: p.entry_price_ticks,
                        leverage: p.leverage as i16,
                        used_margin_atoms: p.used_margin_atoms,
                        cost_atoms: p.cost_atoms,
                    });
                    true
                }
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::PositionDelete) => match frame.as_position_delete() {
                Some(p) => {
                    self.position_ops.push(PositionOp::Delete {
                        user_id: p.user_id,
                        symbol: lightning_transport::wire::persist_event::unpack_str(&p.symbol)
                            .to_string(),
                    });
                    true
                }
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::RiskAccountSet) => match frame.as_risk_account_set() {
                Some(p) => {
                    let status = match lightning_domain::risk::RiskStatus::from_u8(p.status) {
                        Some(s) => s.as_db_str(),
                        None => {
                            self.skipped += 1;
                            self.skip_counts.payload_decode_failed += 1;
                            return false;
                        }
                    };
                    self.risk_accounts.push(RiskAccountRow {
                        user_id: p.user_id,
                        equity_atoms: p.equity_atoms,
                        used_margin_atoms: p.used_margin_atoms,
                        order_margin_atoms: p.order_margin_atoms,
                        status,
                    });
                    true
                }
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::TradeSidePnl) => {
                let Some(payload) = frame.as_trade_side_pnl() else {
                    return false;
                };
                self.trade_side_pnl.push(payload);
                true
            }
            Some(PersistKind::FundingSettled) => match frame.as_funding_settled() {
                Some(p) => {
                    // The caller (pg-writer main loop) guarantees batch
                    // isolation; a second funding in one batch is a bug.
                    debug_assert!(self.pending_funding.is_none());
                    self.pending_funding = Some(p);
                    true
                }
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::InsuranceFundSet) => match frame.as_insurance_fund_set() {
                Some(p) => {
                    // Absolute value: the batch's last frame wins.
                    self.insurance_fund_atoms = Some(p.balance_atoms);
                    true
                }
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::InsuranceFundDelta) => {
                let Some(delta) = frame.as_insurance_fund_delta() else {
                    return false;
                };
                self.insurance_fund_delta_atoms += i128::from(delta);
                true
            }
            None => {
                self.skipped += 1;
                self.skip_counts.unknown_kind += 1;
                false
            }
        }
    }

    pub(crate) fn push_upsert(&mut self, p: &OrderUpsertPayload) -> bool {
        let id: i64 = p.id;
        let user_id: i64 = p.user_id;
        let side: u8 = p.side;
        let status_code: u8 = p.status;
        let price: f64 = p.price;
        let qty: f64 = p.qty;
        let filled: f64 = p.filled;
        let freeze_price: f64 = p.freeze_price;
        let created_at_ms: i64 = p.created_at_ms;
        let Some(status) = status_str(status_code) else {
            self.skipped += 1;
            self.skip_counts.upsert_bad_status += 1;
            return false;
        };
        let Some(created_at) = from_unix_ms(created_at_ms) else {
            self.skipped += 1;
            self.skip_counts.upsert_bad_timestamp += 1;
            return false;
        };
        let symbol = unpack_str(&p.symbol).to_owned();
        let order_type = unpack_str(&p.order_type).to_owned();
        let coid = unpack_str(&p.client_order_id).to_owned();
        if symbol.is_empty() || order_type.is_empty() {
            self.skipped += 1;
            self.skip_counts.upsert_empty_string += 1;
            return false;
        }
        // price=0 is the documented sentinel for "market order" (NULL in PG).
        let pg_price = if price == 0.0 { None } else { Some(price) };
        let coid_opt = if coid.is_empty() { None } else { Some(coid) };
        let (Some(quantity_atoms), Some(filled_atoms)) = (to_atoms(qty), to_atoms(filled)) else {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        };
        let price_atoms = match pg_price {
            None => None,
            Some(v) => match to_atoms(v) {
                Some(a) => Some(a),
                None => {
                    self.skipped += 1;
                    self.skip_counts.amount_atoms_invalid += 1;
                    return false;
                }
            },
        };
        let Some(freeze_price_atoms) = to_atoms(freeze_price) else {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        };
        self.upserts.push(UpsertRow {
            id,
            user_id,
            symbol,
            side: side_str(side),
            order_type,
            price: pg_price,
            quantity: qty,
            filled,
            price_atoms,
            quantity_atoms,
            filled_atoms,
            status,
            freeze_price_atoms,
            client_order_id: coid_opt,
            created_at,
        });
        true
    }

    pub(crate) fn push_delete(&mut self, p: &OrderDeletePayload) {
        let id: i64 = p.id;
        self.deletes.push(id);
    }

    pub(crate) fn push_fill(&mut self, p: &OrderFillUpdatePayload) -> bool {
        let id: i64 = p.id;
        let filled: f64 = p.filled;
        let Some(status) = status_str(p.status) else {
            self.skipped += 1;
            self.skip_counts.fill_bad_status += 1;
            return false;
        };
        let Some(filled_atoms) = to_atoms(filled) else {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        };
        self.fills.push(FillRow {
            id,
            filled,
            filled_atoms,
            status,
        });
        true
    }

    pub(crate) fn push_account(&mut self, p: &AccountSetPayload) -> bool {
        let user_id: i64 = p.user_id;
        let balance: f64 = p.balance;
        let frozen: f64 = p.frozen;
        let mut balance_atoms: i64 = p.balance_atoms;
        let mut frozen_atoms: i64 = p.frozen_atoms;
        let asset = unpack_str(&p.asset).to_owned();
        if asset.is_empty() {
            self.skipped += 1;
            self.skip_counts.account_empty_asset += 1;
            return false;
        }
        if balance_atoms == 0 && balance != 0.0 {
            balance_atoms = match AmountAtoms::from_f64_round(balance) {
                Ok(v) => v.atoms(),
                Err(_) => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    return false;
                }
            };
        }
        if frozen_atoms == 0 && frozen != 0.0 {
            frozen_atoms = match AmountAtoms::from_f64_round(frozen) {
                Ok(v) => v.atoms(),
                Err(_) => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    return false;
                }
            };
        }
        self.accounts.push(AccountRow {
            user_id,
            asset,
            balance_atoms,
            frozen_atoms,
        });
        true
    }

    pub(crate) fn push_trade(&mut self, p: &TradeInsertPayload) -> bool {
        let buy_order_id: i64 = p.buy_order_id;
        let sell_order_id: i64 = p.sell_order_id;
        let price: f64 = p.price;
        let qty: f64 = p.qty;
        let ts_ms: i64 = p.ts_ms;
        let symbol = unpack_str(&p.symbol).to_owned();
        if symbol.is_empty() {
            self.skipped += 1;
            self.skip_counts.trade_empty_symbol += 1;
            return false;
        }
        let Some(created_at) = from_unix_ms(ts_ms) else {
            self.skipped += 1;
            self.skip_counts.trade_bad_timestamp += 1;
            return false;
        };
        let (Some(price_atoms), Some(qty_atoms)) = (to_atoms(price), to_atoms(qty)) else {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        };
        self.trades.push(TradeRow {
            buy_order_id,
            sell_order_id,
            symbol,
            price,
            qty,
            price_atoms,
            qty_atoms,
            created_at,
        });
        true
    }

    pub(crate) fn push_matching_event(&mut self, p: &MatchingEventPayload) -> bool {
        let sequence = p.sequence;
        let response_stream_id = p.response_stream_id;
        let event_kind = p.event_kind;
        let order_id = p.order_id;
        let client_order_id = p.client_order_id;
        let participant_id = p.participant_id;
        let counterparty_order_id = p.counterparty_order_id;
        let price_ticks = p.price_ticks;
        let quantity_lots = p.quantity_lots;
        let remaining_lots = p.remaining_lots;
        let ts_ns = p.ts_ns;
        let symbol = unpack_str(&p.symbol).to_owned();
        if symbol.is_empty() {
            self.skipped += 1;
            self.skip_counts.matching_empty_symbol += 1;
            return false;
        }
        if sequence > i64::MAX as u64 || ts_ns > i64::MAX as u64 {
            self.skipped += 1;
            self.skip_counts.matching_bad_timestamp += 1;
            return false;
        }
        self.matching_events.push(MatchingEventRow {
            sequence: sequence as i64,
            response_stream_id,
            event_kind: event_kind as i16,
            order_id,
            client_order_id,
            participant_id,
            counterparty_order_id,
            symbol,
            price_ticks,
            quantity_lots,
            remaining_lots,
            ts_ns: ts_ns as i64,
        });
        true
    }

    /// Public hook for backfill: stage a fully-decoded row from Redis
    /// into the upsert buffer without going through PersistFrame parsing.
    /// Used by `backfill_from_redis` below.
    #[allow(clippy::too_many_arguments)]
    pub fn push_upsert_row(
        &mut self,
        id: i64,
        user_id: i64,
        symbol: String,
        side: &'static str,
        order_type: String,
        price: Option<f64>,
        quantity: f64,
        filled: f64,
        status: &'static str,
        freeze_price: f64,
        client_order_id: Option<String>,
        created_at: DateTime<Utc>,
    ) -> bool {
        let quantity_atoms = match to_atoms(quantity) {
            Some(v) => v,
            None => {
                tracing::warn!("push_upsert_row: to_atoms failed for quantity, skipping");
                return false;
            }
        };
        let filled_atoms = match to_atoms(filled) {
            Some(v) => v,
            None => {
                tracing::warn!("push_upsert_row: to_atoms failed for filled, skipping");
                return false;
            }
        };
        let freeze_price_atoms = match to_atoms(freeze_price) {
            Some(v) => v,
            None => {
                tracing::warn!("push_upsert_row: to_atoms failed for freeze_price, skipping");
                return false;
            }
        };
        let price_atoms = price.and_then(to_atoms);
        self.upserts.push(UpsertRow {
            id,
            user_id,
            symbol,
            side,
            order_type,
            price,
            quantity,
            filled,
            price_atoms,
            quantity_atoms,
            filled_atoms,
            status,
            freeze_price_atoms,
            client_order_id,
            created_at,
        });
        true
    }

    /// Apply everything to PG inside one transaction. Returns total rows
    /// written (sum of affected per kind). Rows are removed from the batch
    /// only after the transaction commits, so a failed flush can be retried
    /// without losing accepted frames or landing half a settlement.
    pub async fn flush(&mut self, pool: &PgPool) -> anyhow::Result<usize> {
        let mut tx = pool.begin().await?;
        let mut total = 0;

        if !self.upserts.is_empty() {
            total += flush_upserts(&mut *tx, &self.upserts).await?;
        }
        if !self.deletes.is_empty() {
            total += flush_deletes(&mut *tx, &self.deletes).await?;
        }
        if !self.fills.is_empty() {
            total += flush_fills(&mut *tx, &self.fills).await?;
        }
        if !self.accounts.is_empty() {
            total += flush_accounts(&mut *tx, &self.accounts).await?;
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
        if !self.risk_accounts.is_empty() {
            total += flush_risk_accounts(&mut *tx, &self.risk_accounts).await?;
        }
        if let Some(balance) = self.insurance_fund_atoms {
            sqlx::query(
                "UPDATE insurance_fund SET balance_atoms = $1, updated_at = NOW() WHERE id = 1",
            )
            .bind(balance)
            .execute(&mut *tx)
            .await?;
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
        if !self.trade_side_pnl.is_empty() {
            let buys: Vec<_> = self.trade_side_pnl.iter().map(|p| p.buy_order_id).collect();
            let sells: Vec<_> = self.trade_side_pnl.iter().map(|p| p.sell_order_id).collect();
            let orders: Vec<_> = self.trade_side_pnl.iter().map(|p| p.order_id).collect();
            let pnl: Vec<_> = self.trade_side_pnl.iter().map(|p| p.realized_pnl_atoms).collect();
            total += sqlx::query(
                "INSERT INTO trade_side_pnl (buy_order_id, sell_order_id, order_id, realized_pnl_atoms)
                 SELECT * FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[])
                 ON CONFLICT (buy_order_id, sell_order_id, order_id) DO NOTHING",
            )
            .bind(buys).bind(sells).bind(orders).bind(pnl)
            .execute(&mut *tx).await?.rows_affected() as usize;
        }
        if let Some(f) = self.pending_funding {
            total += apply_funding_settlement(&mut tx, &f).await?;
        }
        if !self.pending_max_seq.is_empty() {
            flush_checkpoints(&mut tx, &self.pending_max_seq, self.lane).await?;
        }
        tx.commit().await?;

        // COMMIT succeeded → promote the batch's checkpoint into the floor.
        for (publisher_id, seq) in self.pending_max_seq.drain() {
            let floor = self.applied_seq.entry(publisher_id).or_insert(0);
            if seq > *floor {
                *floor = seq;
            }
        }

        self.upserts.clear();
        self.deletes.clear();
        self.fills.clear();
        self.accounts.clear();
        self.trades.clear();
        self.trade_side_pnl.clear();
        self.matching_events.clear();
        self.position_ops.clear();
        self.risk_accounts.clear();
        self.insurance_fund_atoms = None;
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

pub(crate) fn dedup_keep_last_indices_by_id<T, F: Fn(&T) -> i64>(rows: &[T], key: F) -> Vec<usize> {
    use std::collections::HashMap;
    let mut keep: HashMap<i64, usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        keep.insert(key(r), i);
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
