//! One proposed forced close on a versioned OMS account.
use crate::catalog::InstrumentCatalog;
use lightning_domain::risk::PositionSide;

pub const COMMAND_STREAM: i32 = 90_001;
pub const COMMAND_BYTES: usize = 77;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiquidationCommand {
    pub owner: u16,
    pub owner_epoch: u64,
    pub liquidator_epoch: u64,
    /// Source snapshot sequence. Zero when decoded from a v7 or v8 batch, which omits it.
    pub sequence: u64,
    pub user_id: i64,
    pub trading_account_no: u16,
    pub account_version: u64,
    pub symbol: [u8; 16],
    pub mode: lightning_model::MarginKind,
    pub side: PositionSide,
    pub qty_lots: i64,
}

impl LiquidationCommand {
    pub fn new(frame: &crate::wire::AccountFrame, position: &crate::Position, epoch: u64) -> Self {
        Self { owner: frame.owner, owner_epoch: frame.owner_epoch, liquidator_epoch: epoch,
            sequence: frame.sequence, user_id: frame.user_id, trading_account_no: frame.trading_account_no,
            account_version: frame.account_version, symbol: position.symbol,
            mode: position.mode.kind().expect("ordinary liquidation position"), side: position.side,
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
        if !risk.iter().any(|d| matches!(d, crate::Decision::Liquidate { symbol, mode, .. } if symbol == &self.symbol && *mode == self.mode)) {
            return None;
        }
        current.positions.iter().find(|p| p.symbol == self.symbol && p.mode.kind() == Some(self.mode) && p.side == self.side)
            .map(|p| self.qty_lots.min(p.qty_lots))
    }

    pub fn encode(&self) -> [u8; COMMAND_BYTES] {
        let mut b = [0; COMMAND_BYTES];
        // SBE fixed block length, template 2, schema 81, version 2.
        b[..8].copy_from_slice(&[69, 0, 2, 0, 81, 0, 2, 0]);
        b[8..10].copy_from_slice(&self.owner.to_le_bytes());
        b[10..18].copy_from_slice(&self.owner_epoch.to_le_bytes());
        b[18..26].copy_from_slice(&self.liquidator_epoch.to_le_bytes());
        self.encode_record(&mut b[26..], None);
        b
    }

    fn encode_record(&self, bytes: &mut [u8], instrument_id: Option<u16>) {
        let bytes = if instrument_id.is_none() {
            bytes[..8].copy_from_slice(&self.sequence.to_le_bytes());
            &mut bytes[8..]
        } else {
            bytes
        };
        bytes[..8].copy_from_slice(&self.user_id.to_le_bytes());
        bytes[8..10].copy_from_slice(&self.trading_account_no.to_le_bytes());
        bytes[10..18].copy_from_slice(&self.account_version.to_le_bytes());
        let qty_offset = if let Some(id) = instrument_id {
            bytes[18..20].copy_from_slice(&id.to_le_bytes());
            20
        } else {
            bytes[18..34].copy_from_slice(&self.symbol);
            34
        };
        bytes[qty_offset..qty_offset + 8].copy_from_slice(&self.qty_lots.to_le_bytes());
        // Direction in bit 0, margin kind in the remaining bits.
        bytes[qty_offset + 8] = self.side.to_u8() | ((self.mode as u8) << 1);
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != COMMAND_BYTES || b[..8] != [69, 0, 2, 0, 81, 0, 2, 0] { return None; }
        Self::decode_record(
            u16::from_le_bytes(b[8..10].try_into().ok()?),
            u64::from_le_bytes(b[10..18].try_into().ok()?),
            u64::from_le_bytes(b[18..26].try_into().ok()?),
            &b[26..], None, true,
        )
    }

    fn decode_record(
        owner: u16, owner_epoch: u64, liquidator_epoch: u64, bytes: &[u8],
        compact_symbol: Option<[u8; 16]>, has_sequence: bool,
    ) -> Option<Self> {
        let (sequence, bytes) = if has_sequence {
            let sequence = u64::from_le_bytes(bytes[..8].try_into().ok()?);
            if sequence == 0 { return None; }
            (sequence, &bytes[8..])
        } else {
            (0, bytes)
        };
        let (symbol, qty_offset) = if let Some(symbol) = compact_symbol {
            (symbol, 20)
        } else {
            (bytes[18..34].try_into().ok()?, 34)
        };
        let cmd = Self {
            owner, owner_epoch, liquidator_epoch, sequence,
            user_id: i64::from_le_bytes(bytes[..8].try_into().ok()?),
            trading_account_no: u16::from_le_bytes(bytes[8..10].try_into().ok()?),
            account_version: u64::from_le_bytes(bytes[10..18].try_into().ok()?),
            symbol,
            qty_lots: i64::from_le_bytes(bytes[qty_offset..qty_offset + 8].try_into().ok()?),
            mode: lightning_model::MarginKind::from_code(bytes[qty_offset + 8] >> 1)?,
            side: PositionSide::from_u8(bytes[qty_offset + 8] & 1)?,
        };
        (cmd.owner_epoch > 0 && cmd.liquidator_epoch > 0 && cmd.user_id > 0 && cmd.qty_lots > 0).then_some(cmd)
    }
}

pub const MAX_BATCH_RECORDS: usize = 128;
const RECORD_BYTES: usize = 51;
const COMPACT_V6_RECORD_BYTES: usize = 37;
const COMPACT_RECORD_BYTES: usize = 29;
const BATCH_HEADER_BYTES: usize = 30;
pub const MAX_BATCH_BYTES: usize = BATCH_HEADER_BYTES + MAX_BATCH_RECORDS * RECORD_BYTES;

pub fn batch_stream(owner: u16) -> i32 {
    91_000 + i32::from(owner)
}

pub fn batch_capacity(message_bytes: usize) -> usize {
    batch_capacity_using(message_bytes, false)
}

pub fn batch_capacity_using(message_bytes: usize, compact: bool) -> usize {
    let record_bytes = if compact { COMPACT_RECORD_BYTES } else { RECORD_BYTES };
    (message_bytes.saturating_sub(BATCH_HEADER_BYTES) / record_bytes).min(MAX_BATCH_RECORDS)
}

/// Catalog v8 shares one approved version across all 29-byte records.
pub fn batch_capacity_for(message_bytes: usize, catalog: Option<&InstrumentCatalog>) -> usize {
    let extra = if catalog.is_some_and(|c| c.trading_version.is_some()) { 8 } else { 0 };
    batch_capacity_using(message_bytes.saturating_sub(extra), catalog.is_some())
}

/// Upper bound on commands carried by one Aeron term in the configured format.
pub fn command_backlog_slots(term_bytes: usize, batched: bool, compact: bool) -> usize {
    let bytes_per_command = match (batched, compact) {
        (true, true) => COMPACT_RECORD_BYTES,
        (true, false) => RECORD_BYTES,
        (false, _) => crate::channel::aligned_frame_bytes(COMMAND_BYTES),
    };
    term_bytes / bytes_per_command
}

#[cfg(test)]
#[test]
fn backlog_slots_follow_term_and_the_shortest_accepted_record() {
    for term in [64 << 20, 128 << 20] {
        for (batched, compact, wire_record_bytes) in [(false, false, 128), (true, false, 51), (true, true, 29)] {
            assert_eq!(command_backlog_slots(term, batched, compact), term / wire_record_bytes);
        }
    }
}

/// One SBE repeating group with a shared owner and both authority epochs.
pub fn encode_batch(commands: &[LiquidationCommand], bytes: &mut [u8; MAX_BATCH_BYTES]) -> Option<usize> {
    Some(encode_batch_using(commands, bytes, None)?.bytes)
}

pub struct EncodedBatch {
    pub bytes: usize,
    pub records: usize,
}

pub fn encode_batch_using(
    commands: &[LiquidationCommand], bytes: &mut [u8; MAX_BATCH_BYTES],
    catalog: Option<&InstrumentCatalog>,
) -> Option<EncodedBatch> {
    let first = commands.first()?;
    if commands.len() > MAX_BATCH_RECORDS || commands.iter().any(|cmd|
        (cmd.owner, cmd.owner_epoch, cmd.liquidator_epoch) !=
            (first.owner, first.owner_epoch, first.liquidator_epoch)) {
        return None;
    }
    let (version, record_bytes, group) = match catalog {
        Some(c) if c.trading_version.is_some() => {
            bytes[26..34].copy_from_slice(&c.trading_version?.to_le_bytes());
            (8, COMPACT_RECORD_BYTES, 34)
        }
        Some(_) => (7, COMPACT_RECORD_BYTES, 26),
        None => (5, RECORD_BYTES, 26),
    };
    bytes[..8].copy_from_slice(&[group - 8, 0, 5, 0, 81, 0, version, 0]);
    let group = usize::from(group);
    let header = group + 4;
    bytes[8..10].copy_from_slice(&first.owner.to_le_bytes());
    bytes[10..18].copy_from_slice(&first.owner_epoch.to_le_bytes());
    bytes[18..26].copy_from_slice(&first.liquidator_epoch.to_le_bytes());
    bytes[group..group + 2].copy_from_slice(&(record_bytes as u16).to_le_bytes());
    let mut records = 0;
    for command in commands {
        let id = if let Some(catalog) = catalog {
            let Some(id) = catalog.id(&command.symbol) else { continue };
            Some(id)
        } else {
            None
        };
        let offset = header + records * record_bytes;
        command.encode_record(&mut bytes[offset..offset + record_bytes], id);
        records += 1;
    }
    bytes[group + 2..header].copy_from_slice(&(records as u16).to_le_bytes());
    Some(EncodedBatch { bytes: if records == 0 { 0 } else { header + records * record_bytes }, records })
}

pub struct LiquidationBatch {
    pub owner: u16,
    pub owner_epoch: u64,
    pub liquidator_epoch: u64,
    pub unknown_instruments: usize,
    records: [Option<LiquidationCommand>; MAX_BATCH_RECORDS],
    count: usize,
}

impl LiquidationBatch {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        Self::decode_using(bytes, None)
    }

