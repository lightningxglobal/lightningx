//! The two order persist frames the OMS publishes (`OrderUpsertV2`,
//! `OrderFillV2`) and the status / reason an engine update gives an order.

use super::*;
use lightning_domain::money::AmountAtoms;
use lightning_model::{OrderStatus, OrderTerms, OrderType};
use lightning_transport::OrderMeta;
use lightning_transport::wire::persist_event::{
    OrderFillV2Payload, OrderFillV3Payload, OrderUpsertV2Payload,
};

/// Status and reason an engine update gives its order; `None` for an update
/// that is not a status change (`TakerExecution`).
///
/// `reject_reason` is an `OrderReason` code (0 = none), already resolved from
/// the wire bytes by [`update_reason_code`]: for `Rejected` the engine's
/// reason, for `PartialFill` `ioc_remainder` (3) when the remainder was
/// dropped. A `Rejected` update carrying a canceled-range reason (a zero-fill
/// IOC / FOK / PostOnly) ends `canceled` (D5). `requested_cancel` is the
/// reason the OMS recorded when it sent the cancel itself.
pub(crate) fn order_outcome(
    kind: OrderUpdateKind,
    reject_reason: u8,
    requested_cancel: Option<OrderReason>,
) -> Option<(OrderStatus, Option<OrderReason>)> {
    Some(match kind {
        OrderUpdateKind::Accepted => (OrderStatus::Open, None),
        OrderUpdateKind::PartialFill => match OrderReason::from_code(reject_reason) {
            Some(reason) if reason.status() == OrderStatus::Canceled => {
                (OrderStatus::Canceled, Some(reason))
            }
            _ => (OrderStatus::PartiallyFilled, None),
        },
        OrderUpdateKind::Filled => (OrderStatus::Filled, None),
        OrderUpdateKind::Canceled => (
            OrderStatus::Canceled,
            Some(requested_cancel.unwrap_or(OrderReason::UserCanceled)),
        ),
        OrderUpdateKind::Rejected => {
            let reason =
                OrderReason::from_code(reject_reason).unwrap_or(OrderReason::EngineUnavailable);
            (reason.status(), Some(reason))
        }
        // A refused cancel leaves the order exactly as it was.
        OrderUpdateKind::TakerExecution | OrderUpdateKind::CancelRejected => return None,
    })
}

/// The `OrderReason` code an engine update carries for [`order_outcome`]: a
/// reject's reason (narrowed by the order's own time-in-force when only the
/// coarse "not filled" code came), `ioc_remainder` for a partial fill whose
/// remainder the engine dropped (it reports that as `remaining = 0`), else 0.
pub(crate) fn update_reason_code(msg: &OrderUpdateMsg, time_in_force: TimeInForce) -> u8 {
    match msg.kind() {
        Some(OrderUpdateKind::Rejected) => engine_reject_reason(msg, time_in_force).code(),
        Some(OrderUpdateKind::PartialFill) if { msg.remaining_qty } <= 0.0 => {
            OrderReason::IocRemainder.code()
        }
        _ => 0,
    }
}

/// [`order_outcome`] of a whole engine update.
pub(crate) fn update_outcome(
    msg: &OrderUpdateMsg,
    time_in_force: TimeInForce,
    requested_cancel: Option<OrderReason>,
) -> Option<(OrderStatus, Option<OrderReason>)> {
    order_outcome(
        msg.kind()?,
        update_reason_code(msg, time_in_force),
        requested_cancel,
    )
}

fn atoms(value: f64) -> i64 {
    AmountAtoms::from_f64_round(value)
        .map(|a| a.atoms())
        .unwrap_or(0)
}

