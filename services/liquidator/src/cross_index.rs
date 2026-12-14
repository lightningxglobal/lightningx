use crate::{MarginMode, Position};
use lightning_domain::risk::{RiskStatus, assessment::AccountAssessment};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::Excluded;

type Symbol = [u8; 16];

#[derive(Default)]
struct Book {
    holders: BTreeSet<i64>,
    lower: BTreeSet<(i64, i64)>,
    upper: BTreeSet<(i64, i64)>,
}

struct Guard {
    symbol: Symbol,
    allowed: Option<(i64, i64)>,
}

#[derive(Default)]
pub(crate) struct CrossIndex {
    books: BTreeMap<Symbol, Book>,
    accounts: BTreeMap<i64, Vec<Guard>>,
}

impl CrossIndex {
    pub(crate) fn remove(&mut self, user_id: i64) {
        let Some(guards) = self.accounts.remove(&user_id) else { return };
        for guard in guards {
            let Some(book) = self.books.get_mut(&guard.symbol) else { continue };
            book.holders.remove(&user_id);
            if let Some((lower, upper)) = guard.allowed {
                book.lower.remove(&(lower, user_id));
                book.upper.remove(&(upper, user_id));
            }
            if book.holders.is_empty() {
                self.books.remove(&guard.symbol);
            }
        }
    }

    pub(crate) fn update(
        &mut self, user_id: i64, cash_atoms: i64, positions: &[Position],
        mut quote: impl FnMut(&Symbol) -> Option<i64>,
    ) -> Option<RiskStatus> {
        self.remove(user_id);
        if positions.iter().any(|p| p.mode == MarginMode::Portfolio) { return None; }
        let mut account = AccountAssessment::new(cash_atoms);
        let mut marked = Vec::new();
        let mut ready = true;
        for position in positions {
            match position.mode {
                MarginMode::Cross => {
                    let marked_position = Position { mark_ticks: quote(&position.symbol), ..*position };
                    if let Some(pnl) = marked_position.unrealized_pnl() {
                        account.add_cross(pnl, position.maintenance_atoms);
                    } else {
                        ready = false;
                    }
                    marked.push(marked_position);
                }
                MarginMode::Isolated { collateral_atoms } => {
                    account.add_isolated(collateral_atoms, 0, 0);
                }
                MarginMode::Portfolio => unreachable!(),
            }
        }
        if marked.is_empty() { return None; }

        // A change of d ticks changes a leg by at most ceil(d * qty * 1e6 / scale).
        // Split the integer buffer so the sum of all permitted moves stays within it.
        let allowance = account.cross_status_buffer_atoms() / marked.len() as i128;
        let guards = marked.into_iter().map(|p| {
            let allowed = if ready {
                let mark = p.mark_ticks.expect("complete marks");
                let radius = allowance.checked_mul(i128::from(p.notional_scale))
                    .map_or(0, |budget| budget / (i128::from(p.qty_lots) * 1_000_000));
                let radius = radius.min(i128::from(i64::MAX)) as i64;
                Some((mark.saturating_sub(radius).max(1), mark.saturating_add(radius)))
            } else {
                None
            };
            let book = self.books.entry(p.symbol).or_default();
            book.holders.insert(user_id);
            if let Some((lower, upper)) = allowed {
                book.lower.insert((lower, user_id));
                book.upper.insert((upper, user_id));
            }
            Guard { symbol: p.symbol, allowed }
        }).collect();
        self.accounts.insert(user_id, guards);
        ready.then(|| account.cross_status())
    }

