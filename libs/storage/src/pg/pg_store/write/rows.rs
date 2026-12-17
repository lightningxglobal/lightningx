use super::*;

/// Terminal statuses (filled, canceled, rejected) as stored codes.
pub(crate) fn is_terminal_code(status: i16) -> bool {
    u8::try_from(status)
        .ok()
        .and_then(OrderStatus::from_code)
        .is_some_and(OrderStatus::is_terminal)
}

pub(crate) fn from_unix_ms(ms: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(ms).single()
}

/// Decoded `OrderUpsertV2` row, ready for batch SQL. Enum columns are
/// model codes.
pub(crate) struct UpsertRow {
    pub(crate) id: i64,
    pub(crate) user_id: i64,
    pub(crate) trading_account_no: i16,
    pub(crate) instrument_id: i32,
    pub(crate) side: i16,
    pub(crate) order_type: i16,
    pub(crate) time_in_force: i16,
    pub(crate) flags: i16,
    pub(crate) source: i16,
    pub(crate) price_atoms: Option<i64>,
    pub(crate) quantity_atoms: i64,
    pub(crate) filled_atoms: i64,
    pub(crate) parent_order_id: Option<i64>,
    pub(crate) status: i16,
    pub(crate) reason: Option<i16>,
    pub(crate) client_order_id: Option<String>,
    pub(crate) created_at: DateTime<Utc>,
}

/// Decoded `OrderFillV2` change.
pub(crate) struct FillRow {
    pub(crate) id: i64,
    /// Known for `OrderFillV3` frames only.
    pub(crate) user_id: Option<i64>,
    pub(crate) filled_atoms: i64,
    pub(crate) status: i16,
    pub(crate) reason: Option<i16>,
}

pub(crate) struct AccountRow {
    pub(crate) user_id: i64,
    pub(crate) asset: String,
    pub(crate) balance_atoms: i64,
    pub(crate) frozen_atoms: i64,
}

/// Decoded `TradeInsertV2` row. `taker_side` is a model code.
pub(crate) struct TradeRow {
    pub(crate) instrument_id: i32,
    pub(crate) trade_id: i64,
    pub(crate) buy_order_id: i64,
    pub(crate) sell_order_id: i64,
    pub(crate) taker_side: i16,
    pub(crate) price_atoms: i64,
    pub(crate) quantity_atoms: i64,
    pub(crate) created_at: DateTime<Utc>,
}

/// Decoded `FillInsert` row: one side of one trade. `side` and
/// `liquidity` are model codes.
pub(crate) struct TradeFillRow {
    pub(crate) margin_mode: u8,
    pub(crate) instrument_id: i32,
    pub(crate) trade_id: i64,
    pub(crate) liquidity: i16,
    pub(crate) order_id: i64,
    pub(crate) user_id: i64,
    pub(crate) trading_account_no: i16,
    pub(crate) side: i16,
    pub(crate) price_atoms: i64,
    pub(crate) quantity_atoms: i64,
    pub(crate) fee_atoms: i64,
    pub(crate) realized_pnl_atoms: i64,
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
    pub(crate) instrument_id: i32,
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
    /// Order upsert with an unknown status / side / type / tif / source
    /// code (or a trading account number beyond the column); skipped.
    pub upsert_bad_code: u64,
    /// Canceled / rejected state without a reason; stored with NULL reason.
    pub terminal_without_reason: u64,
    /// Client order id that `ClientOrderId::parse` refuses; stored NULL.
    pub upsert_bad_client_order_id: u64,
    pub upsert_bad_timestamp: u64,
    pub upsert_empty_string: u64,
    pub fill_bad_status: u64,
    pub account_empty_asset: u64,
    /// Trade or fill frame naming an instrument the id table does not know.
    pub trade_empty_symbol: u64,
    pub trade_bad_timestamp: u64,
    /// Trade or fill frame with trade id 0 or beyond `i64`, an unknown
    /// side / liquidity code, or a trading account number beyond the column.
    pub trade_bad_code: u64,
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
            upsert_bad_code: self.upsert_bad_code + other.upsert_bad_code,
            terminal_without_reason: self.terminal_without_reason + other.terminal_without_reason,
            upsert_bad_client_order_id: self.upsert_bad_client_order_id
                + other.upsert_bad_client_order_id,
            upsert_bad_timestamp: self.upsert_bad_timestamp + other.upsert_bad_timestamp,
            upsert_empty_string: self.upsert_empty_string + other.upsert_empty_string,
            fill_bad_status: self.fill_bad_status + other.fill_bad_status,
            account_empty_asset: self.account_empty_asset + other.account_empty_asset,
            trade_empty_symbol: self.trade_empty_symbol + other.trade_empty_symbol,
            trade_bad_timestamp: self.trade_bad_timestamp + other.trade_bad_timestamp,
            trade_bad_code: self.trade_bad_code + other.trade_bad_code,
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
            + self.upsert_bad_code
            + self.upsert_bad_timestamp
            + self.upsert_empty_string
            + self.fill_bad_status
            + self.account_empty_asset
            + self.trade_empty_symbol
            + self.trade_bad_timestamp
            + self.trade_bad_code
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
        instrument_id: i32,
        margin_mode: u8,
        side: &'static str,
        qty_lots: i64,
        entry_price_ticks: i64,
        leverage: i16,
        used_margin_atoms: i64,
        cost_atoms: i64,
        maintenance_atoms: i64,
        bankruptcy_price_ticks: i64,
        remainder_order_id: i64,
        remainder_qty_lots: i64,
    },
    Delete {
        user_id: i64,
        instrument_id: i32,
        margin_mode: u8,
    },
}

impl PositionOp {
    pub(crate) fn key(&self) -> anyhow::Result<(i64, i32, u8)> {
        let (uid, instrument, code) = match *self {
            Self::Upsert { user_id, instrument_id, margin_mode, .. }
            | Self::Delete { user_id, instrument_id, margin_mode } => (user_id, instrument_id, margin_mode),
        };
        anyhow::ensure!(lightning_model::MarginKind::from_code(code).is_some(), "invalid position margin mode {code}");
        Ok((uid, instrument, code))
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
