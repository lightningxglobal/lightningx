use super::*;

/// The writer lane a frame belongs to. Frames that touch the same row always
/// map to the same lane, which keeps their order; funding and insurance-fund
/// frames stay on lane 0.
pub(super) fn lane_of(frame: &PersistFrame, lanes: usize) -> usize {
    let key = match frame.kind() {
        Some(PersistKind::OrderUpsertV2) => frame.as_order_upsert_v2().map(|p| p.id),
        Some(PersistKind::OrderFillV2) => frame.as_order_fill_v2().map(|p| p.id),
        Some(PersistKind::OrderFillV3) => frame.as_order_fill_v3().map(|p| p.id),
        // A trade and its fills share a lane, so one lane sees every frame
        // of a (symbol, trade_id) key and can tell a collision.
        Some(PersistKind::TradeInsertV2) => frame.as_trade_insert_v2().map(|p| p.trade_id as i64),
        Some(PersistKind::FillInsert) => frame.as_fill_insert().map(|p| p.trade_id as i64),
        Some(PersistKind::MatchingEvent) => frame.as_matching_event().map(|p| p.sequence as i64),
        Some(PersistKind::AccountSet) => frame.as_account_set().map(|p| p.user_id),
        Some(PersistKind::PositionUpsert) => frame.as_position_upsert().map(|p| p.user_id),
        Some(PersistKind::PositionDelete) => frame.as_position_delete().map(|p| p.user_id),
        Some(PersistKind::RiskAccountSet) => frame.as_risk_account_set().map(|p| p.user_id),
        Some(PersistKind::TransferApplied) => frame.as_transfer_applied().map(|p| p.user_id),
        Some(PersistKind::AdlPrepare) => frame.as_adl_prepare().map(|p| p.user_id),
        _ => None,
    };
    key.map_or(0, |key| key.rem_euclid(lanes as i64) as usize)
}

