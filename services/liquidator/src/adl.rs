use crate::{Decision, MarginMode, assess, wire::AccountFrame};
use lightning_domain::risk::{PositionSide, RiskStatus};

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

#[derive(Debug)]
pub struct Leg {
    pub owner: u16,
    pub user_id: i64,
    pub version: u64,
    pub qty_lots: i64,
}

/// The caller supplies one current snapshot per eligible position, across all owners.
/// Remaining lots come from the terminal IOC result.
pub fn select(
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

pub fn propose<'a>(accounts: impl IntoIterator<Item = &'a AccountFrame>) -> Vec<Pair> {
    let accounts: Vec<_> = accounts.into_iter()
        .filter(|a| !a.positions.iter().any(|p| p.mode == MarginMode::Portfolio))
        .collect();
    let mut sources = Vec::new();
    for account in &accounts {
        if !account.positions.iter().any(|p| p.liquidation_remainder.is_some()) {
            continue;
        }
        for decision in assess(account.cash_atoms, &account.positions) {
            if let Decision::Liquidate { symbol, status: RiskStatus::Bankruptcy } = decision {
                if let Some(position) = account.positions.iter().find(|p| p.symbol == symbol) {
                    if let Some(remainder) = position.liquidation_remainder.filter(|_| position.cost_atoms.is_some()) {
                        sources.push((*account, position, remainder));
                    }
                }
            }
        }
    }
    if sources.is_empty() {
        return Vec::new();
    }

    let owners: std::collections::BTreeMap<_, _> = accounts.iter()
        .map(|account| (account.user_id, account.owner_epoch)).collect();
    let mut candidates = Vec::new();
    for account in accounts {
        let risk = assess(account.cash_atoms, &account.positions);
        for position in &account.positions {
            if position.cost_atoms.is_none() || risk.iter().any(|d| match d {
                Decision::Liquidate { symbol, .. } => *symbol == position.symbol,
                Decision::MissingMark { symbol } => position.mode == MarginMode::Cross
                    && account.positions.iter().any(|p| p.symbol == *symbol && p.mode == MarginMode::Cross),
                Decision::UnsupportedPortfolio { .. } => true,
            }) {
                continue;
            }
            if let (Some(unrealized_atoms), Some(initial_margin_atoms)) =
                (position.unrealized_pnl(), position.initial_margin_atoms)
            {
                candidates.push(Candidate {
                    owner: account.owner, user_id: account.user_id, version: account.account_version,
                    symbol: position.symbol, side: position.side, qty_lots: position.qty_lots,
                    unrealized_atoms, initial_margin_atoms,
                });
            }
        }
    }

    sources.into_iter().filter_map(|(account, position, remainder)| {
        let counterparty = select(account.user_id, position.symbol, position.side,
            remainder.qty_lots.min(position.qty_lots), &candidates).into_iter().next()?;
        Some(Pair {
            ioc_order_id: remainder.order_id,
            symbol: position.symbol,
            bankrupt_side: position.side,
            bankrupt: Leg { owner: account.owner, user_id: account.user_id,
                version: account.account_version, qty_lots: counterparty.qty_lots },
            bankrupt_epoch: account.owner_epoch,
            counterparty_epoch: owners[&counterparty.user_id],
            counterparty,
        })
    }).collect()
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
        let pairs = propose([&source, &target, &unsupported, &stale]);
        assert_eq!(pairs.len(), 1);
        assert_eq!((pairs[0].counterparty.user_id, pairs[0].counterparty.qty_lots), (3, 3));
        assert_eq!(pairs[0].ioc_order_id, 91);
        let mut recovered = source;
        recovered.cash_atoms = 200;
        assert!(propose([&recovered, &target]).is_empty());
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
