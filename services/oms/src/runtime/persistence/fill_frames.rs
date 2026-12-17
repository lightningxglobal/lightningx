//! The trade and fill persist frames the OMS publishes (`TradeInsertV2`,
//! `FillInsert`), keyed by the engine's per-symbol trade id.

use super::*;
use lightning_domain::money::AmountAtoms;
use lightning_model::Liquidity;
use lightning_transport::wire::persist_event::{FillInsertPayload, TradeInsertV2Payload};

/// Price / quantity in atoms. A value with no atom form (NaN, infinite,
/// out of range) becomes 0, which pg-writer refuses and counts; it is
/// counted here too, so the loss shows on the OMS side.
fn atoms(value: f64) -> i64 {
    AmountAtoms::from_f64_round(value)
        .map(|a| a.atoms())
        .unwrap_or_else(|_| {
            count_unconvertible_amount(value);
            0
        })
}

/// Fill / trade amounts that had no atom form.
fn unconvertible_amounts() -> &'static lightning_infra::metrics::Counter {
    static COUNTER: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    COUNTER.get_or_init(|| {
        lightning_infra::metrics::counter("oms_fill_amount_conversion_errors_total")
    })
}

fn count_unconvertible_amount(value: f64) {
    let errors = unconvertible_amounts();
    errors.inc();
    let n = errors.get();
    if n == 1 || n % 10_000 == 0 {
        tracing::error!(
            value,
            n,
            "fill or trade amount has no atom form: published as 0"
        );
    }
}

/// One side of one trade: `fee_atoms` is what that side was charged
/// (negative = rebate), `realized_pnl_atoms` what its settlement realized.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_payload(
    mode: lightning_model::MarginKind,
    symbol: [u8; 16],
    trade_id: u64,
    order_id: i64,
    user_id: i64,
    side: Side,
    liquidity: Liquidity,
    price: f64,
    qty: f64,
    fee_atoms: i64,
    realized_pnl_atoms: i64,
    ts_ms: i64,
) -> FillInsertPayload {
    FillInsertPayload {
        margin_mode: mode as u8,
        instrument_id: lightning_transport::wire::instruments::id_of(&symbol),
        trade_id,
        order_id,
        user_id,
        trading_account_no: 0,
        side: side.code(),
        liquidity: liquidity.code(),
        price_atoms: atoms(price),
        quantity_atoms: atoms(qty),
        fee_atoms,
        realized_pnl_atoms,
        ts_ms,
    }
}

/// The trade row of one engine trade (`e.sequence` is its trade id,
/// `e.side` the taker's side). Built only from the trade itself, so the
/// taker's and the maker's owners publish the same row; only `ts_ms` is
/// each publisher's own (no common trade time reaches both), and pg-writer
/// keeps the first row per key and judges collisions without it.
pub(crate) fn trade_payload(e: &SettleTradeEntry, ts_ms: i64) -> TradeInsertV2Payload {
    let (buy_order_id, sell_order_id) = match e.side {
        Side::Buy => (e.taker_id, e.maker_id),
        Side::Sell => (e.maker_id, e.taker_id),
    };
    TradeInsertV2Payload {
        instrument_id: lightning_transport::wire::instruments::id_of(&e.symbol),
        trade_id: e.sequence,
        buy_order_id,
        sell_order_id,
        price_atoms: atoms(e.price),
        quantity_atoms: atoms(e.qty),
        taker_side: e.side.code(),
        ts_ms,
    }
}

/// Taker fills that got no fill row because their execution carried no
/// trade id (an engine that predates it, or execution details missing).
fn fills_missing_trade_id() -> &'static lightning_infra::metrics::Counter {
    static COUNTER: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    COUNTER.get_or_init(|| lightning_infra::metrics::counter("oms_fill_missing_trade_id_total"))
}

