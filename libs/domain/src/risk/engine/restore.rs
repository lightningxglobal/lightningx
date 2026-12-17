//! Rebuild an account from its persisted row — the pure half of the OMS
//! hydrate, kept here so it can be unit-tested without PostgreSQL.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use dashmap::mapref::entry::Entry;

use super::super::types::{AccountRiskState, AccountSnapshot, AdlReservation, RiskStatus};
use super::{RiskEngine, refresh_risk_fields, refresh_unrealized_pnl};
use crate::symbol_rules::SymbolRules;

/// Returns `(equity, available)` for a restored account. uPnL restarts at
/// 0, so equity restarts at cash and available excludes the uPnL that was
/// in the snapshot; the first mark-price update adds it back to equity
/// only. Legacy rows (`cash` NULL) keep the old formula, which folds the
/// snapshot's uPnL into available.
pub fn hydrate_values(cash: Option<i64>, equity: i64, used: i64, order: i64) -> (i64, i64) {
    match cash {
        Some(cash) => (cash, cash - used - order),
        None => (equity, equity - used - order),
    }
}

/// Build the in-memory account from a persisted snapshot. uPnL restarts
/// at 0 and maintenance margin at 0; the first mark-price update and the
/// next risk tick recompute them.
pub fn restore_account(
    user_id: i64,
    equity: i64,
    used_margin: i64,
    order_margin: i64,
    cash: Option<i64>,
    version: u64,
    status: RiskStatus,
) -> AccountRiskState {
    let (equity, available) = hydrate_values(cash, equity, used_margin, order_margin);
    AccountRiskState {
        user_id,
        equity,
        available_margin: AtomicI64::new(available),
        order_margin: AtomicI64::new(order_margin),
        used_margin,
        maintenance_margin: 0,
        unrealized_pnl: 0,
        // No liquidation order survives a restart (they are IOC), and the
        // tick never retries an account already in these states: re-arm
        // it so the tick re-evaluates it once marks arrive.
        status: match status {
            RiskStatus::Liquidating | RiskStatus::LiquidationPending => RiskStatus::MarginCall,
            other => other,
        },
        liquidation_blocked: false,
        close_only: false,
        max_leverage: None,
        // B2: run_risk_tick skips this account until update_mark_price()
        // sets it, preventing false liquidations from stale equity right
        // after hydration.
        mark_price_ever_updated: false,
        closes: Vec::new(),
        adl_reservation: None,
        admission_key: AtomicU64::new(0),
        version: AtomicU64::new(version),
    }
}

impl RiskEngine {
    /// The account's write guard synchronizes the restriction with margin reservations.
    pub fn set_liquidation_blocked(&self, user: i64, blocked: bool) {
        if let Some(mut account) = self.accounts.get_mut(&user) {
            account.liquidation_blocked = blocked;
        }
    }

