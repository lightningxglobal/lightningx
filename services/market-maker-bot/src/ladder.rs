use crate::config::Pair;
use lightning_domain::{
    money::AmountAtoms,
    symbol_rules::{SymbolRules, validate_order_shape},
};
use lightning_model::Side;

pub type Level = (Side, i64);

impl Pair {
    pub fn quotable(&self, prices: Option<(i64, i64)>) -> Option<(i64, i64)> {
        prices.filter(|&(bid, ask)| self.quote_grid(bid, ask).is_some())
    }

    fn quote_grid(&self, bid: i64, ask: i64) -> Option<(i64, i64, i64)> {
        if bid <= 0 || ask <= bid {
            return None;
        }
        let tick = SymbolRules::for_symbol(&self.symbol).price_tick_atoms;
        let step = self.step_ticks * tick;
        let bid = bid / tick * tick;
        let ask = ((ask - 1) / tick + 1).checked_mul(tick)?;
        let depth = i64::from(self.levels_per_side);
        let span = (depth - 1) * step;
        if bid <= span || ask.checked_add(span).is_none() {
            return None;
        }

        if validate_order_shape(
            &self.symbol,
            "limit",
            Some(AmountAtoms::from_atoms(bid - span)),
            self.quantity,
        )
        .is_err()
        {
            return None;
        }
        Some((bid, ask, step))
    }

    pub fn ladder(&self, bid: i64, ask: i64) -> Vec<Level> {
        let Some((bid, ask, step)) = self.quote_grid(bid, ask) else {
            return vec![];
        };
        (0..i64::from(self.levels_per_side))
            .flat_map(|i| [(Side::Buy, bid - i * step), (Side::Sell, ask + i * step)])
            .collect()
    }
}

#[test]
fn outward_rounding_and_configured_spacing() {
    use lightning_model::Side::*;
    const BID: i64 = 5_000_000_000_000;
    const TICK: i64 = 1_000_000;
    let cfg = crate::config::example();
    let levels = cfg.pairs[1].ladder(BID + 1, BID + TICK + 1);
    assert_eq!(levels.len(), 40);
    assert!(levels.contains(&(Buy, BID)));
    assert!(levels.contains(&(Sell, BID + 2 * TICK)));
    assert!(levels.contains(&(Buy, BID - 95 * TICK)));
    assert!(levels.contains(&(Sell, BID + 97 * TICK)));
    for (bid, ask) in [(0, 1), (BID, BID), (TICK, 2 * TICK), (BID, i64::MAX)] {
        assert!(cfg.pairs[0].ladder(bid, ask).is_empty());
    }
}
