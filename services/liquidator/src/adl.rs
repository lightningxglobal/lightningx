use crate::{Decision, MarginMode, assess, wire::AccountFrame};
use lightning_domain::risk::{PositionSide, RiskStatus};
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// One eligible source position, identified by its owner and account version.
pub struct Candidate {
    pub owner: u16,
    pub user_id: i64,
    pub version: u64,
    pub symbol: [u8; 16],
    pub side: PositionSide,
    pub qty_lots: i64,
    pub unrealized_atoms: i64,
    pub initial_margin_atoms: i64,
}

fn rank(candidate: &Candidate) -> (Reverse<i128>, i64) {
    let score = i128::from(candidate.unrealized_atoms) * 10_000
        / i128::from(candidate.initial_margin_atoms.max(1));
    (Reverse(score), candidate.user_id)
}

type InstrumentSide = ([u8; 16], u8);
type Rank = (Reverse<i128>, i64);

#[derive(Default)]
pub(crate) struct CandidateIndex {
    ranks: BTreeMap<InstrumentSide, BTreeMap<Rank, Candidate>>,
}

impl CandidateIndex {
    fn insert(&mut self, candidate: Candidate) {
        if candidate.unrealized_atoms > 0 && candidate.qty_lots > 0 {
            self.ranks.entry((candidate.symbol, candidate.side.to_u8()))
                .or_default().insert(rank(&candidate), candidate);
        }
    }

    fn best(&self, symbol: [u8; 16], side: PositionSide, mut eligible: impl FnMut(&Candidate) -> bool)
        -> Option<&Candidate>
    {
        self.ranks.get(&(symbol, side.to_u8()))?.values().find(|candidate| eligible(candidate))
    }
}

#[derive(Default)]
pub(crate) struct AdlIndex {
    candidates: CandidateIndex,
    pub(crate) sources: std::collections::BTreeSet<i64>,
}

impl AdlIndex {
    #[cfg(test)]
    pub(crate) fn build<'a>(accounts: impl IntoIterator<Item = &'a AccountFrame>) -> Self {
        let mut index = Self::default();
        for account in accounts {
            index.insert(account);
        }
        index
    }

    pub(crate) fn update(&mut self, previous: &BTreeMap<i64, AccountFrame>, next: &BTreeMap<i64, AccountFrame>) {
        for (user_id, old) in previous {
            match next.get(user_id) {
                Some(current) if current.account_version == old.account_version
                    && current.positions == old.positions => continue,
                Some(current) => {
                    self.remove(old);
                    self.insert(current);
                }
                None => self.remove(old),
            }
        }
        for (user_id, current) in next {
            if !previous.contains_key(user_id) {
                self.insert(current);
            }
        }
    }

    fn insert(&mut self, account: &AccountFrame) {
        if account.positions.iter().any(|p| p.mode == MarginMode::Portfolio) {
            return;
        }
        if account.positions.iter().any(|p| p.liquidation_remainder.is_some()) {
            self.sources.insert(account.user_id);
        }
        for candidate in Self::candidates(account) {
            self.candidates.insert(candidate);
        }
    }

    fn remove(&mut self, account: &AccountFrame) {
        self.sources.remove(&account.user_id);
        for candidate in Self::candidates(account) {
            if let Some(ranked) = self.candidates.ranks.get_mut(&(candidate.symbol, candidate.side.to_u8())) {
                ranked.remove(&rank(&candidate));
            }
        }
    }

    fn candidates(account: &AccountFrame) -> impl Iterator<Item = Candidate> {
        account.positions.iter().filter_map(|position| {
            position.cost_atoms?;
            Some(Candidate {
                owner: account.owner, user_id: account.user_id, version: account.account_version,
                symbol: position.symbol, side: position.side, qty_lots: position.qty_lots,
                unrealized_atoms: position.unrealized_pnl()?, initial_margin_atoms: position.initial_margin_atoms?,
            })
        })
    }
}

#[derive(Debug)]
pub struct Leg {
    pub owner: u16,
    pub user_id: i64,
    pub version: u64,
    pub qty_lots: i64,
}

