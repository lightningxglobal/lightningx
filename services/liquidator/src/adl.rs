use crate::{Decision, MarginMode, Position, assess, wire::AccountFrame};
use lightning_domain::risk::{PositionSide, RiskStatus};
use lightning_domain::risk::calc::{AdlCloseAmounts, AdlCloseInput, adl_close_amounts, checked_notional_atoms, cross_bankruptcy_ticks};
pub use lightning_domain::risk::calc::SettlementPlan;
use lightning_model::MarginKind;
use std::cmp::Reverse;
use std::collections::BTreeMap;

pub const ADL_PLAN_ENV: &str = "LIQUIDATOR_PLAN_ADL";

/// One eligible source position, identified by its owner and account version.
pub struct Candidate {
    pub mode: MarginKind,
    pub owner: u16,
    pub user_id: i64,
    pub version: u64,
    pub symbol: [u8; 16],
    pub side: PositionSide,
    pub qty_lots: i64,
    pub unrealized_atoms: i64,
    pub initial_margin_atoms: i64,
}

fn rank(candidate: &Candidate) -> Rank {
    let score = i128::from(candidate.unrealized_atoms) * 10_000
        / i128::from(candidate.initial_margin_atoms.max(1));
    (Reverse(score), candidate.user_id, candidate.mode)
}

type InstrumentSide = ([u8; 16], u8);
type Rank = (Reverse<i128>, i64, MarginKind);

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

    pub(crate) fn insert(&mut self, account: &AccountFrame) {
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

    pub(crate) fn remove(&mut self, account: &AccountFrame) {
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
                mode: position.mode.kind()?,
                owner: account.owner, user_id: account.user_id, version: account.account_version,
                symbol: position.symbol, side: position.side, qty_lots: position.qty_lots,
                unrealized_atoms: position.unrealized_pnl()?, initial_margin_atoms: position.initial_margin_atoms?,
            })
        })
    }
}

