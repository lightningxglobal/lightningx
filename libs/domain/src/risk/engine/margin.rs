use super::*;

impl RiskEngine {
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

    pub fn check_and_reserve_margin(
        &self,
        user_id: i64,
        initial_margin_atoms: i64,
    ) -> Result<i64, lightning_model::OrderReason> {
        self.reserve_order(user_id, initial_margin_atoms, u8::MAX, None)
    }

    /// The OMS serializes validation with fills under the account's state lock.
    pub fn reserve_close(
        &self, user: i64, order: u64, symbol: u16, side: lightning_model::Side, lots: i64,
    ) -> Result<(), lightning_model::OrderReason> {
        self.reserve_close_inner(self.legacy_key(user, symbol), order, side, lots, true)
    }

    pub fn reserve_close_for(&self, key: PositionKey, order: u64, side: lightning_model::Side, lots: i64)
        -> Result<(), lightning_model::OrderReason> {
        self.reserve_close_inner(key, order, side, lots, false)
    }

    fn reserve_close_inner(&self, key: PositionKey, order: u64, side: lightning_model::Side, lots: i64, legacy: bool)
        -> Result<(), lightning_model::OrderReason> {
        let (user, symbol, mode) = key;
        use lightning_model::OrderReason;
        if self.lazy_valuation() {
            self.refresh_admission(user);
        }
        let allowed = self.check_reduce_only_for(key, side, i64::MAX)?;
        let mut account = self.accounts.get_mut(&user).ok_or(OrderReason::AccountRestricted)?;
        if !account.can_place_order() || (legacy && (account.close_only || account.max_leverage.is_some())
            && (account.has_closes() || account.order_margin.load(Ordering::Relaxed) != 0)) {
            return Err(OrderReason::AccountRestricted);
        }
        let reserved: i64 = account.closes.iter().filter(|c| c.symbol == symbol && c.mode == mode).map(|c| c.lots).sum();
        if lots <= 0 || lots > allowed - reserved {
            return Err(OrderReason::ReduceOnlyWouldIncrease);
        }
        account.closes.push(super::super::types::CloseReservation { order, symbol, mode, side, lots });
        Ok(())
    }

    pub fn restore_close(&self, user: i64, order: u64, symbol: u16, side: lightning_model::Side, lots: i64) {
        self.restore_close_for(self.legacy_key(user, symbol), order, side, lots);
    }

    pub fn restore_close_for(&self, (user, symbol, mode): PositionKey, order: u64, side: lightning_model::Side, lots: i64) {
        if let Some(mut account) = self.accounts.get_mut(&user) {
            account.closes.push(super::super::types::CloseReservation { order, symbol, mode, side, lots });
        }
    }

    /// None releases the remainder after cancellation, rejection or completion.
    pub fn release_close(&self, user: i64, order: u64, fill: Option<i64>) {
        let Some(mut account) = self.accounts.get_mut(&user) else { return };
        let Some(i) = account.closes.iter().position(|c| c.order == order) else { return };
        if let Some(lots) = fill {
            account.closes[i].lots -= lots;
            if account.closes[i].lots > 0 { return; }
        }
        account.closes.swap_remove(i);
    }

    pub fn reserve_order(
        &self, user_id: i64, initial_margin_atoms: i64, leverage: u8,
        market: Option<(u16, lightning_model::Side)>,
    ) -> Result<i64, lightning_model::OrderReason> {
        self.reserve_order_for(user_id, initial_margin_atoms, leverage,
            market.map(|(symbol, side)| (symbol, self.legacy_key(user_id, symbol).2, side)))
    }

    pub fn reserve_order_for(
        &self, user_id: i64, initial_margin_atoms: i64, leverage: u8,
        market: Option<(u16, MarginKind, lightning_model::Side)>,
    ) -> Result<i64, lightning_model::OrderReason> {
        use lightning_model::OrderReason;
        use std::sync::atomic::Ordering;
        if self.lazy_valuation() {
            // Positions are valued from the live marks here, before the account guard.
            self.refresh_admission(user_id);
        }
        // An account the engine does not hold has no margin to reserve.
        let entry = self
            .accounts
            .get(&user_id)
            .ok_or(OrderReason::InsufficientMargin)?;
        let restricted = entry.close_only || entry.max_leverage.is_some_and(|cap| leverage > cap)
            || (entry.has_closes() && market.is_none_or(|(symbol, mode, side)| entry.conflicts_with_close_for(symbol, mode, side)));
        if restricted || !entry.can_place_order() {
            return Err(OrderReason::AccountRestricted);
        }
        loop {
            let cur = entry.available_margin.load(Ordering::Relaxed);
            if cur < initial_margin_atoms {
                return Err(OrderReason::InsufficientMargin);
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
}