/// The caller supplies one current snapshot per eligible position, across all owners.
/// Remaining lots come from the terminal IOC result.
#[cfg(test)]
fn select(
    bankrupt_user: i64, symbol: [u8; 16], side: PositionSide, mut remaining: i64,
    candidates: &[Candidate],
) -> Vec<Leg> {
    if remaining <= 0 {
        return Vec::new();
    }
    let mut ranked: Vec<_> = candidates.iter().filter(|p|
        p.symbol == symbol && p.side != side && p.user_id != bankrupt_user &&
        p.qty_lots > 0 && p.unrealized_atoms > 0
    ).collect();
    ranked.sort_unstable_by_key(|p| {
        let score = i128::from(p.unrealized_atoms) * 10_000 / i128::from(p.initial_margin_atoms.max(1));
        (std::cmp::Reverse(score), p.user_id)
    });
    let mut legs = Vec::new();
    for p in ranked {
        let qty_lots = remaining.min(p.qty_lots);
        legs.push(Leg { owner: p.owner, user_id: p.user_id, version: p.version, qty_lots });
        remaining -= qty_lots;
        if remaining == 0 {
            break;
        }
    }
    legs
}

/// The next pair to submit for owner validation. Both legs carry the snapshot
/// version and the source IOC identifies the outstanding liquidation.
#[derive(Debug)]
pub struct Pair {
    pub ioc_order_id: u64,
    pub symbol: [u8; 16],
    pub bankrupt_side: PositionSide,
    pub bankrupt: Leg,
    pub counterparty: Leg,
    pub bankrupt_epoch: u64,
    pub counterparty_epoch: u64,
}

pub(crate) fn propose(sweeps: &[(&BTreeMap<i64, AccountFrame>, &AdlIndex)]) -> Vec<Pair> {
    let mut pairs = Vec::new();
    for &(accounts, index) in sweeps {
        for user_id in &index.sources {
            let Some(account) = accounts.get(user_id) else { continue };
            for decision in assess(account.cash_atoms, &account.positions) {
                let Decision::Liquidate { symbol, status: RiskStatus::Bankruptcy } = decision else { continue };
                let Some(position) = account.positions.iter().find(|p| p.symbol == symbol) else { continue };
                let Some(remainder) = position.liquidation_remainder.filter(|_| position.cost_atoms.is_some()) else { continue };
                let opposite = match position.side {
                    PositionSide::Long => PositionSide::Short,
                    PositionSide::Short => PositionSide::Long,
                };
                let best = sweeps.iter().filter_map(|(accounts, idx)| {
                    let candidate = idx.candidates.best(symbol, opposite, |candidate| {
                        candidate.user_id != *user_id && accounts.get(&candidate.user_id)
                            .is_some_and(|a| eligible_account(a, symbol))
                    })?;
                    Some((candidate, accounts.get(&candidate.user_id)?.owner_epoch))
                }).min_by_key(|(candidate, _)| rank(candidate));
                let Some((candidate, counterparty_epoch)) = best else { continue };
                let qty_lots = remainder.qty_lots.min(position.qty_lots).min(candidate.qty_lots);
                pairs.push(Pair {
                    ioc_order_id: remainder.order_id, symbol, bankrupt_side: position.side,
                    bankrupt: Leg { owner: account.owner, user_id: *user_id,
                        version: account.account_version, qty_lots },
                    bankrupt_epoch: account.owner_epoch,
                    counterparty: Leg { owner: candidate.owner, user_id: candidate.user_id,
                        version: candidate.version, qty_lots },
                    counterparty_epoch,
                });
            }
        }
    }
    pairs
}

