//! One proposed forced close on a versioned OMS account.
use lightning_domain::risk::PositionSide;

pub const COMMAND_STREAM: i32 = 90_001;
const LENGTH: usize = 77;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiquidationCommand {
    pub owner: u16,
    pub owner_epoch: u64,
    pub liquidator_epoch: u64,
    pub sequence: u64,
    pub user_id: i64,
    pub trading_account_no: u16,
    pub account_version: u64,
    pub symbol: [u8; 16],
    pub side: PositionSide,
    pub qty_lots: i64,
}

impl LiquidationCommand {
    pub fn new(frame: &crate::wire::AccountFrame, position: &crate::Position, epoch: u64) -> Self {
        Self { owner: frame.owner, owner_epoch: frame.owner_epoch, liquidator_epoch: epoch,
            sequence: frame.sequence, user_id: frame.user_id, trading_account_no: frame.trading_account_no,
            account_version: frame.account_version, symbol: position.symbol, side: position.side,
            qty_lots: position.qty_lots }
    }

    /// Called by the owner while serializing this account with fills and transfers.
    pub fn rechecked_lots(&self, current: &crate::wire::AccountFrame, epoch: u64) -> Option<i64> {
        if self.owner != current.owner || self.owner_epoch != current.owner_epoch
            || self.liquidator_epoch != epoch || self.user_id != current.user_id
            || self.trading_account_no != current.trading_account_no
            || self.account_version != current.account_version {
            return None;
        }
        let risk = crate::assess(current.cash_atoms, &current.positions);
        if !risk.iter().any(|d| matches!(d, crate::Decision::Liquidate { symbol, .. } if symbol == &self.symbol)) {
            return None;
        }
        current.positions.iter().find(|p| p.symbol == self.symbol && p.side == self.side)
            .map(|p| self.qty_lots.min(p.qty_lots))
    }

    pub fn encode(&self) -> [u8; LENGTH] {
        let mut b = [0; LENGTH];
        // SBE fixed block length, template 2, schema 81, version 1.
        b[..8].copy_from_slice(&[69, 0, 2, 0, 81, 0, 1, 0]);
        b[8..10].copy_from_slice(&self.owner.to_le_bytes());
        b[10..18].copy_from_slice(&self.owner_epoch.to_le_bytes());
        b[18..26].copy_from_slice(&self.liquidator_epoch.to_le_bytes());
        b[26..34].copy_from_slice(&self.sequence.to_le_bytes());
        b[34..42].copy_from_slice(&self.user_id.to_le_bytes());
        b[42..44].copy_from_slice(&self.trading_account_no.to_le_bytes());
        b[44..52].copy_from_slice(&self.account_version.to_le_bytes());
        b[52..68].copy_from_slice(&self.symbol);
        b[68..76].copy_from_slice(&self.qty_lots.to_le_bytes());
        b[76] = self.side.to_u8();
        b
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != LENGTH || b[..8] != [69, 0, 2, 0, 81, 0, 1, 0] { return None; }
        let cmd = Self {
            owner: u16::from_le_bytes(b[8..10].try_into().ok()?),
            owner_epoch: u64::from_le_bytes(b[10..18].try_into().ok()?),
            liquidator_epoch: u64::from_le_bytes(b[18..26].try_into().ok()?),
            sequence: u64::from_le_bytes(b[26..34].try_into().ok()?),
            user_id: i64::from_le_bytes(b[34..42].try_into().ok()?),
            trading_account_no: u16::from_le_bytes(b[42..44].try_into().ok()?),
            account_version: u64::from_le_bytes(b[44..52].try_into().ok()?),
            symbol: b[52..68].try_into().ok()?,
            qty_lots: i64::from_le_bytes(b[68..76].try_into().ok()?),
            side: PositionSide::from_u8(b[76])?,
        };
        (cmd.owner_epoch > 0 && cmd.liquidator_epoch > 0 && cmd.sequence > 0 &&
            cmd.user_id > 0 && cmd.qty_lots > 0).then_some(cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_roundtrip_preserves_owner_fence_and_max_position() {
        let cmd = LiquidationCommand { owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82, symbol: [2;16],
            side: PositionSide::Long, qty_lots: 8 };
        let bytes = cmd.encode();
        assert_eq!(LiquidationCommand::decode(&bytes), Some(cmd));
        for i in 0..bytes.len() { assert!(LiquidationCommand::decode(&bytes[..i]).is_none()); }
        let mut bad = bytes;
        *bad.last_mut().unwrap() = 44;
        assert!(LiquidationCommand::decode(&bad).is_none());
    }

    #[test]
    fn owner_rechecks_risk_and_never_increases_the_proposed_quantity() {
        use crate::{MarginMode, Position, wire::AccountFrame};
        let mut frame = AccountFrame { owner: 1, owner_epoch: 55, sequence: 9, user_id: 7,
            trading_account_no: 0, account_version: 82, cash_atoms: 5, positions: vec![
            Position { symbol: [2;16], mode: MarginMode::Cross, side: PositionSide::Long,
                qty_lots: 8, entry_ticks: 100, cost_atoms: None, initial_margin_atoms: None, notional_scale: 1_000_000, mark_ticks: Some(99),
                maintenance_atoms: 3, liquidation_remainder: None }
        ]};
        let cmd = LiquidationCommand::new(&frame, &frame.positions[0], 6);
        assert_eq!(cmd.rechecked_lots(&frame, 6), Some(8));
        assert_eq!(cmd.rechecked_lots(&frame, 7), None);
        frame.cash_atoms += 100;
        assert_eq!(cmd.rechecked_lots(&frame, 6), None);
        frame.cash_atoms -= 100;
        frame.positions[0].qty_lots += 2;
        assert_eq!(cmd.rechecked_lots(&frame, 6), Some(8));
        frame.owner_epoch += 1;
        assert_eq!(cmd.rechecked_lots(&frame, 6), None);
        frame.owner_epoch -= 1;
        frame.account_version += 1;
        assert_eq!(cmd.rechecked_lots(&frame, 6), None);
    }
}
