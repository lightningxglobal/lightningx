use super::*;

// Status encoding matches `DbOrderStatus` (0-indexed) which is what
// desk-server actually publishes on the wire — see
// crate::order_state::DbOrderStatus. Earlier drafts of this module
// used a 1-indexed mapping which silently coerced everything to PENDING.
pub(crate) const STATUS_NAMES: [&str; 5] = ["PENDING", "TRADING", "COMPLETED", "CANCELED", "REJECTED"];

/// PENDING and TRADING: the order is live in the engine. Every other
/// status is terminal, and a terminal row never changes again.
pub(crate) fn is_open_status(status: &str) -> bool {
    matches!(status, "PENDING" | "TRADING")
}

pub(crate) fn status_str(code: u8) -> Option<&'static str> {
    if (code as usize) < STATUS_NAMES.len() {
        Some(STATUS_NAMES[code as usize])
    } else {
        None
    }
}

pub(crate) fn side_str(code: u8) -> &'static str {
    if code == 0 { "buy" } else { "sell" }
}

pub(crate) fn from_unix_ms(ms: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(ms).single()
}

/// Boundary f64 → atoms. None on non-finite/out-of-range input; callers
/// skip the frame and bump `amount_atoms_invalid`.
pub(crate) fn to_atoms(value: f64) -> Option<i64> {
    AmountAtoms::from_f64_round(value).ok().map(|a| a.atoms())
}

/// Decoded upsert row, ready for batch SQL.
pub(crate) struct UpsertRow {
    pub(crate) id: i64,
    pub(crate) user_id: i64,
    pub(crate) symbol: String,
    pub(crate) side: &'static str,
    pub(crate) order_type: String,
    pub(crate) price: Option<f64>,
    pub(crate) quantity: f64,
    pub(crate) filled: f64,
    /// Fixed-point twins, derived once at row construction (the persist
    /// payload still carries f64 — carrying ticks/lots natively is part of
    /// the P2 wire upgrade). Authoritative columns in PG.
    pub(crate) price_atoms: Option<i64>,
    pub(crate) quantity_atoms: i64,
    pub(crate) filled_atoms: i64,
    pub(crate) status: &'static str,
    pub(crate) freeze_price_atoms: i64,
    pub(crate) client_order_id: Option<String>,
    pub(crate) created_at: DateTime<Utc>,
}

pub(crate) struct FillRow {
    pub(crate) id: i64,
    pub(crate) filled: f64,
    pub(crate) filled_atoms: i64,
    pub(crate) status: &'static str,
}

pub(crate) struct AccountRow {
    pub(crate) user_id: i64,
    pub(crate) asset: String,
    pub(crate) balance_atoms: i64,
    pub(crate) frozen_atoms: i64,
}

pub(crate) struct TradeRow {
    pub(crate) buy_order_id: i64,
    pub(crate) sell_order_id: i64,
    pub(crate) symbol: String,
    pub(crate) price: f64,
    pub(crate) qty: f64,
    pub(crate) price_atoms: i64,
    pub(crate) qty_atoms: i64,
    pub(crate) created_at: DateTime<Utc>,
}

pub(crate) struct MatchingEventRow {
    pub(crate) sequence: i64,
    pub(crate) response_stream_id: i32,
    pub(crate) event_kind: i16,
    pub(crate) order_id: i64,
    pub(crate) client_order_id: i64,
    pub(crate) participant_id: i64,
    pub(crate) counterparty_order_id: i64,
    pub(crate) symbol: String,
    pub(crate) price_ticks: i64,
    pub(crate) quantity_lots: i64,
    pub(crate) remaining_lots: i64,
    pub(crate) ts_ns: i64,
}

