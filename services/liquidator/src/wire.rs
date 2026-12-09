//! SBE little-endian account snapshot. One message contains the complete
//! account so evaluation cannot mix a cash update with an older position.
use super::{MarginMode, Position, PositionSide};

pub const STATE_STREAM: i32 = 90_000;
pub const MARK_STREAM: i32 = 90_002;
pub const MARK_FRAME_BYTES: usize = 50;

const HEADER: usize = 8;
const ACCOUNT_BLOCK: u16 = 44;
const POSITION_BLOCK: u16 = 98;
const TEMPLATE: u16 = 1;
const SCHEMA: u16 = 81;
const VERSION: u16 = 3;
const ADL_VERSION: u16 = 4;
const ADL_ACCOUNT_BLOCK: u16 = ACCOUNT_BLOCK + 8;
const ADL_POSITION_BLOCK: u16 = POSITION_BLOCK + 8;
pub(crate) const MAX_ACCOUNT_FRAME_BYTES: usize = HEADER + ADL_ACCOUNT_BLOCK as usize + 4
    + u16::MAX as usize * ADL_POSITION_BLOCK as usize;

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidAccountFrame;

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
    pub fn encode(&self) -> Result<Vec<u8>, InvalidAccountFrame> {
        self.encode_with_adl_inputs(false)
    }

    pub fn encode_with_adl_inputs(&self, adl: bool) -> Result<Vec<u8>, InvalidAccountFrame> {
        let count = u16::try_from(self.positions.len()).map_err(|_| InvalidAccountFrame)?;
        let (account_block, position_block, version) = if adl {
            (ADL_ACCOUNT_BLOCK, ADL_POSITION_BLOCK, ADL_VERSION)
        } else {
            (ACCOUNT_BLOCK, POSITION_BLOCK, VERSION)
        };
        let mut bytes = Vec::with_capacity(HEADER + usize::from(account_block) + 4
            + self.positions.len() * usize::from(position_block));
        for word in [account_block, TEMPLATE, SCHEMA, version, self.owner] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend(self.owner_epoch.to_le_bytes());
        bytes.extend(self.sequence.to_le_bytes());
        bytes.extend(self.user_id.to_le_bytes());
        bytes.extend(self.trading_account_no.to_le_bytes());
        bytes.extend(self.account_version.to_le_bytes());
        bytes.extend(self.cash_atoms.to_le_bytes());
        if adl { bytes.extend(self.used_margin_atoms.unwrap_or(-1).to_le_bytes()); }
        bytes.extend(position_block.to_le_bytes());
        bytes.extend(count.to_le_bytes());
        for p in &self.positions {
            let (mode, collateral) = match p.mode {
                MarginMode::Cross => (0, 0),
                MarginMode::Isolated { collateral_atoms } => (1, collateral_atoms),
                MarginMode::Portfolio => (2, 0),
            };
            bytes.extend(p.symbol);
            for value in [p.qty_lots, p.entry_ticks, p.notional_scale, p.mark_ticks.unwrap_or(0),
                p.maintenance_atoms, collateral] {
                bytes.extend(value.to_le_bytes());
            }
            bytes.push(p.side.to_u8());
            bytes.push(mode);
            let (order_id, qty_lots) = p.liquidation_remainder
                .map_or((0, 0), |r| (r.order_id, r.qty_lots));
            bytes.extend(order_id.to_le_bytes());
            bytes.extend(qty_lots.to_le_bytes());
            bytes.extend(p.cost_atoms.unwrap_or(-1).to_le_bytes());
            bytes.extend(p.initial_margin_atoms.unwrap_or(-1).to_le_bytes());
            if adl { bytes.extend(p.bankruptcy_ticks.unwrap_or(0).to_le_bytes()); }
        }
        Ok(bytes)
    }

    pub fn decode(mut input: &[u8]) -> Result<Self, InvalidAccountFrame> {
        fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N], InvalidAccountFrame> {
            let (next, rest) = input.split_at_checked(N).ok_or(InvalidAccountFrame)?;
            *input = rest;
            Ok(next.try_into().expect("fixed length"))
        }
        let account_block = u16::from_le_bytes(take(&mut input)?);
        for expected in [TEMPLATE, SCHEMA] {
            if u16::from_le_bytes(take(&mut input)?) != expected {
                return Err(InvalidAccountFrame);
            }
        }
        let version = u16::from_le_bytes(take(&mut input)?);
        let expected_block = match version {
            1 => 66,
            2 => 82,
            VERSION => POSITION_BLOCK,
            ADL_VERSION => ADL_POSITION_BLOCK,
            _ => return Err(InvalidAccountFrame),
        };
        let adl = version == ADL_VERSION;
        if account_block != if adl { ADL_ACCOUNT_BLOCK } else { ACCOUNT_BLOCK } {
            return Err(InvalidAccountFrame);
        }
        let owner = u16::from_le_bytes(take(&mut input)?);
        let owner_epoch = u64::from_le_bytes(take(&mut input)?);
        let sequence = u64::from_le_bytes(take(&mut input)?);
        let user_id = i64::from_le_bytes(take(&mut input)?);
        let trading_account_no = u16::from_le_bytes(take(&mut input)?);
        let account_version = u64::from_le_bytes(take(&mut input)?);
        let cash_atoms = i64::from_le_bytes(take(&mut input)?);
        let used_margin_atoms = if adl {
            let used = i64::from_le_bytes(take(&mut input)?);
            if used < -1 { return Err(InvalidAccountFrame); }
            (used >= 0).then_some(used)
        } else { None };
        let block = u16::from_le_bytes(take(&mut input)?);
        let count = u16::from_le_bytes(take(&mut input)?);
        if block != expected_block || input.len() != usize::from(block) * usize::from(count)
            || owner_epoch == 0 || sequence == 0 || user_id <= 0 {
            return Err(InvalidAccountFrame);
        }
        let mut positions = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let symbol = take(&mut input)?;
            let qty_lots = i64::from_le_bytes(take(&mut input)?);
            let entry_ticks = i64::from_le_bytes(take(&mut input)?);
            let notional_scale = i64::from_le_bytes(take(&mut input)?);
            let mark = i64::from_le_bytes(take(&mut input)?);
            let maintenance_atoms = i64::from_le_bytes(take(&mut input)?);
            let collateral_atoms = i64::from_le_bytes(take(&mut input)?);
            let side = PositionSide::from_u8(take::<1>(&mut input)?[0]).ok_or(InvalidAccountFrame)?;
            let mode = match take::<1>(&mut input)?[0] {
                0 if collateral_atoms == 0 => MarginMode::Cross,
                1 if collateral_atoms >= 0 => MarginMode::Isolated { collateral_atoms },
                2 if collateral_atoms == 0 => MarginMode::Portfolio,
                _ => return Err(InvalidAccountFrame),
            };
            if qty_lots <= 0 || entry_ticks <= 0 || notional_scale <= 0 || maintenance_atoms < 0 {
                return Err(InvalidAccountFrame);
            }
            let liquidation_remainder = if version == 1 {
                None
            } else {
                let order_id = u64::from_le_bytes(take(&mut input)?);
                let remaining = i64::from_le_bytes(take(&mut input)?);
                match (order_id, remaining) {
                    (0, 0) => None,
                    (1.., 1..) if remaining <= qty_lots => Some(lightning_domain::risk::LiquidationRemainder {
                        order_id, qty_lots: remaining,
                    }),
                    _ => return Err(InvalidAccountFrame),
                }
            };
            let (cost_atoms, initial_margin_atoms) = if version >= 3 {
                let cost = i64::from_le_bytes(take(&mut input)?);
                let margin = i64::from_le_bytes(take(&mut input)?);
                if cost < -1 || margin < -1 { return Err(InvalidAccountFrame); }
                ((cost >= 0).then_some(cost), (margin >= 0).then_some(margin))
            } else {
                (None, None)
            };
            let bankruptcy_ticks = if adl {
                let price = i64::from_le_bytes(take(&mut input)?);
                if price < 0 { return Err(InvalidAccountFrame); }
                (price > 0).then_some(price)
            } else { None };
            positions.push(Position { symbol, qty_lots, entry_ticks, cost_atoms, initial_margin_atoms, notional_scale,
                mark_ticks: (mark > 0).then_some(mark), maintenance_atoms, side, mode,
                liquidation_remainder, bankruptcy_ticks });
        }
        Ok(Self { owner, owner_epoch, sequence, user_id, trading_account_no, account_version, cash_atoms,
            used_margin_atoms, positions })
    }
}
/// End of a full enumeration. The marker itself consumes sequence `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sweep {
    pub owner: u16,
    pub epoch: u64,
    pub first: u64,
    pub end: u64,
}