    /// Install an already committed ADL leg while the caller owns the user's
    /// state lock. Only the exact held case can change the account.
    pub fn install_adl_receipt(
        &self,
        reservation: AdlReservation,
        receipt: AccountSnapshot,
        position_after: (i64, i64, i64),
        rules: SymbolRules,
    ) -> Option<()> {
        let (lots, cost, position_margin) = position_after;
        if lots < 0 || cost < 0 || position_margin < 0 || receipt.order_margin != 0
            || (lots == 0 && (cost != 0 || position_margin != 0))
        {
            return None;
        }
        let symbol = reservation.instrument_id;
        let user = receipt.user_id;
        let key = (user, symbol, reservation.mode);
        let exposed = lots > 0 || self.held_positions(user).into_iter().any(|held| held != (symbol, key.2));
        // Marks update the same position before adding their PnL delta to the
        // account. Add our own delta so an in-flight mark still applies once.
        let Entry::Occupied(mut position) = self.positions.entry(key) else { return None };
        let mut account = self.accounts.get_mut(&user)?;
        let prior = position.get();
        if account.adl_reservation.as_deref() != Some(&reservation)
            || account.version.load(Ordering::Relaxed).checked_add(1)? != receipt.version
            || account.has_closes() || account.order_margin.load(Ordering::Relaxed) != 0
            || lots >= prior.qty_lots || cost > prior.cost_atoms || position_margin > prior.initial_margin
            || account.used_margin.checked_sub(prior.initial_margin - position_margin)? != receipt.used_margin
            || receipt.used_margin < 0
        {
            return None;
        }
        let closed = prior.qty_lots - lots;
        let remaining = (lots > 0).then(|| {
            let mut remaining = prior.clone();
            remaining.qty_lots = lots;
            remaining.cost_atoms = cost;
            remaining.initial_margin = position_margin;
            remaining.liquidation_remainder = None;
            if let Some(mark) = self.fill_mark(symbol) {
                remaining.mark_price_ticks = mark;
            }
            refresh_risk_fields(&mut remaining, rules.notional_scale, rules.maintenance_rate_bps);
            refresh_unrealized_pnl(&mut remaining, rules.notional_scale);
            remaining
        });
        let unrealized_pnl = i64::try_from(i128::from(account.unrealized_pnl) - i128::from(prior.unrealized_pnl)
            + i128::from(remaining.as_ref().map_or(0, |p| p.unrealized_pnl))).ok()?;
        let maintenance = account.maintenance_margin.checked_sub(prior.maintenance_margin)?
            .checked_add(remaining.as_ref().map_or(0, |p| p.maintenance_margin))?;
        let available = receipt.cash.checked_sub(receipt.used_margin)?;
        let equity = receipt.cash.checked_add(unrealized_pnl)?;
        let status = if exposed {
            match [receipt.status, account.status].into_iter().max_by_key(|status| status.to_u8())? {
                RiskStatus::Normal => RiskStatus::Normal,
                RiskStatus::MarginCall => RiskStatus::MarginCall,
                _ => RiskStatus::LiquidationPending,
            }
        } else {
            RiskStatus::Normal
        };

        if let Some(remaining) = remaining {
            position.insert(remaining);
        } else {
            position.remove();
        }
        account.available_margin.store(available, Ordering::Relaxed);
        account.equity = equity;
        account.unrealized_pnl = unrealized_pnl;
        account.maintenance_margin = maintenance;
        account.used_margin = receipt.used_margin;
        account.status = status;
        account.version.store(receipt.version, Ordering::Relaxed);
        account.adl_reservation = None;
        drop(account);

        if lots == 0 && let Some(mut holders) = self.symbol_position_index.get_mut(&symbol) {
            holders.remove(&(user, key.2));
        }
        if let Some(open_interest) = self.symbol_oi_lots.get(&symbol) {
            open_interest.fetch_sub(closed, Ordering::Relaxed);
        }
        Some(())
    }

