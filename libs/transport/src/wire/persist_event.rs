//! `PersistEvent` — the wire format the desk-server publishes to its
//! "persist" Aeron stream and the redis-writer (and later pg-writer)
//! subscribes to.
//!
//! Hot path on desk-server only updates in-memory cache + WS pushes +
//! publishes one of these events. Persistence consumers run in their own
//! processes (independent restart / crash isolation) and translate events
//! into Redis HASH updates and batched PG writes.
//!
//! Wire format: fixed 152 bytes (16-byte header incl. publisher_id + seq,
//! 136-byte payload union).
//! POD/Copy struct, sent via Aeron as raw bytes — same pattern as
//! `OrderUpdateMsg` / `TradeNotification`.
//!
//! Encoding helpers do unaligned reads with `std::ptr::read_unaligned` to
//! satisfy clippy + miri on architectures that care.

use std::mem::size_of;

/// Event kind discriminator.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistKind {
    // 1 (order upsert), 2 (order delete) and 5 (order fill update) are
    // retired: reserved, never reused. Writers count them as unknown.
    /// Account row absolute (user_id, asset) → balance, frozen.
    AccountSet = 3,
    /// Retired: replaced by `TradeInsertV2` (17). The OMS still sends it
    /// until it publishes kind 17; writers count it as an unknown kind.
    TradeInsert = 4,
    /// Append-only matching output event for audit/replay scaffolding.
    MatchingEvent = 6,
    /// Swap position row absolute (user_id, symbol) — open / size change /
    /// flip. Idempotent UPSERT semantics at the consumer (S1).
    PositionUpsert = 7,
    /// Swap position fully closed: DELETE the row. "No row" is the
    /// canonical flat state (qty 0 rows are forbidden by schema 022).
    PositionDelete = 8,
    /// Margin-account state absolute (per user). Volatile derived values
    /// (uPnL, maintenance margin) are intentionally NOT carried — they
    /// are recomputed from the mark price after hydrate.
    RiskAccountSet = 9,
    /// Insurance-fund balance absolute (the single global row).
    InsuranceFundSet = 10,
    /// One funding-period settlement for a symbol. pg-writer applies the
    /// WHOLE settlement (account deltas from the positions table, residue
    /// → fund, history row, schedule advance) inside its flush
    /// transaction — single-frame atomicity, exactly-once via the seq
    /// floor (S3.3).
    FundingSettled = 11,
    /// Retired: replaced by `FillInsert` (18). The OMS still sends it
    /// until it publishes kind 18; writers count it as an unknown kind.
    TradeSidePnl = 12,
    InsuranceFundDelta = 13,
    /// A wallet <-> trading-account transfer took effect in the OMS.
    /// pg-writer marks the `transfers` row Done (only from Pending), credits
    /// the wallet for a to-funding transfer, and applies the embedded
    /// margin-account snapshot, all in one transaction.
    TransferApplied = 14,
    /// Full order row in model codes and atoms (`OrderUpsertV2Payload`):
    /// the first frame of every order that got an id, including one the
    /// engine rejected (`status = rejected`). Never dropped.
    OrderUpsertV2 = 15,
    /// Fill / status / reason change of a known order (`OrderFillV2Payload`).
    /// Never dropped.
    OrderFillV2 = 16,
    /// One trade keyed by `(symbol, trade_id)` (`TradeInsertV2Payload`).
    /// Never dropped.
    TradeInsertV2 = 17,
    /// One side of one trade (`FillInsertPayload`). Never dropped.
    FillInsert = 18,
}

impl PersistKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            3 => Some(Self::AccountSet),
            4 => Some(Self::TradeInsert),
            6 => Some(Self::MatchingEvent),
            7 => Some(Self::PositionUpsert),
            8 => Some(Self::PositionDelete),
            9 => Some(Self::RiskAccountSet),
            10 => Some(Self::InsuranceFundSet),
            11 => Some(Self::FundingSettled),
            12 => Some(Self::TradeSidePnl),
            13 => Some(Self::InsuranceFundDelta),
            14 => Some(Self::TransferApplied),
            15 => Some(Self::OrderUpsertV2),
            16 => Some(Self::OrderFillV2),
            17 => Some(Self::TradeInsertV2),
            18 => Some(Self::FillInsert),
            _ => None,
        }
    }

    /// Kinds the producer must never drop: it spins until the persist
    /// queue has room instead of counting a drop.
    pub fn is_lossless(self) -> bool {
        matches!(
            self,
            Self::TransferApplied
                | Self::OrderUpsertV2
                | Self::OrderFillV2
                | Self::TradeInsertV2
                | Self::FillInsert
        )
    }
}

/// One order row, every enum a `lightning_model` code (0 = none only where
/// noted), every amount in atoms. 120 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct OrderUpsertV2Payload {
    pub id: i64,
    pub user_id: i64,
    pub symbol: [u8; 16], // null-padded
    pub trading_account_no: u16,
    pub side: u8,
    pub order_type: u8,
    pub time_in_force: u8,
    pub flags: u8,
    pub source: u8,
    pub status: u8,
    /// `OrderReason` code; 0 = none.
    pub reason: u8,
    pub client_order_id_len: u8,
    pub _pad: [u8; 6],
    /// 0 = none (a market order sent without a cap).
    pub price_atoms: i64,
    pub quantity_atoms: i64,
    pub filled_atoms: i64,
    /// 0 = none.
    pub parent_order_id: i64,
    /// First `client_order_id_len` bytes are the id.
    pub client_order_id: [u8; 32],
    pub created_at_ms: i64,
}