impl Sweep {
    pub fn encode(self) -> [u8; 34] {
        let mut bytes = [0; 34];
        bytes[..8].copy_from_slice(&[26, 0, 3, 0, 81, 0, 1, 0]);
        bytes[8..10].copy_from_slice(&self.owner.to_le_bytes());
        bytes[10..18].copy_from_slice(&self.epoch.to_le_bytes());
        bytes[18..26].copy_from_slice(&self.first.to_le_bytes());
        bytes[26..34].copy_from_slice(&self.end.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 34 || bytes[..8] != [26, 0, 3, 0, 81, 0, 1, 0] {
            return None;
        }
        let sweep = Self {
            owner: u16::from_le_bytes(bytes[8..10].try_into().ok()?),
            epoch: u64::from_le_bytes(bytes[10..18].try_into().ok()?),
            first: u64::from_le_bytes(bytes[18..26].try_into().ok()?),
            end: u64::from_le_bytes(bytes[26..34].try_into().ok()?),
        };
        (sweep.epoch > 0 && sweep.first > 0 && sweep.end >= sweep.first).then_some(sweep)
    }
}

/// Absolute quote validity from an OMS owner, sequenced independently of account snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkFrame {
    pub owner: u16,
    pub epoch: u64,
    pub sequence: u64,
    pub symbol: [u8; 16],
    pub price_ticks: Option<i64>,
}

