use super::*;

/// Decode a margin-account snapshot; None for an unknown status code.
fn risk_account_row(
    p: &lightning_transport::wire::persist_event::RiskAccountSetPayload,
) -> Option<RiskAccountRow> {
    let status = lightning_domain::risk::RiskStatus::from_u8(p.status)?.as_db_str();
    Some(RiskAccountRow {
        user_id: p.user_id,
        equity_atoms: p.equity_atoms,
        used_margin_atoms: p.used_margin_atoms,
        order_margin_atoms: p.order_margin_atoms,
        status,
        cash_atoms: (p.version != 0).then_some(p.cash_atoms),
        version: p.version,
    })
}

impl PgWriteBatch {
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
            Some(PersistKind::OrderUpsertV2) => match frame.as_order_upsert_v2() {
                Some(p) => self.push_order_upsert_v2(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::OrderFillV2) => match frame.as_order_fill_v2() {
                Some(p) => self.push_fill(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::OrderFillV3) => match frame.as_order_fill_v3() {
                Some(p) => self.push_fill_row(
                    p.id,
                    Some(p.user_id),
                    p.filled_atoms,
                    p.status,
                    p.reason,
                ),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            // Wallets change only through transfers, deposits and
            // withdrawals now. An absolute wallet overwrite can only come
            // from an old process or an old archive and would undo them.
            Some(PersistKind::AccountSet) => self.refuse_absolute("AccountSet"),
            Some(PersistKind::TradeInsertV2) => match frame.as_trade_insert_v2() {
                Some(p) => self.push_trade(&p),
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::FillInsert) => match frame.as_fill_insert() {
                Some(p) => self.push_trade_fill(&p),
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
                    if lightning_transport::wire::instruments::symbol_of(p.instrument_id).is_none() {
                        self.skipped += 1;
                        self.skip_counts.payload_decode_failed += 1;
                        return false;
                    }
                    self.position_ops.push(PositionOp::Upsert {
                        margin_mode: p.margin_mode,
                        user_id: p.user_id,
                        instrument_id: i32::from(p.instrument_id),
                        side,
                        qty_lots: p.qty_lots,
                        entry_price_ticks: p.entry_price_ticks,
                        leverage: p.leverage as i16,
                        used_margin_atoms: p.used_margin_atoms,
                        cost_atoms: p.cost_atoms,
                        maintenance_atoms: p.maintenance_atoms,
                        bankruptcy_price_ticks: p.bankruptcy_price_ticks,
                        remainder_order_id: p.remainder_order_id as i64,
                        remainder_qty_lots: p.remainder_qty_lots,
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
                    if lightning_transport::wire::instruments::symbol_of(p.instrument_id).is_none() {
                        self.skipped += 1;
                        self.skip_counts.payload_decode_failed += 1;
                        return false;
                    }
                    self.position_ops.push(PositionOp::Delete {
                        margin_mode: p.margin_mode,
                        user_id: p.user_id,
                        instrument_id: i32::from(p.instrument_id),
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
                Some(p) => match risk_account_row(&p) {
                    Some(row) => {
                        self.risk_accounts.push(row);
                        true
                    }
                    None => {
                        self.skipped += 1;
                        self.skip_counts.payload_decode_failed += 1;
                        false
                    }
                },
                None => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            Some(PersistKind::TransferApplied) => {
                let decoded = frame.as_transfer_applied().and_then(|p| {
                    lightning_model::TransferDirection::from_code(p.direction)?;
                    Some((p.transfer_id, risk_account_row(&p.account)?))
                });
                match decoded {
                    Some((transfer_id, account)) => {
                        let at = self.risk_accounts.len();
                        self.transfers.push(TransferAppliedRow {
                            transfer_id,
                            account,
                            at,
                        });
                        true
                    }
                    None => {
                        self.skipped += 1;
                        self.skip_counts.payload_decode_failed += 1;
                        false
                    }
                }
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
            Some(PersistKind::LiquidatorRefresh) => true,
            Some(PersistKind::AdlPrepare) => match frame.as_adl_prepare() {
                Some(p) if p.bankrupt <= 1 && p.position_side <= 1 && p.user_id > 0
                    && p.qty_lots > 0 && p.price_ticks > 0 && p.symbol[0] != 0 => {
                    self.adl_preparations.push(p);
                    true
                }
                _ => {
                    self.skipped += 1;
                    self.skip_counts.payload_decode_failed += 1;
                    false
                }
            },
            // The fund is maintained by deltas; an absolute value would
            // overwrite it.
            Some(PersistKind::InsuranceFundSet) => self.refuse_absolute("InsuranceFundSet"),
            Some(PersistKind::InsuranceFundDelta) => {
                let Some(delta) = frame.as_insurance_fund_delta() else {
                    return false;
                };
                if frame.insurance_order() == 0 {
                    self.insurance_fund_delta_atoms += i128::from(delta);
                } else {
                    self.insurance_settlements.push((frame.insurance_order(), delta));
                }
                true
            }
            // Unknown kinds, among them the retired order kinds 1, 2 and 5
            // (the V2 frames replace them; an old archive may still hold
            // them) and the retired trade kinds 4 and 12 (replaced by 17
            // and 18).
            None => {
                self.skipped += 1;
                self.skip_counts.unknown_kind += 1;
                false
            }
        }
    }

    /// Skips a frame kind that is no longer applied. The frame passed
    /// sequence admission, so the checkpoint still moves past it.
    fn refuse_absolute(&mut self, kind: &'static str) -> bool {
        self.skipped += 1;
        self.skip_counts.refused_absolute += 1;
        tracing::error!(
            "{kind} frame refused: nothing publishes it any more and applying it would overwrite live balances"
        );
        false
    }

    /// Stage one order row. Also the entry for rows that do not come
    /// from a frame (the Redis backfill), so they get the same checks.
    pub fn push_order_upsert_v2(&mut self, p: &OrderUpsertV2Payload) -> bool {
        let (id, user_id, created_at_ms) = (p.id, p.user_id, p.created_at_ms);
        let (price_atoms, quantity_atoms, filled_atoms) =
            (p.price_atoms, p.quantity_atoms, p.filled_atoms);
        let valid_codes = OrderStatus::from_code(p.status).is_some()
            && Side::from_code(p.side).is_some()
            && OrderType::from_code(p.order_type).is_some()
            && TimeInForce::from_code(p.time_in_force).is_some()
            && OrderSource::from_code(p.source).is_some();
        let trading_account_no = i16::try_from(p.trading_account_no).ok();
        let Some(trading_account_no) = trading_account_no.filter(|_| valid_codes) else {
            self.skipped += 1;
            self.skip_counts.upsert_bad_code += 1;
            return false;
        };
        let Some(created_at) = from_unix_ms(created_at_ms) else {
            self.skipped += 1;
            self.skip_counts.upsert_bad_timestamp += 1;
            return false;
        };
        // An id the table does not know is not in `symbols` either: the foreign key would fail the batch.
        let instrument_id = i32::from(p.instrument_id);
        if lightning_transport::wire::instruments::symbol_of(p.instrument_id).is_none() {
            self.skipped += 1;
            self.skip_counts.upsert_empty_string += 1;
            return false;
        }
        // The table's CHECKs would fail the whole batch on every retry.
        if quantity_atoms <= 0 || price_atoms < 0 || !(0..=quantity_atoms).contains(&filled_atoms) {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        }
        let client_order_id = match p.client_order_id_len {
            0 => None,
            len => {
                let parsed = p
                    .client_order_id
                    .get(..usize::from(len))
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|s| ClientOrderId::parse(s).ok());
                if parsed.is_none() {
                    self.skip_counts.upsert_bad_client_order_id += 1;
                }
                parsed.map(|c| c.as_str().to_owned())
            }
        };
        let reason = self.reason_of(p.status, p.reason);
        self.upserts.push(UpsertRow {
            id,
            user_id,
            trading_account_no,
            instrument_id,
            side: i16::from(p.side),
            order_type: i16::from(p.order_type),
            time_in_force: i16::from(p.time_in_force),
            flags: i16::from(p.flags),
            source: i16::from(p.source),
            price_atoms: (price_atoms != 0).then_some(price_atoms),
            quantity_atoms,
            filled_atoms,
            parent_order_id: (p.parent_order_id != 0).then_some(p.parent_order_id),
            status: i16::from(p.status),
            reason,
            client_order_id,
            created_at,
        });
        true
    }

    pub(crate) fn push_fill(&mut self, p: &OrderFillV2Payload) -> bool {
        self.push_fill_row(p.id, None, p.filled_atoms, p.status, p.reason)
    }

    /// A status / fill change; `user_id` is known for V3 frames only.
    pub(crate) fn push_fill_row(
        &mut self,
        id: i64,
        user_id: Option<i64>,
        filled_atoms: i64,
        status: u8,
        reason: u8,
    ) -> bool {
        if OrderStatus::from_code(status).is_none() {
            self.skipped += 1;
            self.skip_counts.fill_bad_status += 1;
            return false;
        }
        if filled_atoms < 0 {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        }
        let reason = self.reason_of(status, reason);
        self.fills.push(FillRow {
            id,
            user_id,
            filled_atoms,
            status: i16::from(status),
            reason,
        });
        true
    }

    /// Stored reason of a frame: 0 is none. A canceled / rejected state
    /// should always carry one; without it the row is still stored, and
    /// counted. A code this build does not know is kept as sent: a newer
    /// publisher may know it.
    fn reason_of(&mut self, status: u8, reason: u8) -> Option<i16> {
        if reason == 0 {
            if matches!(
                OrderStatus::from_code(status),
                Some(OrderStatus::Canceled | OrderStatus::Rejected)
            ) {
                self.skip_counts.terminal_without_reason += 1;
            }
            return None;
        }
        Some(i16::from(reason))
    }

    /// The instrument, trade id and time shared by trade and fill frames,
    /// checked the way the tables' CHECKs would (a refused row would fail
    /// every retry of the flush). None: skipped and counted.
    fn trade_key(
        &mut self,
        instrument_id: u16,
        trade_id: u64,
        ts_ms: i64,
    ) -> Option<(i32, i64, DateTime<Utc>)> {
        // An id the table does not know is not in `symbols` either: the foreign key would fail the batch.
        if lightning_transport::wire::instruments::symbol_of(instrument_id).is_none() {
            self.skipped += 1;
            self.skip_counts.trade_empty_symbol += 1;
            return None;
        }
        let Some(trade_id) = i64::try_from(trade_id).ok().filter(|&id| id > 0) else {
            self.skipped += 1;
            self.skip_counts.trade_bad_code += 1;
            return None;
        };
        let Some(created_at) = from_unix_ms(ts_ms) else {
            self.skipped += 1;
            self.skip_counts.trade_bad_timestamp += 1;
            return None;
        };
        Some((i32::from(instrument_id), trade_id, created_at))
    }

    pub(crate) fn push_trade(&mut self, p: &TradeInsertV2Payload) -> bool {
        let (price_atoms, quantity_atoms) = (p.price_atoms, p.quantity_atoms);
        let Some((instrument_id, trade_id, created_at)) = self.trade_key(p.instrument_id, p.trade_id, p.ts_ms)
        else {
            return false;
        };
        if Side::from_code(p.taker_side).is_none() {
            self.skipped += 1;
            self.skip_counts.trade_bad_code += 1;
            return false;
        }
        if price_atoms <= 0 || quantity_atoms <= 0 {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        }
        self.trades.push(TradeRow {
            instrument_id,
            trade_id,
            buy_order_id: p.buy_order_id,
            sell_order_id: p.sell_order_id,
            taker_side: i16::from(p.taker_side),
            price_atoms,
            quantity_atoms,
            created_at,
        });
        true
    }

    pub(crate) fn push_trade_fill(&mut self, p: &FillInsertPayload) -> bool {
        let (price_atoms, quantity_atoms) = (p.price_atoms, p.quantity_atoms);
        let Some((instrument_id, trade_id, created_at)) = self.trade_key(p.instrument_id, p.trade_id, p.ts_ms)
        else {
            return false;
        };
        let trading_account_no = i16::try_from(p.trading_account_no).ok();
        let valid_codes =
            Side::from_code(p.side).is_some() && Liquidity::from_code(p.liquidity).is_some();
        let Some(trading_account_no) = trading_account_no.filter(|_| valid_codes) else {
            self.skipped += 1;
            self.skip_counts.trade_bad_code += 1;
            return false;
        };
        if price_atoms <= 0 || quantity_atoms <= 0 {
            self.skipped += 1;
            self.skip_counts.amount_atoms_invalid += 1;
            return false;
        }
        self.trade_fills.push(TradeFillRow {
            margin_mode: p.margin_mode,
            instrument_id,
            trade_id,
            liquidity: i16::from(p.liquidity),
            order_id: p.order_id,
            user_id: p.user_id,
            trading_account_no,
            side: i16::from(p.side),
            price_atoms,
            quantity_atoms,
            fee_atoms: p.fee_atoms,
            realized_pnl_atoms: p.realized_pnl_atoms,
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
        let instrument_id = i32::from(p.instrument_id);
        if lightning_transport::wire::instruments::symbol_of(p.instrument_id).is_none() {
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
            instrument_id,
            price_ticks,
            quantity_lots,
            remaining_lots,
            ts_ns: ts_ns as i64,
        });
        true
    }
}

#[test]
fn liquidator_refresh_does_not_post_or_advance_a_checkpoint() {
    let mut batch = PgWriteBatch::new();
    let frame = PersistFrame::position_delete(lightning_transport::wire::persist_event::PositionDeletePayload {
        margin_mode: 1,
        user_id: 7, trading_account_no: 0,
        instrument_id: lightning_transport::wire::instruments::ensure(&lightning_transport::pack_str16("BTC_USDT")),
    });
    assert!(batch.push(&frame.for_liquidator()));
    assert!(batch.push(&PersistFrame::idle_watermark(1, 27)));
    assert!(batch.is_empty());
    assert_eq!(batch.skipped(), 0);
    let mut durable = frame;
    durable.publisher_id = 1;
    durable.seq = 27;
    assert!(batch.push(&durable));
    assert_eq!(batch.len(), 1);
}

#[test]
fn position_keys_separate_modes_and_refuse_legacy_deletes() {
    let mut batch = PgWriteBatch::new();
    for mode in [1, 2, 0, 3] {
        let mut f = PersistFrame::position_delete(lightning_transport::wire::persist_event::PositionDeletePayload {
            user_id: 42, trading_account_no: 0, margin_mode: mode,
            instrument_id: lightning_transport::wire::instruments::ensure(&lightning_transport::pack_str16("BTC_USDT")),
        });
        f.seq = batch.len() as u64 + 1;
        assert!(batch.push(&f));
    }
    let ops = &batch.position_ops;
    assert_ne!(ops[0].key().unwrap(), ops[1].key().unwrap());
    assert!(ops[2].key().is_err());
    assert!(ops[3].key().is_err());
}