/// Fill / status / reason of a known order. 24 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct OrderFillV2Payload {
    pub id: i64,
    pub filled_atoms: i64,
    pub status: u8,
    /// `OrderReason` code; 0 = none.
    pub reason: u8,
    pub _pad: [u8; 6],
}

/// One trade: the engine's per-symbol `trade_sequence` is `trade_id`.
/// `taker_side` is a `lightning_model::Side` code. 72 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TradeInsertV2Payload {
    pub symbol: [u8; 16], // null-padded
    pub trade_id: u64,
    pub buy_order_id: i64,
    pub sell_order_id: i64,
    pub price_atoms: i64,
    pub quantity_atoms: i64,
    pub taker_side: u8,
    pub _pad: [u8; 7],
    pub ts_ms: i64,
}

/// One side of one trade. `side` is a `lightning_model::Side` code,
/// `liquidity` a `lightning_model::Liquidity` code. 88 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct FillInsertPayload {
    pub symbol: [u8; 16], // null-padded
    pub trade_id: u64,
    pub order_id: i64,
    pub user_id: i64,
    pub trading_account_no: u16,
    pub side: u8,
    pub liquidity: u8,
    pub _pad: [u8; 4],
    pub price_atoms: i64,
    pub quantity_atoms: i64,
    /// Signed; negative = rebate.
    pub fee_atoms: i64,
    pub realized_pnl_atoms: i64,
    pub ts_ms: i64,
}

static_assertions::const_assert_eq!(size_of::<OrderUpsertV2Payload>(), 120);
static_assertions::const_assert_eq!(size_of::<OrderFillV2Payload>(), 24);
static_assertions::const_assert_eq!(size_of::<TradeInsertV2Payload>(), 72);
static_assertions::const_assert_eq!(size_of::<FillInsertPayload>(), 88);

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct AccountSetPayload {
    pub user_id: i64,
    pub asset: [u8; 16], // null-padded
    pub balance: f64,
    pub frozen: f64,
    pub balance_atoms: i64,
    pub frozen_atoms: i64,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TradeInsertPayload {
    pub buy_order_id: i64,
    pub sell_order_id: i64,
    pub symbol: [u8; 16], // null-padded
    pub price: f64,
    pub qty: f64,
    pub ts_ms: i64,
}

/// One side of one fill: the realized PnL and the trading fee that side
/// was charged (atoms; negative = rebate). `fee_atoms` was appended after
/// the original 32 bytes; the payload area is zero-filled, so older frames
/// read it as 0. 40 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TradeSidePnlPayload {
    pub buy_order_id: i64,
    pub sell_order_id: i64,
    pub order_id: i64,
    pub realized_pnl_atoms: i64,
    pub fee_atoms: i64,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct MatchingEventPayload {
    pub sequence: u64,
    pub response_stream_id: i32,
    pub event_kind: u8, // lightning_model::MatchingEventKind code
    pub _pad: [u8; 3],
    pub order_id: i64,
    pub client_order_id: i64,
    pub participant_id: i64,
    pub counterparty_order_id: i64,
    pub symbol: [u8; 16], // null-padded
    pub price_ticks: i64,
    pub quantity_lots: i64,
    pub remaining_lots: i64,
    pub ts_ns: u64,
}

/// Absolute swap-position state. Money in ATOMS (schema-022 convention),
/// prices in ticks, quantities in lots. `trading_account_no` took two of
/// the former six padding bytes, so older frames read it as 0; writers
/// ignore it for now. 64 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct PositionUpsertPayload {
    pub user_id: i64,
    pub symbol: [u8; 16], // null-padded
    pub side: u8,         // 0 = long, 1 = short
    pub leverage: u8,
    pub trading_account_no: u16,
    pub _pad: [u8; 4],
    pub qty_lots: i64,
    pub entry_price_ticks: i64,
    pub used_margin_atoms: i64,
    /// Cumulative open cost (atoms) — the PnL-bearing state (S2.4).
    pub cost_atoms: i64,
}

/// Position fully closed → DELETE (user_id, symbol). `trading_account_no`
/// was appended after the original 24 bytes; the frame's payload area is
/// zero-filled, so older frames read it as 0. Writers ignore it for now.
/// 32 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct PositionDeletePayload {
    pub user_id: i64,
    pub symbol: [u8; 16], // null-padded
    pub trading_account_no: u16,
    pub _pad: [u8; 6],
}

/// Absolute margin-account state. equity may be NEGATIVE (transient
/// bankruptcy); reservations may not (schema CHECKs enforce it again at
/// the PG boundary). The first 40 bytes are the original layout;
/// `cash_atoms` (equity without uPnL) and `version` were appended.
/// `version == 0` marks a legacy frame: pg-writer applies it
/// unconditionally and stores `cash_atoms` as NULL. 56 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct RiskAccountSetPayload {
    pub user_id: i64,
    pub equity_atoms: i64,
    pub used_margin_atoms: i64,
    pub order_margin_atoms: i64,
    pub status: u8, // RiskStatus discriminant, see risk::types
    pub _pad: u8,
    pub trading_account_no: u16,
    pub _pad2: [u8; 4],
    pub cash_atoms: i64,
    pub version: u64,
}

