use crate::{MarginMode, Position};
use lightning_domain::risk::PositionSide;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Included};

type Trigger = (i64, i64);
type Book = BTreeSet<Trigger>;

#[derive(Default)]
pub(crate) struct IsolatedIndex {
    books: BTreeMap<[u8; 16], (Book, Book)>,
}

impl IsolatedIndex {
    pub(crate) fn insert(&mut self, user_id: i64, position: &Position) {
        if let Some(tick) = trigger_tick(position) {
            let (longs, shorts) = self.books.entry(position.symbol).or_default();
            match position.side {
                PositionSide::Long => longs.insert((tick, user_id)),
                PositionSide::Short => shorts.insert((tick, user_id)),
            };
        }
    }

    pub(crate) fn remove(&mut self, user_id: i64, position: &Position) {
        if let Some(tick) = trigger_tick(position) {
            if let Some((longs, shorts)) = self.books.get_mut(&position.symbol) {
                match position.side {
                    PositionSide::Long => longs.remove(&(tick, user_id)),
                    PositionSide::Short => shorts.remove(&(tick, user_id)),
                };
            }
        }
    }

    pub(crate) fn replace(&mut self, user_id: i64, old: Option<&Position>, next: Option<&Position>) -> bool {
        let key = |p: &Position| trigger_tick(p).map(|tick| (p.symbol, p.side, tick));
        if old.and_then(key) == next.and_then(key) {
            return false;
        }
        if let Some(old) = old { self.remove(user_id, old); }
        if let Some(next) = next { self.insert(user_id, next); }
        true
    }

    pub(crate) fn breached(position: &Position, mark: i64) -> bool {
        trigger_tick(position).is_some_and(|tick| match position.side {
            PositionSide::Long => mark <= tick,
            PositionSide::Short => mark >= tick,
        })
    }

    /// Enumerate only newly crossed isolated maintenance boundaries.
    pub(crate) fn crossed(&self, symbol: [u8; 16], previous: Option<i64>, mark: i64) -> Vec<i64> {
        let Some((longs, shorts)) = self.books.get(&symbol) else { return Vec::new() };
        let mut affected = Vec::new();
        if previous.is_none_or(|price| mark < price) {
            let upper = previous.map_or(std::ops::Bound::Unbounded, |price| Excluded((price, i64::MIN)));
            affected.extend(longs.range((Included((mark, i64::MIN)), upper)).map(|&(_, uid)| uid));
        }
        if previous.is_none_or(|price| mark > price) {
            let lower = previous.map_or(std::ops::Bound::Unbounded, |price| Excluded((price, i64::MAX)));
            affected.extend(shorts.range((lower, Included((mark, i64::MAX)))).map(|&(_, uid)| uid));
        }
        affected
    }
}

fn trigger_tick(position: &Position) -> Option<i64> {
    let MarginMode::Isolated { collateral_atoms } = position.mode else { return None };
    let cost = i128::from(position.cost_atoms?);
    let collateral = i128::from(collateral_atoms);
    let maintenance = i128::from(position.maintenance_atoms);
    let qty = u128::try_from(position.qty_lots).ok()?.checked_mul(1_000_000)?;
    let scale = u128::try_from(position.notional_scale).ok()?;
    if qty == 0 || scale == 0 {
        return None;
    }
    // The risk formula uses floor(mark * qty * 1e6 / scale).
    match position.side {
        PositionSide::Long => {
            let limit = u128::try_from(cost + maintenance - collateral).ok()?;
            let tick = ((limit + 1).checked_mul(scale)? - 1) / qty;
            (tick > 0).then_some(tick.min(i64::MAX as u128) as i64)
        }
        PositionSide::Short => {
            let limit = (cost + collateral - maintenance).max(0) as u128;
            let tick = limit.checked_mul(scale)?.div_ceil(qty).max(1);
            i64::try_from(tick).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decision, assess};

    fn position(side: PositionSide, cost: i64) -> Position {
        Position {
            symbol: [1; 16], mode: MarginMode::Isolated { collateral_atoms: 20 },
            side, qty_lots: 3, entry_ticks: 77, cost_atoms: Some(cost),
            initial_margin_atoms: Some(20), notional_scale: 7_000_000,
            mark_ticks: None, maintenance_atoms: 4, liquidation_remainder: None, bankruptcy_ticks: None,
        }
    }

    #[test]
    fn mark_only_change_does_not_relocate_threshold() {
        let mut index = IsolatedIndex::default();
        let old = position(PositionSide::Long, 37);
        index.insert(1, &old);
        let mut new = position(PositionSide::Long, 37);
        new.mark_ticks = Some(40);
        assert!(!index.replace(1, Some(&old), Some(&new)));
        assert!(IsolatedIndex::breached(&new, 40));
    }

    #[test]
    fn rounded_threshold_matches_full_risk_check() {
        for side in [PositionSide::Long, PositionSide::Short] {
            let mut p = position(side, 37);
            let boundary = trigger_tick(&p).unwrap();
            for mark in 1..160 {
                p.mark_ticks = Some(mark);
                let expected = match side {
                    PositionSide::Long => mark <= boundary,
                    PositionSide::Short => mark >= boundary,
                };
                assert_eq!(assess(1_000, std::slice::from_ref(&p)).iter()
                    .any(|d| matches!(d, Decision::Liquidate { .. })), expected);
            }
        }
    }

    #[test]
    fn jump_returns_only_crossed_positions_in_the_symbol_and_direction() {
        let mut index = IsolatedIndex::default();
        for user in 1..1_001 {
            index.insert(user, &position(PositionSide::Long, 1));
        }
        index.insert(1001, &position(PositionSide::Long, 37));
        index.insert(1002, &position(PositionSide::Long, 45));
        index.insert(1003, &position(PositionSide::Short, 37));
        assert!(index.crossed([1; 16], Some(80), 79).is_empty());
        assert_eq!(index.crossed([1; 16], Some(80), 40), vec![1001, 1002]);
        assert_eq!(index.crossed([1; 16], Some(40), 145), vec![1003]);
        assert_eq!(index.crossed([1; 16], None, 40), vec![1001, 1002]);
        index.remove(1001, &position(PositionSide::Long, 37));
        assert_eq!(index.crossed([1; 16], Some(80), 40), vec![1002]);
    }
}