#[derive(Debug)]
pub struct Leg {
    pub mode: MarginKind,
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
    ranked.sort_unstable_by_key(|p| rank(p));
    let mut legs = Vec::new();
    for p in ranked {
        let qty_lots = remaining.min(p.qty_lots);
        legs.push(Leg { mode: p.mode, owner: p.owner, user_id: p.user_id, version: p.version, qty_lots });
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
    pub settlement: Option<SettlementPlan>,
}

/// Calculate the same settlement price in the liquidator and in the
/// account owner's recheck. Isolated collateral never crosses accounts.
pub fn adl_settlement_price_ticks(account: &AccountFrame, target: &Position) -> Option<i64> {
    target.mark_ticks.filter(|price| *price > 0)?;
    match target.mode {
        MarginMode::Isolated { collateral_atoms } => cross_bankruptcy_ticks(
            target.side, target.cost_atoms?, target.qty_lots, target.notional_scale, collateral_atoms.into()),
        MarginMode::Portfolio => None,
        MarginMode::Cross => {
            account.used_margin_atoms?;
            let mut outside = i128::from(account.cash_atoms);
            for position in &account.positions {
                match position.mode {
                    MarginMode::Isolated { collateral_atoms } => {
                        if collateral_atoms < 0 { return None; }
                        outside = outside.checked_sub(i128::from(collateral_atoms))?;
                    }
                    MarginMode::Cross if position.symbol == target.symbol => {}
                    MarginMode::Cross => {
                        let notional = i128::from(checked_notional_atoms(
                            position.mark_ticks?, position.qty_lots, position.notional_scale,
                        )?);
                        let cost = i128::from(position.cost_atoms.filter(|cost| *cost > 0)?);
                        let pnl = match position.side {
                            PositionSide::Long => notional - cost,
                            PositionSide::Short => cost - notional,
                        };
                        outside = outside.checked_add(pnl)?;
                    }
                    MarginMode::Portfolio => return None,
                }
            }
            cross_bankruptcy_ticks(target.side, target.cost_atoms?, target.qty_lots, target.notional_scale, outside)
        }
    }
}

fn plan_leg(
    account: &AccountFrame, position: &Position, qty_lots: i64, price_ticks: i64, bankrupt: bool,
) -> Option<AdlCloseAmounts> {
    let used_margin_atoms = account.used_margin_atoms?;
    let isolated = matches!(position.mode, MarginMode::Isolated { .. });
    let protected_cash_on_final_cross = if bankrupt && !isolated && qty_lots == position.qty_lots
        && !account.positions.iter().any(|other| other.symbol != position.symbol && other.mode == MarginMode::Cross)
    {
        Some(account.positions.iter().try_fold(0_i64, |protected, other| match other.mode {
            MarginMode::Isolated { collateral_atoms } => protected.checked_add(collateral_atoms),
            MarginMode::Cross => Some(protected),
            MarginMode::Portfolio => None,
        })?)
    } else {
        None
    };
    adl_close_amounts(AdlCloseInput {
        side: position.side, position_lots: position.qty_lots,
        cost_atoms: position.cost_atoms?, initial_margin_atoms: position.initial_margin_atoms?,
        close_lots: qty_lots, price_ticks, notional_scale: position.notional_scale,
        cash_atoms: account.cash_atoms, used_margin_atoms, isolated, protected_cash_on_final_cross,
    })
}

fn leg_position(account: &AccountFrame, symbol: [u8; 16], mode: MarginKind, single_only: bool) -> Option<&Position> {
    let mut positions = account.positions.iter().filter(|p| p.symbol == symbol);
    // A legacy case has no mode. Neither leg may be ambiguous at handoff.
    if single_only {
        let only = positions.next()?;
        return (positions.next().is_none() && only.mode.kind() == Some(mode)).then_some(only);
    }
    positions.find(|p| p.mode.kind() == Some(mode))
}

pub(crate) fn propose(
    sweeps: &[(&BTreeMap<i64, AccountFrame>, &AdlIndex)], require_settlement: bool, single_only: bool,
) -> Vec<Pair> {
    let mut pairs = Vec::new();
    for &(accounts, index) in sweeps {
        for user_id in &index.sources {
            let Some(account) = accounts.get(user_id) else { continue };
            for decision in assess(account.cash_atoms, &account.positions) {
                let Decision::Liquidate { symbol, mode, status: RiskStatus::Bankruptcy } = decision else { continue };
                let Some(position) = leg_position(account, symbol, mode, single_only) else { continue };
                let Some(remainder) = position.liquidation_remainder.filter(|_| position.cost_atoms.is_some()) else { continue };
                let price = if require_settlement {
                    let Some(price) = adl_settlement_price_ticks(account, position) else { continue };
                    if account.used_margin_atoms.is_none() { continue; }
                    Some(price)
                } else {
                    None
                };
                let outstanding = remainder.qty_lots.min(position.qty_lots);
                let opposite = match position.side {
                    PositionSide::Long => PositionSide::Short,
                    PositionSide::Short => PositionSide::Long,
                };
                let best = sweeps.iter().filter_map(|(accounts, idx)| {
                    let candidate = idx.candidates.best(symbol, opposite, |candidate| {
                        if candidate.user_id == *user_id { return false; }
                        let Some(target) = accounts.get(&candidate.user_id) else { return false };
                        let Some(other) = leg_position(target, symbol, candidate.mode, single_only) else { return false };
                        eligible_account(target, other) && price.is_none_or(|price| {
                            let qty = outstanding.min(candidate.qty_lots);
                            plan_leg(target, other, qty, price, false)
                                .is_some_and(|amounts| amounts.realized_pnl_atoms >= 0 && amounts.insurance_delta_atoms == 0)
                        })
                    })?;
                    Some((candidate, accounts.get(&candidate.user_id)?))
                }).min_by_key(|(candidate, _)| rank(candidate));
                let Some((candidate, target)) = best else { continue };
                let qty_lots = outstanding.min(candidate.qty_lots);
                let settlement = if let Some(price_ticks) = price {
                    let Some(other) = leg_position(target, symbol, candidate.mode, single_only) else { continue };
                    let Some(bankrupt) = plan_leg(account, position, qty_lots, price_ticks, true) else { continue };
                    let Some(counterparty) = plan_leg(target, other, qty_lots, price_ticks, false) else { continue };
                    Some(SettlementPlan { price_ticks, bankrupt, counterparty })
                } else {
                    None
                };
                pairs.push(Pair {
                    ioc_order_id: remainder.order_id, symbol, bankrupt_side: position.side,
                    bankrupt: Leg { mode, owner: account.owner, user_id: *user_id,
                        version: account.account_version, qty_lots },
                    bankrupt_epoch: account.owner_epoch,
                    counterparty: Leg { mode: candidate.mode, owner: candidate.owner, user_id: candidate.user_id,
                        version: candidate.version, qty_lots },
                    counterparty_epoch: target.owner_epoch, settlement,
                });
            }
        }
    }
    pairs
}

fn eligible_account(account: &AccountFrame, position: &Position) -> bool {
    !assess(account.cash_atoms, &account.positions).iter().any(|decision| match decision {
        Decision::Liquidate { symbol, mode, .. } => *symbol == position.symbol && Some(*mode) == position.mode.kind(),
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
        Candidate { mode: MarginKind::Cross, owner, user_id: uid, version: 1, symbol: [1;16], side: Short,
            qty_lots: 3, unrealized_atoms: profit, initial_margin_atoms: margin }
    }

    #[test]
    fn same_score_dual_margin_candidates_do_not_overwrite_each_other() {
        let mut index = CandidateIndex::default();
        let cross = candidate(1, 3, 10, 10);
        let mut isolated = candidate(1, 3, 10, 10);
        isolated.mode = MarginKind::Isolated;
        let key = rank(&cross);
        index.insert(isolated);
        index.insert(cross);
        assert_eq!(index.best([1;16], Short, |_| true).unwrap().mode, MarginKind::Cross);
        index.ranks.get_mut(&([1;16], Short.to_u8())).unwrap().remove(&key);
        assert_eq!(index.best([1;16], Short, |_| true).unwrap().mode, MarginKind::Isolated);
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
    fn cross_price_uses_other_legs_without_spending_isolated_collateral() {
        let target = Position {
            symbol: [1; 16], mode: MarginMode::Cross, side: Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100),
            initial_margin_atoms: Some(10), notional_scale: 1_000_000,
            mark_ticks: Some(110), maintenance_atoms: 1,
            liquidation_remainder: None, bankruptcy_ticks: Some(90),
        };
        let other = Position { symbol: [2; 16], side: Short, mark_ticks: Some(140), ..target };
        let isolated = Position {
            symbol: [3; 16], mode: MarginMode::Isolated { collateral_atoms: 5 },
            mark_ticks: None, ..target
        };
        let mut account = AccountFrame {
            owner: 0, owner_epoch: 1, sequence: 1, user_id: 8, trading_account_no: 0,
            account_version: 1, cash_atoms: 30, used_margin_atoms: Some(25),
            positions: vec![target, other, isolated],
        };
        assert_eq!(adl_settlement_price_ticks(&account, &target), Some(115));
        account.positions[1].mark_ticks = None;
        assert_eq!(adl_settlement_price_ticks(&account, &target), None);
        account.positions[1] = other;
        account.used_margin_atoms = None;
        assert_eq!(adl_settlement_price_ticks(&account, &target), None);
    }

    #[test]
    fn proposes_next_pair_only_for_still_bankrupt_ioc_remainder() {
        use crate::{MarginMode, Position};
        use lightning_domain::risk::LiquidationRemainder;

        let frame = |user_id: i64, side, mark_ticks, mode, cash_atoms, remainder| AccountFrame {
            owner: user_id as u16 % 2, owner_epoch: 1, sequence: user_id as u64,
            user_id, trading_account_no: 0, account_version: 10, cash_atoms, used_margin_atoms: None,
            positions: vec![Position {
                symbol: [1; 16], mode, side, qty_lots: 10, entry_ticks: 100,
                cost_atoms: Some(1_000), initial_margin_atoms: Some(100),
                notional_scale: 1_000_000, mark_ticks, maintenance_atoms: 5,
                liquidation_remainder: remainder, bankruptcy_ticks: None,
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
        let mut right = BTreeMap::from([(target.user_id, target), (unsupported.user_id, unsupported), (stale.user_id, stale)]);
        let left_index = AdlIndex::build(left.values());
        let right_index = AdlIndex::build(right.values());
        let pairs = propose(&[(&left, &left_index), (&right, &right_index)], false, false);
        assert_eq!(pairs.len(), 1);
        assert_eq!((pairs[0].counterparty.user_id, pairs[0].counterparty.qty_lots), (3, 3));
        assert_eq!(pairs[0].ioc_order_id, 91);
        assert!(propose(&[(&left, &left_index), (&right, &right_index)], true, false).is_empty());
        left.get_mut(&2).unwrap().used_margin_atoms = Some(100);
        left.get_mut(&2).unwrap().positions[0].bankruptcy_ticks = Some(90);
        right.get_mut(&3).unwrap().used_margin_atoms = Some(125);
        let planned = propose(&[(&left, &left_index), (&right, &right_index)], true, false);
        let settlement = planned[0].settlement.unwrap();
        assert_eq!(settlement.price_ticks, 95);
        assert_eq!(settlement.bankrupt, AdlCloseAmounts {
            cost_reduction_atoms: 300, margin_release_atoms: 30, realized_pnl_atoms: -15,
            cash_delta_atoms: -15, insurance_delta_atoms: 0,
        });
        assert_eq!(settlement.counterparty, AdlCloseAmounts {
            cost_reduction_atoms: 300, margin_release_atoms: 30, realized_pnl_atoms: 15,
            cash_delta_atoms: 15, insurance_delta_atoms: 0,
        });
        // Only the isolated short is profitable at the planned settlement price.
        let target = right.get_mut(&3).unwrap();
        let mut isolated = target.positions[0];
        isolated.mode = MarginMode::Isolated { collateral_atoms: 100 };
        target.positions[0].cost_atoms = Some(910);
        target.positions.push(isolated);
        target.cash_atoms = 300;
        target.used_margin_atoms = Some(225);
        let dual = AdlIndex::build(right.values());
        let books = [(&left, &left_index), (&right, &dual)];
        let pair = &propose(&books, true, false)[0];
        assert_eq!(pair.bankrupt.mode, MarginKind::Cross);
        assert_eq!(pair.counterparty.mode, MarginKind::Isolated);
        assert_eq!(pair.settlement.unwrap().counterparty.realized_pnl_atoms, 15);
        assert!(propose(&books, true, true).is_empty());
        let mut fallback = frame(9, Short, Some(90), MarginMode::Cross, 200, None);
        fallback.used_margin_atoms = Some(100);
        fallback.positions[0].cost_atoms = Some(980);
        let backup = BTreeMap::from([(9, fallback)]);
        let backup_index = AdlIndex::build(backup.values());
        let books = [(&left, &left_index), (&right, &dual), (&backup, &backup_index)];
        assert_eq!(propose(&books, true, true)[0].counterparty.user_id, 9);

        let mut right_index = right_index;
        right_index.update(&right, &BTreeMap::new());
        assert!(propose(&[(&left, &left_index), (&BTreeMap::new(), &right_index)], false, false).is_empty());
        let right_index = AdlIndex::build(right.values());

        left.get_mut(&2).unwrap().cash_atoms = 200;
        let left_index = AdlIndex::build(left.values());
        assert!(propose(&[(&left, &left_index), (&right, &right_index)], false, false).is_empty());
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