/// A transfer the OMS applied to a trading account, with that account's
/// state after the transfer. `direction` is a
/// `lightning_model::TransferDirection` code. 88 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TransferAppliedPayload {
    pub transfer_id: i64,
    pub user_id: i64,
    pub amount_atoms: i64,
    pub direction: u8,
    pub _pad: u8,
    pub trading_account_no: u16,
    pub _pad2: [u8; 4],
    pub account: RiskAccountSetPayload,
}

/// Absolute insurance-fund balance (single global row, id pinned 1). 8 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct InsuranceFundSetPayload {
    pub balance_atoms: i64,
}

/// One funding settlement (S3.3). The desk's in-memory apply and
/// pg-writer's durable apply both derive every account delta from this
/// frame + the position set at this frame's sequence point, through the
/// SAME funding::compute_settlement function. 48 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct FundingSettledPayload {
    pub symbol: [u8; 16], // null-padded
    pub rate_e9: i64,
    pub mark_price_ticks: i64,
    pub notional_scale: i64,
    pub settled_at_ms: i64,
    /// Next period boundary, decided by the desk (schedule owner);
    /// pg-writer just writes it into funding_state.
    pub next_settlement_at_ms: i64,
}

/// Largest payload size. Anything new must fit here or the union grows.
pub const MAX_PAYLOAD: usize = 136;

const _: () = {
    // Compile-time check that every payload fits in the union.
    assert!(size_of::<AccountSetPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<TradeInsertPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<TradeSidePnlPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<TradeSidePnlPayload>() == 40);
    assert!(size_of::<MatchingEventPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<PositionUpsertPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<PositionDeletePayload>() <= MAX_PAYLOAD);
    assert!(size_of::<PositionUpsertPayload>() == 64);
    assert!(size_of::<PositionDeletePayload>() == 32);
    assert!(size_of::<RiskAccountSetPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<RiskAccountSetPayload>() == 56);
    assert!(size_of::<TransferAppliedPayload>() == 88);
    assert!(size_of::<InsuranceFundSetPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<FundingSettledPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<OrderUpsertV2Payload>() <= MAX_PAYLOAD);
    assert!(size_of::<OrderFillV2Payload>() <= MAX_PAYLOAD);
    assert!(size_of::<TradeInsertV2Payload>() <= MAX_PAYLOAD);
    assert!(size_of::<FillInsertPayload>() <= MAX_PAYLOAD);
};

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct PersistFrame {
    pub kind: u8,
    pub _pad: u8,
    /// Identifies the publishing process (desk_id). Together with `seq`
    /// forms the consumer-checkpoint key: writers persist "applied up to
    /// (publisher_id, seq)" and skip duplicates on replay/restart.
    pub publisher_id: u16,
    pub _pad2: [u8; 4],
    /// Per-publisher monotonically increasing sequence, assigned by the
    /// single drain thread right before the Aeron publish. 0 = unsequenced
    /// (legacy producers/tests); such frames bypass checkpoint dedup.
    pub seq: u64,
    pub payload: [u8; MAX_PAYLOAD],
}

pub const FRAME_SIZE: usize = size_of::<PersistFrame>();

const _: () = {
    assert!(FRAME_SIZE == 16 + MAX_PAYLOAD);
};

impl PersistFrame {
    pub fn zero() -> Self {
        Self {
            kind: 0,
            _pad: 0,
            publisher_id: 0,
            _pad2: [0; 4],
            seq: 0,
            payload: [0; MAX_PAYLOAD],
        }
    }

    pub fn account_set(p: AccountSetPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::AccountSet as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<AccountSetPayload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn trade_insert(p: TradeInsertPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::TradeInsert as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<TradeInsertPayload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn matching_event(p: MatchingEventPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::MatchingEvent as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<MatchingEventPayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn trade_side_pnl(p: TradeSidePnlPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::TradeSidePnl as u8;
        f.payload[..8].copy_from_slice(&p.buy_order_id.to_le_bytes());
        f.payload[8..16].copy_from_slice(&p.sell_order_id.to_le_bytes());
        f.payload[16..24].copy_from_slice(&p.order_id.to_le_bytes());
        f.payload[24..32].copy_from_slice(&p.realized_pnl_atoms.to_le_bytes());
        f.payload[32..40].copy_from_slice(&p.fee_atoms.to_le_bytes());
        f
    }

    pub fn as_trade_side_pnl(&self) -> Option<TradeSidePnlPayload> {
        if self.kind() != Some(PersistKind::TradeSidePnl) {
            return None;
        }
        Some(TradeSidePnlPayload {
            buy_order_id: i64::from_le_bytes(self.payload[..8].try_into().ok()?),
            sell_order_id: i64::from_le_bytes(self.payload[8..16].try_into().ok()?),
            order_id: i64::from_le_bytes(self.payload[16..24].try_into().ok()?),
            realized_pnl_atoms: i64::from_le_bytes(self.payload[24..32].try_into().ok()?),
            fee_atoms: i64::from_le_bytes(self.payload[32..40].try_into().ok()?),
        })
    }

    pub fn position_upsert(p: PositionUpsertPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::PositionUpsert as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<PositionUpsertPayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn position_delete(p: PositionDeletePayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::PositionDelete as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<PositionDeletePayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn risk_account_set(p: RiskAccountSetPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::RiskAccountSet as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<RiskAccountSetPayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn transfer_applied(p: TransferAppliedPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::TransferApplied as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<TransferAppliedPayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn insurance_fund_set(p: InsuranceFundSetPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::InsuranceFundSet as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<InsuranceFundSetPayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    /// Cast the frame as a flat byte slice for an Aeron `publish`.
    pub fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self as *const _ as *const u8, FRAME_SIZE) }
    }

    /// Parse an incoming Aeron payload into a frame, validating length.
    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        if data.len() < FRAME_SIZE {
            return None;
        }
        let frame = unsafe { std::ptr::read_unaligned(data.as_ptr() as *const PersistFrame) };
        Some(frame)
    }

    pub fn kind(&self) -> Option<PersistKind> {
        PersistKind::from_u8(self.kind)
    }

    pub fn order_upsert_v2(p: OrderUpsertV2Payload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::OrderUpsertV2 as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<OrderUpsertV2Payload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn order_fill_v2(p: OrderFillV2Payload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::OrderFillV2 as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<OrderFillV2Payload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn as_order_upsert_v2(&self) -> Option<OrderUpsertV2Payload> {
        if self.kind() != Some(PersistKind::OrderUpsertV2) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const OrderUpsertV2Payload)
        })
    }

    pub fn as_order_fill_v2(&self) -> Option<OrderFillV2Payload> {
        if self.kind() != Some(PersistKind::OrderFillV2) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const OrderFillV2Payload)
        })
    }