impl MarkFrame {
    pub fn encode(self) -> [u8; MARK_FRAME_BYTES] {
        let mut bytes = [0; MARK_FRAME_BYTES];
        bytes[..8].copy_from_slice(&[42, 0, 4, 0, 81, 0, 1, 0]);
        bytes[8..10].copy_from_slice(&self.owner.to_le_bytes());
        bytes[10..18].copy_from_slice(&self.epoch.to_le_bytes());
        bytes[18..26].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[26..42].copy_from_slice(&self.symbol);
        bytes[42..50].copy_from_slice(&self.price_ticks.unwrap_or(0).to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != MARK_FRAME_BYTES || bytes[..8] != [42, 0, 4, 0, 81, 0, 1, 0] {
            return None;
        }
        let price = i64::from_le_bytes(bytes[42..50].try_into().ok()?);
        let frame = Self {
            owner: u16::from_le_bytes(bytes[8..10].try_into().ok()?),
            epoch: u64::from_le_bytes(bytes[10..18].try_into().ok()?),
            sequence: u64::from_le_bytes(bytes[18..26].try_into().ok()?),
            symbol: bytes[26..42].try_into().ok()?,
            price_ticks: (price > 0).then_some(price),
        };
        (frame.epoch > 0 && frame.sequence > 0 && price >= 0 && (frame.symbol[0] != 0 || (frame.symbol == [0; 16] && price == 0)))
            .then_some(frame)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mark_frame_roundtrips_price_and_unavailable_state() {
        let mut frame = MarkFrame {
            owner: 1, epoch: 9, sequence: 30, symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
            price_ticks: Some(10_500),
        };
        assert_eq!(MarkFrame::decode(&frame.encode()), Some(frame));
        frame.price_ticks = None;
        assert_eq!(MarkFrame::decode(&frame.encode()), Some(frame));
        frame.sequence = 0;
        assert_eq!(MarkFrame::decode(&frame.encode()), None);
        frame.sequence = 31;
        frame.price_ticks = Some(-1);
        assert_eq!(MarkFrame::decode(&frame.encode()), None);
    }

    #[test]
    fn account_frame_preserves_owner_scope_and_rejects_truncation() {
        let frame = AccountFrame {
            owner: 2, owner_epoch: 5, sequence: 99, user_id: 12, trading_account_no: 3, account_version: 77, cash_atoms: 22,
            used_margin_atoms: Some(12),
            positions: vec![Position { symbol: [4; 16], mode: MarginMode::Isolated { collateral_atoms: 12 },
                side: PositionSide::Short, qty_lots: 3, entry_ticks: 220, cost_atoms: Some(132), initial_margin_atoms: Some(12), notional_scale: 5,
                mark_ticks: None, maintenance_atoms: 2, bankruptcy_ticks: Some(240),
                liquidation_remainder: Some(lightning_domain::risk::LiquidationRemainder { order_id: 32, qty_lots: 2 }) }],
        };
        let v4 = AccountFrame::decode(&frame.encode_with_adl_inputs(true).unwrap()).unwrap();
        assert_eq!(v4.used_margin_atoms, Some(12));
        assert_eq!(v4.positions[0].bankruptcy_ticks, Some(240));
        let bytes = frame.encode().unwrap();
        let decoded = AccountFrame::decode(&bytes).unwrap();
        assert_eq!(decoded.used_margin_atoms, None);
        assert_eq!(decoded.positions[0].bankruptcy_ticks, None);
        assert_eq!(decoded.positions[0].liquidation_remainder, Some(lightning_domain::risk::LiquidationRemainder { order_id: 32, qty_lots: 2 }));
        assert_eq!(decoded.encode().unwrap(), bytes);
        let mut v2 = bytes[..bytes.len() - 16].to_vec();
        v2[6..8].copy_from_slice(&2u16.to_le_bytes());
        v2[52..54].copy_from_slice(&82u16.to_le_bytes());
        let v2_frame = AccountFrame::decode(&v2).unwrap();
        assert_eq!(v2_frame.positions[0].cost_atoms, None);
        assert_eq!(v2_frame.positions[0].liquidation_remainder, decoded.positions[0].liquidation_remainder);
        let mut old = v2[..v2.len() - 16].to_vec();
        old[6..8].copy_from_slice(&1u16.to_le_bytes());
        old[52..54].copy_from_slice(&66u16.to_le_bytes());
        assert_eq!(AccountFrame::decode(&old).unwrap().positions[0].liquidation_remainder, None);
        for cut in 0..bytes.len() {
            assert!(AccountFrame::decode(&bytes[..cut]).is_err());
        }
        let mut invalid = bytes.clone();
        invalid[bytes.len() - 32..bytes.len() - 24].fill(0);
        assert!(AccountFrame::decode(&invalid).is_err());
    }
}
