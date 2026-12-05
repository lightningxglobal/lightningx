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
                        self.transfers.push(TransferAppliedRow { transfer_id, account, at });
                        true
                    }
                    None => {
                        self.skipped += 1;
                        self.skip_counts.payload_decode_failed += 1;
                        false
                    }
                }
            }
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
}
