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
    // 1 (order upsert), 2 (order delete), 4 (trade insert), 5 (order fill
    // update) and 12 (trade side PnL) are retired: reserved, never reused.
    // Writers count them as unknown.
    /// Account row absolute (user_id, asset) → balance, frozen.
    AccountSet = 3,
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
    /// One trade keyed by `(instrument_id, trade_id)` (`TradeInsertV2Payload`).
    /// Never dropped.
    TradeInsertV2 = 17,
    /// One side of one trade (`FillInsertPayload`). Never dropped.
    FillInsert = 18,
    /// An OMS has held this ADL leg. The PG writer checks the account after
    /// flushing earlier ledger records, then records the leg's preparation.
    AdlPrepare = 19,
    /// `OrderFillV2` plus the order's user (`OrderFillV3Payload`): the
    /// tiered order tables are keyed by `(user_id, id)`. Never dropped.
    OrderFillV3 = 20,
    /// Aeron-only OMS projection. Never a ledger write or a checkpoint.
    LiquidatorRefresh = 21,
}

impl PersistKind {
    pub fn group(self) -> lightning_model::PersistGroup {
        use lightning_model::PersistGroup;
        match self {
            Self::OrderUpsertV2 | Self::OrderFillV2 | Self::OrderFillV3 => PersistGroup::Orders,
            Self::TradeInsertV2 | Self::FillInsert => PersistGroup::Trades,
            Self::MatchingEvent => PersistGroup::MatchingEvents,
            Self::PositionUpsert | Self::PositionDelete | Self::RiskAccountSet
            | Self::AccountSet | Self::InsuranceFundSet | Self::InsuranceFundDelta
            | Self::TransferApplied | Self::FundingSettled | Self::AdlPrepare | Self::LiquidatorRefresh => PersistGroup::Ledger,
        }
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            3 => Some(Self::AccountSet),
            6 => Some(Self::MatchingEvent),
            7 => Some(Self::PositionUpsert),
            8 => Some(Self::PositionDelete),
            9 => Some(Self::RiskAccountSet),
            10 => Some(Self::InsuranceFundSet),
            11 => Some(Self::FundingSettled),
            13 => Some(Self::InsuranceFundDelta),
            14 => Some(Self::TransferApplied),
            15 => Some(Self::OrderUpsertV2),
            16 => Some(Self::OrderFillV2),
            17 => Some(Self::TradeInsertV2),
            18 => Some(Self::FillInsert),
            19 => Some(Self::AdlPrepare),
            20 => Some(Self::OrderFillV3),
            21 => Some(Self::LiquidatorRefresh),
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
                | Self::AdlPrepare
                | Self::OrderFillV3
                | Self::LiquidatorRefresh
        )
    }
}

/// One order row, every enum a `lightning_model` code (0 = none only where
/// noted), every amount in atoms. 100 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct OrderUpsertV2Payload {
    pub id: i64,
    pub user_id: i64,
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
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

/// Fill / status / reason of a known order, with its user. 32 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct OrderFillV3Payload {
    pub id: i64,
    pub user_id: i64,
    pub filled_atoms: i64,
    pub status: u8,
    /// `OrderReason` code; 0 = none.
    pub reason: u8,
    pub _pad: [u8; 6],
}

/// One trade: the engine's per-symbol `trade_sequence` is `trade_id`.
/// `taker_side` is a `lightning_model::Side` code. The instrument is its
/// 2-byte id, not the symbol text. 51 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TradeInsertV2Payload {
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
    pub trade_id: u64,
    pub buy_order_id: i64,
    pub sell_order_id: i64,
    pub price_atoms: i64,
    pub quantity_atoms: i64,
    pub taker_side: u8,
    pub ts_ms: i64,
}

/// One side of one trade. `side` is a `lightning_model::Side` code,
/// `liquidity` a `lightning_model::Liquidity` code. The instrument is its
/// 2-byte id, not the symbol text. 70 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct FillInsertPayload {
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
    pub trade_id: u64,
    pub order_id: i64,
    pub user_id: i64,
    pub trading_account_no: u16,
    pub side: u8,
    pub liquidity: u8,
    pub price_atoms: i64,
    pub quantity_atoms: i64,
    /// Signed; negative = rebate.
    pub fee_atoms: i64,
    pub realized_pnl_atoms: i64,
    pub ts_ms: i64,
    /// Byte 70 was zero in legacy frames. Zero means unknown.
    pub margin_mode: u8,
}