    pub(crate) fn affected(&self, symbol: Symbol, mark: i64, recovery: bool) -> Vec<i64> {
        let Some(book) = self.books.get(&symbol) else { return Vec::new() };
        if recovery {
            return book.holders.iter().copied().collect();
        }
        book.lower.range((Excluded((mark, i64::MAX)), std::ops::Bound::Unbounded))
            .chain(book.upper.range(..(mark, i64::MIN)))
            .map(|&(_, user)| user).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::risk::PositionSide;

    fn leg(symbol: [u8; 16]) -> Position {
        Position {
            symbol, mode: MarginMode::Cross, side: PositionSide::Long, qty_lots: 1,
            entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(20),
            notional_scale: 1_000_000, mark_ticks: None, maintenance_atoms: 10,
            liquidation_remainder: None, bankruptcy_ticks: None,
        }
    }

    #[test]
    fn moves_in_different_symbols_accumulate_toward_liquidation() {
        let (btc, eth) = ([1; 16], [2; 16]);
        let positions = [leg(btc), leg(eth)];
        let mut marks = BTreeMap::from([(btc, 100), (eth, 100)]);
        let mut index = CrossIndex::default();
        assert_eq!(index.update(1, 40, &positions, |s| marks.get(s).copied()), Some(RiskStatus::Normal));
        assert!(index.affected(btc, 99, false).is_empty());
        marks.insert(btc, 96);
        assert!(index.affected(btc, 96, false).is_empty());
        marks.insert(eth, 93);
        assert_eq!(index.affected(eth, 93, false), vec![1]);
        assert_eq!(index.update(1, 40, &positions, |s| marks.get(s).copied()), Some(RiskStatus::MarginCall));
        marks.insert(btc, 87);
        assert_eq!(index.affected(btc, 87, false), vec![1]);
        assert_eq!(index.update(1, 40, &positions, |s| marks.get(s).copied()), Some(RiskStatus::LiquidationPending));
    }
    #[test]
    fn ordinary_move_visits_only_accounts_near_their_boundary() {
        let symbol = [1; 16];
        let positions = [leg(symbol)];
        let mut index = CrossIndex::default();
        for user in 1..=1_000 {
            let cash = if user == 7 { 15 } else { 1_000 };
            assert_eq!(index.update(user, cash, &positions, |_| Some(100)), Some(RiskStatus::Normal));
        }
        assert_eq!(index.affected(symbol, 99, false), vec![7]);
        index.remove(7);
        assert!(index.affected(symbol, 99, false).is_empty());
    }

    #[test]
    fn indexed_rechecks_agree_with_full_account_revaluation() {
        let symbols = [[1; 16], [2; 16], [3; 16]];
        let users: Vec<_> = (1..=80).map(|user_id| {
            let positions: Vec<_> = symbols.iter().enumerate().map(|(i, symbol)| {
                let mut p = leg(*symbol);
                p.qty_lots = user_id % 7 + 1;
                p.side = if (user_id + i as i64) % 2 == 0 { PositionSide::Long } else { PositionSide::Short };
                p.notional_scale = 3_000_000 + i as i64 * 1_000_000;
                p.cost_atoms = Some(100 * p.qty_lots / (3 + i as i64));
                p
            }).collect();
            (user_id, positions)
        }).collect();
        let mut marks = BTreeMap::from_iter(symbols.into_iter().map(|s| (s, 100)));
        let mut index = CrossIndex::default();
        let mut status = BTreeMap::new();
        for (uid, positions) in &users {
            status.insert(*uid, index.update(*uid, *uid, positions, |s| marks.get(s).copied()));
        }

        for tick in 0..240 {
            let symbol = symbols[tick % symbols.len()];
            let price = (50 + (tick * 31) % 102) as i64;
            marks.insert(symbol, price);
            for uid in index.affected(symbol, price, false) {
                let (_, positions) = &users[(uid - 1) as usize];
                status.insert(uid, index.update(uid, uid, positions, |s| marks.get(s).copied()));
            }
            for (uid, positions) in &users {
                let mut assessment = AccountAssessment::new(*uid);
                for p in positions {
                    let marked = Position { mark_ticks: marks.get(&p.symbol).copied(), ..*p };
                    assessment.add_cross(marked.unrealized_pnl().unwrap(), marked.maintenance_atoms);
                }
                assert_eq!(status[uid], Some(assessment.cross_status()), "tick {tick}, account {uid}");
            }
        }
    }

}
