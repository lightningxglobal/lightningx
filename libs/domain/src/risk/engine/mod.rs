use dashmap::DashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Instant;

use super::calc;
use super::types::{
    AccountRiskState, AccountSnapshot, PositionRiskState, PositionSide, RiskStatus,
};

use lightning_model::MarginKind;
pub type PositionKey = (i64, u16, MarginKind);

pub struct RiskEngine {
    feed_marks: std::sync::OnceLock<Arc<super::mark_snapshot::FeedMarks>>,
    // Selected by the account owner before trading starts; absent entries use cross margin.
    isolated_markets: std::sync::OnceLock<std::collections::HashMap<i64, Vec<u16>>>,
    pub accounts: DashMap<i64, AccountRiskState>,
    pub positions: DashMap<PositionKey, PositionRiskState>,
    pub mark_prices: DashMap<u16, i64>,
    // symbol → (user, margin mode) pairs with open positions (for mark-price scan in Phase 3).
    // HashSet for O(1) insert/remove in on_fill (hot recv-spin path).
    user_positions: DashMap<i64, smallvec::SmallVec<[(u16, MarginKind); 8]>>,
    pub symbol_position_index: DashMap<u16, std::collections::HashSet<(i64, MarginKind)>>,
    /// Gross open interest per symbol in lots: Σ qty_lots over every open
    /// position. Maintained incrementally by on_fill (O(1)); read by the
    /// order-entry OI cap check.
    pub symbol_oi_lots: DashMap<u16, AtomicI64>,
    /// Insurance fund balance in cents.  Positive = surplus absorbed from profitable
    /// liquidations; negative = fund debt from socialised losses. The OMS
    /// runtime keeps only the changes not yet published here and posts them
    /// to PostgreSQL as deltas, where the balance lives.
    pub insurance_fund_atoms: AtomicI64,
    // A forced IOC owns its spread and deficits until the terminal report.
    insured: DashMap<i64, (u64, i64)>,
    /// Symbols that have had a mark-price update in this process, with
    /// when and from where the last one came. A fill seeds `mark_prices`
    /// with its own price, so presence there proves nothing; transfers out
    /// need every held symbol to be here (and a posted mark to be fresh),
    /// and revalue positions with its scale.
    pub mark_updated_symbols: DashMap<u16, MarkState>,
    /// Age in ms after which a posted mark no longer counts as a mark for
    /// transfers out and the account view (`MARK_STALE_MS`). Liquidation
    /// keeps using the last mark regardless.
    mark_stale_after_ms: AtomicU64,
    /// Symbol → (epoch, disputed). The management side disputes a symbol
    /// while it refuses posts as out of band; until a mark accepted after
    /// the latest dispute is applied, the symbol counts as having no mark
    /// for transfers out and the account view. Liquidation ignores it.
    mark_disputes: DashMap<u16, (u64, bool)>,
    /// OMS with an external liquidator: a mark change only records the mark. Positions are
    /// valued from the marks when read (`refresh_admission`, `account_view`), so a price
    /// change costs O(1) however many accounts hold the symbol.
    lazy_valuation: std::sync::atomic::AtomicBool,
    /// Bumped by every mark change in lazy mode; part of the per-account admission cache key.
    mark_generation: AtomicU64,
    /// The symbols a lazy-mode account can hold with their notional scale, so admission probes
    /// them instead of walking the holder index, and reads their prices from the feed's atomics.
    lazy_symbols: std::sync::OnceLock<std::collections::HashMap<u16, i64>>,
    /// Origin of the 16 ms buckets in the admission cache key.
    started: Instant,
}

/// Where a symbol's mark last came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkSource {
    /// The depth mid, smoothed (`update_mark_price`).
    Depth,
    /// Posted to the management port, set as given (`set_mark_price`).
    Posted,
}

#[derive(Debug, Clone, Copy)]
pub struct MarkState {
    pub price_ticks: i64,
    pub notional_scale: i64,
    pub at: Instant,
    pub source: MarkSource,
}

pub const DEFAULT_MARK_STALE_MS: u64 = 30_000;