/// The whole order row: the first frame of every order that got an id.
pub(crate) fn order_upsert_frame(
    order_id: u64,
    meta: &OrderMeta,
    status: OrderStatus,
    reason: Option<OrderReason>,
    filled_qty: f64,
) -> PersistFrame {
    // Entry validated the id (at most 32 bytes): copied whole, never cut.
    let coid = meta
        .client_order_id
        .as_ref()
        .map_or(&[][..], |c| c.as_bytes());
    let mut client_order_id = [0u8; 32];
    client_order_id[..coid.len()].copy_from_slice(coid);
    let client_order_id_len = coid.len() as u8;
    PersistFrame::order_upsert_v2(OrderUpsertV2Payload {
        id: order_id as i64,
        user_id: meta.user_id,
        instrument_id: lightning_transport::wire::instruments::id_of(&meta.symbol),
        trading_account_no: 0,
        side: meta.side.code(),
        order_type: meta.terms.order_type.code(),
        time_in_force: meta.terms.time_in_force.code(),
        flags: meta.terms.flags.0,
        source: meta.terms.source.code(),
        status: status.code(),
        reason: reason.map_or(0, |r| r.code()),
        client_order_id_len,
        price_atoms: meta.price.map_or(0, atoms),
        quantity_atoms: atoms(meta.qty),
        filled_atoms: atoms(filled_qty),
        parent_order_id: meta.parent_order_id.map_or(0, |id| id as i64),
        client_order_id,
        created_at_ms: meta.created_at_ms,
    })
}

/// Fill / status / reason change of an order whose row was published. The
/// frame carries the order's user (the order tables are keyed by it); when
/// the user is not known (`user_id <= 0`) it goes out as the older frame
/// without one, which the writer looks up by order id alone.
pub(crate) fn order_fill_frame(
    order_id: u64,
    user_id: i64,
    filled_qty: f64,
    status: OrderStatus,
    reason: Option<OrderReason>,
) -> PersistFrame {
    let (filled_atoms, status, reason) = (
        atoms(filled_qty),
        status.code(),
        reason.map_or(0, |r| r.code()),
    );
    if user_id > 0 {
        PersistFrame::order_fill_v3(OrderFillV3Payload {
            id: order_id as i64,
            user_id,
            filled_atoms,
            status,
            reason,
            _pad: [0; 6],
        })
    } else {
        PersistFrame::order_fill_v2(OrderFillV2Payload {
            id: order_id as i64,
            filled_atoms,
            status,
            reason,
            _pad: [0; 6],
        })
    }
}

