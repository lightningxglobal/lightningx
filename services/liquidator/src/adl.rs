use lightning_domain::risk::PositionSide;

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

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::risk::PositionSide::{Long, Short};

    fn candidate(owner: u16, uid: i64, profit: i64, margin: i64) -> Candidate {
        Candidate { owner, user_id: uid, version: 1, symbol: [1;16], side: Short,
            qty_lots: 3, unrealized_atoms: profit, initial_margin_atoms: margin }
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