/// A taker fill without a trade id: no id is invented, the fill row is
/// skipped and counted (settlement itself is unaffected).
pub(crate) fn count_fill_missing_trade_id(order_id: u64) {
    let missing = fills_missing_trade_id();
    missing.inc();
    let n = missing.get();
    if n == 1 || n % 10_000 == 0 {
        tracing::error!(
            order_id,
            n,
            "taker fill without a trade id: no fill row published (engine older than the OMS?)"
        );
    }
}

#[cfg(test)]
pub(crate) fn fill_missing_trade_id_count() -> u64 {
    fills_missing_trade_id().get()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn btc() -> [u8; 16] {
        let symbol = pack_str("BTC_USDT");
        lightning_transport::wire::instruments::ensure(&symbol);
        symbol
    }

    #[test]
    fn taker_fill_payload_fields() {
        let p = fill_payload(
            lightning_model::MarginKind::Isolated, btc(),
            42,
            900,
            7,
            Side::Sell,
            Liquidity::Taker,
            50_000.5,
            0.01,
            25_000,
            -3,
            1_700_000_000_123,
        );
        let (symbol, trade_id, order_id, user_id, account) = (
            lightning_transport::wire::instruments::symbol_of(p.instrument_id).unwrap(),
            p.trade_id,
            p.order_id,
            p.user_id,
            p.trading_account_no,
        );
        assert_eq!(
            (symbol, trade_id, order_id, user_id, account),
            (btc(), 42, 900, 7, 0)
        );
        assert_eq!((p.side, p.liquidity, p.margin_mode), (2, 2, 2));
        let (price, qty, fee, pnl, ts) = (
            p.price_atoms,
            p.quantity_atoms,
            p.fee_atoms,
            p.realized_pnl_atoms,
            p.ts_ms,
        );
        assert_eq!((price, qty), (5_000_050_000_000, 1_000_000));
        assert_eq!((fee, pnl, ts), (25_000, -3, 1_700_000_000_123));
        let frame = PersistFrame::fill_insert(p);
        let back = frame.as_fill_insert().expect("a FillInsert frame");
        assert_eq!({ back.trade_id }, 42);
    }

    #[test]
    fn trade_payload_orders_ids_by_the_taker_side() {
        let entry = SettleTradeEntry {
            sequence: 17,
            taker_id: 600,
            maker_id: 500,
            taker_uid: 7,
            maker_uid: 8,
            price: 50_000.0,
            qty: 0.01,
            side: Side::Buy,
            symbol: btc(),
        };
        let buy = trade_payload(&entry, 5);
        let (id, buy_id, sell_id, side, ts) = (
            buy.trade_id,
            buy.buy_order_id,
            buy.sell_order_id,
            buy.taker_side,
            buy.ts_ms,
        );
        assert_eq!((id, buy_id, sell_id, side, ts), (17, 600, 500, 1, 5));
        let (price, qty, symbol) = (buy.price_atoms, buy.quantity_atoms, lightning_transport::wire::instruments::symbol_of(buy.instrument_id).unwrap());
        assert_eq!((price, qty, symbol), (5_000_000_000_000, 1_000_000, btc()));
        let sell = trade_payload(
            &SettleTradeEntry {
                side: Side::Sell,
                ..entry
            },
            5,
        );
        let (buy_id, sell_id, side) = (sell.buy_order_id, sell.sell_order_id, sell.taker_side);
        assert_eq!((buy_id, sell_id, side), (500, 600, 2));
    }

    #[test]
    fn unconvertible_amount_is_counted_as_zero() {
        let before = unconvertible_amounts().get();
        let p = fill_payload(
            lightning_model::MarginKind::Cross, btc(),
            1,
            1,
            1,
            Side::Buy,
            Liquidity::Taker,
            f64::NAN,
            f64::INFINITY,
            0,
            0,
            0,
        );
        let (price, qty) = (p.price_atoms, p.quantity_atoms);
        assert_eq!((price, qty), (0, 0));
        assert!(unconvertible_amounts().get() >= before + 2);
    }

    #[test]
    fn missing_trade_id_is_counted() {
        let before = fill_missing_trade_id_count();
        count_fill_missing_trade_id(1);
        assert!(fill_missing_trade_id_count() > before);
    }
}