impl RiskEngine {
    pub fn set_isolated_markets(&self, markets: impl IntoIterator<Item = (i64, u16)>)
        -> Result<(), &'static str> {
        let mut by_user = std::collections::HashMap::<i64, Vec<u16>>::new();
        for (user, symbol) in markets {
            by_user.entry(user).or_default().push(symbol);
        }
        self.isolated_markets.set(by_user).map_err(|_| "margin modes already loaded")
    }

    pub fn is_isolated(&self, user: i64, symbol: u16) -> bool {
        self.isolated_markets.get().and_then(|m| m.get(&user)).is_some_and(|symbols| symbols.contains(&symbol))
    }

    /// Only for single-mode inputs while migrating pre-mode orders.
    pub fn legacy_key(&self, user: i64, symbol: u16) -> PositionKey {
        (user, symbol, if self.is_isolated(user, symbol) { MarginKind::Isolated } else { MarginKind::Cross })
    }

    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            isolated_markets: std::sync::OnceLock::new(),
            feed_marks: std::sync::OnceLock::new(),
            accounts: DashMap::new(),
            positions: DashMap::new(),
            mark_prices: DashMap::new(),
            user_positions: DashMap::new(),
            symbol_position_index: DashMap::new(),
            symbol_oi_lots: DashMap::new(),
            insured: DashMap::new(),
            insurance_fund_atoms: AtomicI64::new(0),
            mark_updated_symbols: DashMap::new(),
            mark_stale_after_ms: AtomicU64::new(DEFAULT_MARK_STALE_MS),
            mark_disputes: DashMap::new(),
            lazy_valuation: std::sync::atomic::AtomicBool::new(false),
            mark_generation: AtomicU64::new(0),
            lazy_symbols: std::sync::OnceLock::new(),
            started: Instant::now(),
        })
    }

    pub fn attach_feed_marks(&self, marks: Arc<super::mark_snapshot::FeedMarks>) -> Result<(), &'static str> {
        self.feed_marks.set(marks).map_err(|_| "mark feed already attached")
    }

    /// Switch to valuing positions from the marks when read. Call once at start-up, before
    /// any mark arrives; the stored per-position and per-account uPnL then stay as the last
    /// fill left them (consistent with each other, not current).
    pub fn enable_lazy_valuation(&self, symbols: Vec<(u16, i64)>) {
        let _ = self.lazy_symbols.set(symbols.into_iter().collect());
        self.lazy_valuation.store(true, Ordering::Relaxed);
    }

    pub fn lazy_valuation(&self) -> bool {
        self.lazy_valuation.load(Ordering::Relaxed)
    }

    pub fn has_feed_marks(&self) -> bool {
        self.feed_marks.get().is_some()
    }

    /// Returns the current insurance fund balance in cents.
    pub fn insurance_fund(&self) -> i64 {
        self.insurance_fund_atoms.load(Ordering::Relaxed)
    }

    /// Tests only: replaces the account with one holding the given equity.
    /// Production code creates accounts with `ensure_account` and funds
    /// them with `transfer_in`.
    pub fn initialize_account(&self, user_id: i64, usdt_balance_atoms: i64) {
        self.accounts
            .insert(user_id, AccountRiskState::new(user_id, usdt_balance_atoms));
    }

    /// Capture an account for persistence and stamp it with the next
    /// version. Shared guard only: the return thread calls this on its hot
    /// path, so it must not take the shard write-lock.
    ///
    /// The non-atomic fields only change under the exclusive guard, so
    /// they are fixed while we hold the shared one. `order_margin` is the
    /// one snapshotted atomic (cash derives from equity and uPnL, not from
    /// `available_margin`), and reservations move it under shared guards
    /// concurrently. The version bump must be the instant the frame
    /// represents: read it, bump, re-read, retry if it moved. Then the
    /// value held throughout an interval containing the bump. All three
    /// ops are SeqCst, so bumps and reads share one total order S that
    /// respects coherence: for versions a < b, a's first read precedes
    /// b's second read in S, so b cannot read an older store than a. That
    /// holds whatever ordering the writers use (they stay as they are).
    pub fn account_snapshot(&self, user_id: i64) -> Option<AccountSnapshot> {
        let acct = self.accounts.get(&user_id)?;
        let (order_margin, version) = loop {
            let before = acct.order_margin.load(Ordering::SeqCst);
            let version = acct.version.fetch_add(1, Ordering::SeqCst) + 1;
            if acct.order_margin.load(Ordering::SeqCst) == before {
                break (before, version);
            }
        };
        Some(AccountSnapshot {
            user_id,
            equity: acct.equity,
            used_margin: acct.used_margin,
            order_margin,
            cash: acct.cash(),
            version,
            status: acct.status,
        })
    }

    pub fn mark_price_ticks(&self, symbol: u16) -> Option<i64> {
        self.mark_prices.get(&symbol).map(|v| *v)
    }

    pub fn force_mark_price_for_test(&self, symbol: u16, price_ticks: i64) {
        self.mark_prices.insert(symbol, price_ticks);
    }

    pub fn set_account_status(&self, user_id: i64, status: RiskStatus) -> bool {
        let Some(mut acct) = self.accounts.get_mut(&user_id) else {
            return false;
        };
        acct.status = status;
        true
    }

    /// The account's liquidation order was cancelled, refused or never
    /// sent. Moves `Liquidating` to `MarginCall`: still refused for
    /// transfers out, and a status the next risk tick re-evaluates, so it
    /// emits the liquidation again while the account stays below
    /// maintenance (it emits only on entering `LiquidationPending`, so
    /// that status would never be retried). Returns whether it changed.
    pub fn rearm_liquidation(&self, user_id: i64) -> bool {
        self.set_account_status_if(user_id, RiskStatus::Liquidating, RiskStatus::MarginCall)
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
}

