//! Transfers between the user's funding wallet and the trading (margin)
//! account. Money enters or leaves the trading account only here.
//!
//! Callers must serialize fills and transfers per user. `on_fill` removes
//! a closed position before it debits the realised loss from the account;
//! a transfer running between those two steps would see neither the
//! floating loss nor the realised one and overstate what may move out.
//! Margin reservation is NOT serialized with transfers: it runs under the
//! shared account guard, and the exclusive guard taken here excludes it.
//!
//! Lock order: positions (and the marked-symbol set) are read first, with
//! no account guard held; the account's `get_mut` is taken afterwards and
//! no other map is touched while it is held.

use lightning_model::TransferRejectReason;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountView {
    pub equity: i64,
    pub available: i64,
    pub used_margin: i64,
    pub order_margin: i64,
    pub unrealized_pnl: i64,
    pub transferable: i64,
    pub status: RiskStatus,
}

/// Only free margin may leave: a floating loss reduces it, a floating
/// profit does not add to it, and a negative balance gives zero.
fn transferable(available: i64, unrealized_pnl: i64) -> i64 {
    (available + unrealized_pnl.min(0)).max(0)
}

/// Snapshot taken under the account's exclusive guard. No reservation can
/// move `order_margin` meanwhile, so `account_snapshot`'s retry loop is
/// not needed; the version is bumped once for the transfer.
fn locked_snapshot(user_id: i64, acct: &AccountRiskState) -> AccountSnapshot {
    AccountSnapshot {
        user_id,
        equity: acct.equity,
        used_margin: acct.used_margin,
        order_margin: acct.order_margin.load(Ordering::SeqCst),
        cash: acct.cash(),
        version: acct.version.fetch_add(1, Ordering::SeqCst) + 1,
        status: acct.status,
    }
}

impl RiskEngine {
    /// Creates the account with zero equity if it does not exist. Never
    /// overwrites an existing one.
    pub fn ensure_account(&self, user_id: i64) {
        self.accounts
            .entry(user_id)
            .or_insert_with(|| AccountRiskState::new(user_id, 0));
    }

    /// Unrealized PnL summed over the user's positions (each valued at the
    /// last mark applied to it), not the account's running total, which
    /// can drift when fills and mark updates interleave. Also reports
    /// whether any held symbol has had no mark-price update in this
    /// process. Must be called without holding an account guard. The
    /// nested `mark_updated_symbols` read is safe: its only writer holds
    /// no other lock.
    fn positions_upnl(&self, user_id: i64) -> (i64, bool) {
        let mut upnl = 0;
        let mut unmarked = false;
        for pos in self.positions.iter() {
            if pos.key().0 != user_id {
                continue;
            }
            upnl += pos.unrealized_pnl;
            if !self.mark_updated_symbols.contains(&pos.key().1) {
                unmarked = true;
            }
        }
        (upnl, unmarked)
    }

    pub fn account_view(&self, user_id: i64) -> Option<AccountView> {
        let (upnl, _) = self.positions_upnl(user_id);
        let acct = self.accounts.get(&user_id)?;
        let available = acct.available_margin.load(Ordering::Relaxed);
        Some(AccountView {
            equity: acct.cash() + upnl,
            available,
            used_margin: acct.used_margin,
            order_margin: acct.order_margin.load(Ordering::Relaxed),
            unrealized_pnl: upnl,
            transferable: transferable(available, upnl),
            status: acct.status,
        })
    }

    /// Credits `amount` to the trading account, creating it if needed.
    /// Allowed in every status. `emit` receives the post-transfer snapshot
    /// while the exclusive guard is still held, so no later-versioned
    /// snapshot can be queued ahead of it; `emit` must not touch
    /// `accounts`.
    pub fn transfer_in(
        &self,
        user_id: i64,
        amount: i64,
        emit: impl FnOnce(AccountSnapshot),
    ) -> Result<(), TransferRejectReason> {
        if amount <= 0 {
            return Err(TransferRejectReason::InvalidAmount);
        }
        let mut acct = self
            .accounts
            .entry(user_id)
            .or_insert_with(|| AccountRiskState::new(user_id, 0));
        acct.equity += amount;
        acct.available_margin.fetch_add(amount, Ordering::Relaxed);
        emit(locked_snapshot(user_id, &acct));
        Ok(())
    }

    /// Debits `amount` from the trading account if it is within the
    /// transferable limit. `emit` as in [`Self::transfer_in`].
    pub fn transfer_out(
        &self,
        user_id: i64,
        amount: i64,
        emit: impl FnOnce(AccountSnapshot),
    ) -> Result<(), TransferRejectReason> {
        if amount <= 0 {
            return Err(TransferRejectReason::InvalidAmount);
        }
        // Read before the account guard (lock order). A mark update landing
        // in between only shifts uPnL by that tick's move.
        let (upnl, unmarked) = self.positions_upnl(user_id);
        let Some(mut acct) = self.accounts.get_mut(&user_id) else {
            return Err(TransferRejectReason::UnknownAccount);
        };
        if acct.status != RiskStatus::Normal {
            return Err(TransferRejectReason::AccountRestricted);
        }
        // Without a mark the floating loss is unknown.
        if unmarked {
            return Err(TransferRejectReason::NoMarkPrice);
        }
        // The exclusive guard shuts out check_and_reserve_margin, so
        // available cannot shrink between this check and the debit.
        let available = acct.available_margin.load(Ordering::Relaxed);
        if amount > transferable(available, upnl) {
            return Err(TransferRejectReason::InsufficientTransferable);
        }
        acct.equity -= amount;
        acct.available_margin.fetch_sub(amount, Ordering::Relaxed);
        emit(locked_snapshot(user_id, &acct));
        Ok(())
    }
}
