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
        self.encode_record(&mut b[26..]);
        b
    }

    fn encode_record(&self, bytes: &mut [u8]) {
        bytes[..8].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.user_id.to_le_bytes());
        bytes[16..18].copy_from_slice(&self.trading_account_no.to_le_bytes());
        bytes[18..26].copy_from_slice(&self.account_version.to_le_bytes());
        bytes[26..42].copy_from_slice(&self.symbol);
        bytes[42..50].copy_from_slice(&self.qty_lots.to_le_bytes());
        bytes[50] = self.side.to_u8();
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != LENGTH || b[..8] != [69, 0, 2, 0, 81, 0, 1, 0] { return None; }
        Self::decode_record(
            u16::from_le_bytes(b[8..10].try_into().ok()?),
            u64::from_le_bytes(b[10..18].try_into().ok()?),
            u64::from_le_bytes(b[18..26].try_into().ok()?),
            &b[26..],
        )
    }

    fn decode_record(owner: u16, owner_epoch: u64, liquidator_epoch: u64, bytes: &[u8]) -> Option<Self> {
        let cmd = Self {
            owner, owner_epoch, liquidator_epoch,
            sequence: u64::from_le_bytes(bytes[..8].try_into().ok()?),
            user_id: i64::from_le_bytes(bytes[8..16].try_into().ok()?),
            trading_account_no: u16::from_le_bytes(bytes[16..18].try_into().ok()?),
            account_version: u64::from_le_bytes(bytes[18..26].try_into().ok()?),
            symbol: bytes[26..42].try_into().ok()?,
            qty_lots: i64::from_le_bytes(bytes[42..50].try_into().ok()?),
            side: PositionSide::from_u8(bytes[50])?,
        };
        (cmd.owner_epoch > 0 && cmd.liquidator_epoch > 0 && cmd.sequence > 0
            && cmd.user_id > 0 && cmd.qty_lots > 0).then_some(cmd)
    }
}

pub const MAX_BATCH_RECORDS: usize = 128;
const RECORD_BYTES: usize = 51;
const BATCH_HEADER_BYTES: usize = 30;
pub const MAX_BATCH_BYTES: usize = BATCH_HEADER_BYTES + MAX_BATCH_RECORDS * RECORD_BYTES;

pub fn batch_stream(owner: u16) -> i32 {
    91_000 + i32::from(owner)
}

pub fn batch_capacity(message_bytes: usize) -> usize {
    (message_bytes.saturating_sub(BATCH_HEADER_BYTES) / RECORD_BYTES).min(MAX_BATCH_RECORDS)
}

/// One SBE repeating group with a shared owner and both authority epochs.
pub fn encode_batch(commands: &[LiquidationCommand], bytes: &mut [u8; MAX_BATCH_BYTES]) -> Option<usize> {
    let first = commands.first()?;
    if commands.len() > MAX_BATCH_RECORDS || commands.iter().any(|cmd|
        (cmd.owner, cmd.owner_epoch, cmd.liquidator_epoch) !=
            (first.owner, first.owner_epoch, first.liquidator_epoch)) {
        return None;
    }
    bytes[..8].copy_from_slice(&[18, 0, 5, 0, 81, 0, 1, 0]);
    bytes[8..10].copy_from_slice(&first.owner.to_le_bytes());
    bytes[10..18].copy_from_slice(&first.owner_epoch.to_le_bytes());
    bytes[18..26].copy_from_slice(&first.liquidator_epoch.to_le_bytes());
    bytes[26..28].copy_from_slice(&(RECORD_BYTES as u16).to_le_bytes());
    bytes[28..30].copy_from_slice(&(commands.len() as u16).to_le_bytes());
    for (command, destination) in commands.iter().zip(bytes[BATCH_HEADER_BYTES..].chunks_exact_mut(RECORD_BYTES)) {
        command.encode_record(destination);
    }
    Some(BATCH_HEADER_BYTES + commands.len() * RECORD_BYTES)
}