/// Pure function — computes next position state given existing position and a fill.
/// Returns (new_position_or_none, released_used_margin, realized_pnl_cents).
fn compute_position_update(
    existing: Option<&PositionRiskState>,
    user_id: i64,
    symbol: u16,
    fill_side: PositionSide,
    fill_price_ticks: i64,
    mark: Option<i64>,
    fill_qty_lots: i64,
    fill_margin_atoms: i64,
    notional_scale: i64,
    leverage: u8,
    maintenance_rate_bps: i64,
) -> (Option<PositionRiskState>, i64, i64) {
    let mark_price_ticks = mark.or_else(|| existing.map(|p| p.mark_price_ticks))
        .filter(|&price| price > 0).unwrap_or(fill_price_ticks);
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
                instrument_id: symbol,
                side: fill_side,
                qty_lots: fill_qty_lots,
                cost_atoms: notional, // open cost = fill value
                entry_price_ticks: fill_price_ticks,
                mark_price_ticks,
                unrealized_pnl: calc::pnl_from_cost_atoms(
                    fill_side, fill_qty_lots, notional, mark_price_ticks, notional_scale,
                ),
                initial_margin: fill_margin_atoms,
                maintenance_margin: maint,
                liquidation_price_ticks: liq,
                bankruptcy_price_ticks: bkrpt,
                liquidation_remainder: None,
                leverage,
            }),
            0,
            0,
        );
    };

    let mut updated = pos.clone();
    updated.mark_price_ticks = mark_price_ticks;
    updated.liquidation_remainder = None;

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
                instrument_id: symbol,
                side: fill_side,
                qty_lots: remaining_qty,
                cost_atoms: notional, // fresh side opens at the fill value
                entry_price_ticks: fill_price_ticks,
                mark_price_ticks,
                unrealized_pnl: calc::pnl_from_cost_atoms(
                    fill_side, remaining_qty, notional, mark_price_ticks, notional_scale,
                ),
                initial_margin: flip_margin,
                maintenance_margin: maint,
                liquidation_price_ticks: liq,
                bankruptcy_price_ticks: bkrpt,
                liquidation_remainder: None,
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
        let released_margin =
            (i128::from(pos.initial_margin) * i128::from(close_qty) / i128::from(pos.qty_lots)) as i64;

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
    pos.unrealized_pnl = calc::pnl_from_cost_atoms(
        pos.side,
        pos.qty_lots,
        pos.cost_atoms,
        pos.mark_price_ticks,
        notional_scale,
    );
}

pub use fills::AdlClose;
pub use restore::{hydrate_values, restore_account};
pub use transfer::AccountView;

mod fills;
mod limits;
mod liquidation;
mod margin;
mod restore;
#[cfg(test)]
mod tests;
mod transfer;
#[cfg(test)]
mod transfer_tests;