static_assertions::const_assert_eq!(size_of::<OrderUpsertV2Payload>(), 100);
static_assertions::const_assert_eq!(size_of::<OrderFillV2Payload>(), 24);
static_assertions::const_assert_eq!(size_of::<OrderFillV3Payload>(), 32);
static_assertions::const_assert_eq!(size_of::<TradeInsertV2Payload>(), 51);
static_assertions::const_assert_eq!(size_of::<FillInsertPayload>(), 71);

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
pub struct MatchingEventPayload {
    pub sequence: u64,
    pub response_stream_id: i32,
    pub event_kind: u8, // lightning_model::MatchingEventKind code
    pub order_id: i64,
    pub client_order_id: i64,
    pub participant_id: i64,
    pub counterparty_order_id: i64,
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
    pub price_ticks: i64,
    pub quantity_lots: i64,
    pub remaining_lots: i64,
    pub ts_ns: u64,
}

/// Absolute swap-position state. Money in ATOMS (schema-022 convention),
/// prices in ticks, quantities in lots. The instrument is its 2-byte id,
/// not the symbol text. 79 bytes. Wire change: OMS, pg-writer and the
/// liquidator upgrade and roll back together.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct PositionUpsertPayload {
    pub user_id: i64,
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
    pub side: u8, // 0 = long, 1 = short
    pub leverage: u8,
    pub trading_account_no: u16,
    pub qty_lots: i64,
    pub entry_price_ticks: i64,
    pub used_margin_atoms: i64,
    /// Cumulative open cost (atoms) — the PnL-bearing state (S2.4).
    pub cost_atoms: i64,
    /// Inputs the liquidator needs and the database did not hold. Appended
    /// after the original 64 bytes: older frames read them as 0 (absent).
    pub maintenance_atoms: i64,
    pub bankruptcy_price_ticks: i64,
    /// Unfilled part of the last forced IOC (0/0 = none).
    pub remainder_order_id: u64,
    pub remainder_qty_lots: i64,
    pub margin_mode: u8,
}

/// Position fully closed → DELETE (user_id, instrument, margin_mode). Writers ignore
/// `trading_account_no` for now. 13 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct PositionDeletePayload {
    pub user_id: i64,
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
    pub trading_account_no: u16,
    pub margin_mode: u8,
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
/// SAME funding::compute_settlement function. 42 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct FundingSettledPayload {
    /// `symbols.instrument_id` (see `wire::instruments`).
    pub instrument_id: u16,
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

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct AdlPreparePayload {
    pub symbol: [u8; 16],
    pub user_id: i64,
    pub bankrupt_user_id: i64,
    pub ioc_order_id: u64,
    pub bankrupt_epoch: u64,
    pub owner_epoch: u64,
    pub decision_epoch: u64,
    pub account_version: u64,
    pub price_ticks: i64,
    pub qty_lots: i64,
    pub cash_atoms: i64,
    pub used_margin_atoms: i64,
    pub position_lots: i64,
    pub cost_atoms: i64,
    pub position_margin_atoms: i64,
    pub owner: u16,
    pub position_side: u8,
    /// 1 for the bankrupt leg, 0 for the counterparty.
    pub bankrupt: u8,
    pub margin_mode: u8,
    pub _pad: [u8; 3],
}