/// Reason a frame was rejected by `push`, for diagnostics. Counters are
/// printed by the pg-writer stats log so we can see whether the persist
/// stream is carrying malformed frames or just unknown kinds.
#[derive(Debug, Default, Clone, Copy)]
pub struct SkipCounts {
    pub unknown_kind: u64,
    pub upsert_bad_status: u64,
    pub upsert_bad_timestamp: u64,
    pub upsert_empty_string: u64,
    pub fill_bad_status: u64,
    pub account_empty_asset: u64,
    pub trade_empty_symbol: u64,
    pub trade_bad_timestamp: u64,
    pub matching_empty_symbol: u64,
    pub matching_bad_timestamp: u64,
    pub payload_decode_failed: u64,
    /// f64 → atoms conversion failed (non-finite or beyond i64 atoms range).
    pub amount_atoms_invalid: u64,
    /// `AccountSet` and `InsuranceFundSet` frames, which are no longer applied.
    pub refused_absolute: u64,
}

impl std::ops::Add for SkipCounts {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self {
            unknown_kind: self.unknown_kind + other.unknown_kind,
            upsert_bad_status: self.upsert_bad_status + other.upsert_bad_status,
            upsert_bad_timestamp: self.upsert_bad_timestamp + other.upsert_bad_timestamp,
            upsert_empty_string: self.upsert_empty_string + other.upsert_empty_string,
            fill_bad_status: self.fill_bad_status + other.fill_bad_status,
            account_empty_asset: self.account_empty_asset + other.account_empty_asset,
            trade_empty_symbol: self.trade_empty_symbol + other.trade_empty_symbol,
            trade_bad_timestamp: self.trade_bad_timestamp + other.trade_bad_timestamp,
            matching_empty_symbol: self.matching_empty_symbol + other.matching_empty_symbol,
            matching_bad_timestamp: self.matching_bad_timestamp + other.matching_bad_timestamp,
            payload_decode_failed: self.payload_decode_failed + other.payload_decode_failed,
            amount_atoms_invalid: self.amount_atoms_invalid + other.amount_atoms_invalid,
            refused_absolute: self.refused_absolute + other.refused_absolute,
        }
    }
}

impl SkipCounts {
    pub fn total(&self) -> u64 {
        self.unknown_kind
            + self.upsert_bad_status
            + self.upsert_bad_timestamp
            + self.upsert_empty_string
            + self.fill_bad_status
            + self.account_empty_asset
            + self.trade_empty_symbol
            + self.trade_bad_timestamp
            + self.matching_empty_symbol
            + self.matching_bad_timestamp
            + self.payload_decode_failed
            + self.amount_atoms_invalid
            + self.refused_absolute
    }
}

/// One swap-position operation. Upsert and Delete share a queue so that
/// "open then close within one batch" keeps its order after the
/// keep-last-by-key dedup (the survivor IS the final state).
#[derive(Clone, Debug)]
pub(crate) enum PositionOp {
    Upsert {
        user_id: i64,
        symbol: String,
        side: &'static str,
        qty_lots: i64,
        entry_price_ticks: i64,
        leverage: i16,
        used_margin_atoms: i64,
        cost_atoms: i64,
    },
    Delete {
        user_id: i64,
        symbol: String,
    },
}

impl PositionOp {
    pub(crate) fn key(&self) -> (i64, &str) {
        match self {
            PositionOp::Upsert { user_id, symbol, .. }
            | PositionOp::Delete { user_id, symbol } => (*user_id, symbol.as_str()),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RiskAccountRow {
    pub(crate) user_id: i64,
    pub(crate) equity_atoms: i64,
    pub(crate) used_margin_atoms: i64,
    pub(crate) order_margin_atoms: i64,
    pub(crate) status: &'static str,
    /// None for a legacy (version 0) frame.
    pub(crate) cash_atoms: Option<i64>,
    pub(crate) version: u64,
}

/// A `TransferApplied` frame's transfer. The flush reads user, asset,
/// direction and amount back from the `transfers` row it moves out of
/// Pending. `account` is written only if this frame moved the row.
#[derive(Clone, Debug)]
pub(crate) struct TransferAppliedRow {
    pub(crate) transfer_id: i64,
    pub(crate) account: RiskAccountRow,
    /// `risk_accounts.len()` when the frame was pushed: its place in frame
    /// order among the plain account snapshots.
    pub(crate) at: usize,
}
