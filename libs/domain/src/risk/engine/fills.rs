use super::*;
use lightning_model::Side;

pub struct AdlClose {
    pub realized_pnl_atoms: i64,
    pub cash_atoms: i64,
    pub used_margin_atoms: i64,
    pub insurance_delta_atoms: i64,
    pub remaining_position: Option<PositionRiskState>,
}

fn consume_remaining_isolated_margin(
    remaining: Option<&mut PositionRiskState>,
    released_margin: &mut i64,
    realized_pnl: i64,
) {
    if let Some(remaining) = remaining {
        let shortage = (-i128::from(realized_pnl) - i128::from(*released_margin)).max(0);
        let from_remaining = shortage.min(i128::from(remaining.initial_margin)) as i64;
        remaining.initial_margin -= from_remaining;
        *released_margin += from_remaining;
    }
}

impl RiskEngine {
    pub fn begin_insured_ioc(&self, user: i64, order: u64) {
        self.insured.insert(user, (order, 0));
    }

    pub fn finish_insured_ioc(&self, user: i64, order: u64) -> Option<i64> {
        self.insured.remove_if(&user, |_, (id, _)| *id == order).map(|(_, (_, delta))| delta)
    }

    // Read the local quote before taking a position guard. Executions determine
    // cost and realized PnL only. They must not reprice the remaining position.
    pub(super) fn fill_mark(&self, symbol: u16) -> Option<i64> {
        if let Some(feed) = self.feed_marks.get() {
            return feed.eligible_price(symbol, self.mark_stale_after_ms.load(Ordering::Relaxed));
        }
        self.mark_updated_symbols.get(&symbol).map(|m| m.price_ticks)
    }

    /// Project one forced close at the agreed price while the OMS holds the
    /// account's state lock. Both legs use the same price and quantity.
    pub fn preview_adl_close(
        &self, user_id: i64, symbol: u16, side: PositionSide, qty_lots: i64,
        settle_ticks: i64, bankrupt: bool, notional_scale: i64, maintenance_rate_bps: i64,
    ) -> Option<AdlClose> {
        self.preview_close_for(self.legacy_key(user_id, symbol), side, qty_lots, settle_ticks, bankrupt, notional_scale, maintenance_rate_bps)
    }

    pub fn preview_close_for(
        &self, key: PositionKey, side: PositionSide, qty_lots: i64, settle_ticks: i64,
        bankrupt: bool, notional_scale: i64, maintenance_rate_bps: i64,
    ) -> Option<AdlClose> {
        let (user_id, symbol, mode) = key;
        if qty_lots <= 0 || settle_ticks <= 0 || notional_scale <= 0 { return None; }
        let position = self.positions.get(&key)?.clone();
        if position.side != side || qty_lots > position.qty_lots { return None; }
        let close_side = match side {
            PositionSide::Long => PositionSide::Short,
            PositionSide::Short => PositionSide::Long,
        };
        let (mut remaining_position, mut released_margin, realized_pnl_atoms) = compute_position_update(
            Some(&position), user_id, symbol, close_side, settle_ticks, self.fill_mark(symbol), qty_lots, 0,
            notional_scale, position.leverage, maintenance_rate_bps,
        );
        let isolated = mode == MarginKind::Isolated;
        if isolated {
            consume_remaining_isolated_margin(remaining_position.as_mut(), &mut released_margin, realized_pnl_atoms);
        }
        let account = self.accounts.get(&user_id)?;
        let cash = account.cash().checked_add(realized_pnl_atoms)?;
        let used_margin_atoms = (account.used_margin - released_margin).max(0);
        drop(account);
        let insurance_delta_atoms = if isolated {
            (i128::from(released_margin) + i128::from(realized_pnl_atoms)).min(0) as i64
        } else if bankrupt && remaining_position.is_none() && cash < used_margin_atoms {
            let deficit = self.other_isolated_collateral(user_id, symbol)
                .map_or(0, |protected| (i128::from(cash) - i128::from(protected)).min(0));
            i64::try_from(deficit).ok()?
        } else {
            0
        };
        Some(AdlClose {
            realized_pnl_atoms,
            cash_atoms: cash.checked_sub(insurance_delta_atoms)?,
            used_margin_atoms,
            insurance_delta_atoms,
            remaining_position,
        })
    }

