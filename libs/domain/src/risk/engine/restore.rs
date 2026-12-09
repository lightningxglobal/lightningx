//! Rebuild an account from its persisted row — the pure half of the OMS
//! hydrate, kept here so it can be unit-tested without PostgreSQL.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use super::super::types::{AccountRiskState, RiskStatus};
use super::RiskEngine;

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
        // B2: run_risk_tick skips this account until update_mark_price()
        // sets it, preventing false liquidations from stale equity right
        // after hydration.
        mark_price_ever_updated: false,
        adl_reserved_until: None,
        version: AtomicU64::new(version),
    }
}

impl RiskEngine {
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