pub struct LiquidationBatch {
    pub owner: u16,
    pub owner_epoch: u64,
    pub liquidator_epoch: u64,
    records: [Option<LiquidationCommand>; MAX_BATCH_RECORDS],
    count: usize,
}

impl LiquidationBatch {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < BATCH_HEADER_BYTES || bytes[..8] != [18, 0, 5, 0, 81, 0, 1, 0] {
            return None;
        }
        let record_bytes = usize::from(u16::from_le_bytes(bytes[26..28].try_into().ok()?));
        let count = usize::from(u16::from_le_bytes(bytes[28..30].try_into().ok()?));
        if !(1..=MAX_BATCH_RECORDS).contains(&count) || record_bytes != RECORD_BYTES
            || bytes.len() != BATCH_HEADER_BYTES + count * RECORD_BYTES {
            return None;
        }
        let owner = u16::from_le_bytes(bytes[8..10].try_into().ok()?);
        let owner_epoch = u64::from_le_bytes(bytes[10..18].try_into().ok()?);
        let liquidator_epoch = u64::from_le_bytes(bytes[18..26].try_into().ok()?);
        let mut records = [None; MAX_BATCH_RECORDS];
        for (destination, record) in records.iter_mut().zip(bytes[BATCH_HEADER_BYTES..].chunks_exact(RECORD_BYTES)) {
            *destination = Some(LiquidationCommand::decode_record(owner, owner_epoch, liquidator_epoch, record)?);
        }
        Some(Self { owner, owner_epoch, liquidator_epoch, records, count })
    }

    pub fn commands(&self) -> impl Iterator<Item = LiquidationCommand> + '_ {
        self.records[..self.count].iter().copied().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_preserve_order_and_reject_mixed_owners_or_epochs() {
        let first = LiquidationCommand {
            owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82,
            symbol: [2; 16], side: PositionSide::Long, qty_lots: 8,
        };
        let second = LiquidationCommand { user_id: 9, sequence: 10, side: PositionSide::Short, ..first };
        let mut bytes = [0; MAX_BATCH_BYTES];
        assert!(encode_batch(&[], &mut bytes).is_none());
        assert!(encode_batch(&[first, LiquidationCommand { owner: 0, ..second }], &mut bytes).is_none());
        assert!(encode_batch(&[first, LiquidationCommand { owner_epoch: 9, ..second }], &mut bytes).is_none());
        let size = encode_batch(&[first, second], &mut bytes).unwrap();
        assert!(size < first.encode().len() * 2);
        let batch = LiquidationBatch::decode(&bytes[..size]).unwrap();
        assert_eq!(batch.owner, 1);
        assert_eq!(batch.commands().collect::<Vec<_>>(), [first, second]);
        assert!(LiquidationBatch::decode(&bytes[..size - 1]).is_none());
        bytes[size - 1] = 255;
        assert!(LiquidationBatch::decode(&bytes[..size]).is_none());
    }

    #[test]
    fn liquidation_batches_accept_64_and_128_records() {
        let first = LiquidationCommand {
            owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82,
            symbol: [2; 16], side: PositionSide::Long, qty_lots: 8,
        };
        let mut bytes = [0; MAX_BATCH_BYTES];
        for (count, expected_size) in [(64, 3_294), (128, 6_558)] {
            let commands: Vec<_> = (0..count).map(|i| LiquidationCommand {
                user_id: first.user_id + i as i64,
                sequence: first.sequence + i as u64,
                ..first
            }).collect();
            assert_eq!(batch_capacity(expected_size), count);
            assert_eq!(batch_capacity(expected_size - 1), count - 1);
            let size = encode_batch(&commands, &mut bytes).unwrap();
            assert_eq!(size, expected_size);
            assert_eq!(LiquidationBatch::decode(&bytes[..size]).unwrap().commands().collect::<Vec<_>>(), commands);
        }
        assert!(encode_batch(&[first; 129], &mut bytes).is_none());
    }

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