    /// Boot only, before anything is served: set the account's order
    /// margin to `order_margin`, the margin its restored open orders still
    /// hold, and move available by the difference. The persisted value can
    /// include orders that were closed without an event. Returns whether
    /// it changed; false for an unknown user.
    pub fn rebuild_order_margin(&self, user_id: i64, order_margin: i64) -> bool {
        let Some(acct) = self.accounts.get_mut(&user_id) else {
            return false;
        };
        let restored = acct.order_margin.swap(order_margin, Ordering::SeqCst);
        if restored == order_margin {
            return false;
        }
        acct.available_margin
            .fetch_add(restored - order_margin, Ordering::SeqCst);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::{AccountSnapshot, AdlReservation};
    use crate::symbol_rules::SymbolRules;
    use lightning_model::Side;

    const BTC: u16 = 1;
    const ETH: u16 = 2;
    const HOLD: AdlReservation = AdlReservation {
        mode: lightning_model::MarginKind::Cross, instrument_id: BTC, bankrupt_user_id: 7, bankrupt_epoch: 1, ioc_order_id: 11, bankrupt: true,
    };
    const USER: i64 = 7;

    #[test]
    fn adl_receipt_reduces_only_the_reserved_isolated_leg() {
        use lightning_model::MarginKind::{Cross, Isolated};
        let engine = RiskEngine::new();
        let rules = SymbolRules { notional_scale: 1_000_000, ..SymbolRules::for_symbol("BTC_USDT") };
        engine.initialize_account(USER, 100);
        for mode in [Cross, Isolated] {
            engine.on_fill_for((USER, BTC, mode), Side::Buy, 100, 2, 20, 0, 1_000_000, 10, 50, 0);
        }
        let hold = AdlReservation { mode: Isolated, ..HOLD };
        assert!(engine.try_reserve_adl_account(USER, hold));
        let prior = engine.account_snapshot(USER).unwrap();
        let receipt = AccountSnapshot { cash: 90, equity: 90, used_margin: 30, version: prior.version + 1, ..prior };
        assert!(engine.install_adl_receipt(HOLD, receipt, (1, 100, 10), rules).is_none());
        assert!(engine.install_adl_receipt(hold, receipt, (1, 100, 10), rules).is_some());
        assert!(engine.install_adl_receipt(hold, receipt, (1, 100, 10), rules).is_none());
        assert_eq!(engine.positions.get(&(USER, BTC, Cross)).unwrap().qty_lots, 2);
        assert_eq!(engine.positions.get(&(USER, BTC, Isolated)).unwrap().qty_lots, 1);
    }

    #[test]
    fn partial_adl_receipt_preserves_live_risk_and_does_not_reapply_after_a_deposit() {
        let engine = RiskEngine::new();
        let rules = SymbolRules { notional_scale: 1_000_000, ..SymbolRules::for_symbol("BTC_USDT") };
        engine.initialize_account(USER, 30);
        engine.on_fill(USER, BTC, Side::Buy, 100, 2, 20, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        engine.on_fill(USER, ETH, Side::Buy, 100, 1, 0, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        let prior = engine.account_snapshot(USER).unwrap();
        let receipt = AccountSnapshot { cash: 20, equity: 20, used_margin: 10, version: prior.version + 1, ..prior };
        assert!(engine.try_reserve_adl_account(USER, HOLD));
        engine.set_mark_price(BTC, 85, rules.notional_scale);
        engine.set_mark_price(ETH, 90, rules.notional_scale);
        engine.update_external_admission();

        assert!(engine.install_adl_receipt(HOLD, receipt, (1, 100, 10), rules).is_some());
        let position = engine.positions.get(&engine.legacy_key(USER, BTC)).unwrap();
        assert_eq!((position.qty_lots, position.cost_atoms, position.initial_margin), (1, 100, 10));
        drop(position);
        assert_eq!(engine.symbol_oi_lots.get(&BTC).unwrap().load(Ordering::Relaxed), 1);
        let account = engine.accounts.get(&USER).unwrap();
        assert_eq!((account.cash(), account.equity, account.used_margin), (20, -5, 10));
        assert_eq!(account.status, RiskStatus::LiquidationPending);
        assert_eq!(account.version.load(Ordering::Relaxed), receipt.version);
        assert!(!account.can_place_order());
        drop(account);

        engine.transfer_in(USER, 20, |_| {}).unwrap();
        engine.update_external_admission();
        assert_eq!(engine.accounts.get(&USER).unwrap().status, RiskStatus::Normal);
        let next_hold = AdlReservation { ioc_order_id: 22, ..HOLD };
        assert!(engine.try_reserve_adl_account(USER, next_hold));
        assert!(engine.install_adl_receipt(HOLD, receipt, (1, 100, 10), rules).is_none());
        assert_eq!(engine.adl_reservation(USER), Some(next_hold));
        assert_eq!(engine.accounts.get(&USER).unwrap().cash(), 40);
    }

    #[test]
    fn full_adl_receipt_removes_the_last_position_and_reopens_admission() {
        let engine = RiskEngine::new();
        let rules = SymbolRules { notional_scale: 1_000_000, ..SymbolRules::for_symbol("BTC_USDT") };
        engine.initialize_account(USER, 10);
        engine.on_fill(USER, BTC, Side::Buy, 100, 1, 10, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        engine.set_mark_price(BTC, 85, rules.notional_scale);
        engine.update_external_admission();
        let prior = engine.account_snapshot(USER).unwrap();
        let receipt = AccountSnapshot { cash: 0, equity: 0, used_margin: 0,
            status: RiskStatus::Normal, version: prior.version + 1, ..prior };
        assert!(engine.try_reserve_adl_account(USER, HOLD));

        assert!(engine.install_adl_receipt(HOLD, receipt, (0, 0, 0), rules).is_some());
        assert!(!engine.positions.contains_key(&engine.legacy_key(USER, BTC)));
        assert!(engine.symbol_position_index.get(&BTC).unwrap().is_empty());
        assert_eq!(engine.symbol_oi_lots.get(&BTC).unwrap().load(Ordering::Relaxed), 0);
        let account = engine.accounts.get(&USER).unwrap();
        assert_eq!((account.equity, account.used_margin, account.unrealized_pnl), (0, 0, 0));
        assert_eq!(account.version.load(Ordering::Relaxed), receipt.version);
        assert!(account.can_place_order());
    }
}