    /// After the last cross leg closes, all remaining isolated collateral
    /// stays protected. Return None if the account still has another cross leg.
    fn other_isolated_collateral(&self, user_id: i64, closing: u16) -> Option<i64> {
        let mut protected = 0;
        for (held, mode) in self.held_positions(user_id) {
            if held == closing && mode == MarginKind::Cross { continue; }
            let Some(p) = self.positions.get(&(user_id, held, mode)) else { continue };
            if mode == MarginKind::Cross { return None; }
            protected += p.initial_margin;
        }
        Some(protected)
    }

    /// [`Self::on_fill_reserved`] for callers that track no per-order
    /// reservation: the fill consumes whatever order margin the account
    /// holds, up to `fill_margin_atoms` (none for a liquidation fill).
    pub fn on_fill(
        &self,
        user_id: i64,
        symbol: u16,
        order_side: Side,
        fill_price_ticks: i64,
        fill_qty_lots: i64,
        fill_margin_atoms: i64,
        notional_scale: i64,
        leverage: u8,
        maintenance_rate_bps: i64,
        liq_price_ticks: i64,
    ) -> i64 {
        let consumed = if liq_price_ticks != 0 {
            0
        } else {
            fill_margin_atoms
        };
        self.on_fill_reserved(
            user_id,
            symbol,
            order_side,
            fill_price_ticks,
            fill_qty_lots,
            fill_margin_atoms,
            consumed,
            notional_scale,
            leverage,
            maintenance_rate_bps,
            liq_price_ticks,
        )
    }

    /// Called on every FILLED or PARTIAL_FILL event.
    ///
    /// order_side: buy fills go long, sell fills go short.
    /// fill_margin_atoms: initial margin of this fill at the fill price.
    /// order_margin_consumed_atoms: the part of it THIS order still had
    ///   reserved (the caller clamps to the order's remaining reservation);
    ///   clamped again to the account's order margin. The rest comes out of
    ///   available.
    pub fn on_fill_reserved(
        &self,
        user_id: i64,
        symbol: u16,
        order_side: Side,
        fill_price_ticks: i64,
        fill_qty_lots: i64,
        fill_margin_atoms: i64,
        order_margin_consumed_atoms: i64,
        notional_scale: i64,
        leverage: u8,
        maintenance_rate_bps: i64,
        liq_price_ticks: i64, // non-zero for forced-liquidation: user settled here, spread → insurance fund
    ) -> i64 {
        self.on_fill_for(self.legacy_key(user_id, symbol), order_side, fill_price_ticks, fill_qty_lots,
            fill_margin_atoms, order_margin_consumed_atoms, notional_scale, leverage, maintenance_rate_bps, liq_price_ticks)
    }

