use crate::config::Pair;
use lightning_domain::{
    money::AmountAtoms,
    symbol_rules::{SymbolRules, validate_order_shape},
};
use lightning_model::Side;

pub type Level = (Side, i64);
pub const DEPTH: i64 = 20;

impl Pair {
    pub fn ladder(&self, bid: i64, ask: i64) -> Vec<Level> {
        if bid <= 0 || ask <= bid {
            return vec![];
        }
        let tick = SymbolRules::for_symbol(&self.symbol).price_tick_atoms;
        let step = self.step_ticks * tick;
        let bid = bid / tick * tick;
        let Some(ask) = ((ask - 1) / tick + 1).checked_mul(tick) else {
            return vec![];
        };
        let span = (DEPTH - 1) * step;
        if bid <= span || ask.checked_add(span).is_none() {
            return vec![];
        }

        if validate_order_shape(
            &self.symbol,
            "limit",
            Some(AmountAtoms::from_atoms(bid - span)),
            self.quantity,
        )
        .is_err()
        {
            return vec![];
        }
        (0..DEPTH)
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