/// Several [`PgWriteBatch`] writers fed from one frame stream. Each lane
/// applies every kind of frame in its own transaction on its own
/// connection, and all lanes flush together.
pub struct PgWriteLanes {
    pub(super) lanes: Vec<PgWriteBatch>,
    group: WriteGroup,
    /// Highest sequence routed so far, per publisher.
    pub(super) dispatched: std::collections::HashMap<u16, u64>,
    pub duplicate_seq_frames: u64,
    pub seq_gap_frames: u64,
    pub publisher_restarts: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteGroup {
    Ledger,
    AdlPrepare,
    Funding,
}

impl WriteGroup {
    fn for_frame(frame: &PersistFrame) -> Self {
        match frame.kind() {
            Some(PersistKind::AdlPrepare) => Self::AdlPrepare,
            Some(PersistKind::FundingSettled) => Self::Funding,
            _ => Self::Ledger,
        }
    }
}

impl PgWriteLanes {
    /// Resume `lanes` writers from the committed checkpoints. If the stored
    /// rows are for a different lane count, every lane restarts from the
    /// lowest stored sequence of its publisher and the rows are rewritten.
    pub async fn load(pool: &PgPool, lanes: usize) -> anyhow::Result<Self> {
        use std::collections::HashMap;
        let rows: Vec<(i32, i64)> =
            sqlx::query_as("SELECT publisher_id, last_seq FROM persist_checkpoints")
                .fetch_all(pool)
                .await?;
        let mut stored: HashMap<u16, HashMap<usize, u64>> = HashMap::new();
        for (id, seq) in rows {
            stored
                .entry(id as u16)
                .or_default()
                .insert((id >> 16) as usize, seq.max(0) as u64);
        }
        let mut batches: Vec<PgWriteBatch> = (0..lanes)
            .map(|lane| PgWriteBatch {
                lane: lane as u16,
                ..PgWriteBatch::default()
            })
            .collect();
        let mut dispatched = HashMap::new();
        for (publisher_id, by_lane) in stored {
            let lowest = by_lane.values().copied().min().unwrap_or(0);
            let same_layout = by_lane.len() == lanes && by_lane.keys().all(|&lane| lane < lanes);
            if !same_layout {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM persist_checkpoints WHERE (publisher_id & 65535) = $1")
                    .bind(i32::from(publisher_id))
                    .execute(&mut *tx)
                    .await?;
                for lane in 0..lanes {
                    sqlx::query(
                        "INSERT INTO persist_checkpoints (publisher_id, last_seq, updated_at) VALUES ($1, $2, NOW())",
                    )
                    .bind(checkpoint_key(publisher_id, lane as u16))
                    .bind(lowest as i64)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
            }
            for (lane, batch) in batches.iter_mut().enumerate() {
                let floor = if same_layout { by_lane[&lane] } else { lowest };
                batch.applied_seq.insert(publisher_id, floor);
            }
            dispatched.insert(publisher_id, lowest);
        }
        Ok(Self {
            lanes: batches,
            group: WriteGroup::Ledger,
            dispatched,
            duplicate_seq_frames: 0,
            seq_gap_frames: 0,
            publisher_restarts: 0,
        })
    }

    /// Group adjacent ADL preparations and give each funding settlement its
    /// own transaction. Both operate on the preceding committed ledger.
    pub fn requires_flush_before(&self, frame: &PersistFrame) -> bool {
        let next = WriteGroup::for_frame(frame);
        (self.group != next || next == WriteGroup::Funding) && !self.is_empty()
    }

    /// Route one frame to its lane. Returns false for duplicates and
    /// malformed frames.
    pub fn push(&mut self, frame: &PersistFrame) -> bool {
        self.route(frame, None)
    }

    /// Advance dedup and recovery state without storing an event history row.
    pub fn admit_external_event(&mut self, frame: &PersistFrame) -> bool {
        let Some(event) = frame.as_matching_event() else { return false };
        self.route(frame, Some(event.order_id))
    }

    fn route(&mut self, frame: &PersistFrame, external_order: Option<i64>) -> bool {
        assert!(!self.requires_flush_before(frame), "flush before crossing a writer group");
        self.group = WriteGroup::for_frame(frame);
        // Keep the seen marker on the same transaction lane as the order.
        let lane = match external_order {
            Some(id) => id.rem_euclid(self.lanes.len() as i64) as usize,
            None => lane_of(frame, self.lanes.len()),
        };
        let (publisher_id, seq) = (frame.publisher_id, frame.seq);
        if seq == 0 {
            tracing::warn!("seq=0 frame from publisher {publisher_id} -- applying without dedup");
            return self.lanes[lane].push_routed(frame, external_order);
        }
        let last = self.dispatched.get(&publisher_id).copied().unwrap_or(0);
        if seq <= last {
            self.duplicate_seq_frames += 1;
            return false;
        }
        let jump = seq - last;
        if last > 0 && jump > 1 {
            if jump > JOURNAL_RESTART_JUMP {
                self.publisher_restarts += 1;
            } else {
                self.seq_gap_frames += jump - 1;
            }
        }
        self.dispatched.insert(publisher_id, seq);
        let batch = &mut self.lanes[lane];
        // After an unclean stop a lane may be ahead of the others.
        if seq <= batch.applied_seq.get(&publisher_id).copied().unwrap_or(0) {
            self.duplicate_seq_frames += 1;
            return false;
        }
        batch.push_routed(frame, external_order)
    }

    pub fn len(&self) -> usize {
        self.lanes.iter().map(PgWriteBatch::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.lanes.iter().all(PgWriteBatch::is_empty)
    }

    pub fn skipped(&self) -> u64 {
        self.lanes.iter().map(PgWriteBatch::skipped).sum()
    }

    /// Trade frames whose (symbol, trade_id) already held another trade, all lanes.
    pub fn trade_id_collisions(&self) -> u64 {
        self.lanes.iter().map(|lane| lane.trade_id_collisions).sum()
    }

    /// Order fills clamped to the order quantity, all lanes.
    pub fn fill_clamps(&self) -> u64 {
        self.lanes.iter().map(|lane| lane.fill_clamps).sum()
    }

    pub fn skip_counts(&self) -> SkipCounts {
        self.lanes
            .iter()
            .fold(SkipCounts::default(), |sum, lane| sum + lane.skip_counts())
    }

    /// Flush every lane at once. Every frame routed so far is in some
    /// lane's batch, so each lane checkpoints the same sequence. A lane
    /// that fails keeps its rows and checkpoint for the next flush.
    pub async fn flush(&mut self, pool: &PgPool) -> anyhow::Result<usize> {
        let dispatched = &self.dispatched;
        let flushes = self.lanes.iter_mut().filter_map(|lane| {
            for (&publisher_id, &seq) in dispatched {
                if seq > lane.applied_seq.get(&publisher_id).copied().unwrap_or(0) {
                    lane.pending_max_seq.insert(publisher_id, seq);
                }
            }
            (!lane.is_empty() || !lane.pending_max_seq.is_empty()).then(|| lane.flush(pool))
        });
        let mut written = 0;
        let mut failed = None;
        for result in futures::future::join_all(flushes).await {
            match result {
                Ok(rows) => written += rows,
                Err(error) => failed = Some(error),
            }
        }
        failed.map_or(Ok(written), Err)
    }
}
