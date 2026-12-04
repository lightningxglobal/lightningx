use dashmap::DashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use super::calc;
use super::types::{AccountRiskState, PositionRiskState, PositionSide, RiskStatus};

pub struct RiskEngine {
    pub accounts: DashMap<i64, AccountRiskState>,
    pub positions: DashMap<(i64, [u8; 16]), PositionRiskState>,
    pub mark_prices: DashMap<[u8; 16], i64>,
    // symbol → user_ids with open positions (for mark-price scan in Phase 3).
    // HashSet for O(1) insert/remove in on_fill (hot recv-spin path).
    pub symbol_position_index: DashMap<[u8; 16], std::collections::HashSet<i64>>,
    /// Gross open interest per symbol in lots: Σ qty_lots over every open
    /// position. Maintained incrementally by on_fill (O(1)); read by the
    /// order-entry OI cap check.
    pub symbol_oi_lots: DashMap<[u8; 16], AtomicI64>,
    /// Insurance fund balance in cents.  Positive = surplus absorbed from profitable
    /// liquidations; negative = fund debt from socialised losses.
    pub insurance_fund_atoms: AtomicI64,
}

impl RiskEngine {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            accounts: DashMap::new(),
            positions: DashMap::new(),
            mark_prices: DashMap::new(),
            symbol_position_index: DashMap::new(),
            symbol_oi_lots: DashMap::new(),
            insurance_fund_atoms: AtomicI64::new(0),
        })
    }

    /// Returns the current insurance fund balance in cents.
    pub fn insurance_fund(&self) -> i64 {
        self.insurance_fund_atoms.load(Ordering::Relaxed)
    }

    pub fn initialize_account(&self, user_id: i64, usdt_balance_atoms: i64) {
        self.accounts
            .insert(user_id, AccountRiskState::new(user_id, usdt_balance_atoms));
    }

    /// Apply a newly committed USDT deposit to an already loaded account.
    pub fn credit_deposit(&self, user_id: i64, amount_atoms: i64) {
        if let Some(mut account) = self.accounts.get_mut(&user_id) {
            account.equity += amount_atoms;
            account.available_margin.fetch_add(amount_atoms, Ordering::Relaxed);
        }
    }

    pub fn account_count(&self) -> usize {
        self.accounts.len()
    }

    pub fn mark_price_ticks(&self, symbol: &[u8; 16]) -> Option<i64> {
        self.mark_prices.get(symbol).map(|v| *v)
    }

    pub fn force_mark_price_for_test(&self, symbol: [u8; 16], price_ticks: i64) {
        self.mark_prices.insert(symbol, price_ticks);
    }

    pub fn set_account_status(&self, user_id: i64, status: RiskStatus) -> bool {
        let Some(mut acct) = self.accounts.get_mut(&user_id) else {
            return false;
        };
        acct.status = status;
        true
    }

    pub fn set_account_status_if(
        &self,
        user_id: i64,
        expected: RiskStatus,
        status: RiskStatus,
    ) -> bool {
        let Some(mut acct) = self.accounts.get_mut(&user_id) else {
            return false;
        };
        if acct.status != expected {
            return false;
        }
        acct.status = status;
        true
    }

    /// Hot path: lock-free reserve using CAS on `available_margin`.
    /// Uses `accounts.get()` (shared shard read-lock) so concurrent
    /// `release_order_margin` calls on other users in the same shard never block.
    /// Gross open interest for a symbol in lots. O(1).
    pub fn symbol_open_interest_lots(&self, symbol: &[u8; 16]) -> i64 {
        self.symbol_oi_lots
            .get(symbol)
            .map(|v| v.load(Ordering::Relaxed).max(0))
            .unwrap_or(0)
    }

    /// Per-user-per-symbol position cap. `max_position_lots == 0` disables.
    /// O(1): one DashMap read. Conservative: counts the existing position
    /// plus the full new order quantity (a closing order may be rejected
    /// near the cap — acceptable, the user can close in smaller clips).
    pub fn check_position_limit(
        &self,
        user_id: i64,
        symbol: &[u8; 16],
        additional_lots: i64,
        max_position_lots: i64,
    ) -> Result<(), &'static str> {
        if max_position_lots <= 0 {
            return Ok(());
        }
        let current = self
            .positions
            .get(&(user_id, *symbol))
            .map(|p| p.qty_lots)
            .unwrap_or(0);
        if current.saturating_add(additional_lots) > max_position_lots {
            return Err("Position limit exceeded");
        }
        Ok(())
    }

    /// Market-wide gross open interest cap for a symbol.
    /// `max_oi_lots == 0` disables. O(1).
    pub fn check_symbol_oi_limit(
        &self,
        symbol: &[u8; 16],
        additional_lots: i64,
        max_oi_lots: i64,
    ) -> Result<(), &'static str> {
        if max_oi_lots <= 0 {
            return Ok(());
        }
        if self
            .symbol_open_interest_lots(symbol)
            .saturating_add(additional_lots)
            > max_oi_lots
        {
            return Err("Symbol open interest limit exceeded");
        }
        Ok(())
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
    pub fn run_adl(
        &self,
        symbol: [u8; 16],
        notional_scale: i64,
        leverage: u8,
        maintenance_rate_bps: i64,
    ) -> Vec<super::types::AdlEvent> {
        use super::types::{AdlEvent, PositionSide};
        let mut events = Vec::new();

        // Bankrupt holders of this symbol (cheap scan of the symbol index).
        let holders: Vec<i64> = self
            .symbol_position_index
            .get(&symbol)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        let bankrupts: Vec<(i64, PositionSide, i64, i64)> = holders
            .iter()
            .filter(|uid| {
                self.accounts
                    .get(uid)
                    .map(|a| a.status == RiskStatus::Bankruptcy)
                    .unwrap_or(false)
            })
            .filter_map(|uid| {
                let p = self.positions.get(&(*uid, symbol))?;
                Some((*uid, p.side, p.qty_lots, p.bankruptcy_price_ticks))
            })
            .collect();
        if bankrupts.is_empty() {
            return events;
        }

        for (bankrupt_uid, b_side, mut qty_left, bkrpt_price) in bankrupts {
            // Opposite-side candidates ranked by ADL score:
            // profit share × leverage proxy (uPnL relative to margin).
            let mut candidates: Vec<(i64, i64, i128)> = holders
                .iter()
                .filter(|uid| **uid != bankrupt_uid)
                .filter_map(|uid| {
                    let p = self.positions.get(&(*uid, symbol))?;
                    if p.side == b_side {
                        return None;
                    }
                    let score = (p.unrealized_pnl.max(0) as i128 * 10_000)
                        / p.initial_margin.max(1) as i128;
                    Some((*uid, p.qty_lots, score))
                })
                .collect();
            candidates.sort_by_key(|&(_, _, score)| std::cmp::Reverse(score));

            for (cand_uid, cand_qty, _) in candidates {
                if qty_left <= 0 {
                    break;
                }
                let take = qty_left.min(cand_qty);
                // Counterparty: forced close at the bankruptcy price
                // (normal PnL against their own cost basis).
                let close_side_cand = if b_side == PositionSide::Long { 0 } else { 1 };
                self.on_fill(
                    cand_uid, symbol, close_side_cand, bkrpt_price, take, 0,
                    notional_scale, leverage, maintenance_rate_bps, 0,
                );
                // Bankrupt: settled at the same price (liq path, zero
                // spread → no fund movement on this leg).
                let close_side_b = if b_side == PositionSide::Long { 1 } else { 0 };
                self.on_fill(
                    bankrupt_uid, symbol, close_side_b, bkrpt_price, take, 0,
                    notional_scale, leverage, maintenance_rate_bps, bkrpt_price,
                );
                events.push(AdlEvent {
                    bankrupt_user_id: bankrupt_uid,
                    counterparty_user_id: cand_uid,
                    qty_lots: take,
                    price_ticks: bkrpt_price,
                });
                qty_left -= take;
            }

            // Socialize whatever deficit remains: the account is zeroed,
            // the fund absorbs the loss (possibly going negative).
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

    /// S7.2 — charge `fee_atoms` to `user_id` (negative = rebate credit)
    /// and credit it to the insurance fund. equity and available both
    /// move by −fee (realized cash out). Conservation:
    /// Σequity + fund is unchanged, so the venue-wide law extends to fees
    /// with no new term. O(1).
    pub fn charge_fee(&self, user_id: i64, fee_atoms: i64) {
        if fee_atoms == 0 {
            return;
        }
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(mut acct) = self.accounts.get_mut(&user_id) {
            acct.equity -= fee_atoms;
            acct.available_margin.fetch_sub(fee_atoms, Relaxed);
        }
        self.insurance_fund_atoms.fetch_add(fee_atoms, Relaxed);
    }

    /// reduce-only gate (testnet): the order must REDUCE an existing
    /// opposite-side position and not exceed it. Returns Ok with the
    /// (possibly capped) quantity that is allowed to execute, or Err if
    /// it would open/increase/flip. O(1): one position point read.
    ///   * no position, or same side as the order's resulting exposure →
    ///     reject (a buy reduces a SHORT; a sell reduces a LONG);
    ///   * qty > position size → cap to the position size.
    pub fn check_reduce_only(
        &self,
        user_id: i64,
        symbol: &[u8; 16],
        order_side: u8, // 0 = buy, 1 = sell
        qty_lots: i64,
    ) -> Result<i64, &'static str> {
        let pos = self
            .positions
            .get(&(user_id, *symbol))
            .ok_or("reduce-only: no open position to reduce")?;
        let reduces = match pos.side {
            PositionSide::Long => order_side == 1,  // sell reduces a long
            PositionSide::Short => order_side == 0, // buy reduces a short
        };
        if !reduces {
            return Err("reduce-only: order would increase the position");
        }
        Ok(qty_lots.min(pos.qty_lots))
    }

    pub fn check_leverage_tier(
        &self,
        user_id: i64,
        symbol: &[u8; 16],
        add_notional_atoms: i64,
        notional_scale: i64,
        tiers: &[(i64, u8)],
        used_leverage: u8,
    ) -> Result<(), &'static str> {
        if tiers.is_empty() {
            return Ok(());
        }
        let current = self
            .positions
            .get(&(user_id, *symbol))
            .map(|p| {
                calc::calc_notional_atoms(p.mark_price_ticks, p.qty_lots, notional_scale)
            })
            .unwrap_or(0);
        let total = current.saturating_add(add_notional_atoms.max(0));
        if calc::max_leverage_for_notional(total, tiers) < used_leverage {
            return Err("Leverage exceeds risk tier for position size");
        }
        Ok(())
    }

    pub fn check_and_reserve_margin(
        &self,
        user_id: i64,
        initial_margin_atoms: i64,
    ) -> Result<i64, &'static str> {
        use std::sync::atomic::Ordering;
        let entry = self.accounts.get(&user_id).ok_or("Account not found")?;
        if !entry.can_place_order() {
            return Err("Account in liquidation");
        }
        loop {
            let cur = entry.available_margin.load(Ordering::Relaxed);
            if cur < initial_margin_atoms {
                return Err("Insufficient margin");
            }
            if entry
                .available_margin
                .compare_exchange_weak(
                    cur,
                    cur - initial_margin_atoms,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                entry
                    .order_margin
                    .fetch_add(initial_margin_atoms, Ordering::Relaxed);
                return Ok(initial_margin_atoms);
            }
        }
    }

    /// Hot path (recv-spin): lock-free release, clamped to the amount that is
    /// still reserved so duplicate or stale terminal events cannot underflow.
    /// Uses `accounts.get()` (shared shard read-lock) — never blocks concurrent
    /// `check_and_reserve_margin` on other users in the same shard.
    pub fn release_order_margin(&self, user_id: i64, initial_margin_atoms: i64) -> i64 {
        use std::sync::atomic::Ordering;
        let Some(entry) = self.accounts.get(&user_id) else {
            return 0;
        };
        loop {
            let current = entry.order_margin.load(Ordering::Relaxed);
            let released = initial_margin_atoms.max(0).min(current.max(0));
            if released == 0 {
                return 0;
            }
            if entry
                .order_margin
                .compare_exchange_weak(
                    current,
                    current - released,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                entry
                    .available_margin
                    .fetch_add(released, Ordering::Relaxed);
                return released;
            }
        }
    }

    /// Called on every FILLED or PARTIAL_FILL event.
    ///
    /// order_side: 0=buy (long), 1=sell (short) — same encoding as SBE/OrderRuntimeMeta.
    /// fill_margin_atoms: proportional initial margin for this fill (caller computes from
    ///   original order margin × fill_qty / order_qty).
    pub fn on_fill(
        &self,
        user_id: i64,
        symbol: [u8; 16],
        order_side: u8,
        fill_price_ticks: i64,
        fill_qty_lots: i64,
        fill_margin_atoms: i64,
        notional_scale: i64,
        leverage: u8,
        maintenance_rate_bps: i64,
        liq_price_ticks: i64, // non-zero for forced-liquidation: user settled here, spread → insurance fund
    ) -> i64 {
        if fill_qty_lots <= 0 {
            return 0;
        }

        let fill_side = if order_side == 0 {
            PositionSide::Long
        } else {
            PositionSide::Short
        };
        let key = (user_id, symbol);

        // For liquidation orders, the user is settled at liq_price_ticks (not the actual
        // fill price). The spread between fill and liq price is exchange revenue.
        let settlement_price_ticks = if liq_price_ticks != 0 {
            liq_price_ticks
        } else {
            fill_price_ticks
        };

        // Compute new position state without holding shard locks.
        let (old_unrealized_pnl, old_maintenance_margin, old_qty_lots) = self
            .positions
            .get(&key)
            .map(|p| (p.unrealized_pnl, p.maintenance_margin, p.qty_lots))
            .unwrap_or((0, 0, 0));

        let (new_pos, released_used_margin, realized_pnl_cents) = {
            let existing = self.positions.get(&key);
            compute_position_update(
                existing.as_deref(),
                user_id,
                symbol,
                fill_side,
                settlement_price_ticks,
                fill_qty_lots,
                fill_margin_atoms,
                notional_scale,
                leverage,
                maintenance_rate_bps,
            )
        };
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
        let insurance_delta: i64 = if released_used_margin > 0 {
            if liq_price_ticks != 0 {
                // Exchange pockets the spread between actual fill and liquidation price.
                // sell close (long liq): fill > liq → (fill - liq) * qty / scale > 0
                // buy  close (short liq): liq > fill → (liq - fill) * qty / scale > 0
                let sign: i64 = if order_side == 1 { 1 } else { -1 }; // sell=+1, buy=-1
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
                if is_liquidating {
                    realized_pnl_cents
                } else {
                    0
                }
            }
        } else {
            0
        };
        if insurance_delta != 0 {
            self.insurance_fund_atoms
                .fetch_add(insurance_delta, Ordering::Relaxed);
        }

        // Apply account update: move fill_margin from order_margin → used_margin (opening),
        // or release used_margin and credit realized PnL (closing).
        //
        // Flip case: closed old position AND opened a new one on the opposite side.
        // The flip's new_pos.side == fill_side (e.g. closed long via sell → new Short pos).
        // For a simple partial close, new_pos.side is still the old side → flip_margin = 0.
        let (flip_margin, flip_dust) = match &new_pos {
            Some(p) if p.side == fill_side => {
                let fm = p.initial_margin;
                // A4: integer division truncates; the remainder (dust) would be silently
                // lost. Credit it back to available_margin so the venue-wide sum is exact.
                let dust = if fill_qty_lots > 0 {
                    fill_margin_atoms * p.qty_lots % fill_qty_lots
                } else {
                    0
                };
                (fm, dust)
            }
            _ => (0, 0),
        };
        if let Some(mut acct) = self.accounts.get_mut(&user_id) {
            use std::sync::atomic::Ordering::Relaxed;
            // B3: liquidation IOC orders never go through check_and_reserve_margin,
            // so order_margin was never incremented for them. Decrementing it with
            // .max(0) would silently lose value. Skip the order_margin adjustment
            // entirely for liquidation fills (liq_price_ticks != 0).
            if liq_price_ticks == 0 {
                let old_om = acct.order_margin.load(Relaxed);
                acct.order_margin
                    .store((old_om - fill_margin_atoms).max(0), Relaxed);
            }
            if released_used_margin > 0 {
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
                    old_av + fill_margin_atoms + released_used_margin + realized_pnl_cents
                        - flip_margin + flip_dust,
                    Relaxed,
                );
                // After forced liquidation close, let run_risk_tick re-evaluate status.
                if acct.status == RiskStatus::Liquidating {
                    acct.status = RiskStatus::Normal;
                }
            } else {
                // Opening: move order_margin → used_margin.
                acct.used_margin += fill_margin_atoms;
            }
            acct.unrealized_pnl += unrealized_pnl_delta;
            acct.maintenance_margin = (acct.maintenance_margin + maintenance_margin_delta).max(0);
            acct.equity = acct.available_margin.load(Relaxed)
                + acct.order_margin.load(Relaxed)
                + acct.used_margin
                + acct.unrealized_pnl;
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
                .insert(user_id);
        } else if let Some(mut idx) = self.symbol_position_index.get_mut(&symbol) {
            idx.remove(&user_id);
        }
        realized_pnl_cents
    }

    // -------------------------------------------------------------------------
    // Phase 3: mark price + incremental unrealized PnL + risk tick
    // -------------------------------------------------------------------------

    /// Update the EWMA mark price for a symbol and incrementally adjust unrealized PnL
    /// for users with open positions.  Called from the WS Aeron public receive thread
    /// every time a depth snapshot arrives (~10ms cadence).
    ///
    /// EWMA: mark = 0.1 × new_price + 0.9 × old_mark  (α=0.1)
    pub fn update_mark_price(&self, symbol: [u8; 16], new_price_ticks: i64, notional_scale: i64) {
        if new_price_ticks <= 0 {
            return;
        }

        // Compute the new EWMA mark price.
        let mark_ticks = {
            let old = self
                .mark_prices
                .get(&symbol)
                .map(|v| *v)
                .unwrap_or(new_price_ticks);
            // α=0.1 in integer: (1*new + 9*old) / 10
            (new_price_ticks + 9 * old) / 10
        };
        self.mark_prices.insert(symbol, mark_ticks);

        // Update unrealized PnL for every user with a position in this symbol.
        let user_ids: Vec<i64> = self
            .symbol_position_index
            .get(&symbol)
            .map(|v| v.iter().copied().collect())
            .unwrap_or_default();

        for uid in user_ids {
            let key = (uid, symbol);
            let upnl_delta = {
                let Some(mut pos) = self.positions.get_mut(&key) else {
                    continue;
                };
                let old_upnl = pos.unrealized_pnl;
                let new_upnl = calc::calc_unrealized_pnl_atoms(
                    pos.side,
                    pos.qty_lots,
                    pos.entry_price_ticks,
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
    }

    /// Called every ~10ms from a dedicated timer task.  Scans open-position users,
    /// updates RiskStatus, and returns a vec of positions that need liquidation.
    ///
    /// Two-pass design to avoid nested DashMap shard lock acquisition:
    ///   Pass 1 (positions.iter + accounts.get): compute new statuses for users with exposure
    ///            that transition to LiquidationPending.
    ///   Pass 2 (positions.iter — shared read): collect LiquidationEvents for those UIDs.
    ///   Pass 3 (accounts.get_mut — per-key write): apply status updates.
    pub fn run_risk_tick(&self) -> Vec<super::types::LiquidationEvent> {
        use super::types::RiskStatus;

        // Only accounts with open positions can breach maintenance margin.
        // Scanning every cached account every 10ms regresses 40K/100K WS tests even
        // when the test only places resting orders and no position exists.
        let mut risk_user_ids: Vec<i64> = self.positions.iter().map(|e| e.key().0).collect();
        if risk_user_ids.is_empty() {
            return Vec::new();
        }
        // Keep sort+dedup for the current pressure-test shape. Benchmarked in
        // benches/risk_dedup_bench.rs on 2026-06-05: with 40K users and 1-2
        // positions/user, sort+dedup is ~7-9x faster than HashSet. HashSet only
        // wins in high-duplicate shapes such as 10K users x 4 symbols. Revisit
        // if the typical account position fanout grows beyond ~3 positions/user.
        risk_user_ids.sort_unstable();
        risk_user_ids.dedup();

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
                if !acct.mark_price_ever_updated {
                    return None;
                }
                if matches!(
                    acct.status,
                    RiskStatus::Liquidating | RiskStatus::Liquidated | RiskStatus::Bankruptcy
                ) {
                    return None;
                }
                let equity = acct.equity;
                let used_margin = acct.used_margin;
                let maintenance_margin = acct.maintenance_margin;

                let new_status = if used_margin == 0 {
                    RiskStatus::Normal
                } else if equity <= 0 {
                    RiskStatus::Bankruptcy
                } else if equity <= maintenance_margin {
                    RiskStatus::LiquidationPending
                } else if equity * 2 < 3 * maintenance_margin {
                    RiskStatus::MarginCall
                } else {
                    RiskStatus::Normal
                };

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

        let to_liquidate: Vec<super::types::LiquidationEvent> = if liq_uids.is_empty() {
            Vec::new()
        } else {
            let mut liq_uids = liq_uids;
            liq_uids.sort_unstable();
            self.positions
                .iter()
                .filter(|e| liq_uids.binary_search(&e.key().0).is_ok())
                .map(|e| super::types::LiquidationEvent {
                    user_id: e.key().0,
                    symbol: e.key().1,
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

/// Pure function — computes next position state given existing position and a fill.
/// Returns (new_position_or_none, released_used_margin, realized_pnl_cents).
fn compute_position_update(
    existing: Option<&PositionRiskState>,
    user_id: i64,
    symbol: [u8; 16],
    fill_side: PositionSide,
    fill_price_ticks: i64,
    fill_qty_lots: i64,
    fill_margin_atoms: i64,
    notional_scale: i64,
    leverage: u8,
    maintenance_rate_bps: i64,
) -> (Option<PositionRiskState>, i64, i64) {
    let Some(pos) = existing else {
        // No existing position — open new.
        let notional = calc::calc_notional_atoms(fill_price_ticks, fill_qty_lots, notional_scale);
        let maint = calc::calc_maintenance_margin_atoms(notional, maintenance_rate_bps);
        let liq = calc::calc_liquidation_price_ticks(
            fill_price_ticks,
            leverage,
            maintenance_rate_bps,
            fill_side,
        );
        let bkrpt = calc::calc_bankruptcy_price_ticks(fill_price_ticks, leverage, fill_side);
        return (
            Some(PositionRiskState {
                user_id,
                symbol,
                side: fill_side,
                qty_lots: fill_qty_lots,
                cost_atoms: notional, // open cost = fill value
                entry_price_ticks: fill_price_ticks,
                mark_price_ticks: fill_price_ticks,
                unrealized_pnl: 0,
                initial_margin: fill_margin_atoms,
                maintenance_margin: maint,
                liquidation_price_ticks: liq,
                bankruptcy_price_ticks: bkrpt,
                leverage,
            }),
            0,
            0,
        );
    };

    let mut updated = pos.clone();
    updated.mark_price_ticks = fill_price_ticks;

    if pos.side == fill_side {
        // Adding to same-side position — weighted-average entry price for
        // display/liq reference; the PnL-bearing state is cost_atoms.
        let old_qty = pos.qty_lots;
        let new_qty = old_qty + fill_qty_lots;
        updated.entry_price_ticks = ((pos.entry_price_ticks as i128 * old_qty as i128
            + fill_price_ticks as i128 * fill_qty_lots as i128)
            / new_qty as i128) as i64;
        updated.qty_lots = new_qty;
        updated.cost_atoms +=
            calc::calc_notional_atoms(fill_price_ticks, fill_qty_lots, notional_scale);
        updated.initial_margin += fill_margin_atoms;
        refresh_risk_fields(&mut updated, notional_scale, maintenance_rate_bps);
        refresh_unrealized_pnl(&mut updated, notional_scale);
        return (Some(updated), 0, 0);
    }

    // Opposite side — reducing or closing the position.
    let sign: i128 = if pos.side == PositionSide::Long {
        1
    } else {
        -1
    };

    if fill_qty_lots >= pos.qty_lots {
        // Close (and possibly flip). PnL against COST BASIS: the exit
        // value and the recorded cost are both exact atoms, so the two
        // sides of every trade book equal-and-opposite amounts and the
        // venue-wide zero-sum law holds with no truncation residue
        // (S2.4; VWAP-based PnL provably minted ~1e6 atoms per 300
        // random trades).
        let close_qty = pos.qty_lots;
        let exit_value =
            calc::calc_notional_atoms(fill_price_ticks, close_qty, notional_scale) as i128;
        let realized_pnl = sign * (exit_value - pos.cost_atoms as i128);
        let released_margin = pos.initial_margin;

        let remaining_qty = fill_qty_lots - close_qty;
        if remaining_qty == 0 {
            return (None, released_margin, realized_pnl as i64);
        }

        // Flipped to opposite side.
        let flip_margin = fill_margin_atoms * remaining_qty / fill_qty_lots;
        let notional = calc::calc_notional_atoms(fill_price_ticks, remaining_qty, notional_scale);
        let maint = calc::calc_maintenance_margin_atoms(notional, maintenance_rate_bps);
        let liq = calc::calc_liquidation_price_ticks(
            fill_price_ticks,
            leverage,
            maintenance_rate_bps,
            fill_side,
        );
        let bkrpt = calc::calc_bankruptcy_price_ticks(fill_price_ticks, leverage, fill_side);
        (
            Some(PositionRiskState {
                user_id,
                symbol,
                side: fill_side,
                qty_lots: remaining_qty,
                cost_atoms: notional, // fresh side opens at the fill value
                entry_price_ticks: fill_price_ticks,
                mark_price_ticks: fill_price_ticks,
                unrealized_pnl: 0,
                initial_margin: flip_margin,
                maintenance_margin: maint,
                liquidation_price_ticks: liq,
                bankruptcy_price_ticks: bkrpt,
                leverage,
            }),
            released_margin,
            realized_pnl as i64,
        )
    } else {
        // Partial close: release a PRO-RATA share of the cost basis. The
        // division truncates, but the残 remainder stays inside
        // cost_atoms — redistribution within the user, never creation.
        let close_qty = fill_qty_lots;
        let released_cost =
            (pos.cost_atoms as i128 * close_qty as i128 / pos.qty_lots as i128) as i64;
        let exit_value =
            calc::calc_notional_atoms(fill_price_ticks, close_qty, notional_scale) as i128;
        let realized_pnl = sign * (exit_value - released_cost as i128);
        let released_margin = pos.initial_margin * close_qty / pos.qty_lots;

        updated.qty_lots = pos.qty_lots - close_qty;
        updated.cost_atoms = pos.cost_atoms - released_cost;
        updated.initial_margin = pos.initial_margin - released_margin;
        refresh_risk_fields(&mut updated, notional_scale, maintenance_rate_bps);
        refresh_unrealized_pnl(&mut updated, notional_scale);
        (Some(updated), released_margin, realized_pnl as i64)
    }
}

/// Recompute maintenance_margin, liquidation_price, bankruptcy_price from current qty/entry.
fn refresh_risk_fields(
    pos: &mut PositionRiskState,
    notional_scale: i64,
    maintenance_rate_bps: i64,
) {
    let notional = calc::calc_notional_atoms(pos.entry_price_ticks, pos.qty_lots, notional_scale);
    pos.maintenance_margin = calc::calc_maintenance_margin_atoms(notional, maintenance_rate_bps);
    pos.liquidation_price_ticks = calc::calc_liquidation_price_ticks(
        pos.entry_price_ticks,
        pos.leverage,
        maintenance_rate_bps,
        pos.side,
    );
    pos.bankruptcy_price_ticks =
        calc::calc_bankruptcy_price_ticks(pos.entry_price_ticks, pos.leverage, pos.side);
}

fn refresh_unrealized_pnl(pos: &mut PositionRiskState, notional_scale: i64) {
    pos.unrealized_pnl = calc::calc_unrealized_pnl_atoms(
        pos.side,
        pos.qty_lots,
        pos.entry_price_ticks,
        pos.mark_price_ticks,
        notional_scale,
    );
}

#[cfg(test)]
mod tests;