    pub fn trade_insert_v2(p: TradeInsertV2Payload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::TradeInsertV2 as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<TradeInsertV2Payload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn fill_insert(p: FillInsertPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::FillInsert as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<FillInsertPayload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn as_trade_insert_v2(&self) -> Option<TradeInsertV2Payload> {
        if self.kind() != Some(PersistKind::TradeInsertV2) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const TradeInsertV2Payload)
        })
    }

    pub fn as_fill_insert(&self) -> Option<FillInsertPayload> {
        if self.kind() != Some(PersistKind::FillInsert) {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(self.payload.as_ptr() as *const FillInsertPayload) })
    }

    pub fn as_account_set(&self) -> Option<AccountSetPayload> {
        if self.kind() != Some(PersistKind::AccountSet) {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(self.payload.as_ptr() as *const AccountSetPayload) })
    }

    pub fn as_trade_insert(&self) -> Option<TradeInsertPayload> {
        if self.kind() != Some(PersistKind::TradeInsert) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const TradeInsertPayload)
        })
    }

    pub fn as_matching_event(&self) -> Option<MatchingEventPayload> {
        if self.kind() != Some(PersistKind::MatchingEvent) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const MatchingEventPayload)
        })
    }

    pub fn as_position_upsert(&self) -> Option<PositionUpsertPayload> {
        if self.kind() != Some(PersistKind::PositionUpsert) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const PositionUpsertPayload)
        })
    }

    pub fn as_position_delete(&self) -> Option<PositionDeletePayload> {
        if self.kind() != Some(PersistKind::PositionDelete) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const PositionDeletePayload)
        })
    }

    pub fn as_risk_account_set(&self) -> Option<RiskAccountSetPayload> {
        if self.kind() != Some(PersistKind::RiskAccountSet) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const RiskAccountSetPayload)
        })
    }

    pub fn as_transfer_applied(&self) -> Option<TransferAppliedPayload> {
        if self.kind() != Some(PersistKind::TransferApplied) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const TransferAppliedPayload)
        })
    }

    pub fn funding_settled(p: FundingSettledPayload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::FundingSettled as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<FundingSettledPayload>(),
            )
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn as_funding_settled(&self) -> Option<FundingSettledPayload> {
        if self.kind() != Some(PersistKind::FundingSettled) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const FundingSettledPayload)
        })
    }

    pub fn insurance_fund_delta(atoms: i64) -> Self {
        let mut frame = Self::zero();
        frame.kind = PersistKind::InsuranceFundDelta as u8;
        frame.payload[..8].copy_from_slice(&atoms.to_le_bytes());
        frame
    }

    pub fn as_insurance_fund_delta(&self) -> Option<i64> {
        if self.kind() != Some(PersistKind::InsuranceFundDelta) {
            return None;
        }
        Some(i64::from_le_bytes(self.payload[..8].try_into().ok()?))
    }

    pub fn as_insurance_fund_set(&self) -> Option<InsuranceFundSetPayload> {
        if self.kind() != Some(PersistKind::InsuranceFundSet) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const InsuranceFundSetPayload)
        })
    }
}

/// Pack a `&str` into a fixed-length null-padded byte array.
pub fn pack_str<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let bytes = s.as_bytes();
    let n = bytes.len().min(N);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