const _: () = {
    assert!(size_of::<AdlPreparePayload>() == MAX_PAYLOAD);
    // Compile-time check that every payload fits in the union.
    assert!(size_of::<AccountSetPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<MatchingEventPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<PositionUpsertPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<PositionDeletePayload>() <= MAX_PAYLOAD);
    assert!(size_of::<PositionUpsertPayload>() == 79);
    assert!(size_of::<PositionDeletePayload>() == 13);
    assert!(size_of::<RiskAccountSetPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<RiskAccountSetPayload>() == 56);
    assert!(size_of::<TransferAppliedPayload>() == 88);
    assert!(size_of::<InsuranceFundSetPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<FundingSettledPayload>() <= MAX_PAYLOAD);
    assert!(size_of::<OrderUpsertV2Payload>() <= MAX_PAYLOAD);
    assert!(size_of::<OrderFillV2Payload>() <= MAX_PAYLOAD);
    assert!(size_of::<OrderFillV3Payload>() <= MAX_PAYLOAD);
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

    /// Keep the original payload and carry its type in the reserved header byte.
    /// Older writers see an unknown kind, never an absolute balance overwrite.
    pub fn for_liquidator(mut self) -> Self {
        assert!(matches!(self.kind(), Some(PersistKind::PositionUpsert |
            PersistKind::PositionDelete | PersistKind::RiskAccountSet)));
        self._pad = self.kind;
        self.kind = PersistKind::LiquidatorRefresh as u8;
        self.seq = 0;
        self
    }

    pub fn refresh_state(mut self) -> Option<Self> {
        if self.kind() != Some(PersistKind::LiquidatorRefresh) { return None; }
        self.kind = self._pad;
        self._pad = 0;
        matches!(self.kind(), Some(PersistKind::PositionUpsert |
            PersistKind::PositionDelete | PersistKind::RiskAccountSet)).then_some(self)
    }

    /// No inner kind. Idle publishers advertise the last real sequence,
    /// including zero for a fresh OMS with no durable events yet.
    pub fn idle_watermark(publisher_id: u16, last: u64) -> Self {
        let mut frame = Self::zero();
        frame.kind = PersistKind::LiquidatorRefresh as u8;
        frame.publisher_id = publisher_id;
        frame.payload[..8].copy_from_slice(&last.to_le_bytes());
        frame
    }

    pub fn as_idle_watermark(&self) -> Option<u64> {
        (self.kind() == Some(PersistKind::LiquidatorRefresh) && self._pad == 0)
            .then(|| u64::from_le_bytes(self.payload[..8].try_into().unwrap()))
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
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<OrderUpsertV2Payload>(),
            )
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

    pub fn order_fill_v3(p: OrderFillV3Payload) -> Self {
        let mut f = Self::zero();
        f.kind = PersistKind::OrderFillV3 as u8;
        let bytes = unsafe {
            std::slice::from_raw_parts(&p as *const _ as *const u8, size_of::<OrderFillV3Payload>())
        };
        f.payload[..bytes.len()].copy_from_slice(bytes);
        f
    }

    pub fn as_order_fill_v3(&self) -> Option<OrderFillV3Payload> {
        if self.kind() != Some(PersistKind::OrderFillV3) {
            return None;
        }
        Some(unsafe {
            std::ptr::read_unaligned(self.payload.as_ptr() as *const OrderFillV3Payload)
        })
    }

    /// A status / fill change of either kind, as the V2 payload (the user of
    /// a V3 frame is read with [`Self::as_order_fill_v3`]).
    pub fn as_order_fill(&self) -> Option<OrderFillV2Payload> {
        self.as_order_fill_v2().or_else(|| {
            self.as_order_fill_v3().map(|p| OrderFillV2Payload {
                id: p.id,
                filled_atoms: p.filled_atoms,
                status: p.status,
                reason: p.reason,
                _pad: [0; 6],
            })
        })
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
            std::slice::from_raw_parts(
                &p as *const _ as *const u8,
                size_of::<TradeInsertV2Payload>(),
            )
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

    pub fn adl_prepare(payload: AdlPreparePayload) -> Self {
        let mut frame = Self::zero();
        frame.kind = PersistKind::AdlPrepare as u8;
        frame.payload = unsafe { std::mem::transmute::<AdlPreparePayload, [u8; MAX_PAYLOAD]>(payload) };
        frame
    }

    pub fn as_adl_prepare(&self) -> Option<AdlPreparePayload> {
        if self.kind() != Some(PersistKind::AdlPrepare) {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(self.payload.as_ptr() as *const AdlPreparePayload) })
    }

    pub fn insurance_fund_delta(atoms: i64) -> Self {
        let mut frame = Self::zero();
        frame.kind = PersistKind::InsuranceFundDelta as u8;
        frame.payload[..8].copy_from_slice(&atoms.to_le_bytes());
        frame
    }

    pub fn insurance_settlement(order: u64, atoms: i64) -> Self {
        let mut frame = Self::insurance_fund_delta(atoms);
        frame.payload[8..16].copy_from_slice(&order.to_le_bytes());
        frame
    }

    pub fn insurance_order(&self) -> u64 {
        u64::from_le_bytes(self.payload[8..16].try_into().unwrap())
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

    #[test]
    fn position_upsert_roundtrips_the_liquidator_inputs() {
        let pos = PositionUpsertPayload {
            margin_mode: 2,
            user_id: 5,
            instrument_id: 1,
            side: 0,
            leverage: 10,
            trading_account_no: 0,
            qty_lots: 3,
            entry_price_ticks: 100,
            used_margin_atoms: 10,
            cost_atoms: 300,
            maintenance_atoms: 7,
            bankruptcy_price_ticks: 91,
            remainder_order_id: 123_456,
            remainder_qty_lots: 2,
        };
        let back = PersistFrame::from_bytes(PersistFrame::position_upsert(pos).as_bytes()).unwrap();
        let p = back.as_position_upsert().unwrap();
        assert_eq!(p.margin_mode, 2);
        let got = (p.maintenance_atoms, p.bankruptcy_price_ticks, p.remainder_order_id, p.remainder_qty_lots);
        assert_eq!(got, (7, 91, 123_456, 2));
    }

    /// S1.2: every swap-margin frame round-trips the wire byte-exactly,
    /// the cast helpers enforce kind, and truncation never parses.
    #[test]
    fn swap_margin_frames_roundtrip() {
        let pos = PositionUpsertPayload {
            margin_mode: 1,
            user_id: 42,
            instrument_id: 1,
            side: 1, // short
            leverage: 20,
            trading_account_no: 0,
            qty_lots: 1_000_000,
            entry_price_ticks: 5_000_000,
            used_margin_atoms: 25_000_000_000,
            cost_atoms: 250_000_000_000,
            maintenance_atoms: 0,
            bankruptcy_price_ticks: 0,
            remainder_order_id: 0,
            remainder_qty_lots: 0,
        };
        let mut f = PersistFrame::position_upsert(pos);
        f.publisher_id = 7;
        f.seq = 99;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("frame parses");
        assert_eq!(back.kind(), Some(PersistKind::PositionUpsert));
        let p = back.as_position_upsert().expect("payload casts");
        // packed struct: copy fields out before asserting (alignment).
        let (uid, side, lev, qty, entry, margin) = (
            p.user_id,
            p.side,
            p.leverage,
            p.qty_lots,
            p.entry_price_ticks,
            p.used_margin_atoms,
        );
        assert_eq!(
            (uid, side, lev, qty, entry, margin),
            (42, 1, 20, 1_000_000, 5_000_000, 25_000_000_000)
        );
        assert_eq!({ p.instrument_id }, 1);
        // kind enforcement: a position frame is NOT an account frame.
        assert!(back.as_account_set().is_none());
        assert!(back.as_position_delete().is_none());
        // truncation must never parse.
        let bytes = f.as_bytes();
        assert!(PersistFrame::from_bytes(&bytes[..bytes.len() - 1]).is_none());

        let del = PositionDeletePayload {
            margin_mode: 1,
            user_id: 42,
            instrument_id: 2,
            trading_account_no: 0,
        };
        let f = PersistFrame::position_delete(del);
        let p = PersistFrame::from_bytes(f.as_bytes())
            .and_then(|b| b.as_position_delete())
            .expect("delete roundtrip");
        let uid = p.user_id;
        assert_eq!(uid, 42);
        assert_eq!({ p.instrument_id }, 2);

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
        let (id, uid, amount, dir, no) = (
            p.transfer_id,
            p.user_id,
            p.amount_atoms,
            p.direction,
            p.trading_account_no,
        );
        assert_eq!((id, uid, amount, dir, no), (77, 9, 500, 2, 3));
        let a = p.account;
        let (auid, cash, ver, ano) = (a.user_id, a.cash_atoms, a.version, a.trading_account_no);
        assert_eq!((auid, cash, ver, ano), (9, 900, 12, 3));
        assert!(back.as_risk_account_set().is_none());
    }

    /// Byte layout of the position frames: the instrument is its 2-byte id,
    /// there is no padding.
    #[test]
    fn position_payload_layout() {
        use std::mem::{offset_of, size_of};
        assert_eq!(FRAME_SIZE, 152);
        assert_eq!(size_of::<PositionUpsertPayload>(), 79);
        assert_eq!(size_of::<PositionDeletePayload>(), 13);
        assert_eq!(
            [
                offset_of!(PositionUpsertPayload, user_id),
                offset_of!(PositionUpsertPayload, instrument_id),
                offset_of!(PositionUpsertPayload, side),
                offset_of!(PositionUpsertPayload, leverage),
                offset_of!(PositionUpsertPayload, trading_account_no),
                offset_of!(PositionUpsertPayload, qty_lots),
                offset_of!(PositionUpsertPayload, entry_price_ticks),
                offset_of!(PositionUpsertPayload, used_margin_atoms),
                offset_of!(PositionUpsertPayload, cost_atoms),
                offset_of!(PositionUpsertPayload, maintenance_atoms),
                offset_of!(PositionUpsertPayload, bankruptcy_price_ticks),
                offset_of!(PositionUpsertPayload, remainder_order_id),
                offset_of!(PositionUpsertPayload, remainder_qty_lots),
            ],
            [0, 8, 10, 11, 12, 14, 22, 30, 38, 46, 54, 62, 70],
        );
        assert_eq!(
            [
                offset_of!(PositionDeletePayload, user_id),
                offset_of!(PositionDeletePayload, instrument_id),
                offset_of!(PositionDeletePayload, trading_account_no),
            ],
            [0, 8, 10],
        );
    }

    #[test]
    fn frame_size_known() {
        // 16-byte header (kind + publisher_id + seq) + 136-byte payload.
        assert_eq!(FRAME_SIZE, 152);
    }

    #[test]
    fn frame_seq_header_roundtrips() {
        let mut f = PersistFrame::order_fill_v2(OrderFillV2Payload {
            id: 9,
            filled_atoms: 0,
            status: 6,
            reason: 39,
            _pad: [0; 6],
        });
        f.publisher_id = 3;
        f.seq = 0xDEAD_BEEF_CAFE;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        assert_eq!({ back.publisher_id }, 3);
        assert_eq!({ back.seq }, 0xDEAD_BEEF_CAFE);
        assert_eq!({ back.as_order_fill_v2().unwrap().id }, 9);
    }

    /// Kinds 1, 2, 4, 5 and 12 are retired: they decode as unknown and are
    /// never reused.
    #[test]
    fn retired_kinds_are_unknown() {
        for retired in [1u8, 2, 4, 5, 12] {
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
    fn matching_event_roundtrip() {
        let p = MatchingEventPayload {
            sequence: 9,
            response_stream_id: 200,
            event_kind: lightning_model::MatchingEventKind::Accepted.code(),
            order_id: 1001,
            client_order_id: 1000,
            participant_id: 77,
            counterparty_order_id: 0,
            instrument_id: 1,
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
        assert_eq!(
            q.event_kind,
            lightning_model::MatchingEventKind::Accepted.code()
        );
        assert_eq!({ q.order_id }, 1001);
        assert_eq!({ q.instrument_id }, 1);
        assert_eq!({ q.price_ticks }, 7_000_000);
        assert_eq!({ q.quantity_lots }, 12_345);
    }

    #[test]
    fn v2_payload_sizes() {
        use std::mem::offset_of;
        assert_eq!(size_of::<OrderUpsertV2Payload>(), 100);
        assert_eq!(size_of::<OrderFillV2Payload>(), 24);
        assert_eq!(
            [
                offset_of!(OrderUpsertV2Payload, id),
                offset_of!(OrderUpsertV2Payload, user_id),
                offset_of!(OrderUpsertV2Payload, instrument_id),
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
            [
                0, 8, 16, 18, 20, 21, 22, 23, 24, 25, 26, 27, 28, 36, 44, 52, 60, 92
            ],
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

    /// The Redpanda channel routes by group: a status frame of either
    /// version goes with its order's topic.
    #[test]
    fn both_order_fill_versions_belong_to_the_orders_group() {
        use lightning_model::PersistGroup;
        assert_eq!(PersistKind::OrderFillV2.group(), PersistGroup::Orders);
        assert_eq!(PersistKind::OrderFillV3.group(), PersistGroup::Orders);
    }

    #[test]
    fn order_fill_v3_carries_the_user_and_is_32_bytes() {
        use std::mem::offset_of;
        assert_eq!(size_of::<OrderFillV3Payload>(), 32);
        assert_eq!(
            [
                offset_of!(OrderFillV3Payload, id),
                offset_of!(OrderFillV3Payload, user_id),
                offset_of!(OrderFillV3Payload, filled_atoms),
                offset_of!(OrderFillV3Payload, status),
                offset_of!(OrderFillV3Payload, reason),
            ],
            [0, 8, 16, 24, 25],
        );
        let frame = PersistFrame::order_fill_v3(OrderFillV3Payload {
            id: 9,
            user_id: 77,
            filled_atoms: 5,
            status: 4,
            reason: 3,
            _pad: [0; 6],
        });
        let back = PersistFrame::from_bytes(frame.as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::OrderFillV3));
        let p = back.as_order_fill_v3().expect("v3");
        assert_eq!(
            ({ p.id }, { p.user_id }, { p.filled_atoms }, p.status, p.reason),
            (9, 77, 5, 4, 3)
        );
        // A V3 frame is not a V2 frame and vice versa.
        assert!(back.as_order_fill_v2().is_none());
        let v2 = PersistFrame::order_fill_v2(OrderFillV2Payload {
            id: 9,
            filled_atoms: 0,
            status: 6,
            reason: 0,
            _pad: [0; 6],
        });
        assert!(v2.as_order_fill_v3().is_none());
    }

    #[test]
    fn lossless_kinds() {
        for (code, lossless) in [
            (14, true),
            (15, true),
            (16, true),
            (17, true),
            (18, true),
            (19, true),
            (3, false),
            (6, false),
            (9, false),
            (13, false),
        ] {
            let kind = PersistKind::from_u8(code).expect("known kind");
            assert_eq!(kind.is_lossless(), lossless, "kind {code}");
        }
        assert_eq!(PersistKind::from_u8(15), Some(PersistKind::OrderUpsertV2));
        assert_eq!(PersistKind::from_u8(16), Some(PersistKind::OrderFillV2));
        assert_eq!(PersistKind::from_u8(20), Some(PersistKind::OrderFillV3));
        assert!(PersistKind::OrderFillV3.is_lossless());
        assert_eq!(PersistKind::from_u8(21), Some(PersistKind::LiquidatorRefresh));
        assert!(PersistKind::LiquidatorRefresh.is_lossless());
        assert_eq!(PersistKind::from_u8(22), None);
    }

    #[test]
    fn v2_frames_roundtrip() {
        let p = OrderUpsertV2Payload {
            id: 42,
            user_id: 7,
            instrument_id: 1,
            trading_account_no: 3,
            side: 2,
            order_type: 1,
            time_in_force: 4,
            flags: 1,
            source: 2,
            status: 3,
            reason: 0,
            client_order_id_len: 8,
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
        let ids = (
            q.id,
            q.user_id,
            q.trading_account_no,
            q.parent_order_id,
            q.created_at_ms,
        );
        assert_eq!(ids, (42, 7, 3, 41, 1_700_000_000_000));
        let codes = (
            q.side,
            q.order_type,
            q.time_in_force,
            q.flags,
            q.source,
            q.status,
            q.reason,
        );
        assert_eq!(codes, (2, 1, 4, 1, 2, 3, 0));
        let amounts = (q.price_atoms, q.quantity_atoms, q.filled_atoms);
        assert_eq!(amounts, (7_300_050_000_000, 12_300_000, 4_500_000));
        assert_eq!({ q.instrument_id }, 1);
        assert_eq!(q.client_order_id_len, 8);
        assert_eq!(&q.client_order_id[..8], b"mm-abc-7");
        assert!(back.as_order_fill_v2().is_none());

        let fill = OrderFillV2Payload {
            id: 42,
            filled_atoms: 12_300_000,
            status: 5,
            reason: 3,
            _pad: [0; 6],
        };
        let back =
            PersistFrame::from_bytes(PersistFrame::order_fill_v2(fill).as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::OrderFillV2));
        let q = back.as_order_fill_v2().expect("fill v2");
        let got = (q.id, q.filled_atoms, q.status, q.reason);
        assert_eq!(got, (42, 12_300_000, 5, 3));
        assert!(back.as_order_upsert_v2().is_none());
    }

    #[test]
    fn trade_payload_sizes() {
        use std::mem::offset_of;
        assert_eq!(size_of::<TradeInsertV2Payload>(), 51);
        assert_eq!(size_of::<FillInsertPayload>(), 71);
        assert_eq!(size_of::<MatchingEventPayload>(), 79);
        assert_eq!(size_of::<FundingSettledPayload>(), 42);
        assert_eq!(
            [
                offset_of!(TradeInsertV2Payload, instrument_id),
                offset_of!(TradeInsertV2Payload, trade_id),
                offset_of!(TradeInsertV2Payload, buy_order_id),
                offset_of!(TradeInsertV2Payload, sell_order_id),
                offset_of!(TradeInsertV2Payload, price_atoms),
                offset_of!(TradeInsertV2Payload, quantity_atoms),
                offset_of!(TradeInsertV2Payload, taker_side),
                offset_of!(TradeInsertV2Payload, ts_ms),
            ],
            [0, 2, 10, 18, 26, 34, 42, 43],
        );
        assert_eq!(
            [
                offset_of!(FillInsertPayload, instrument_id),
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
            [0, 2, 10, 18, 26, 28, 29, 30, 38, 46, 54, 62],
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
            instrument_id: 1,
            trade_id: 9_000_000_001,
            buy_order_id: 11,
            sell_order_id: 12,
            price_atoms: 7_000_000_000_000,
            quantity_atoms: 1_000_000,
            taker_side: 2,
            ts_ms: 1_700_000_000_123,
        };
        let mut f = PersistFrame::trade_insert_v2(trade);
        f.publisher_id = 2;
        f.seq = 5;
        let back = PersistFrame::from_bytes(f.as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::TradeInsertV2));
        let q = back.as_trade_insert_v2().expect("trade v2");
        let got = (
            q.trade_id,
            q.buy_order_id,
            q.sell_order_id,
            q.price_atoms,
            q.quantity_atoms,
            q.taker_side,
            q.ts_ms,
        );
        assert_eq!(
            got,
            (
                9_000_000_001,
                11,
                12,
                7_000_000_000_000,
                1_000_000,
                2,
                1_700_000_000_123
            )
        );
        assert_eq!({ q.instrument_id }, 1);
        assert!(back.as_fill_insert().is_none());

        let fill = FillInsertPayload {
            margin_mode: 2,
            instrument_id: 2,
            trade_id: 3,
            order_id: 11,
            user_id: 7,
            trading_account_no: 2,
            side: 1,
            liquidity: 2,
            price_atoms: 350_000_000_000,
            quantity_atoms: 20_000_000,
            fee_atoms: -1_750,
            realized_pnl_atoms: -42,
            ts_ms: 1_700_000_000_456,
        };
        let back =
            PersistFrame::from_bytes(PersistFrame::fill_insert(fill).as_bytes()).expect("parse");
        assert_eq!(back.kind(), Some(PersistKind::FillInsert));
        let q = back.as_fill_insert().expect("fill");
        assert_eq!(q.margin_mode, 2);
        assert_eq!(std::mem::offset_of!(FillInsertPayload, margin_mode), 70);
        let ids = (
            q.trade_id,
            q.order_id,
            q.user_id,
            q.trading_account_no,
            q.side,
            q.liquidity,
        );
        assert_eq!(ids, (3, 11, 7, 2, 1, 2));
        let amounts = (
            q.price_atoms,
            q.quantity_atoms,
            q.fee_atoms,
            q.realized_pnl_atoms,
            q.ts_ms,
        );
        assert_eq!(
            amounts,
            (350_000_000_000, 20_000_000, -1_750, -42, 1_700_000_000_456)
        );
        assert_eq!({ q.instrument_id }, 2);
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

#[test]
fn publisher_checkpoints_are_independent_across_topics() {
    use PersistKind::*;
    assert_eq!(FundingSettled.group(), PositionUpsert.group());
    assert_eq!(RiskAccountSet.group(), AdlPrepare.group());
    assert_eq!(OrderUpsertV2.group(), OrderFillV2.group());
    assert_ne!(OrderFillV2.group().publisher(1), TradeInsertV2.group().publisher(1));
    assert_eq!(TransferApplied.group().publisher(1), 1);
}
