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
        if !entry.can_place_order() {
            // In liquidation: no new exposure until it is resolved.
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