/// Unix milliseconds now: an order's `created_at`, taken when the OMS
/// receives it.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A liquidation order: market IOC whose `price` is the protective cap sent
/// to the engine (the liquidation price). It reserves no order margin.
pub(crate) fn liquidation_order_meta(
    user_id: i64,
    symbol: [u8; 16],
    side: Side,
    liq_price_ticks: i64,
    quantity: f64,
) -> OrderMeta {
    // Listed: a liquidation closes a position, and positions exist only in
    // listed symbols (see for_symbol).
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(
        unpack_str16(&symbol).unwrap_or(""),
    );
    OrderMeta {
        user_id,
        symbol,
        side,
        terms: OrderTerms {
            order_type: OrderType::Market,
            time_in_force: TimeInForce::IOC,
            flags: lightning_model::OrderFlags::default().with_margin_mode(lightning_model::MarginKind::Cross),
            source: lightning_model::OrderSource::Liquidation,
        },
        created_at_ms: now_ms(),
        parent_order_id: None,
        price: Some(rules.ticks_to_price(liq_price_ticks)),
        qty: quantity,
        // A system order carries no client order id.
        client_order_id: None,
        freeze_price: 0.0,
        initial_margin_atoms: 0,
        first_reply_slot: None,
        liq_price_ticks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::{OrderFlags, OrderSource};

    fn sym(s: &str) -> [u8; 16] {
        lightning_transport::pack_str16(s)
    }

    pub(crate) fn ws_meta(user_id: i64, initial_margin_atoms: i64) -> OrderMeta {
        OrderMeta {
            user_id,
            symbol: sym("BTC_USDT"),
            side: Side::Buy,
            terms: OrderTerms {
                order_type: OrderType::Limit,
                time_in_force: TimeInForce::GTC,
                flags: OrderFlags::default().with_margin_mode(lightning_model::MarginKind::Cross),
                source: OrderSource::ApiWs,
            },
            created_at_ms: 1_700_000_000_123,
            parent_order_id: None,
            price: Some(50_000.0),
            qty: 0.02,
            client_order_id: Some(lightning_model::ClientOrderId::parse("c-1").unwrap()),
            freeze_price: 50_000.0,
            initial_margin_atoms,
            first_reply_slot: None,
            liq_price_ticks: 0,
        }
    }

    #[test]
    fn order_outcome_table() {
        use OrderReason as R;
        use OrderStatus as S;
        use OrderUpdateKind as K;
        assert_eq!(order_outcome(K::Accepted, 0, None), Some((S::Open, None)));
        assert_eq!(
            order_outcome(K::PartialFill, 0, None),
            Some((S::PartiallyFilled, None))
        );
        assert_eq!(
            order_outcome(K::PartialFill, 3, None),
            Some((S::Canceled, Some(R::IocRemainder)))
        );
        assert_eq!(order_outcome(K::Filled, 0, None), Some((S::Filled, None)));
        assert_eq!(
            order_outcome(K::Canceled, 0, None),
            Some((S::Canceled, Some(R::UserCanceled)))
        );
        assert_eq!(
            order_outcome(K::Canceled, 0, Some(R::LiquidationCanceled)),
            Some((S::Canceled, Some(R::LiquidationCanceled))),
        );
        for reason in [
            R::PriceOutOfBand,
            R::SystemBusy,
            R::CircuitBreaker,
            R::TooManyOpenOrders,
        ] {
            assert_eq!(
                order_outcome(K::Rejected, reason.code(), None),
                Some((S::Rejected, Some(reason)))
            );
        }
        // D5: a zero-fill IOC / FOK / PostOnly is canceled with its reason.
        for reason in [R::IocRemainder, R::FokNotFilled, R::PostOnlyWouldTake] {
            assert_eq!(
                order_outcome(K::Rejected, reason.code(), None),
                Some((S::Canceled, Some(reason)))
            );
        }
        assert_eq!(
            order_outcome(K::Rejected, 0, None),
            Some((S::Rejected, Some(R::EngineUnavailable)))
        );
        assert_eq!(order_outcome(K::TakerExecution, 0, None), None);
    }

    /// The engine reports an IOC partial fill as a partial fill with nothing
    /// left; that order is closed (canceled, ioc_remainder) with its fill kept.
    #[test]
    fn ioc_partial_fill_is_terminal() {
        let ioc = OrderUpdateMsg::partial_fill(9, 9, 7, 100.0, 0.01, 0.0, 1);
        assert_eq!(
            update_outcome(&ioc, TimeInForce::IOC, None),
            Some((OrderStatus::Canceled, Some(OrderReason::IocRemainder))),
        );
        let resting = OrderUpdateMsg::partial_fill(9, 9, 7, 100.0, 0.01, 0.01, 1);
        assert_eq!(
            update_outcome(&resting, TimeInForce::GTC, None),
            Some((OrderStatus::PartiallyFilled, None))
        );
    }

    /// Only the coarse "not filled" code arrived: the order's own
    /// time-in-force says which canceled reason it was.
    #[test]
    fn coarse_not_filled_is_narrowed_by_time_in_force() {
        let mut msg = OrderUpdateMsg::rejected(9, 7, OrderReason::IocRemainder, 1);
        msg.exact_reason = 0;
        for (tif, reason) in [
            (TimeInForce::FOK, OrderReason::FokNotFilled),
            (TimeInForce::PostOnly, OrderReason::PostOnlyWouldTake),
            (TimeInForce::IOC, OrderReason::IocRemainder),
            (TimeInForce::GTC, OrderReason::IocRemainder),
        ] {
            assert_eq!(
                update_outcome(&msg, tif, None),
                Some((OrderStatus::Canceled, Some(reason))),
                "{tif:?}"
            );
        }
        // The exact byte wins.
        let exact = OrderUpdateMsg::rejected(9, 7, OrderReason::FokNotFilled, 1);
        assert_eq!(
            update_reason_code(&exact, TimeInForce::IOC),
            OrderReason::FokNotFilled.code()
        );
    }

    /// D7: an order the engine rejected on the WS path still gets its row.
    #[test]
    fn ws_engine_reject_persists_rejected_row() {
        let risk = lightning_domain::risk::RiskEngine::new();
        risk.transfer_in(7, 100, |_| {}).unwrap();
        risk.check_and_reserve_margin(7, 30).unwrap();
        let staged = StagedPersistFrames::default();
        let meta = ws_meta(7, 30);

        release_rejected_reservation(7, &meta, &risk, &staged, OrderReason::PriceOutOfBand);

        let queue = crossbeam_queue::ArrayQueue::new(4);
        staged.flush(&queue);
        assert_eq!(queue.len(), 1, "exactly one frame");
        let row = queue
            .pop()
            .unwrap()
            .as_order_upsert_v2()
            .expect("an upsert row");
        let got = (
            row.id,
            row.status,
            row.reason,
            row.source,
            row.user_id,
            row.filled_atoms,
        );
        assert_eq!(got, (7, 6, 28, 2, 7, 0));
        let (order_type, tif, side, price, qty, created) = (
            row.order_type,
            row.time_in_force,
            row.side,
            row.price_atoms,
            row.quantity_atoms,
            row.created_at_ms,
        );
        assert_eq!((order_type, tif, side), (1, 1, 1));
        assert_eq!(
            (price, qty, created),
            (5_000_000_000_000, 2_000_000, 1_700_000_000_123)
        );
        assert_eq!(
            &row.client_order_id[..usize::from(row.client_order_id_len)],
            b"c-1"
        );
        assert_eq!(
            risk.account_view(7).unwrap().order_margin,
            0,
            "reservation released"
        );
    }

    /// REST publishes its row before the engine answers: `pending`, created
    /// when the OMS received the request.
    #[test]
    fn rest_provisional_frame_is_pending() {
        let meta = OrderMeta {
            terms: OrderTerms {
                source: OrderSource::ApiRest,
                ..ws_meta(7, 0).terms
            },
            ..ws_meta(7, 0)
        };
        let row = order_upsert_frame(11, &meta, OrderStatus::Pending, None, 0.0)
            .as_order_upsert_v2()
            .unwrap();
        let got = (
            row.id,
            row.status,
            row.reason,
            row.source,
            row.created_at_ms,
        );
        assert_eq!(got, (11, 1, 0, 1, meta.created_at_ms));
    }

    #[test]
    fn liquidation_row_records_cap_price() {
        let meta = liquidation_order_meta(7, sym("BTC_USDT"), Side::Sell, 4_900_000, 0.5);
        let row = order_upsert_frame(31, &meta, OrderStatus::Open, None, 0.0)
            .as_order_upsert_v2()
            .unwrap();
        let (order_type, tif, source, price, side) = (
            row.order_type,
            row.time_in_force,
            row.source,
            row.price_atoms,
            row.side,
        );
        assert_eq!((order_type, tif, source, side), (2, 2, 4, 2));
        assert!(price > 0, "the cap sent to the engine is stored");
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        assert_eq!(price, 4_900_000 * rules.price_tick_atoms);
        assert_eq!(
            (meta.initial_margin_atoms, meta.liq_price_ticks),
            (0, 4_900_000)
        );
    }

    /// Remembering an order records its client order id in the same
    /// update; re-remembering without one keeps it, and the cancel reason.
    #[test]
    fn remember_records_and_keeps_the_client_order_id() {
        let cache = OrderIndex::default();
        let coid = lightning_model::ClientOrderId::parse("k-1").ok();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            7,
            100.0,
            1.0,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::GTC,
            coid,
        );
        note_cancel_reason(&cache, 5, OrderReason::LiquidationCanceled);
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            7,
            100.0,
            1.0,
            Side::Buy,
            sym("BTC_USDT"),
            9,
            TimeInForce::GTC,
            None,
        );
        let meta = runtime_meta(&cache, 5).unwrap();
        assert_eq!(
            (
                meta.client_order_id,
                meta.cancel_reason,
                meta.remaining_margin_atoms
            ),
            (coid, Some(OrderReason::LiquidationCanceled), 9)
        );
    }

    /// A status frame names the order's user (the tiered order tables are
    /// keyed by it); one for an order whose user is unknown goes out
    /// without it, for the writer to find by id.
    #[test]
    fn fill_frame_carries_the_user_when_known() {
        use lightning_transport::wire::persist_event::PersistKind;
        let known = order_fill_frame(9, 77, 0.5, OrderStatus::Filled, None);
        assert_eq!(known.kind(), Some(PersistKind::OrderFillV3));
        let p = known.as_order_fill_v3().expect("v3");
        assert_eq!(({ p.id }, { p.user_id }, p.status), (9, 77, OrderStatus::Filled.code()));
        assert_eq!({ known.as_order_fill().unwrap().id }, 9);

        let unknown = order_fill_frame(9, 0, 0.5, OrderStatus::Filled, None);
        assert_eq!(unknown.kind(), Some(PersistKind::OrderFillV2));
        assert_eq!({ unknown.as_order_fill().unwrap().id }, 9);
    }

    /// A cancel the OMS sent for its own reason closes the order with it.
    #[test]
    fn cancel_uses_requested_reason() {
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            7,
            100.0,
            1.0,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::GTC,
            None,
        );
        runtime_bump_filled(&cache, 5, 0.25);
        note_cancel_reason(&cache, 5, OrderReason::LiquidationCanceled);
        // The engine's ACCEPTED re-records the order: the reason survives.
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            7,
            100.0,
            1.0,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::GTC,
            None,
        );
        runtime_bump_filled(&cache, 5, 0.25);

        let staged = StagedPersistFrames::default();
        let entries = [cancel_release_entry(&cache, 5); 64];
        process_db_cmd(
            DbCmd::BatchCancelConfirmed { entries, count: 1 },
            &crate::entry::rest::UserTxRegistry::new(),
            &staged,
            &lightning_domain::risk::RiskEngine::new(),
            &crate::exchange_config::ExchangeConfig::new(),
            &cache,
        );
        let queue = crossbeam_queue::ArrayQueue::new(4);
        staged.flush(&queue);
        let fill = queue
            .pop()
            .unwrap()
            .as_order_fill()
            .expect("a fill frame");
        let got = (fill.id, fill.status, fill.reason, fill.filled_atoms);
        assert_eq!(got, (5, 5, 6, 25_000_000));
        assert!(queue.pop().is_none());

        // Without a recorded reason, a cancel is the user's.
        let plain = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &plain,
            6,
            7,
            100.0,
            1.0,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::GTC,
            None,
        );
        assert_eq!(
            cancel_release_entry(&plain, 6).reason,
            OrderReason::UserCanceled
        );
    }

    /// A 32-byte client order id fills the row's field whole; a system
    /// order (liquidation) has none.
    #[test]
    fn client_order_id_is_copied_whole() {
        let full = lightning_model::ClientOrderId::parse(&"y".repeat(32)).unwrap();
        let meta = OrderMeta {
            client_order_id: Some(full),
            parent_order_id: Some(77),
            ..ws_meta(7, 0)
        };
        let row = order_upsert_frame(1, &meta, OrderStatus::Pending, None, 0.0)
            .as_order_upsert_v2()
            .unwrap();
        assert_eq!((row.client_order_id_len, row.parent_order_id), (32, 77));
        assert_eq!(&row.client_order_id[..], "y".repeat(32).as_bytes());
        let liq = liquidation_order_meta(7, sym("BTC_USDT"), Side::Sell, 4_900_000, 0.5);
        assert!(liq.client_order_id.is_none());
        let row = order_upsert_frame(31, &liq, OrderStatus::Open, None, 0.0)
            .as_order_upsert_v2()
            .unwrap();
        assert_eq!(row.client_order_id_len, 0);
    }
}