/// Read a null-padded fixed-length byte array back as a `&str`.
pub fn unpack_str(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// S1.2: every swap-margin frame round-trips the wire byte-exactly,
    /// the cast helpers enforce kind, and truncation never parses.
    #[test]
    fn trade_side_pnl_preserves_signed_atoms_and_side() {
        let frame = PersistFrame::trade_side_pnl(TradeSidePnlPayload {
            buy_order_id: 12,
            sell_order_id: 8,
            order_id: 8,
            realized_pnl_atoms: -500_000_000,
            fee_atoms: -25_000,
        });
        let back = PersistFrame::from_bytes(frame.as_bytes()).expect("parse");
        let decoded = back.as_trade_side_pnl().expect("trade side PnL");
        let (buy, sell, order, pnl, fee) = (
            decoded.buy_order_id, decoded.sell_order_id,
            decoded.order_id, decoded.realized_pnl_atoms, decoded.fee_atoms,
        );
        assert_eq!((buy, sell, order, pnl, fee), (12, 8, 8, -500_000_000, -25_000));
    }

    /// A frame from a publisher that predates `fee_atoms` (32-byte
    /// payload, rest of the area zero) reads as no fee.
    #[test]
    fn trade_side_pnl_without_fee_reads_zero_fee() {
        let mut bytes = [0u8; FRAME_SIZE];
        bytes[0] = PersistKind::TradeSidePnl as u8;
        bytes[16..24].copy_from_slice(&12i64.to_le_bytes());
        bytes[24..32].copy_from_slice(&8i64.to_le_bytes());
        bytes[32..40].copy_from_slice(&12i64.to_le_bytes());
        bytes[40..48].copy_from_slice(&700i64.to_le_bytes());
        let decoded = PersistFrame::from_bytes(&bytes).unwrap().as_trade_side_pnl().unwrap();
        let (order, pnl, fee) = (decoded.order_id, decoded.realized_pnl_atoms, decoded.fee_atoms);
        assert_eq!((order, pnl, fee), (12, 700, 0));
    }

    #[test]
    fn swap_margin_frames_roundtrip() {
        let pos = PositionUpsertPayload {
            user_id: 42,
            symbol: pack_str("BTC_USDT"),
            side: 1, // short
            leverage: 20,
            trading_account_no: 0,
            _pad: [0; 4],
            qty_lots: 1_000_000,
            entry_price_ticks: 5_000_000,
            used_margin_atoms: 25_000_000_000,
            cost_atoms: 250_000_000_000,
        };
        let mut f = PersistFrame::position_upsert(pos);
        f.publisher_id = 7;
        f.seq = 99;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("frame parses");
        assert_eq!(back.kind(), Some(PersistKind::PositionUpsert));
        let p = back.as_position_upsert().expect("payload casts");
        // packed struct: copy fields out before asserting (alignment).
        let (uid, side, lev, qty, entry, margin) = (
            p.user_id, p.side, p.leverage, p.qty_lots, p.entry_price_ticks, p.used_margin_atoms,
        );
        assert_eq!(
            (uid, side, lev, qty, entry, margin),
            (42, 1, 20, 1_000_000, 5_000_000, 25_000_000_000)
        );
        assert_eq!(unpack_str(&p.symbol), "BTC_USDT");
        // kind enforcement: a position frame is NOT an account frame.
        assert!(back.as_account_set().is_none());
        assert!(back.as_position_delete().is_none());
        // truncation must never parse.
        let bytes = f.as_bytes();
        assert!(PersistFrame::from_bytes(&bytes[..bytes.len() - 1]).is_none());

        let del = PositionDeletePayload {
            user_id: 42,
            symbol: pack_str("ETH_USDT"),
            trading_account_no: 0,
            _pad: [0; 6],
        };
        let f = PersistFrame::position_delete(del);
        let p = PersistFrame::from_bytes(f.as_bytes())
            .and_then(|b| b.as_position_delete())
            .expect("delete roundtrip");
        let uid = p.user_id;
        assert_eq!(uid, 42);
        assert_eq!(unpack_str(&p.symbol), "ETH_USDT");

        let acct = RiskAccountSetPayload {
            user_id: 9,
            equity_atoms: -5_000, // negative equity is representable (bankruptcy)
            used_margin_atoms: 0,
            order_margin_atoms: 123,
            status: 5, // bankruptcy discriminant
            _pad: 0,
            trading_account_no: 0,
            _pad2: [0; 4],
            cash_atoms: -4_000,
            version: 7,
        };
        let f = PersistFrame::risk_account_set(acct);
        let p = PersistFrame::from_bytes(f.as_bytes())
            .and_then(|b| b.as_risk_account_set())
            .expect("risk account roundtrip");
        let (uid, eq, om, st) = (p.user_id, p.equity_atoms, p.order_margin_atoms, p.status);
        assert_eq!((uid, eq, om, st), (9, -5_000, 123, 5));
        let (cash, ver) = (p.cash_atoms, p.version);
        assert_eq!((cash, ver), (-4_000, 7));

        let fund = InsuranceFundSetPayload {
            balance_atoms: 777_000_000,
        };
        let f = PersistFrame::insurance_fund_set(fund);
        let p = PersistFrame::from_bytes(f.as_bytes())
            .and_then(|b| b.as_insurance_fund_set())
            .expect("fund roundtrip");
        let bal = p.balance_atoms;
        assert_eq!(bal, 777_000_000);
    }

    #[test]
    fn transfer_applied_roundtrip() {
        let account = RiskAccountSetPayload {
            user_id: 9,
            equity_atoms: 1_000,
            used_margin_atoms: 0,
            order_margin_atoms: 0,
            status: 0,
            _pad: 0,
            trading_account_no: 3,
            _pad2: [0; 4],
            cash_atoms: 900,
            version: 12,
        };
        let mut f = PersistFrame::transfer_applied(TransferAppliedPayload {
            transfer_id: 77,
            user_id: 9,
            amount_atoms: 500,
            direction: 2,
            _pad: 0,
            trading_account_no: 3,
            _pad2: [0; 4],
            account,
        });
        f.publisher_id = 4;
        f.seq = 8;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::TransferApplied));
        assert_eq!(PersistKind::from_u8(14), Some(PersistKind::TransferApplied));
        let p = back.as_transfer_applied().expect("transfer applied");
        let (id, uid, amount, dir, no) =
            (p.transfer_id, p.user_id, p.amount_atoms, p.direction, p.trading_account_no);
        assert_eq!((id, uid, amount, dir, no), (77, 9, 500, 2, 3));
        let a = p.account;
        let (auid, cash, ver, ano) = (a.user_id, a.cash_atoms, a.version, a.trading_account_no);
        assert_eq!((auid, cash, ver, ano), (9, 900, 12, 3));
        assert!(back.as_risk_account_set().is_none());
    }

    /// The trading account number sits in former padding (upsert) or after
    /// the last field (delete): the frame and every older field keep their
    /// place, and a frame written before the field existed reads 0.
    #[test]
    fn position_payloads_reserve_the_trading_account_number() {
        use std::mem::{offset_of, size_of};
        assert_eq!(FRAME_SIZE, 152);
        assert_eq!(size_of::<PositionUpsertPayload>(), 64);
        assert_eq!(
            [
                offset_of!(PositionUpsertPayload, user_id),
                offset_of!(PositionUpsertPayload, symbol),
                offset_of!(PositionUpsertPayload, side),
                offset_of!(PositionUpsertPayload, leverage),
                offset_of!(PositionUpsertPayload, trading_account_no),
                offset_of!(PositionUpsertPayload, qty_lots),
                offset_of!(PositionUpsertPayload, entry_price_ticks),
                offset_of!(PositionUpsertPayload, used_margin_atoms),
                offset_of!(PositionUpsertPayload, cost_atoms),
            ],
            [0, 8, 24, 25, 26, 32, 40, 48, 56],
        );
        assert_eq!(
            [
                offset_of!(PositionDeletePayload, user_id),
                offset_of!(PositionDeletePayload, symbol),
                offset_of!(PositionDeletePayload, trading_account_no),
            ],
            [0, 8, 24],
        );

        // Old layouts, written by hand: upsert with six zero pad bytes at
        // 26, delete ending at 24. The rest of the payload is zero.
        let old_frame = |kind: PersistKind, payload: &[u8]| {
            let mut bytes = [0u8; FRAME_SIZE];
            bytes[0] = kind as u8;
            bytes[16..16 + payload.len()].copy_from_slice(payload);
            PersistFrame::from_bytes(&bytes).expect("old frame parses")
        };
        let mut upsert = [0u8; 64];
        upsert[..8].copy_from_slice(&42i64.to_le_bytes());
        upsert[8..16].copy_from_slice(b"BTC_USDT");
        upsert[24] = 1;
        upsert[25] = 20;
        upsert[32..40].copy_from_slice(&7i64.to_le_bytes());
        let p = old_frame(PersistKind::PositionUpsert, &upsert).as_position_upsert().unwrap();
        let (uid, side, lev, qty, no) = (p.user_id, p.side, p.leverage, p.qty_lots, p.trading_account_no);
        assert_eq!((uid, side, lev, qty, no), (42, 1, 20, 7, 0));

        let mut delete = [0u8; 24];
        delete[..8].copy_from_slice(&42i64.to_le_bytes());
        delete[8..16].copy_from_slice(b"ETH_USDT");
        let p = old_frame(PersistKind::PositionDelete, &delete).as_position_delete().unwrap();
        let (uid, no) = (p.user_id, p.trading_account_no);
        assert_eq!((uid, unpack_str(&p.symbol), no), (42, "ETH_USDT", 0));
    }

    #[test]
    fn frame_size_known() {
        // 16-byte header (kind + publisher_id + seq) + 136-byte payload.
        assert_eq!(FRAME_SIZE, 152);
    }

    #[test]
    fn frame_seq_header_roundtrips() {
        let mut f = PersistFrame::order_fill_v2(OrderFillV2Payload { id: 9, filled_atoms: 0, status: 6, reason: 39, _pad: [0; 6] });
        f.publisher_id = 3;
        f.seq = 0xDEAD_BEEF_CAFE;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        assert_eq!({ back.publisher_id }, 3);
        assert_eq!({ back.seq }, 0xDEAD_BEEF_CAFE);
        assert_eq!({ back.as_order_fill_v2().unwrap().id }, 9);
    }

    /// Kinds 1, 2 and 5 are retired: they decode as unknown and are never reused.
    #[test]
    fn retired_order_kinds_are_unknown() {
        for retired in [1u8, 2, 5] {
            assert_eq!(PersistKind::from_u8(retired), None, "{retired}");
        }
    }

    #[test]
    fn account_set_roundtrip() {
        let p = AccountSetPayload {
            user_id: 16,
            asset: pack_str("USDT"),
            balance: 12345.6,
            frozen: 100.0,
            balance_atoms: 1_234_560_000_000,
            frozen_atoms: 10_000_000_000,
        };
        let f = PersistFrame::account_set(p);
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        let q = back.as_account_set().expect("acct");
        assert_eq!({ q.user_id }, 16);
        assert_eq!(unpack_str(&q.asset), "USDT");
        assert!(({ q.balance } - 12345.6).abs() < 1e-9);
        assert!(({ q.frozen } - 100.0).abs() < 1e-9);
        assert_eq!({ q.balance_atoms }, 1_234_560_000_000);
        assert_eq!({ q.frozen_atoms }, 10_000_000_000);
    }

    #[test]
    fn trade_insert_roundtrip() {
        let p = TradeInsertPayload {
            buy_order_id: 100,
            sell_order_id: 101,
            symbol: pack_str("BTC_USDT"),
            price: 73000.0,
            qty: 0.001,
            ts_ms: 1_700_000_000_000,
        };
        let f = PersistFrame::trade_insert(p);
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        let q = back.as_trade_insert().expect("trade");
        assert_eq!({ q.buy_order_id }, 100);
        assert_eq!({ q.sell_order_id }, 101);
        assert_eq!(unpack_str(&q.symbol), "BTC_USDT");
    }

    #[test]
    fn matching_event_roundtrip() {
        let p = MatchingEventPayload {
            sequence: 9,
            response_stream_id: 200,
            event_kind: lightning_model::MatchingEventKind::Accepted.code(),
            _pad: [0; 3],
            order_id: 1001,
            client_order_id: 1000,
            participant_id: 77,
            counterparty_order_id: 0,
            symbol: pack_str("BTC_USDT"),
            price_ticks: 7_000_000,
            quantity_lots: 12_345,
            remaining_lots: 12_345,
            ts_ns: 1_700_000_001_000_000_000,
        };
        let f = PersistFrame::matching_event(p);
        assert_eq!(f.kind(), Some(PersistKind::MatchingEvent));
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        let q = back.as_matching_event().expect("matching event");
        assert_eq!({ q.sequence }, 9);
        assert_eq!({ q.response_stream_id }, 200);
        assert_eq!(q.event_kind, lightning_model::MatchingEventKind::Accepted.code());
        assert_eq!({ q.order_id }, 1001);
        assert_eq!(unpack_str(&q.symbol), "BTC_USDT");
        assert_eq!({ q.price_ticks }, 7_000_000);
        assert_eq!({ q.quantity_lots }, 12_345);
    }

    #[test]
    fn v2_payload_sizes() {
        use std::mem::offset_of;
        assert_eq!(size_of::<OrderUpsertV2Payload>(), 120);
        assert_eq!(size_of::<OrderFillV2Payload>(), 24);
        assert_eq!(
            [
                offset_of!(OrderUpsertV2Payload, id),
                offset_of!(OrderUpsertV2Payload, user_id),
                offset_of!(OrderUpsertV2Payload, symbol),
                offset_of!(OrderUpsertV2Payload, trading_account_no),
                offset_of!(OrderUpsertV2Payload, side),
                offset_of!(OrderUpsertV2Payload, order_type),
                offset_of!(OrderUpsertV2Payload, time_in_force),
                offset_of!(OrderUpsertV2Payload, flags),
                offset_of!(OrderUpsertV2Payload, source),
                offset_of!(OrderUpsertV2Payload, status),
                offset_of!(OrderUpsertV2Payload, reason),
                offset_of!(OrderUpsertV2Payload, client_order_id_len),
                offset_of!(OrderUpsertV2Payload, price_atoms),
                offset_of!(OrderUpsertV2Payload, quantity_atoms),
                offset_of!(OrderUpsertV2Payload, filled_atoms),
                offset_of!(OrderUpsertV2Payload, parent_order_id),
                offset_of!(OrderUpsertV2Payload, client_order_id),
                offset_of!(OrderUpsertV2Payload, created_at_ms),
            ],
            [0, 8, 16, 32, 34, 35, 36, 37, 38, 39, 40, 41, 48, 56, 64, 72, 80, 112],
        );
        assert_eq!(
            [
                offset_of!(OrderFillV2Payload, id),
                offset_of!(OrderFillV2Payload, filled_atoms),
                offset_of!(OrderFillV2Payload, status),
                offset_of!(OrderFillV2Payload, reason),
            ],
            [0, 8, 16, 17],
        );
    }

    #[test]
    fn lossless_kinds() {
        for (code, lossless) in
            [(14, true), (15, true), (16, true), (17, true), (18, true), (3, false), (6, false), (9, false), (4, false)]
        {
            let kind = PersistKind::from_u8(code).expect("known kind");
            assert_eq!(kind.is_lossless(), lossless, "kind {code}");
        }
        assert_eq!(PersistKind::from_u8(15), Some(PersistKind::OrderUpsertV2));
        assert_eq!(PersistKind::from_u8(16), Some(PersistKind::OrderFillV2));
        assert_eq!(PersistKind::from_u8(19), None);
    }

    #[test]
    fn v2_frames_roundtrip() {
        let p = OrderUpsertV2Payload {
            id: 42,
            user_id: 7,
            symbol: pack_str("BTC_USDT"),
            trading_account_no: 3,
            side: 2,
            order_type: 1,
            time_in_force: 4,
            flags: 1,
            source: 2,
            status: 3,
            reason: 0,
            client_order_id_len: 8,
            _pad: [0; 6],
            price_atoms: 7_300_050_000_000,
            quantity_atoms: 12_300_000,
            filled_atoms: 4_500_000,
            parent_order_id: 41,
            client_order_id: pack_str("mm-abc-7"),
            created_at_ms: 1_700_000_000_000,
        };
        let mut f = PersistFrame::order_upsert_v2(p);
        f.publisher_id = 5;
        f.seq = 77;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::OrderUpsertV2));
        let q = back.as_order_upsert_v2().expect("upsert v2");
        let ids = (q.id, q.user_id, q.trading_account_no, q.parent_order_id, q.created_at_ms);
        assert_eq!(ids, (42, 7, 3, 41, 1_700_000_000_000));
        let codes = (q.side, q.order_type, q.time_in_force, q.flags, q.source, q.status, q.reason);
        assert_eq!(codes, (2, 1, 4, 1, 2, 3, 0));
        let amounts = (q.price_atoms, q.quantity_atoms, q.filled_atoms);
        assert_eq!(amounts, (7_300_050_000_000, 12_300_000, 4_500_000));
        assert_eq!(unpack_str(&q.symbol), "BTC_USDT");
        assert_eq!(q.client_order_id_len, 8);
        assert_eq!(&q.client_order_id[..8], b"mm-abc-7");
        assert!(back.as_order_fill_v2().is_none());

        let fill = OrderFillV2Payload { id: 42, filled_atoms: 12_300_000, status: 5, reason: 3, _pad: [0; 6] };
        let back = PersistFrame::from_bytes(PersistFrame::order_fill_v2(fill).as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::OrderFillV2));
        let q = back.as_order_fill_v2().expect("fill v2");
        let got = (q.id, q.filled_atoms, q.status, q.reason);
        assert_eq!(got, (42, 12_300_000, 5, 3));
        assert!(back.as_order_upsert_v2().is_none());
    }

    #[test]
    fn trade_payload_sizes() {
        use std::mem::offset_of;
        assert_eq!(size_of::<TradeInsertV2Payload>(), 72);
        assert_eq!(size_of::<FillInsertPayload>(), 88);
        assert_eq!(
            [
                offset_of!(TradeInsertV2Payload, symbol),
                offset_of!(TradeInsertV2Payload, trade_id),
                offset_of!(TradeInsertV2Payload, buy_order_id),
                offset_of!(TradeInsertV2Payload, sell_order_id),
                offset_of!(TradeInsertV2Payload, price_atoms),
                offset_of!(TradeInsertV2Payload, quantity_atoms),
                offset_of!(TradeInsertV2Payload, taker_side),
                offset_of!(TradeInsertV2Payload, ts_ms),
            ],
            [0, 16, 24, 32, 40, 48, 56, 64],
        );
        assert_eq!(
            [
                offset_of!(FillInsertPayload, symbol),
                offset_of!(FillInsertPayload, trade_id),
                offset_of!(FillInsertPayload, order_id),
                offset_of!(FillInsertPayload, user_id),
                offset_of!(FillInsertPayload, trading_account_no),
                offset_of!(FillInsertPayload, side),
                offset_of!(FillInsertPayload, liquidity),
                offset_of!(FillInsertPayload, price_atoms),
                offset_of!(FillInsertPayload, quantity_atoms),
                offset_of!(FillInsertPayload, fee_atoms),
                offset_of!(FillInsertPayload, realized_pnl_atoms),
                offset_of!(FillInsertPayload, ts_ms),
            ],
            [0, 16, 24, 32, 40, 42, 43, 48, 56, 64, 72, 80],
        );
    }

    /// Kinds 17 and 18 decode, are never dropped, and round-trip every
    /// field; each cast refuses the other kind.
    #[test]
    fn trade_kinds_are_lossless() {
        assert_eq!(PersistKind::from_u8(17), Some(PersistKind::TradeInsertV2));
        assert_eq!(PersistKind::from_u8(18), Some(PersistKind::FillInsert));
        assert!(PersistKind::TradeInsertV2.is_lossless());
        assert!(PersistKind::FillInsert.is_lossless());

        let trade = TradeInsertV2Payload {
            symbol: pack_str("BTC_USDT"),
            trade_id: 9_000_000_001,
            buy_order_id: 11,
            sell_order_id: 12,
            price_atoms: 7_000_000_000_000,
            quantity_atoms: 1_000_000,
            taker_side: 2,
            _pad: [0; 7],
            ts_ms: 1_700_000_000_123,
        };
        let mut f = PersistFrame::trade_insert_v2(trade);
        f.publisher_id = 2;
        f.seq = 5;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::TradeInsertV2));
        let q = back.as_trade_insert_v2().expect("trade v2");
        let got = (q.trade_id, q.buy_order_id, q.sell_order_id, q.price_atoms, q.quantity_atoms, q.taker_side, q.ts_ms);
        assert_eq!(got, (9_000_000_001, 11, 12, 7_000_000_000_000, 1_000_000, 2, 1_700_000_000_123));
        assert_eq!(unpack_str(&q.symbol), "BTC_USDT");
        assert!(back.as_fill_insert().is_none());

        let fill = FillInsertPayload {
            symbol: pack_str("ETH_USDT"),
            trade_id: 3,
            order_id: 11,
            user_id: 7,
            trading_account_no: 2,
            side: 1,
            liquidity: 2,
            _pad: [0; 4],
            price_atoms: 350_000_000_000,
            quantity_atoms: 20_000_000,
            fee_atoms: -1_750,
            realized_pnl_atoms: -42,
            ts_ms: 1_700_000_000_456,
        };
        let back = PersistFrame::from_bytes(PersistFrame::fill_insert(fill).as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::FillInsert));
        let q = back.as_fill_insert().expect("fill");
        let ids = (q.trade_id, q.order_id, q.user_id, q.trading_account_no, q.side, q.liquidity);
        assert_eq!(ids, (3, 11, 7, 2, 1, 2));
        let amounts = (q.price_atoms, q.quantity_atoms, q.fee_atoms, q.realized_pnl_atoms, q.ts_ms);
        assert_eq!(amounts, (350_000_000_000, 20_000_000, -1_750, -42, 1_700_000_000_456));
        assert_eq!(unpack_str(&q.symbol), "ETH_USDT");
        assert!(back.as_trade_insert_v2().is_none());
    }

    #[test]
    fn rejects_short_buffer() {
        assert!(PersistFrame::from_bytes(&[0u8; 10]).is_none());
    }

    #[test]
    fn rejects_wrong_kind() {
        let mut f = PersistFrame::zero();
        f.kind = 99;
        assert!(f.kind().is_none());
        assert!(f.as_order_upsert_v2().is_none());
    }
}
