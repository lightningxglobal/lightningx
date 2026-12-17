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
//! Lock order: positions, then mark prices and scales, are read one map
//! at a time with no guard nested and no account guard held; the
//! account's `get_mut` is taken afterwards and no other map is touched
//! while it is held.

use lightning_model::TransferRejectReason;
use smallvec::SmallVec;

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
    /// False while a held symbol has had no mark-price update in this
    /// process, or its posted mark is stale; `transferable` is then 0, as
    /// a transfer out is refused.
    pub mark_available: bool,
}

/// Only free margin may leave: a floating loss reduces it, a floating
/// profit does not add to it, and a negative balance gives zero.
fn transferable(available: i64, unrealized_pnl: i64) -> i64 {
    available.saturating_add(unrealized_pnl.min(0)).max(0)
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
    /// overwrites an existing one. Order entry calls this on every order,
    /// so the common case takes only a shard read lock.
    pub fn ensure_account(&self, user_id: i64) {
        if self.accounts.contains_key(&user_id) {
            return;
        }
        self.accounts
            .entry(user_id)
            .or_insert_with(|| AccountRiskState::new(user_id, 0));
    }

    /// Snapshot only this account's keys, releasing the index before position reads.
    pub fn held_positions(&self, user: i64) -> SmallVec<[(u16, MarginKind); 8]> {
        self.user_positions.get(&user).map(|keys| keys.clone()).unwrap_or_default()
    }

    /// Called for new positions and by the OMS snapshot loader.
    pub fn index_position(&self, (user, symbol, mode): super::PositionKey) {
        if self.symbol_position_index.entry(symbol).or_default().insert((user, mode)) {
            let mut keys = self.user_positions.entry(user).or_default();
            if let Err(i) = keys.binary_search(&(symbol, mode)) {
                keys.insert(i, (symbol, mode));
            }
        }
    }

    pub(super) fn unindex_position(&self, (user, symbol, mode): super::PositionKey) {
        if let Some(mut holders) = self.symbol_position_index.get_mut(&symbol) {
            holders.remove(&(user, mode));
        }
        self.user_positions.remove_if_mut(&user, |_, keys| {
            if let Ok(i) = keys.binary_search(&(symbol, mode)) {
                keys.remove(i);
            }
            keys.is_empty()
        });
    }

    /// The scale of the symbol's mark if it may be used for transfers out
    /// and the account view: there has been a mark-price update in this
    /// process, the symbol is not disputed and, if the mark was posted, it
    /// is not stale. The single place that decides "this symbol has a
    /// mark". O(1): two map reads, one after the other; reads the clock
    /// only for a posted mark.
    fn usable_mark_state(&self, symbol: u16) -> Option<MarkState> {
        if self.mark_disputed(symbol) {
            return None;
        }
        let mark = *self.mark_updated_symbols.get(&symbol)?;
        if mark.source == MarkSource::Posted && self.is_stale(&mark) {
            return None;
        }
        if !self.feed_projection_is_current(symbol, mark.price_ticks) {
            return None;
        }
        Some(mark)
    }

    /// A position's mark and unrealized PnL from the live mark: what the stored fields hold when
    /// valuation is eager, and the only current value when it is lazy.
    pub fn position_at_mark(&self, position: &PositionRiskState) -> (i64, i64) {
        match self.mark_updated_symbols.get(&position.instrument_id).map(|m| *m) {
            Some(mark) => (mark.price_ticks, calc::pnl_from_cost_atoms(position.side, position.qty_lots,
                position.cost_atoms, mark.price_ticks, mark.notional_scale)),
            None => (position.mark_price_ticks, position.unrealized_pnl),
        }
    }

    /// Unrealized PnL of the user's positions, each revalued at the
    /// symbol's current mark price — not the account's running total,
    /// which can drift, nor the position's stored value, which a fill
    /// resets to the fill price until the next mark tick. Also reports
    /// whether any held symbol has had no mark-price update in this
    /// process; such a position falls back to its stored value (only
    /// `account_view` uses the sum then). Must be called without holding
    /// an account guard; positions are copied out before the mark maps
    /// are read, so no two guards are ever held at once.
    fn positions_upnl(&self, user_id: i64) -> (i64, i64, bool) {
        let held: SmallVec<[(PositionRiskState, u16, MarginKind); 8]> = self
            .held_positions(user_id)
            .into_iter()
            .filter_map(|(symbol, mode)| {
                let position = self.positions.get(&(user_id, symbol, mode))?;
                Some((position.value().clone(), symbol, mode))
            })
            .collect();
        let mut upnl = 0;
        let mut cross_upnl = 0;
        let mut unmarked = false;
        for (pos, symbol, mode) in &held {
            let valuation = self.usable_mark_state(*symbol).and_then(|mark| {
                let price = if self.has_feed_marks() {
                    mark.price_ticks
                } else {
                    *self.mark_prices.get(&symbol)?
                };
                Some((mark.notional_scale, price))
            });
            let pnl = match valuation {
                Some((scale, mark)) => calc::pnl_from_cost_atoms(
                        pos.side,
                        pos.qty_lots,
                        pos.cost_atoms,
                        mark,
                        scale,
                    ),
                _ => {
                    unmarked = true;
                    pos.unrealized_pnl
                }
            };
            upnl += pnl;
            if *mode == MarginKind::Cross { cross_upnl += pnl; }
        }
        (upnl, cross_upnl, unmarked)
    }

    pub fn account_view(&self, user_id: i64) -> Option<AccountView> {
        if self.lazy_valuation() {
            self.refresh_admission(user_id);
        }
        let (upnl, cross_upnl, unmarked) = self.positions_upnl(user_id);
        let acct = self.accounts.get(&user_id)?;
        let available = acct.available_margin.load(Ordering::Relaxed);
        Some(AccountView {
            equity: acct.cash() + upnl,
            available,
            used_margin: acct.used_margin,
            order_margin: acct.order_margin.load(Ordering::Relaxed),
            unrealized_pnl: upnl,
            // Invariant: never more than transfer_out would allow now.
            transferable: if unmarked {
                0
            } else {
                transferable(available, cross_upnl)
            },
            status: acct.status,
            mark_available: !unmarked,
        })
    }

    /// [`Self::account_view`] from the account alone: uPnL is the running
    /// total the last fill or mark tick left, not a revaluation of the
    /// positions. One account read and no walk over the positions map, so
    /// fill settlement can afford it per fill. Its `transferable` is
    /// indicative: until the next mark tick a fresh position carries no
    /// stored loss, so it can exceed what [`Self::transfer_out`] allows;
    /// the transfer re-checks at the mark. While a held symbol is unmarked
    /// it reports 0, as the transfer would refuse.
    pub fn stored_account_view(&self, user_id: i64) -> Option<AccountView> {
        // Read before the account guard (lock order).
        let held = self.held_positions(user_id);
        if self.lazy_valuation() || held.iter().any(|(_, mode)| *mode == MarginKind::Isolated) {
            return self.account_view(user_id);
        }
        let unmarked = held.iter().any(|(symbol, _)| self.usable_mark_state(*symbol).is_none());
        let acct = self.accounts.get(&user_id)?;
        let available = acct.available_margin.load(Ordering::Relaxed);
        Some(AccountView {
            equity: acct.equity,
            available,
            used_margin: acct.used_margin,
            order_margin: acct.order_margin.load(Ordering::Relaxed),
            unrealized_pnl: acct.unrealized_pnl,
            transferable: if unmarked {
                0
            } else {
                transferable(available, acct.unrealized_pnl)
            },
            status: acct.status,
            mark_available: !unmarked,
        })
    }

    /// Credits `amount` to the trading account, creating it if needed.
    /// Allowed in every status when the account has no ADL reservation. `emit` receives the post-transfer snapshot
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
        if acct.adl_reserved() {
            return Err(TransferRejectReason::AccountRestricted);
        }
        let available = acct.available_margin.load(Ordering::Relaxed);
        let (Some(equity), Some(available)) = (
            acct.equity.checked_add(amount),
            available.checked_add(amount),
        ) else {
            return Err(TransferRejectReason::InvalidAmount);
        };
        // Stores are safe: the exclusive guard shuts out every other writer.
        acct.equity = equity;
        acct.available_margin.store(available, Ordering::Relaxed);
        emit(locked_snapshot(user_id, &acct));
        drop(acct);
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
        let (_, cross_upnl, unmarked) = self.positions_upnl(user_id);
        if self.lazy_valuation() {
            self.refresh_admission(user_id);
        }
        let Some(mut acct) = self.accounts.get_mut(&user_id) else {
            return Err(TransferRejectReason::UnknownAccount);
        };
        if acct.adl_reserved() || acct.status != RiskStatus::Normal {
            return Err(TransferRejectReason::AccountRestricted);
        }
        // Without a mark the floating loss is unknown.
        if unmarked {
            return Err(TransferRejectReason::NoMarkPrice);
        }
        // The exclusive guard shuts out check_and_reserve_margin, so
        // available cannot shrink between this check and the debit.
        let available = acct.available_margin.load(Ordering::Relaxed);
        if amount > transferable(available, cross_upnl) {
            return Err(TransferRejectReason::InsufficientTransferable);
        }
        let Some(equity) = acct.equity.checked_sub(amount) else {
            return Err(TransferRejectReason::InvalidAmount);
        };
        // available - amount cannot overflow: amount <= available here.
        acct.equity = equity;
        acct.available_margin
            .store(available - amount, Ordering::Relaxed);
        emit(locked_snapshot(user_id, &acct));
        drop(acct);
        Ok(())
    }
}
