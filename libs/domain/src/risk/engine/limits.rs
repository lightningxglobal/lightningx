use super::*;
use lightning_model::{OrderReason, Side};

impl RiskEngine {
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
    ) -> Result<(), OrderReason> {
        if max_position_lots <= 0 {
            return Ok(());
        }
        let current = self
            .positions
            .get(&(user_id, *symbol))
            .map(|p| p.qty_lots)
            .unwrap_or(0);
        if current.saturating_add(additional_lots) > max_position_lots {
            return Err(OrderReason::PositionLimit);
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
    ) -> Result<(), OrderReason> {
        if max_oi_lots <= 0 {
            return Ok(());
        }
        if self
            .symbol_open_interest_lots(symbol)
            .saturating_add(additional_lots)
            > max_oi_lots
        {
            return Err(OrderReason::OpenInterestLimit);
        }
        Ok(())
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
        order_side: Side,
        qty_lots: i64,
    ) -> Result<i64, OrderReason> {
        let pos = self
            .positions
            .get(&(user_id, *symbol))
            .ok_or(OrderReason::ReduceOnlyWouldIncrease)?;
        let reduces = match pos.side {
            PositionSide::Long => order_side == Side::Sell,  // sell reduces a long
            PositionSide::Short => order_side == Side::Buy, // buy reduces a short
        };
        if !reduces {
            return Err(OrderReason::ReduceOnlyWouldIncrease);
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
    ) -> Result<(), OrderReason> {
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
            // The position would outgrow the tier this leverage is allowed in.
            return Err(OrderReason::PositionLimit);
        }
        Ok(())
    }
}
