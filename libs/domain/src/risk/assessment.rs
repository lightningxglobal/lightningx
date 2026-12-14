use super::RiskStatus;

/// Inputs are atoms. Account cash includes collateral allocated to isolated positions.
/// Supply each open position exactly once, with values from one account version.
pub struct AccountAssessment {
    cross_equity: i128,
    cross_maintenance: i128,
    has_cross_position: bool,
}

impl AccountAssessment {
    pub fn new(account_cash: i64) -> Self {
        Self {
            cross_equity: i128::from(account_cash),
            cross_maintenance: 0,
            has_cross_position: false,
        }
    }

    pub fn add_cross(&mut self, unrealized_pnl: i64, maintenance: i64) {
        self.cross_equity += i128::from(unrealized_pnl);
        self.cross_maintenance += i128::from(maintenance);
        self.has_cross_position = true;
    }

    pub fn add_isolated(&mut self, collateral: i64, unrealized_pnl: i64, maintenance: i64) -> RiskStatus {
        self.cross_equity -= i128::from(collateral);
        margin_status(i128::from(collateral) + i128::from(unrealized_pnl), i128::from(maintenance))
    }

    /// Maximum absolute change in equity that preserves the current
    /// classification while maintenance and exposures remain constant.
    pub fn cross_status_buffer_atoms(&self) -> i128 {
        let equity = self.cross_equity;
        let maintenance = self.cross_maintenance;
        let normal_floor = ((3 * maintenance + 1) / 2).max(maintenance + 1).max(1);
        match self.cross_status() {
            RiskStatus::Bankruptcy => -equity,
            RiskStatus::LiquidationPending => (equity - 1).min(maintenance - equity),
            RiskStatus::MarginCall => (equity - maintenance - 1).min(normal_floor - 1 - equity),
            RiskStatus::Normal => (equity - normal_floor).max(0),
            _ => 0,
        }
    }

    pub fn cross_status(&self) -> RiskStatus {
        if self.has_cross_position {
            margin_status(self.cross_equity, self.cross_maintenance)
        } else {
            RiskStatus::Normal
        }
    }
}

pub(super) fn margin_status(equity: i128, maintenance: i128) -> RiskStatus {
    if equity <= 0 {
        RiskStatus::Bankruptcy
    } else if equity <= maintenance {
        RiskStatus::LiquidationPending
    } else if equity * 2 < 3 * maintenance {
        RiskStatus::MarginCall
    } else {
        RiskStatus::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_loss_triggers_while_cross_is_healthy() {
        let mut assessment = AccountAssessment::new(1_000);
        assert_eq!(assessment.add_isolated(100, -90, 10), RiskStatus::LiquidationPending);
        assessment.add_cross(50, 10);
        assert_eq!(assessment.cross_status(), RiskStatus::Normal);
    }

    #[test]
    fn cross_cannot_spend_isolated_collateral_or_gains() {
        let mut assessment = AccountAssessment::new(1_000);
        assert_eq!(assessment.add_isolated(900, 150, 10), RiskStatus::Normal);
        assessment.add_cross(-70, 20);
        assessment.add_cross(-10, 5);
        assert_eq!(assessment.cross_status(), RiskStatus::LiquidationPending);
    }

    #[test]
    fn exhausted_isolated_collateral_is_bankruptcy_even_with_large_cross_profit() {
        let mut assessment = AccountAssessment::new(i64::MAX);
        assessment.add_cross(i64::MAX, i64::MAX);
        assert_eq!(assessment.add_isolated(10, -10, 2), RiskStatus::Bankruptcy);
        assert_eq!(assessment.cross_status(), RiskStatus::Normal);
    }
}