    pub fn decode_using(bytes: &[u8], catalog: Option<&InstrumentCatalog>) -> Option<Self> {
        if bytes.len() < BATCH_HEADER_BYTES || bytes[1..6] != [0, 5, 0, 81, 0] || bytes[7] != 0 {
            return None;
        }
        let approved = catalog.and_then(|c| c.trading_version);
        let (record_bytes, catalog, has_sequence, group) = match (bytes[6], approved) {
            (5, None) => (RECORD_BYTES, None, true, 26),
            (6, None) => (COMPACT_V6_RECORD_BYTES, Some(catalog?), true, 26),
            (7, None) => (COMPACT_RECORD_BYTES, Some(catalog?), false, 26),
            (8, Some(expected)) if bytes.get(26..34)? == expected.to_le_bytes() =>
                (COMPACT_RECORD_BYTES, Some(catalog?), false, 34),
            _ => return None,
        };
        let header = group + 4;
        if bytes.len() < header || usize::from(bytes[0]) != group - 8 {
            return None;
        }
        let count = usize::from(u16::from_le_bytes(bytes[group + 2..header].try_into().ok()?));
        if !(1..=MAX_BATCH_RECORDS).contains(&count)
            || usize::from(u16::from_le_bytes(bytes[group..group + 2].try_into().ok()?)) != record_bytes
            || bytes.len() != header + count * record_bytes {
            return None;
        }
        let owner = u16::from_le_bytes(bytes[8..10].try_into().ok()?);
        let owner_epoch = u64::from_le_bytes(bytes[10..18].try_into().ok()?);
        let liquidator_epoch = u64::from_le_bytes(bytes[18..26].try_into().ok()?);
        let mut unknown_instruments = 0;
        let mut records = [None; MAX_BATCH_RECORDS];
        for (destination, record) in records.iter_mut().zip(bytes[header..].chunks_exact(record_bytes)) {
            let instrument = if let Some(catalog) = catalog {
                let offset = if has_sequence { 26 } else { 18 };
                let id = u16::from_le_bytes(record[offset..offset + 2].try_into().ok()?);
                let Some(symbol) = catalog.symbol(id) else {
                    unknown_instruments += 1;
                    continue;
                };
                Some(symbol)
            } else {
                None
            };
            *destination = Some(LiquidationCommand::decode_record(owner, owner_epoch, liquidator_epoch, record, instrument, has_sequence)?);
        }
        Some(Self { owner, owner_epoch, liquidator_epoch, unknown_instruments, records, count })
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
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82,
            symbol: [2; 16], side: PositionSide::Long, qty_lots: 8,
        };
        let second = LiquidationCommand {
            mode: lightning_model::MarginKind::Isolated, user_id: 9, sequence: 10, side: PositionSide::Short, ..first };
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
        bytes[6] = 1;
        assert!(LiquidationBatch::decode(&bytes[..size]).is_none());
        bytes[6] = 5;
        bytes[size - 1] = 255;
        assert!(LiquidationBatch::decode(&bytes[..size]).is_none());
    }

    #[test]
    fn compact_batches_use_the_catalog_id_and_reject_an_unknown_id() {
        use crate::catalog::InstrumentCatalog;
        use lightning_transport::wire::persist_event::pack_str;
        let catalog = InstrumentCatalog::from_entries([(40_000, "ETH_USDT"), (65_535, "BTC_USDT")]).unwrap();
        let command = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82,
            symbol: pack_str("BTC_USDT"), side: PositionSide::Long, qty_lots: 8,
        };
        let commands = [command; 128];
        let mut bytes = [0; MAX_BATCH_BYTES];
        let size = encode_batch_using(&commands, &mut bytes, Some(&catalog)).unwrap().bytes;
        assert_eq!(size, 3_742);
        assert_eq!(bytes[6], 7);
        assert_eq!(batch_capacity_using(size, true), 128);
        assert_eq!(batch_capacity_using(size - 1, true), 127);
        assert_eq!(&bytes[48..50], &65_535u16.to_le_bytes());
        assert_eq!(LiquidationBatch::decode_using(&bytes[..size], Some(&catalog)).unwrap()
            .commands().collect::<Vec<_>>(), [LiquidationCommand { sequence: 0, ..command }; 128]);
        assert!(LiquidationBatch::decode(&bytes[..size]).is_none());
        bytes[48..50].copy_from_slice(&7u16.to_le_bytes());
        let batch = LiquidationBatch::decode_using(&bytes[..size], Some(&catalog)).unwrap();
        assert_eq!(batch.unknown_instruments, 1);
        assert_eq!(batch.commands().count(), 127);

        let size = encode_batch(&commands, &mut bytes).unwrap();
        assert_eq!(size, 6_558);
        assert_eq!(LiquidationBatch::decode_using(&bytes[..size], Some(&catalog)).unwrap()
            .commands().collect::<Vec<_>>(), commands);
    }

    #[test]
    fn trading_version_is_checked_once_per_compact_batch() {
        let mut sender = InstrumentCatalog::from_entries([(65_535, "BTC_USDT")]).unwrap();
        let mut receiver = InstrumentCatalog::from_entries([(65_535, "BTC_USDT")]).unwrap();
        let command = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 0, owner_epoch: 2, liquidator_epoch: 4, sequence: 9,
            user_id: 7, trading_account_no: 1, account_version: 82,
            symbol: lightning_transport::wire::persist_event::pack_str("BTC_USDT"),
            side: PositionSide::Long, qty_lots: 8,
        };
        let mut wire = [0; MAX_BATCH_BYTES];
        let commands = [command; 128];
        sender.trading_version = Some(42);
        let n = encode_batch_using(&commands, &mut wire, Some(&sender)).unwrap().bytes;
        assert_eq!(n, 38 + 29 * 128);
        assert_eq!(batch_capacity_for(n, Some(&sender)), 128);
        assert_eq!(batch_capacity_for(n - 1, Some(&sender)), 127);
        assert!(LiquidationBatch::decode_using(&wire[..n], Some(&receiver)).is_none());
        receiver.trading_version = Some(41);
        assert!(LiquidationBatch::decode_using(&wire[..n], Some(&receiver)).is_none());
        receiver.trading_version = Some(42);
        let decoded = LiquidationBatch::decode_using(&wire[..n], Some(&receiver)).unwrap();
        assert_eq!(decoded.commands().count(), 128);
        assert!(decoded.commands().all(|cmd| cmd == LiquidationCommand { sequence: 0, ..command }));
        sender.trading_version = None;
        let n = encode_batch_using(&commands, &mut wire, Some(&sender)).unwrap().bytes;
        assert!(LiquidationBatch::decode_using(&wire[..n], Some(&receiver)).is_none());
        let n = encode_batch(&commands, &mut wire).unwrap();
        assert!(LiquidationBatch::decode_using(&wire[..n], Some(&receiver)).is_none());
    }

    #[test]
    fn compact_batch_keeps_known_instruments_around_an_unknown_record() {
        use lightning_transport::wire::persist_event::pack_str;
        let btc_only = InstrumentCatalog::from_entries([(101, "BTC_USDT")]).unwrap();
        let full = InstrumentCatalog::from_entries([(101, "BTC_USDT"), (203, "ETH_USDT")]).unwrap();
        let first = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82, symbol: pack_str("BTC_USDT"),
            side: PositionSide::Long, qty_lots: 8,
        };
        let second = LiquidationCommand { symbol: pack_str("ETH_USDT"), ..first };
        let last = LiquidationCommand { sequence: 10, user_id: 9, ..first };
        let mut bytes = [0; MAX_BATCH_BYTES];
        for (sender, encoded_records, unknown_received) in [(&full, 3, 1), (&btc_only, 2, 0)] {
            let encoded = encode_batch_using(&[first, second, last], &mut bytes, Some(sender)).unwrap();
            assert_eq!(encoded.records, encoded_records);
            let batch = LiquidationBatch::decode_using(&bytes[..encoded.bytes], Some(&btc_only)).unwrap();
            assert_eq!(batch.unknown_instruments, unknown_received);
            assert_eq!(batch.commands().collect::<Vec<_>>(),
                [first, last].map(|cmd| LiquidationCommand { sequence: 0, ..cmd }));
        }
        assert_eq!(encode_batch_using(&[second], &mut bytes, Some(&btc_only)).unwrap().bytes, 0);
    }

    #[test]
    fn compact_v6_receivers_decode_the_source_sequence() {
        use lightning_transport::wire::persist_event::pack_str;
        let catalog = InstrumentCatalog::from_entries([(101, "BTC_USDT")]).unwrap();
        let command = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82, symbol: pack_str("BTC_USDT"),
            side: PositionSide::Long, qty_lots: 8,
        };
        let mut legacy = [0; 67];
        legacy[..8].copy_from_slice(&[18, 0, 5, 0, 81, 0, 6, 0]);
        legacy[8..26].copy_from_slice(&command.encode()[8..26]);
        legacy[26..30].copy_from_slice(&[37, 0, 1, 0]);
        legacy[30..56].copy_from_slice(&command.encode()[26..52]);
        legacy[56..58].copy_from_slice(&101u16.to_le_bytes());
        legacy[58..].copy_from_slice(&command.encode()[68..]);
        let batch = LiquidationBatch::decode_using(&legacy, Some(&catalog)).unwrap();
        assert_eq!(batch.commands().collect::<Vec<_>>(), [command]);
        legacy[30..38].fill(0);
        assert!(LiquidationBatch::decode_using(&legacy, Some(&catalog)).is_none());
    }

    #[test]
    fn liquidation_batches_accept_64_and_128_records() {
        let first = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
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
        let cmd = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross, owner: 1, owner_epoch: 55, liquidator_epoch: 6, sequence: 9,
            user_id: 7, trading_account_no: 0, account_version: 82, symbol: [2;16],
            side: PositionSide::Long, qty_lots: 8 };
        let bytes = cmd.encode();
        assert_eq!(LiquidationCommand::decode(&bytes), Some(cmd));
        for i in 0..bytes.len() { assert!(LiquidationCommand::decode(&bytes[..i]).is_none()); }
        let mut bad = bytes;
        bad[6] = 1;
        assert!(LiquidationCommand::decode(&bad).is_none());
        bad = bytes;
        for code in [0, 1, 6, 7, 255] {
            *bad.last_mut().unwrap() = code;
            assert!(LiquidationCommand::decode(&bad).is_none());
        }
        *bad.last_mut().unwrap() = 44;
        assert!(LiquidationCommand::decode(&bad).is_none());
    }

    #[test]
    fn owner_rechecks_risk_and_never_increases_the_proposed_quantity() {
        use crate::{MarginMode, Position, wire::AccountFrame};
        let mut frame = AccountFrame { owner: 1, owner_epoch: 55, sequence: 9, user_id: 7,
            trading_account_no: 0, account_version: 82, cash_atoms: 5, used_margin_atoms: None, positions: vec![
            Position { symbol: [2;16], mode: MarginMode::Cross, side: PositionSide::Long,
                qty_lots: 8, entry_ticks: 100, cost_atoms: None, initial_margin_atoms: None, notional_scale: 1_000_000, mark_ticks: Some(99),
                maintenance_atoms: 3, liquidation_remainder: None, bankruptcy_ticks: None }
        ]};
        let cmd = LiquidationCommand::new(&frame, &frame.positions[0], 6);
        assert_eq!(cmd.rechecked_lots(&frame, 6), Some(8));
        assert_eq!(cmd.rechecked_lots(&frame, 7), None);
        let iso = LiquidationCommand { mode: lightning_model::MarginKind::Isolated, ..cmd };
        assert_eq!(iso.rechecked_lots(&frame, 6), None);
        frame.positions.push(Position { mode: MarginMode::Isolated { collateral_atoms: 100 }, ..frame.positions[0] });
        frame.cash_atoms += 100;
        assert_eq!(iso.rechecked_lots(&frame, 6), None);
        assert_eq!(cmd.rechecked_lots(&frame, 6), Some(8));
        frame.positions.pop();
        frame.cash_atoms -= 100;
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
