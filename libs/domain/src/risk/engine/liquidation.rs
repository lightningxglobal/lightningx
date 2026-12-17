use super::*;
use crate::risk::AdlReservation;
use lightning_model::Side;
use smallvec::SmallVec;

impl RiskEngine {
    /// Called under the owner's user lock after checking that the account
    /// has no outstanding matching orders.
    pub fn try_reserve_adl_account(&self, user_id: i64, reservation: AdlReservation) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(mut account) = self.accounts.get_mut(&user_id) else { return false };
        if account.liquidation_blocked || account.has_closes() || account.adl_reserved() || account.order_margin.load(Relaxed) != 0 {
            return false;
        }
        account.adl_reservation = Some(Box::new(reservation));
        true
    }

    /// The caller holds the user's lock and has resolved this exact leg.
    pub fn release_adl_account(&self, user_id: i64, reservation: AdlReservation) -> bool {
        let Some(mut account) = self.accounts.get_mut(&user_id) else { return false };
        if account.adl_reservation.as_deref() != Some(&reservation) {
            return false;
        }
        account.adl_reservation = None;
        true
    }

    pub fn adl_reservation(&self, user_id: i64) -> Option<AdlReservation> {
        self.accounts.get(&user_id)?.adl_reservation.as_deref().copied()
    }

    pub fn adl_account_reserved(&self, user_id: i64) -> bool {
        self.accounts.get(&user_id).is_some_and(|account| account.adl_reserved())
    }

    pub fn record_liquidation_remainder(
        &self,
        user_id: i64,
        symbol: u16,
        side: PositionSide,
        remainder: crate::risk::LiquidationRemainder,
    ) {
        self.record_remainder_for(self.legacy_key(user_id, symbol), side, remainder);
    }

    pub fn record_remainder_for(&self, key: PositionKey, side: PositionSide, remainder: crate::risk::LiquidationRemainder) {
        let user_id = key.0;
        if let Some(mut position) = self.positions.get_mut(&key) {
            if position.side == side && remainder.qty_lots > 0 && remainder.order_id != 0 {
                let remainder = Some(crate::risk::LiquidationRemainder {
                    qty_lots: remainder.qty_lots.min(position.qty_lots),
                    ..remainder
                });
                if position.liquidation_remainder == remainder { return; }
                position.liquidation_remainder = remainder;
                drop(position);
                // The OMS serializes this with account snapshots and IOC admission.
                // A price update using an older snapshot must not replace this ADL source.
                if let Some(account) = self.accounts.get(&user_id) {
                    account.version.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
    }

    fn exposed_users(&self) -> Vec<i64> {
        let mut users: Vec<_> = self.positions.iter().map(|p| p.key().0).collect();
        users.sort_unstable();
        users.dedup();
        users
    }

    /// The status admission assigns the user from the live marks, or None when the account is
    /// absent or in a status admission leaves alone (Liquidating, Liquidated, Bankruptcy).
    /// Cost: O(symbols + the user's positions); no lock is held across reads.
    fn admission_status(&self, uid: i64) -> Option<RiskStatus> {
        let (cash, used, maintenance) = {
            let acct = self.accounts.get(&uid)?;
            if !matches!(acct.status, RiskStatus::Normal | RiskStatus::MarginCall | RiskStatus::LiquidationPending) {
                return None;
            }
            (acct.cash(), acct.used_margin, acct.maintenance_margin)
        };
        let mut eligible = true;
        let (mut upnl, mut isolated_equity, mut isolated_maintenance, mut isolated_used) = (0i128, 0i128, 0i128, 0i128);
        let mut isolated_status = RiskStatus::Normal;
        let mut held_any = false;
        let stale_ms = self.mark_stale_after_ms.load(Ordering::Relaxed);
        // Lazy mode with a feed reads prices from the feed's atomic slots only: no map lock,
        // no allocation, nothing the projection thread could hold.
        let lazy_feed = self.feed_marks.get().filter(|_| self.lazy_valuation())
            .zip(self.lazy_symbols.get());
        let now_ms = lazy_feed.map(|(feed, _)| feed.clock.timestamp(Instant::now()));
        let held: SmallVec<[(u16, MarginKind, i64); 16]> = match lazy_feed {
            Some((_, symbols)) => symbols.iter().flat_map(|&(symbol, scale)|
                MarginKind::ALL.map(|mode| (symbol, mode, scale))).collect(),
            None => self.held_positions(uid).into_iter().map(|(symbol, mode)| (symbol, mode, 0)).collect(),
        };
        for (symbol, mode, scale) in held {
            let Some(p) = self.positions.get(&(uid, symbol, mode)).map(|p| p.clone()) else { continue };
            held_any = true;
            let mark = match lazy_feed {
                Some((feed, _)) => {
                    let quote = feed.quote(symbol);
                    eligible &= quote.zip(now_ms).is_some_and(|(q, now)| q.eligible_price(now, stale_ms).is_some());
                    quote.and_then(|q| q.price_ticks).map(|price| MarkState {
                        price_ticks: price, notional_scale: scale, at: Instant::now(), source: MarkSource::Posted })
                }
                None => {
                    let mark = self.mark_updated_symbols.get(&symbol).map(|m| *m);
                    eligible &= mark.is_some_and(|mark| mark.source == MarkSource::Posted
                        && mark.at.elapsed().as_millis() <= u128::from(stale_ms)
                        && self.feed_projection_is_current(symbol, mark.price_ticks)
                        && !self.mark_disputed(symbol));
                    mark
                }
            };
            let pnl = match mark {
                Some(mark) => calc::pnl_from_cost_atoms(p.side, p.qty_lots, p.cost_atoms, mark.price_ticks, mark.notional_scale),
                None => p.unrealized_pnl,
            };
            upnl += i128::from(pnl);
            if mode == MarginKind::Isolated {
                let equity = i128::from(p.initial_margin) + i128::from(pnl);
                let maint = i128::from(p.maintenance_margin);
                isolated_equity += equity;
                isolated_maintenance += maint;
                isolated_used += i128::from(p.initial_margin);
                let status = crate::risk::assessment::margin_status(equity, maint);
                if status.to_u8() > isolated_status.to_u8() {
                    isolated_status = status;
                }
            }
        }
        if !held_any {
            return None;
        }
        if !eligible {
            return Some(RiskStatus::LiquidationPending);
        }
        let cross_status = if i128::from(used) <= isolated_used {
            RiskStatus::Normal
        } else {
            crate::risk::assessment::margin_status(i128::from(cash) + upnl - isolated_equity,
                i128::from(maintenance) - isolated_maintenance)
        };
        let status = if isolated_status.to_u8() > cross_status.to_u8() { isolated_status } else { cross_status };
        Some(match status {
            RiskStatus::Bankruptcy => RiskStatus::LiquidationPending,
            other => other,
        })
    }

    /// Brings one user's stored status to what admission assigns from the live marks. Called
    /// where the status is read (order entry, transfers, account views) in lazy mode, and for
    /// every holder by [`Self::update_external_admission`] otherwise.
    pub fn refresh_admission(&self, uid: i64) {
        self.refresh_admission_with(uid, true);
    }

    fn refresh_admission_with(&self, uid: i64, cached: bool) {
        // Evaluated again when a mark changed or 16 ms passed (the old sweep ran every 10 ms),
        // and whenever the status moved. One shared-lock read and one clock read otherwise.
        let bucket = (self.started.elapsed().as_millis() >> 4) as u64 & 0xFFFF;
        let moved = self.mark_generation.load(Ordering::Relaxed)
            .wrapping_add(self.feed_marks.get().map_or(0, |feed| feed.snapshots.version()));
        let key = |status: RiskStatus| 1 | (moved & 0xFF_FFFF) << 8
            | bucket << 32 | u64::from(status.to_u8()) << 48;
        if cached && let Some(acct) = self.accounts.get(&uid)
            && acct.admission_key.load(Ordering::Relaxed) == key(acct.status)
        {
            return;
        }
        let Some(status) = self.admission_status(uid) else { return };
        // No change takes only the shared lock.
        if let Some(acct) = self.accounts.get(&uid)
            && acct.status == status
        {
            acct.admission_key.store(key(status), Ordering::Relaxed);
            return;
        }
        let Some(mut acct) = self.accounts.get_mut(&uid) else { return };
        if matches!(acct.status, RiskStatus::Normal | RiskStatus::MarginCall | RiskStatus::LiquidationPending) {
            acct.status = status;
        }
    }

    /// Account admission remains with the OMS when a separate liquidator owns
    /// the decision to send IOC orders. Walks every holder, so the OMS uses it only
    /// without lazy valuation; with it each user is refreshed where the status is read.
    pub fn update_external_admission(&self) {
        let mut users: Vec<i64> = self.positions.iter().map(|p| p.key().0).collect();
        users.sort_unstable();
        users.dedup();
        for uid in users {
            self.refresh_admission_with(uid, false);
        }
    }

    /// S6.3 — leverage risk tiers: bigger total notional ⇒ less leverage
    /// allowed. `add_notional_atoms` is the incoming order's notional;
    /// the user's CURRENT position notional (at its mark) counts toward
    /// the tier. O(1): one DashMap point read. Empty tiers = disabled.
    /// S6.2 — auto-deleveraging. A Bankruptcy account that still holds a
    /// position (its liquidation IOC could not fully fill — until now
    /// such positions simply HUNG) is force-closed against the
    /// highest-scoring opposite-side holders at the BANKRUPTCY price;
    /// any negative equity left afterwards is socialized into the
    /// insurance fund (which may go negative — that is its job).
    ///
    /// Cold path by construction (bankruptcies are rare): the sort is
    /// O(n log n) over the symbol's opposite-side holders and runs only
    /// when a bankrupt position exists. Conservation: every pair books
    /// the SAME fill value on both legs, and the socialization step
    /// moves the deficit fund-ward — Σequity + fund is unchanged.
    ///
    /// `lock_user(uid)` returns a guard held while that user's leg is
    /// applied (fills and transfers must not interleave, see transfer.rs).
    /// One user at a time: no two guards are ever alive together. Callers
    /// without such locks pass `|_| ()`.
    pub fn run_adl<G>(
        &self,
        symbol: u16,
        notional_scale: i64,
        leverage: u8,
        maintenance_rate_bps: i64,
        lock_user: impl Fn(i64) -> G,
    ) -> Vec<super::super::types::AdlEvent> {
        use super::super::types::{AdlEvent, PositionSide};
        let mut events = Vec::new();

        // Bankrupt holders of this symbol (cheap scan of the symbol index).
        let holders: Vec<(i64, MarginKind)> = self
            .symbol_position_index
            .get(&symbol)
            .map(|s| s.iter().copied().filter(|&(uid, mode)| {
                // Legacy local ADL only handles single-mode holdings.
                !MarginKind::ALL.into_iter().any(|other| other != mode && s.contains(&(uid, other)))
            }).collect())
            .unwrap_or_default();
        let bankrupts: Vec<(i64, MarginKind, PositionSide, i64, i64)> = holders
            .iter()
            .filter(|(uid, _)| {
                self.accounts
                    .get(uid)
                    .map(|a| a.status == RiskStatus::Bankruptcy && !a.liquidation_blocked && !a.has_closes())
                    .unwrap_or(false)
            })
            .filter_map(|(uid, mode)| {
                let p = self.positions.get(&(*uid, symbol, *mode))?;
                Some((*uid, *mode, p.side, p.qty_lots, p.bankruptcy_price_ticks))
            })
            .collect();
        if bankrupts.is_empty() {
            return events;
        }

        for (bankrupt_uid, b_mode, b_side, mut qty_left, bkrpt_price) in bankrupts {
            // Opposite-side candidates ranked by ADL score:
            // profit share × leverage proxy (uPnL relative to margin).
            let mut candidates: Vec<(i64, MarginKind, i64, i128)> = holders
                .iter()
                .filter(|(uid, _)| *uid != bankrupt_uid)
                .filter(|(uid, _)| self.accounts.get(uid).is_none_or(|account| !account.liquidation_blocked))
                .filter_map(|(uid, mode)| {
                    let p = self.positions.get(&(*uid, symbol, *mode))?;
                    if p.side == b_side {
                        return None;
                    }
                    let score = (p.unrealized_pnl.max(0) as i128 * 10_000)
                        / p.initial_margin.max(1) as i128;
                    Some((*uid, *mode, p.qty_lots, score))
                })
                .collect();
            candidates.sort_by_key(|&(_, _, _, score)| std::cmp::Reverse(score));

            for (cand_uid, cand_mode, cand_qty, _) in candidates {
                if qty_left <= 0 {
                    break;
                }
                let take = qty_left.min(cand_qty);
                // Counterparty: forced close at the bankruptcy price
                // (normal PnL against their own cost basis).
                let close_side_cand = if b_side == PositionSide::Long {
                    Side::Buy
                } else {
                    Side::Sell
                };
                {
                    let _guard = lock_user(cand_uid);
                    // Bankruptcy already blocks new orders on the first leg.
                    // Recheck the ranked candidate before either book changes.
                    if self.accounts.get(&cand_uid).is_none_or(|a|
                        a.liquidation_blocked || a.has_closes() || a.adl_reserved())
                        || self.check_reduce_only_for((cand_uid, symbol, cand_mode), close_side_cand, take) != Ok(take)
                    {
                        continue;
                    }
                    self.on_fill_for(
                        (cand_uid, symbol, cand_mode),
                        close_side_cand,
                        bkrpt_price,
                        take,
                        0,
                        0,
                        notional_scale,
                        leverage,
                        maintenance_rate_bps,
                        0,
                    );
                }
                // Bankrupt: settled at the same price (liq path, zero
                // spread → no fund movement on this leg).
                let close_side_b = if b_side == PositionSide::Long {
                    Side::Sell
                } else {
                    Side::Buy
                };
                {
                    let _guard = lock_user(bankrupt_uid);
                    self.on_fill_for(
                        (bankrupt_uid, symbol, b_mode),
                        close_side_b,
                        bkrpt_price,
                        take,
                        0,
                        0,
                        notional_scale,
                        leverage,
                        maintenance_rate_bps,
                        bkrpt_price,
                    );
                }
                events.push(AdlEvent {
                    bankrupt_user_id: bankrupt_uid,
                    counterparty_user_id: cand_uid,
                    qty_lots: take,
                    price_ticks: bkrpt_price,
                });
                qty_left -= take;
            }

            if qty_left != 0 { continue; }
            // Socialize whatever deficit remains: the account is zeroed,
            // the fund absorbs the loss (possibly going negative).
            let _guard = lock_user(bankrupt_uid);
            if let Some(mut acct) = self.accounts.get_mut(&bankrupt_uid) {
                use std::sync::atomic::Ordering::Relaxed;
                if acct.equity < 0 {
                    self.insurance_fund_atoms.fetch_add(acct.equity, Relaxed);
                    acct.equity = 0;
                    acct.available_margin.store(0, Relaxed);
                }
                if acct.used_margin == 0 {
                    acct.status = RiskStatus::Normal; // flat & settled
                }
            }
        }
        events
    }

    /// Bankruptcy is sticky (the risk tick skips it), so an account the
    /// tick found insolvent stays bankrupt even after the mark recovers.
    /// Before a deferred ADL runs at a new mark, each bankrupt holder of
    /// the symbol whose equity at the current mark is positive again goes
    /// back to MarginCall, the status `rearm_liquidation` uses: refused for
    /// transfers out and re-evaluated by the next tick. Returns how many.
    /// O(holders of the symbol) shared reads, like `run_adl`'s own scan
    /// on every tick; a write only for an account it moves.
    pub fn reprieve_solvent_bankrupts(&self, symbol: u16) -> usize {
        let holders: SmallVec<[i64; 16]> = match self.symbol_position_index.get(&symbol) {
            Some(set) => set.iter().map(|&(uid, _)| uid).collect(),
            None => return 0,
        };
        let solvent =
            |acct: &AccountRiskState| acct.status == RiskStatus::Bankruptcy && acct.equity > 0;
        let mut reprieved = 0;
        for uid in holders {
            if !self.accounts.get(&uid).is_some_and(|acct| solvent(&acct)) {
                continue;
            }
            // Re-checked under the write guard.
            if let Some(mut acct) = self.accounts.get_mut(&uid)
                && solvent(&acct)
            {
                acct.status = RiskStatus::MarginCall;
                reprieved += 1;
            }
        }
        reprieved
    }

    // -------------------------------------------------------------------------
    // Phase 3: mark price + incremental unrealized PnL + risk tick
    // -------------------------------------------------------------------------

    /// Update the EWMA mark price for a symbol and incrementally adjust unrealized PnL
    /// for users with open positions.  Called from the WS Aeron public receive thread
    /// every time a depth snapshot arrives (~10ms cadence).
    ///
    /// EWMA: mark = 0.1 × new_price + 0.9 × old_mark  (α=0.1)
    pub fn update_mark_price(&self, symbol: u16, new_price_ticks: i64, notional_scale: i64) {
        if new_price_ticks <= 0 {
            return;
        }

        // Compute the new EWMA mark price. The first update in this
        // process starts from new_price: any value already in mark_prices
        // was seeded by a fill (or a restart), and one off-market fill
        // must not dominate the first mark.
        let mark_ticks = {
            let old = if self.mark_updated_symbols.contains_key(&symbol) {
                self.mark_prices
                    .get(&symbol)
                    .map(|v| *v)
                    .unwrap_or(new_price_ticks)
            } else {
                new_price_ticks
            };
            // α=0.1 in integer: (1*new + 9*old) / 10
            (new_price_ticks + 9 * old) / 10
        };
        self.apply_mark(symbol, mark_ticks, notional_scale, MarkSource::Depth, None);
    }

    /// Sets a posted mark as given, without smoothing: the poster sends an
    /// already-aggregated index. Otherwise as [`Self::update_mark_price`].
    pub fn set_mark_price(&self, symbol: u16, price_ticks: i64, notional_scale: i64) {
        self.set_mark_price_at(symbol, price_ticks, notional_scale, None);
    }

    pub fn set_mark_price_at(&self, symbol: u16, price_ticks: i64, notional_scale: i64,
        observed: Option<std::time::Instant>) {
        if price_ticks <= 0 {
            return;
        }
        self.apply_mark(symbol, price_ticks, notional_scale, MarkSource::Posted, observed);
    }

    /// Refresh the timestamp of an unchanged authoritative risk-feed quote.
    pub fn refresh_mark_observation(&self, symbol: u16, received: std::time::Instant) {
        if let Some(mut mark) = self.mark_updated_symbols.get_mut(&symbol) {
            mark.at = received;
        }
    }

    /// Only observations supplied by the mark feed are eligible for liquidation.
    pub fn liquidation_mark_ticks(&self, symbol: u16, max_age: std::time::Duration) -> Option<i64> {
        let mark = *self.mark_updated_symbols.get(&symbol)?;
        (mark.at.elapsed() <= max_age
            && !(mark.source == MarkSource::Posted && self.is_stale(&mark))
            && self.feed_projection_is_current(symbol, mark.price_ticks)
            && !self.mark_disputed(symbol)
            && mark.price_ticks > 0).then_some(mark.price_ticks)
    }

    /// Ordinary forced liquidation can continue from the last accepted feed quote.
    pub fn last_posted_mark_ticks(&self, symbol: u16) -> Option<i64> {
        if let Some(feed) = self.feed_marks.get() {
            return feed.quote(symbol)?.price_ticks;
        }
        let mark = self.mark_updated_symbols.get(&symbol)?;
        (mark.source == MarkSource::Posted && mark.price_ticks > 0).then_some(mark.price_ticks)
    }

    pub(super) fn feed_projection_is_current(&self, symbol: u16, price_ticks: i64) -> bool {
        self.feed_marks.get().is_none_or(|feed| {
            feed.eligible_price(symbol, self.mark_stale_after_ms.load(std::sync::atomic::Ordering::Relaxed))
                == Some(price_ticks)
        })
    }

    /// Called by the single auxiliary projection task, before its admission pass.
    pub fn apply_feed_projection(&self, symbol: u16, notional_scale: i64) {
        let Some(feed) = self.feed_marks.get() else { return };
        let Some(quote) = feed.quote(symbol) else { return };
        let Some(price) = quote.price_ticks else { return };
        let Some(at) = feed.clock.instant(quote.observed_ms) else { return };
        let projected = self.mark_updated_symbols.get(&symbol).map(|mark| *mark);
        let current = projected.is_some_and(|mark| mark.source == MarkSource::Posted && mark.price_ticks == price);
        let epoch = if current { self.mark_dispute_epoch(symbol) } else { self.dispute_mark(symbol) };
        if !current {
            self.set_mark_price_at(symbol, price, notional_scale, Some(at));
        } else if projected.is_some_and(|mark| mark.at < at) {
            self.refresh_mark_observation(symbol, at);
        }
        if self.feed_projection_is_current(symbol, price) {
            self.clear_mark_dispute(symbol, epoch);
        } else if !self.mark_disputed(symbol) {
            self.dispute_mark(symbol);
        }
    }

    /// Whether the symbol's last mark was posted rather than taken from depth.
    pub fn mark_is_posted(&self, symbol: u16) -> bool {
        if self.feed_marks.get().is_some() {
            return self.last_posted_mark_ticks(symbol).is_some();
        }
        self.mark_updated_symbols
            .get(&symbol)
            .is_some_and(|m| m.source == MarkSource::Posted)
    }

    /// Whether the symbol's last mark was posted and is older than the
    /// stale threshold.
    pub fn posted_mark_is_stale(&self, symbol: u16) -> bool {
        self.mark_updated_symbols
            .get(&symbol)
            .is_some_and(|m| m.source == MarkSource::Posted && self.is_stale(&m))
    }

    /// The price a first posted mark is checked against: the current mark
    /// (a fill seeds it), else the entry price of one holder of the symbol
    /// (hydrated positions seed no mark). None when nobody holds it.
    pub fn mark_anchor_ticks(&self, symbol: u16) -> Option<i64> {
        if let Some(mark) = self.mark_prices.get(&symbol).map(|v| *v) {
            return Some(mark);
        }
        // No guard nested: the index guard is dropped before positions.
        let holder = {
            let holders = self.symbol_position_index.get(&symbol)?;
            holders.iter().next().copied()?
        };
        self.positions
            .get(&(holder.0, symbol, holder.1))
            .map(|p| p.entry_price_ticks)
    }

    /// Marks the symbol disputed and returns the new dispute epoch.
    pub fn dispute_mark(&self, symbol: u16) -> u64 {
        let mut dispute = self.mark_disputes.entry(symbol).or_insert((0, false));
        dispute.0 += 1;
        dispute.1 = true;
        self.mark_generation.fetch_add(1, Ordering::Relaxed);
        let epoch = dispute.0;
        epoch
    }

    /// The current dispute epoch; a mark accepted now carries it.
    pub fn mark_dispute_epoch(&self, symbol: u16) -> u64 {
        self.mark_disputes.get(&symbol).map_or(0, |d| d.0)
    }

    /// Ends the dispute if no new one was raised since the mark carrying
    /// `epoch` was accepted.
    pub fn clear_mark_dispute(&self, symbol: u16, epoch: u64) {
        if let Some(mut dispute) = self.mark_disputes.get_mut(&symbol)
            && dispute.0 == epoch
        {
            if dispute.1 {
                dispute.1 = false;
                self.mark_generation.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn mark_disputed(&self, symbol: u16) -> bool {
        self.mark_disputes.get(&symbol).is_some_and(|d| d.1)
    }

    pub fn set_mark_stale_after_ms(&self, ms: u64) {
        self.mark_stale_after_ms.store(ms, Ordering::Relaxed);
    }

    pub(super) fn is_stale(&self, mark: &MarkState) -> bool {
        mark.at.elapsed().as_millis() > u128::from(self.mark_stale_after_ms.load(Ordering::Relaxed))
    }

    /// Records the mark and revalues every holder of the symbol.
    fn apply_mark(
        &self,
        symbol: u16,
        mark_ticks: i64,
        notional_scale: i64,
        source: MarkSource,
        observed: Option<std::time::Instant>,
    ) {
        self.mark_prices.insert(symbol, mark_ticks);
        self.mark_generation.fetch_add(1, Ordering::Relaxed);

        if self.lazy_valuation() {
            // Holders are valued where they are read; recording the mark is the whole change.
            self.mark_updated_symbols.insert(symbol, MarkState {
                price_ticks: mark_ticks,
                notional_scale,
                at: observed.unwrap_or_else(std::time::Instant::now),
                source,
            });
            return;
        }

        // Update unrealized PnL for every user with a position in this symbol.
        let user_ids: Vec<_> = self
            .symbol_position_index
            .get(&symbol)
            .map(|v| v.iter().copied().collect())
            .unwrap_or_default();

        for (uid, mode) in user_ids {
            let key = (uid, symbol, mode);
            let upnl_delta = {
                let Some(mut pos) = self.positions.get_mut(&key) else {
                    continue;
                };
                let old_upnl = pos.unrealized_pnl;
                let new_upnl = calc::pnl_from_cost_atoms(
                    pos.side,
                    pos.qty_lots,
                    pos.cost_atoms,
                    mark_ticks,
                    notional_scale,
                );
                pos.mark_price_ticks = mark_ticks;
                pos.unrealized_pnl = new_upnl;
                new_upnl - old_upnl
            };
            if let Some(mut acct) = self.accounts.get_mut(&uid) {
                use std::sync::atomic::Ordering::Relaxed;
                acct.unrealized_pnl += upnl_delta;
                acct.equity = acct.available_margin.load(Relaxed)
                    + acct.order_margin.load(Relaxed)
                    + acct.used_margin
                    + acct.unrealized_pnl;
                // B2: mark that this account has seen at least one real mark-price update.
                acct.mark_price_ever_updated = true;
            }
        }
        // Registered after every position carries this mark, with no
        // other lock held.
        self.mark_updated_symbols.insert(
            symbol,
            MarkState {
                price_ticks: mark_ticks,
                notional_scale,
                at: observed.unwrap_or_else(std::time::Instant::now),
                source,
            },
        );
    }

    /// Called every ~10ms from a dedicated timer task.  Scans open-position users,
    /// updates RiskStatus, and returns a vec of positions that need liquidation.
    ///
    /// Two-pass design to avoid nested DashMap shard lock acquisition:
    ///   Pass 1 (positions.iter + accounts.get): compute new statuses for users with exposure
    ///            that transition to LiquidationPending.
    ///   Pass 2 (positions.iter — shared read): collect LiquidationEvents for those UIDs.
    ///   Pass 3 (accounts.get_mut — per-key write): apply status updates.
    pub fn run_risk_tick(&self) -> Vec<super::super::types::LiquidationEvent> {
        use super::super::types::RiskStatus;

        // Only accounts with open positions can breach maintenance margin.
        // Scanning every cached account every 10ms regresses 40K/100K WS tests even
        // when the test only places resting orders and no position exists.
        let risk_user_ids = self.exposed_users();

        // Pass 1: read exposed accounts, compute new status for each.
        struct Update {
            user_id: i64,
            old_status: RiskStatus,
            new_status: RiskStatus,
        }

        let updates: Vec<Update> = risk_user_ids
            .iter()
            .filter_map(|user_id| self.accounts.get(user_id))
            .filter_map(|entry| {
                let acct = entry.value();
                // B2: skip accounts whose mark price has never been updated — their
                // equity is stale (mark == entry_price, unrealized_pnl == 0) and
                // checking them would produce false liquidations.
                if acct.liquidation_blocked || !acct.mark_price_ever_updated {
                    return None;
                }
                if matches!(
                    acct.status,
                    RiskStatus::Liquidating | RiskStatus::Liquidated
                ) || (acct.status == RiskStatus::Bankruptcy && !acct.has_closes()) {
                    return None;
                }
                let equity = acct.equity;
                let used_margin = acct.used_margin;
                let maintenance_margin = acct.maintenance_margin;

                let new_status = if used_margin == 0 {
                    RiskStatus::Normal
                } else {
                    crate::risk::assessment::margin_status(i128::from(equity), i128::from(maintenance_margin))
                };

                // A zero-margin close may still be executable. Route the account
                // through cancellation before the local bankruptcy sweep.
                let new_status = if new_status == RiskStatus::Bankruptcy && acct.has_closes() {
                    RiskStatus::LiquidationPending
                } else { new_status };
                Some(Update {
                    user_id: acct.user_id,
                    old_status: acct.status,
                    new_status,
                })
            })
            .collect();

        // Pass 2: scan positions for UIDs newly entering LiquidationPending.
        let liq_uids: Vec<i64> = updates
            .iter()
            .filter(|u| {
                u.new_status == RiskStatus::LiquidationPending
                    && u.old_status != RiskStatus::LiquidationPending
            })
            .map(|u| u.user_id)
            .collect();

        let to_liquidate: Vec<super::super::types::LiquidationEvent> = if liq_uids.is_empty() {
            Vec::new()
        } else {
            let mut liq_uids = liq_uids;
            liq_uids.sort_unstable();
            self.positions
                .iter()
                .filter(|e| liq_uids.binary_search(&e.key().0).is_ok())
                .map(|e| super::super::types::LiquidationEvent {
                    user_id: e.key().0,
                    instrument_id: e.key().1,
                    margin_mode: e.key().2,
                    side: e.value().side,
                    qty_lots: e.value().qty_lots,
                    liq_price_ticks: e.value().liquidation_price_ticks,
                })
                .collect()
        };

        // Pass 3: apply status updates one at a time (no iter_mut).
        // Compare-and-swap: only update if status hasn't been changed by on_fill
        // (e.g. Liquidating set by the tick task) between Pass 1 and Pass 3.
        for u in &updates {
            if let Some(mut acct) = self.accounts.get_mut(&u.user_id) {
                if acct.status == u.old_status {
                    acct.status = u.new_status;
                }
            }
        }

        to_liquidate
    }
}