fn eligible_account(account: &AccountFrame, symbol: [u8; 16]) -> bool {
    let Some(position) = account.positions.iter().find(|p| p.symbol == symbol) else { return false };
    !assess(account.cash_atoms, &account.positions).iter().any(|decision| match decision {
        Decision::Liquidate { symbol: distressed, .. } => *distressed == symbol,
        Decision::MissingMark { symbol: missing } => position.mode == MarginMode::Cross
            && account.positions.iter().any(|p| p.symbol == *missing && p.mode == MarginMode::Cross),
        Decision::UnsupportedPortfolio { .. } => true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::risk::PositionSide::{Long, Short};

    fn candidate(owner: u16, uid: i64, profit: i64, margin: i64) -> Candidate {
        Candidate { owner, user_id: uid, version: 1, symbol: [1;16], side: Short,
            qty_lots: 3, unrealized_atoms: profit, initial_margin_atoms: margin }
    }

    #[test]
    fn ranked_query_leaves_lower_scores_unvisited() {
        let mut index = CandidateIndex::default();
        for uid in 2..=1_001 {
            index.insert(candidate(0, uid, 2_000 - uid, 1));
        }
        let mut visited = 0;
        let top = index.best([1; 16], Short, |entry| {
            visited += 1;
            entry.user_id != 2
        }).unwrap();
        assert_eq!(top.user_id, 3);
        assert_eq!(visited, 2);
    }

    #[test]
    fn proposes_next_pair_only_for_still_bankrupt_ioc_remainder() {
        use crate::{MarginMode, Position};
        use lightning_domain::risk::LiquidationRemainder;

        let frame = |user_id: i64, side, mark_ticks, mode, cash_atoms, remainder| AccountFrame {
            owner: user_id as u16 % 2, owner_epoch: 1, sequence: user_id as u64,
            user_id, trading_account_no: 0, account_version: 10, cash_atoms,
            positions: vec![Position {
                symbol: [1; 16], mode, side, qty_lots: 10, entry_ticks: 100,
                cost_atoms: Some(1_000), initial_margin_atoms: Some(100),
                notional_scale: 1_000_000, mark_ticks, maintenance_atoms: 5,
                liquidation_remainder: remainder,
            }],
        };
        let source = frame(2, Long, Some(90), MarginMode::Cross, 50,
            Some(LiquidationRemainder { order_id: 91, qty_lots: 3 }));
        let mut target = frame(3, Short, Some(90), MarginMode::Cross, 100, None);
        let mut unmarked_isolated = frame(3, Short, None,
            MarginMode::Isolated { collateral_atoms: 25 }, 100, None).positions.remove(0);
        unmarked_isolated.symbol = [2; 16];
        target.positions.push(unmarked_isolated);
        let unsupported = frame(5, Short, Some(50), MarginMode::Portfolio, 100, None);
        let stale = frame(7, Short, None, MarginMode::Cross, 100, None);
        let mut left = BTreeMap::from([(source.user_id, source)]);
        let right = BTreeMap::from([(target.user_id, target), (unsupported.user_id, unsupported), (stale.user_id, stale)]);
        let left_index = AdlIndex::build(left.values());
        let right_index = AdlIndex::build(right.values());
        let pairs = propose(&[(&left, &left_index), (&right, &right_index)]);
        assert_eq!(pairs.len(), 1);
        assert_eq!((pairs[0].counterparty.user_id, pairs[0].counterparty.qty_lots), (3, 3));
        assert_eq!(pairs[0].ioc_order_id, 91);
        let mut right_index = right_index;
        right_index.update(&right, &BTreeMap::new());
        assert!(propose(&[(&left, &left_index), (&BTreeMap::new(), &right_index)]).is_empty());
        let right_index = AdlIndex::build(right.values());

        left.get_mut(&2).unwrap().cash_atoms = 200;
        let left_index = AdlIndex::build(left.values());
        assert!(propose(&[(&left, &left_index), (&right, &right_index)]).is_empty());
    }

    #[test]
    fn pairs_outstanding_lots_with_profitable_opposite_positions_across_owners() {
        let mut wrong_symbol = candidate(0, 8, 300, 1);
        wrong_symbol.symbol = [2;16];
        let mut same_side = candidate(1, 9, 300, 1);
        same_side.side = Long;
        let candidates = [
            candidate(1, 3, 10, 10), candidate(0, 2, 10, 10),
            candidate(1, 5, 20, 10), candidate(1, 1, 300, 1),
            wrong_symbol, same_side, candidate(0, 4, 0, 1),
        ];
        let pairs = select(1, [1;16], Long, 7, &candidates);
        let legs: Vec<_> = pairs.iter().map(|p| (p.owner, p.user_id, p.qty_lots)).collect();
        assert_eq!(legs, [(1,5,3), (0,2,3), (1,3,1)]);
        assert!(select(1, [1;16], Long, 0, &candidates).is_empty());
    }
}
