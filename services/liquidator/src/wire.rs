//! The liquidator's in-memory account and mark frames. Accounts come from the database baseline
//! and the OMS's persist events, marks from the risk feed; neither crosses a wire in this form.
use super::Position;

pub struct AccountFrame {
    pub owner: u16,
    pub owner_epoch: u64,
    pub sequence: u64,
    pub user_id: i64,
    pub trading_account_no: u16,
    pub account_version: u64,
    pub cash_atoms: i64,
    /// Present only when the OMS included every held position.
    pub used_margin_atoms: Option<i64>,
    pub positions: Vec<Position>,
}

impl AccountFrame {
    pub fn duplicate(&self) -> Self {
        Self {
            owner: self.owner, owner_epoch: self.owner_epoch, sequence: self.sequence, user_id: self.user_id,
            trading_account_no: self.trading_account_no, account_version: self.account_version,
            cash_atoms: self.cash_atoms, used_margin_atoms: self.used_margin_atoms, positions: self.positions.clone(),
        }
    }
}

/// An in-process feed quote aligned with one owner risk index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkFrame {
    pub owner: u16,
    pub epoch: u64,
    pub sequence: u64,
    pub symbol: [u8; 16],
    pub price_ticks: Option<i64>,
}
