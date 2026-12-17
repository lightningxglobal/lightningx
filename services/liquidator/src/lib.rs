use lightning_model::MarginKind;
use lightning_domain::risk::{PositionSide, RiskStatus, assessment::AccountAssessment, calc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MarginMode {
    Cross,
    Isolated { collateral_atoms: i64 },
    Portfolio,
}

impl MarginMode {
    pub fn from_kind(kind: MarginKind, collateral_atoms: i64) -> Self {
        match kind {
            MarginKind::Cross => Self::Cross,
            MarginKind::Isolated => Self::Isolated { collateral_atoms },
        }
    }

    pub fn kind(self) -> Option<MarginKind> {
        match self {
            Self::Cross => Some(MarginKind::Cross),
            Self::Isolated { .. } => Some(MarginKind::Isolated),
            Self::Portfolio => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub symbol: [u8; 16],
    pub mode: MarginMode,
    pub side: PositionSide,
    pub qty_lots: i64,
    pub entry_ticks: i64,
    pub cost_atoms: Option<i64>,
    pub initial_margin_atoms: Option<i64>,
    pub notional_scale: i64,
    /// The OMS price input is absent when stale or disputed.
    pub mark_ticks: Option<i64>,
    pub maintenance_atoms: i64,
    pub liquidation_remainder: Option<lightning_domain::risk::LiquidationRemainder>,
    pub bankruptcy_ticks: Option<i64>,
}

impl Position {
    pub fn unrealized_pnl(&self) -> Option<i64> {
        let mark = self.mark_ticks.filter(|mark| *mark > 0)?;
        let Some(cost) = self.cost_atoms else {
            return Some(calc::calc_unrealized_pnl_atoms(
                self.side, self.qty_lots, self.entry_ticks, mark, self.notional_scale,
            ));
        };
        Some(calc::pnl_from_cost_atoms(
            self.side, self.qty_lots, cost, mark, self.notional_scale,
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Liquidate { symbol: [u8; 16], mode: MarginKind, status: RiskStatus },
    MissingMark { symbol: [u8; 16] },
    UnsupportedPortfolio { symbol: [u8; 16] },
}

/// Evaluate the complete open-position snapshot of one trading account.
/// A portfolio group owns its collateral as a unit and requires a separate assessment.
pub fn assess(cash_atoms: i64, positions: &[Position]) -> Vec<Decision> {
    let mut decisions = Vec::new();
    for position in positions.iter().filter(|p| p.mode == MarginMode::Portfolio) {
        decisions.push(Decision::UnsupportedPortfolio { symbol: position.symbol });
    }
    if !decisions.is_empty() {
        return decisions;
    }
    let mut account = AccountAssessment::new(cash_atoms);
    let mut cross_ready = true;
    for p in positions {
        let pnl = p.unrealized_pnl();
        if pnl.is_none() {
            decisions.push(Decision::MissingMark { symbol: p.symbol });
        }
        match p.mode {
            MarginMode::Cross => {
                if let Some(pnl) = pnl {
                    account.add_cross(pnl, p.maintenance_atoms);
                } else {
                    cross_ready = false;
                }
            }
            MarginMode::Isolated { collateral_atoms } => {
                // Reserved cash remains unavailable to cross even with a stale mark.
                let status = account.add_isolated(collateral_atoms, pnl.unwrap_or(0), p.maintenance_atoms);
                if pnl.is_some() && needs_liquidation(status) {
                    decisions.push(Decision::Liquidate { symbol: p.symbol, mode: MarginKind::Isolated, status });
                }
            }
            MarginMode::Portfolio => unreachable!("portfolio group handled above"),
        }
    }
    let status = account.cross_status();
    if cross_ready && needs_liquidation(status) {
        decisions.extend(positions.iter().filter(|p| p.mode == MarginMode::Cross)
            .map(|p| Decision::Liquidate { symbol: p.symbol, mode: MarginKind::Cross, status }));
    }
    decisions
}

fn needs_liquidation(status: RiskStatus) -> bool {
    matches!(status, RiskStatus::LiquidationPending | RiskStatus::Bankruptcy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position(symbol: u8, mode: MarginMode, mark: Option<i64>) -> Position {
        Position {
            symbol: [symbol; 16], mode, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: None, initial_margin_atoms: None, notional_scale: 1_000_000,
            mark_ticks: mark, maintenance_atoms: 10, liquidation_remainder: None, bankruptcy_ticks: None,
        }
    }

    #[test]
    fn bankruptcy_boundary_uses_exact_open_cost_instead_of_truncated_entry() {
        let mut position = position(1, MarginMode::Cross, Some(100));
        position.qty_lots = 2;
        position.cost_atoms = Some(201);
        position.maintenance_atoms = 0;
        assert_eq!(assess(1, &[position]), vec![Decision::Liquidate {
            mode: MarginKind::Cross, symbol: [1; 16],
            status: RiskStatus::Bankruptcy,
        }]);
    }

    #[test]
    fn emits_only_the_breached_scope_and_ignores_portfolio_groups() {
        let positions = [
            position(1, MarginMode::Isolated { collateral_atoms: 20 }, Some(90)),
            position(2, MarginMode::Cross, Some(150)),
        ];
        let result = assess(1_000, &positions);
        assert_eq!(result, vec![Decision::Liquidate { mode: MarginKind::Isolated, symbol: [1; 16], status: RiskStatus::LiquidationPending }]);
        assert_eq!(assess(0, &[position(3, MarginMode::Portfolio, Some(1))]), vec![Decision::UnsupportedPortfolio { symbol: [3; 16] }]);
    }

    #[test]
    fn combined_cross_loss_triggers_each_open_leg_at_maintenance() {
        let mut short = position(2, MarginMode::Cross, Some(105));
        short.side = PositionSide::Short;
        let positions = [position(1, MarginMode::Cross, Some(90)), short];
        assert_eq!(assess(35, &positions), vec![
            Decision::Liquidate { mode: MarginKind::Cross, symbol: [1; 16], status: RiskStatus::LiquidationPending },
            Decision::Liquidate { mode: MarginKind::Cross, symbol: [2; 16], status: RiskStatus::LiquidationPending },
        ]);
        assert!(assess(36, &positions).is_empty());
    }

    #[test]
    fn nonpositive_marks_block_cross_but_leave_independent_isolated_actions() {
        for mark in [0, -1] {
            let positions = [
                position(1, MarginMode::Cross, Some(mark)),
                position(2, MarginMode::Isolated { collateral_atoms: 10 }, Some(90)),
            ];
            assert_eq!(assess(10, &positions), vec![
                Decision::MissingMark { symbol: [1; 16] },
                Decision::Liquidate { mode: MarginKind::Isolated, symbol: [2; 16], status: RiskStatus::Bankruptcy },
            ]);
        }
    }

    #[test]
    fn missing_cross_mark_blocks_cross_actions_but_not_independent_isolated_risk() {
        let positions = [
            position(1, MarginMode::Cross, Some(1)),
            position(2, MarginMode::Cross, None),
            position(3, MarginMode::Isolated { collateral_atoms: 10 }, Some(89)),
        ];
        assert_eq!(assess(30, &positions), vec![
            Decision::MissingMark { symbol: [2; 16] },
            Decision::Liquidate { mode: MarginKind::Isolated, symbol: [3; 16], status: RiskStatus::Bankruptcy },
        ]);
    }
}
pub mod adl;
pub mod baseline;
pub mod persist_intake;
pub mod catalog;
pub mod channel;
pub mod snapshot_claims;
pub mod wire;
pub mod command;
pub mod roster;
mod isolated_index;
mod cross_index;