    pub fn on_fill_for(
        &self, key: PositionKey, order_side: Side, fill_price_ticks: i64, fill_qty_lots: i64,
        fill_margin_atoms: i64, order_margin_consumed_atoms: i64, notional_scale: i64,
        leverage: u8, maintenance_rate_bps: i64, liq_price_ticks: i64,
    ) -> i64 {
        let (user_id, symbol, mode) = key;
        if fill_qty_lots <= 0 {
            return 0;
        }

        let fill_side = match order_side {
            Side::Buy => PositionSide::Long,
            Side::Sell => PositionSide::Short,
        };

        // For liquidation orders, the user is settled at liq_price_ticks (not the actual
        // fill price). The spread between fill and liq price is exchange revenue.
        let settlement_price_ticks = if liq_price_ticks != 0 {
            liq_price_ticks
        } else {
            fill_price_ticks
        };

        // Compute new position state without holding shard locks.
        let (old_unrealized_pnl, old_maintenance_margin, old_qty_lots, closing) = self
            .positions
            .get(&key)
            .map(|p| (p.unrealized_pnl, p.maintenance_margin, p.qty_lots, p.side != fill_side))
            .unwrap_or((0, 0, 0, false));

        let mark = self.fill_mark(symbol);
        let (mut new_pos, mut released_used_margin, realized_pnl_cents) = {
            let existing = self.positions.get(&key);
            compute_position_update(
                existing.as_deref(),
                user_id,
                symbol,
                fill_side,
                settlement_price_ticks,
                mark,
                fill_qty_lots,
                fill_margin_atoms,
                notional_scale,
                leverage,
                maintenance_rate_bps,
            )
        };
        let isolated_close = closing && mode == MarginKind::Isolated;
        if isolated_close {
            // A flipped leg has its own collateral. A partial reduction
            // consumes the original leg's remaining collateral before insurance.
            consume_remaining_isolated_margin(
                new_pos.as_mut().filter(|p| p.side != fill_side),
                &mut released_used_margin,
                realized_pnl_cents,
            );
        }
        let new_unrealized_pnl = new_pos.as_ref().map(|p| p.unrealized_pnl).unwrap_or(0);
        let unrealized_pnl_delta = new_unrealized_pnl - old_unrealized_pnl;
        let new_maintenance_margin = new_pos.as_ref().map(|p| p.maintenance_margin).unwrap_or(0);
        let maintenance_margin_delta = new_maintenance_margin - old_maintenance_margin;

        // Apply position update.
        match new_pos {
            Some(ref p) => {
                self.positions.insert(key, p.clone());
            }
            None => {
                self.positions.remove(&key);
            }
        }

        // Incremental gross open interest: delta of this user's position
        // size on this symbol. O(1) atomic add; clamping handled at read.
        let new_qty_lots = new_pos.as_ref().map(|p| p.qty_lots).unwrap_or(0);
        let oi_delta = new_qty_lots - old_qty_lots;
        if oi_delta != 0 {
            self.symbol_oi_lots
                .entry(symbol)
                .or_insert_with(|| AtomicI64::new(0))
                .fetch_add(oi_delta, Ordering::Relaxed);
        }

        // Insurance fund accounting for liquidation closes.
        // When liq_price_ticks is set: exchange revenue = |fill - liq| × qty / scale.
        // When the account is Liquidating without liq_price: fund absorbs the full realized_pnl
        // (legacy path, should not occur in normal operation).
        let mut insurance_delta: i64 = if closing {
            if liq_price_ticks != 0 {
                // Exchange pockets the spread between actual fill and liquidation price.
                // sell close (long liq): fill > liq → (fill - liq) * qty / scale > 0
                // buy  close (short liq): liq > fill → (liq - fill) * qty / scale > 0
                let sign: i64 = if order_side == Side::Sell { 1 } else { -1 }; // sell=+1, buy=-1
                // Difference of two independently-computed fill VALUES —
                // not a difference-of-ticks divided once. This makes the
                // user's settlement leg + the fund's spread leg sum to
                // exactly the counterparty's fill value for ANY
                // notional_scale (zero-sum law, S2.4).
                let fill_value =
                    calc::calc_notional_atoms(fill_price_ticks, fill_qty_lots, notional_scale);
                let settle_value =
                    calc::calc_notional_atoms(liq_price_ticks, fill_qty_lots, notional_scale);
                sign * (fill_value - settle_value)
            } else {
                let is_liquidating = self
                    .accounts
                    .get(&user_id)
                    .map(|a| a.status == RiskStatus::Liquidating)
                    .unwrap_or(false);
                if is_liquidating && !isolated_close {
                    realized_pnl_cents
                } else {
                    0
                }
            }
        } else {
            0
        };

        // Apply account update: move fill_margin from order_margin → used_margin (opening),
        // or release used_margin and credit realized PnL (closing).
        //
        // Flip case: closed old position AND opened a new one on the opposite side.
        // The flip's new_pos.side == fill_side (e.g. closed long via sell → new Short pos).
        // For a simple partial close, new_pos.side is still the old side → flip_margin = 0.
        // Invariant: the flip keeps `flip_margin` in used and the whole rest
        // of `consumed` goes back to available, so the truncated share loses
        // nothing; crediting the division's remainder on top minted atoms.
        let flip_margin = match &new_pos {
            Some(p) if p.side == fill_side => p.initial_margin,
            _ => 0,
        };
        let mut check_final_deficit = false;
        if let Some(mut acct) = self.accounts.get_mut(&user_id) {
            use std::sync::atomic::Ordering::Relaxed;
            // Invariant: a fill moves margin between buckets and never
            // creates it. Order margin gives up only what this order had
            // reserved; the rest of the fill's margin comes out of
            // available, which may go negative (a real deficit).
            let old_om = acct.order_margin.load(Relaxed);
            let consumed = order_margin_consumed_atoms
                .min(fill_margin_atoms)
                .clamp(0, old_om.max(0));
            acct.order_margin.store(old_om - consumed, Relaxed);
            if closing {
                // Closing (or closing+flipping): release old position's used_margin and credit pnl.
                acct.used_margin = (acct.used_margin - released_used_margin).max(0);
                // For flip: flip_margin portion stays in used_margin, not available.
                acct.used_margin += flip_margin;
                let old_av = acct.available_margin.load(Relaxed);
                // NO clamp to zero here: a close that leaves available
                // negative is a real DEFICIT (bankruptcy beyond the
                // margin). Clamping silently minted the difference —
                // caught by the S6.2 ADL conservation test. The deficit
                // flows to socialization (run_adl) → insurance fund.
                acct.available_margin.store(
                    old_av + consumed + released_used_margin + realized_pnl_cents - flip_margin,
                    Relaxed,
                );
                // After forced liquidation close, let run_risk_tick re-evaluate status.
                if acct.status == RiskStatus::Liquidating {
                    acct.status = RiskStatus::Normal;
                }
            } else {
                // Opening: move order_margin → used_margin.
                acct.used_margin += fill_margin_atoms;
                acct.available_margin
                    .fetch_sub(fill_margin_atoms - consumed, Relaxed);
            }
            if isolated_close {
                // Credit only the loss beyond the released share of the isolated
                // collateral. The execution-price spread is already booked above.
                let deficit = (i128::from(released_used_margin) + i128::from(realized_pnl_cents)).min(0) as i64;
                if deficit < 0 {
                    acct.available_margin.fetch_sub(deficit, Relaxed);
                    insurance_delta += deficit;
                }
            }
            acct.unrealized_pnl += unrealized_pnl_delta;
            acct.maintenance_margin = (acct.maintenance_margin + maintenance_margin_delta).max(0);
            acct.equity = acct.available_margin.load(Relaxed)
                + acct.order_margin.load(Relaxed)
                + acct.used_margin
                + acct.unrealized_pnl;
            check_final_deficit = liq_price_ticks != 0 && !isolated_close && new_pos.is_none() && acct.cash() < acct.used_margin;
        }
        if check_final_deficit {
            if let Some(protected) = self.other_isolated_collateral(user_id, symbol) {
                use std::sync::atomic::Ordering::Relaxed;
                if let Some(mut acct) = self.accounts.get_mut(&user_id) {
                    let deficit = (acct.cash() - protected).min(0);
                    acct.equity -= deficit;
                    acct.available_margin.fetch_sub(deficit, Relaxed);
                    insurance_delta += deficit;
                }
            }
        }

        if insurance_delta != 0 {
            if liq_price_ticks != 0 && let Some(mut held) = self.insured.get_mut(&user_id) {
                held.1 += insurance_delta;
            } else {
                self.insurance_fund_atoms.fetch_add(insurance_delta, Ordering::Relaxed);
            }
        }

        // Seed mark_prices with entry price the first time any position opens.
        self.mark_prices.entry(symbol).or_insert(fill_price_ticks);

        // Maintain symbol_position_index for Phase 3 mark-price scan.
        // HashSet insert/remove are O(1) — safe on recv-spin hot path.
        let has_open = self
            .positions
            .get(&key)
            .map(|p| p.qty_lots > 0)
            .unwrap_or(false);
        if has_open {
            self.symbol_position_index
                .entry(symbol)
                .or_default()
                .insert((user_id, mode));
        } else if let Some(mut idx) = self.symbol_position_index.get_mut(&symbol) {
            idx.remove(&(user_id, mode));
        }
        realized_pnl_cents
    }
}
