use crate::entry::rest::{AppState, router};
use aeron_wrapper::{AeronClient, Pub};
use dashmap::DashMap;
use lightning_infra::db;
use lightning_model::{
    MatchingEventKind, OrderReason, OrderStatus, OrderUpdateKind, Side, TimeInForce,
};
use lightning_transport::aeron::aeron_channels::{
    DEPTH_STREAM, DEPTH50_STREAM, LEVEL2_STREAM, METRICS_CHANNEL, METRICS_STREAM, PERSIST_CHANNEL,
    PERSIST_STREAM, TRADE_STREAM, aeron_dir, counter_forward_channel,
    counter_forward_cmd_stream_for_desk, counter_forward_resp_stream_for_desk, depth_channel,
    order_update_channel, order_update_stream_for_desk, orders_channel, orders_stream_for_symbol,
    trade_channel,
};
use lightning_transport::aeron::aeron_transport::{
    CounterForwardPublisher, CounterForwardSubscriber, DeskDepthSubscriber, DeskOrderPublisher,
    DeskOrderUpdateSubscriber, DeskTradeSubscriber, PersistPublisher,
};
use lightning_transport::aeron::counter_forward::{
    CounterForwardMsg, CounterForwardOrderMeta, CounterForwardWsFrame,
};
use lightning_transport::wire::persist_event::{
    MatchingEventPayload, PersistFrame, PersistKind, pack_str,
};
use lightning_transport::{AeronCmd, OrderUpdateMsg};
// MS_CMD_RING_POPPED, MS_AERON_ORDER_SEND, MS_AERON_UPDATE_RECV,
// MS_USER_TX_SENT, MS_WS_UPDATE_SEND,  // uncomment to enable 6-gap breakdown
use lightning_transport::tracer::{
    DESK_INSTANCE_ID, MS_LIQ_FILL_RECV, MS_LIQ_ORDER_SENT, MS_LIQ_TICK_EMIT, spawn_tracer,
};
use lightning_transport::unpack_str16;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::net::TcpListener;
use tower_http::cors::{Any, CorsLayer};

mod hot_maps;
mod live_market;
mod liquidator_link;
mod insurance;
mod orders;
mod os;
mod persistence;
mod priority_orders;
mod threads;

pub use priority_orders::PriorityOrders;
use live_market::*;
use orders::*;
pub(crate) use orders::{
    OrderIndex, OrderRuntimeMeta, liquidation_orders_drained, cancel_trigger, order_margin_by_user, order_meta_from_forward,
    preload_open_orders, release_rejected_reservation, remember_runtime_order,
};
use os::*;
#[cfg(test)]
pub(crate) use persistence::admission_headroom;
use persistence::*;
pub(crate) use persistence::{
    PersistSink, SpinningQueue, StagedPersistFrames, liquidation_order_meta, now_ms,
    order_upsert_frame, persist_admits, publish_owed, update_outcome,
};
use threads::*;

macro_rules! counter_forward_debug {
    ($($arg:tt)*) => {
        if counter_forward_debug_enabled() {
            eprintln!($($arg)*);
        }
    };
}
pub(crate) use counter_forward_debug;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_adl_gates_on_the_current_projected_feed_quote() {
        use lightning_domain::risk::mark_snapshot::{FeedMarks, MarkClock};
        let engine = lightning_domain::risk::RiskEngine::new();
        let btc = sym("BTC_USDT");
        let clock = MarkClock::new(std::time::Instant::now(), 10_000);
        let feed = Arc::new(FeedMarks::new([lightning_transport::wire::instruments::ensure(&btc)], clock));
        engine.attach_feed_marks(feed.clone()).unwrap();
        assert!(!adl_ready(&engine, &btc));
        feed.snapshots.publish(1, Some(1000), 10_000, 1);
        engine.apply_feed_projection(lightning_transport::wire::instruments::ensure(&btc), 1_000_000);
        assert!(adl_ready(&engine, &btc));
        feed.snapshots.publish(1, None, 0, 1);
        assert!(!adl_ready(&engine, &btc));
        assert_eq!(engine.last_posted_mark_ticks(lightning_transport::wire::instruments::ensure(&btc)), Some(1000));
    }

    /// ADL settles counterparties at the bankruptcy price; it must not run
    /// on a stale posted mark. Depth marks and fresh posted marks allow it.
    /// A deferred ADL runs only at a fresh, undisputed posted mark, and
    /// first lets an account that is solvent again at that mark out of
    /// Bankruptcy, so it is not deleveraged at the stale price's verdict.
    #[test]
    fn deferred_adl_rechecks_bankruptcy_at_the_fresh_mark() {
        use lightning_domain::risk::RiskStatus;
        let engine = lightning_domain::risk::RiskEngine::new();
        let btc = sym("BTC_USDT");
        engine.transfer_in(1, 1000, |_| {}).unwrap();
        engine.check_and_reserve_margin(1, 100).unwrap();
        engine.on_fill(1, lightning_transport::wire::instruments::ensure(&btc), Side::Buy, 1000, 10, 100, 1_000_000, 10, 50, 0);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&btc), 800, 1_000_000);
        let _ = engine.run_risk_tick();
        let status = || engine.accounts.get(&1).unwrap().status;
        assert_eq!(status(), RiskStatus::Bankruptcy);

        engine.set_mark_stale_after_ms(0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(!adl_ready(&engine, &btc), "stale posted mark");
        engine.set_mark_stale_after_ms(30_000);
        engine.dispute_mark(lightning_transport::wire::instruments::ensure(&btc));
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&btc), 1000, 1_000_000);
        assert!(!adl_ready(&engine, &btc), "disputed");
        assert_eq!(
            status(),
            RiskStatus::Bankruptcy,
            "nothing decided while gated"
        );
        engine.clear_mark_dispute(lightning_transport::wire::instruments::ensure(&btc), engine.mark_dispute_epoch(lightning_transport::wire::instruments::ensure(&btc)));
        assert!(adl_ready(&engine, &btc));
        assert_eq!(
            status(),
            RiskStatus::MarginCall,
            "solvent at the fresh mark"
        );
    }

    #[test]
    fn adl_waits_for_a_fresh_posted_mark() {
        let engine = lightning_domain::risk::RiskEngine::new();
        let btc = sym("BTC_USDT");
        assert!(
            adl_ready(&engine, &btc),
            "no mark: run_adl finds nothing to do anyway"
        );
        engine.update_mark_price(lightning_transport::wire::instruments::ensure(&btc), 1000, 1_000_000);
        assert!(adl_ready(&engine, &btc));
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&btc), 1000, 1_000_000);
        assert!(adl_ready(&engine, &btc));
        engine.set_mark_stale_after_ms(0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(!adl_ready(&engine, &btc));
    }

    /// B4 and B5 guard depth-fed marks only. A posted mark is the index
    /// itself, and a stale posted mark keeps liquidating (deliberate).
    #[test]
    fn posted_marks_bypass_the_depth_gates() {
        for (index_empty, depth_stale) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            assert_eq!(liquidation_gate(true, index_empty, depth_stale), None);
        }
        assert_eq!(liquidation_gate(false, false, false), None);
        assert!(
            liquidation_gate(false, true, false)
                .unwrap()
                .contains("INDEX_SOURCES")
        );
        assert!(
            liquidation_gate(false, false, true)
                .unwrap()
                .contains("frozen")
        );
    }

    fn sym(s: &str) -> [u8; 16] {
        let mut b = [0u8; 16];
        let n = s.as_bytes().len().min(16);
        b[..n].copy_from_slice(&s.as_bytes()[..n]);
        b
    }

    #[test]
    fn oms_return_persistence_flush_preserves_order_when_queue_is_full() {
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1));
        let staged = StagedPersistFrames::default();
        for id in 1..=3 {
            publish_frame(
                &staged,
                &order_fill_frame(
                    id,
                    0,
                    0.0,
                    OrderStatus::Rejected,
                    Some(OrderReason::SystemBusy),
                ),
            );
        }
        assert!(queue.is_empty());

        let target = queue.clone();
        let writer = std::thread::spawn(move || staged.flush(&target));
        let mut observed = Vec::new();
        while observed.len() != 3 {
            if let Some(frame) = queue.pop() {
                let id = frame.as_order_fill().unwrap().id;
                observed.push(id);
            } else {
                std::thread::yield_now();
            }
        }
        writer.join().unwrap();
        assert_eq!(observed, [1, 2, 3]);
    }

    #[test]
    fn rejected_order_releases_only_its_reservation() {
        use lightning_domain::risk::RiskEngine;
        use lightning_transport::OrderMeta;

        let uid = 7;
        let risk = RiskEngine::new();
        risk.transfer_in(uid, 100, |_| {}).unwrap();
        risk.check_and_reserve_margin(uid, 30).unwrap();

        let rejected = OrderMeta {
            user_id: uid,
            symbol: sym("BTC_USDT"),
            side: Side::Sell,
            terms: test_terms(
                lightning_model::OrderType::Limit,
                TimeInForce::GTC,
                lightning_model::OrderSource::ApiRest,
            ),
            created_at_ms: 1,
            parent_order_id: None,
            price: None,
            qty: 1.0,
            client_order_id: None,
            freeze_price: 0.0,
            initial_margin_atoms: 20,
            first_reply_slot: None,
            liq_price_ticks: 0,
        };
        let persist = Arc::new(crossbeam_queue::ArrayQueue::new(2));
        release_rejected_reservation(42, &rejected, &risk, &persist, OrderReason::SystemBusy);
        let closed = persist.pop().unwrap().as_order_upsert_v2().unwrap();
        let got = (closed.id, closed.status, closed.reason);
        assert_eq!(got, (42, 6, 39), "the row is closed, never deleted");
        assert!(
            persist.pop().is_none(),
            "no wallet frame for a rejected order"
        );
        assert!(risk.check_and_reserve_margin(uid, 91).is_err());
        assert_eq!(risk.check_and_reserve_margin(uid, 90), Ok(90));
    }

    fn test_terms(
        order_type: lightning_model::OrderType,
        time_in_force: TimeInForce,
        source: lightning_model::OrderSource,
    ) -> lightning_model::OrderTerms {
        lightning_model::OrderTerms {
            order_type,
            time_in_force,
            flags: lightning_model::OrderFlags::default().with_margin_mode(lightning_model::MarginKind::Cross),
            source,
        }
    }

    fn fired_trigger_meta(uid: i64, margin: i64) -> lightning_transport::OrderMeta {
        lightning_transport::OrderMeta {
            user_id: uid,
            symbol: sym("BTC_USDT"),
            side: Side::Sell,
            terms: test_terms(
                lightning_model::OrderType::Market,
                TimeInForce::IOC,
                lightning_model::OrderSource::Trigger,
            ),
            created_at_ms: 1,
            parent_order_id: Some(9),
            price: Some(47_500.0),
            qty: 0.01,
            client_order_id: None,
            freeze_price: 47_500.0,
            initial_margin_atoms: margin,
            first_reply_slot: None,
            liq_price_ticks: 0,
        }
    }

    fn rejected_status_of(frame: &PersistFrame) -> Option<(i64, u8, u8, i64)> {
        frame
            .as_order_upsert_v2()
            .map(|u| (u.id, u.status, u.reason, u.parent_order_id))
    }

    /// A fired trigger's row is written TRADING before it is published.
    /// The engine's refusal must close the row (through pg-writer), or
    /// every boot reserves its margin again for an order nobody holds.
    #[test]
    fn rejected_trigger_order_closes_its_row() {
        let (uid, risk) = (7, lightning_domain::risk::RiskEngine::new());
        risk.transfer_in(uid, 100, |_| {}).unwrap();
        risk.check_and_reserve_margin(uid, 30).unwrap();
        let persist = Arc::new(crossbeam_queue::ArrayQueue::new(4));

        release_rejected_reservation(
            42,
            &fired_trigger_meta(uid, 30),
            &risk,
            &persist,
            OrderReason::PriceOutOfBand,
        );

        let frame = persist.pop().expect("terminal status for the trigger row");
        assert_eq!(rejected_status_of(&frame), Some((42, 6, 28, 9)));
        assert!(persist.pop().is_none());
        assert_eq!(risk.account_view(uid).unwrap().order_margin, 0);
    }

    /// The liquidation ring could not publish an order: a fired trigger
    /// gives its margin back and closes its row; a liquidation order puts
    /// the account back where the next risk tick retries it.
    #[test]
    fn unpublished_liquidation_ring_orders_are_undone() {
        use lightning_domain::risk::RiskStatus;
        let (uid, risk) = (7, lightning_domain::risk::RiskEngine::new());
        risk.transfer_in(uid, 100, |_| {}).unwrap();
        risk.check_and_reserve_margin(uid, 30).unwrap();
        let (pending, cache) = (OrderIndex::default(), OrderIndex::default());
        let persist = Arc::new(crossbeam_queue::ArrayQueue::new(4));
        pending.insert(42, fired_trigger_meta(uid, 30));
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            42,
            uid,
            47_500.0,
            0.01,
            Side::Sell,
            sym("BTC_USDT"),
            30,
            TimeInForce::GTC,
            None,
        );

        refuse_unpublished_order(
            42,
            &pending,
            &cache,
            &risk,
            &persist,
            OrderReason::SystemBusy,
        );

        assert_eq!(
            rejected_status_of(&persist.pop().unwrap()),
            Some((42, 6, 39, 9))
        );
        assert_eq!(risk.account_view(uid).unwrap().order_margin, 0);
        assert!(pending.is_empty() && cache.is_empty());

        risk.set_account_status(uid, RiskStatus::Liquidating);
        pending.insert(
            43,
            liquidation_order_meta(uid, sym("BTC_USDT"), Side::Sell, 4_900_000, 0.01),
        );
        refuse_unpublished_order(
            43,
            &pending,
            &cache,
            &risk,
            &persist,
            OrderReason::SystemBusy,
        );
        assert_eq!(
            risk.account_view(uid).unwrap().status,
            RiskStatus::MarginCall
        );
        // D7: the liquidation order got an id, so it has a row too.
        let row = persist.pop().unwrap().as_order_upsert_v2().unwrap();
        let got = (row.id, row.status, row.reason, row.source);
        assert_eq!(got, (43, 6, 39, 4));
        assert!(persist.pop().is_none());
    }

    #[tokio::test]
    async fn user_orders_cancel_routes_merge_pending_and_live_without_pg() {
        use lightning_model::MarginKind::Cross;
        let state = margin_state(7, 100);
        let btc = sym("BTC_USDT");
        lightning_transport::wire::instruments::ensure(&btc);
        lightning_transport::wire::instruments::ensure(&sym("ETH_USDT"));
        state.pending_meta.insert(1, fired_trigger_meta(7, 10));
        state.pending_meta.insert(2, fired_trigger_meta(7, 10));
        state.pending_meta.insert(3, fired_trigger_meta(8, 10));
        remember_runtime_order(false, Cross, &state.live_orders, 1, 7, 100., 1., Side::Sell,
            btc, 10, TimeInForce::GTC, None);
        remember_runtime_order(true, Cross, &state.live_orders, 4, 7, 100., 1., Side::Buy,
            sym("ETH_USDT"), 0, TimeInForce::GTC, None);
        let ids = |symbol| state.cancel_routes(7, symbol).iter().map(|c| c.order_id).collect::<Vec<_>>();
        assert_eq!(ids(None), [1,2,4]);
        assert_eq!(ids(Some("BTC_USDT")), [1,2]);
        assert!(ids(Some("BTC_USDT\0")).is_empty());
        assert!(ids(Some("BTC_USDT\0\0\0\0\0\0\0\0x")).is_empty());
        assert!(!state.live_orders.conflicts(7, sym("ETH_USDT"), Cross, Side::Buy));
        state.pending_meta.remove(&1);
        state.pending_meta.remove(&2);
        assert_eq!(ids(None), [1,4]);
        state.live_orders.remove(&1);
        assert!(ids(Some("BTC_USDT")).is_empty());
    }

    #[test]
    fn user_orders_track_modes_replacements_and_remaps() {
        use lightning_model::MarginKind::{Cross, Isolated};
        let cache = OrderIndex::default();
        let btc = sym("BTC_USDT");
        for (id, user, mode) in [(1,7,Cross), (2,7,Isolated), (3,8,Cross), (1,7,Cross)] {
            remember_runtime_order(false, mode, &cache, id, user, 100., 1., Side::Buy, btc, 10, TimeInForce::GTC, None);
        }
        assert!(cache.conflicts(7, btc, Cross, Side::Buy));
        assert!(!cache.conflicts(7, btc, Cross, Side::Sell));
        remap_runtime_order_id(&cache, 1, 11);
        let mut ids = cache.ids(7);
        ids.sort_unstable();
        assert_eq!(ids.as_slice(), &[2,11]);
        remove_runtime_order(&cache, 11, 1);
        assert!(!cache.has_leg(7, btc, Cross));
        assert!(cache.has_leg(7, btc, Isolated));
        cache.remove(&2);
        assert!(!cache.has_user(7));
        assert_eq!(cache.ids(8).as_slice(), &[3]);
    }

    #[test]
    fn oms_cancel_waits_for_maker_fill_before_releasing_remainder() {
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            10,
            7,
            100.0,
            5.0,
            Side::Buy,
            sym("BTC_USDT"),
            50,
            TimeInForce::GTC,
            None,
        );
        let cancel = OrderUpdateMsg::cancelled(10, 0, 7, 2.0, 1);
        assert!(oms_cancel_waits_for_fill(&cache, &cancel));
        let duplicate = OrderUpdateMsg::cancelled(10, 0, 7, 0.0, 2);
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.initialize_account(7, 100);
        assert!(oms_ignores_unconfirmed_cancel(&cache, &engine, &duplicate));
        cache.get_mut(&10).unwrap().recovered_pending_trigger = true;
        assert!(!oms_ignores_unconfirmed_cancel(&cache, &engine, &duplicate));
        engine.set_liquidation_blocked(7, true);
        assert!(oms_ignores_unconfirmed_cancel(&cache, &engine, &duplicate));
        note_cancel_reason(&cache, 10, OrderReason::LiquidationCanceled);
        assert!(oms_ignores_unconfirmed_cancel(&cache, &engine, &duplicate));
        assert!(!oms_ignores_unconfirmed_cancel(&cache, &engine, &cancel));
        runtime_bump_filled(&cache, 10, 3.0);
        assert!(!oms_cancel_waits_for_fill(&cache, &cancel));
    }

    #[test]
    fn liquidation_waits_for_both_an_unregistered_reservation_and_a_resting_order() {
        let user = 7;
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.initialize_account(user, 100);
        engine.check_and_reserve_margin(user, 20).unwrap();
        engine.set_liquidation_blocked(user, true);
        let pending = OrderIndex::default();
        let live = OrderIndex::default();
        let commands = crossbeam_queue::ArrayQueue::new(2);
        let drained = || liquidation_orders_drained(user, &engine, &pending, &live, &commands, 7, true);
        assert!(!drained(), "reservation may be held before the order is registered");
        assert!(commands.is_empty());

        let eth = lightning_transport::wire::instruments::ensure(&sym("ETH_USDT"));
        remember_runtime_order(false, lightning_model::MarginKind::Cross, &live, 40, user, 100.0, 1.0, Side::Sell, sym("ETH_USDT"), 20, TimeInForce::GTC, None);
        pending.insert(40, lightning_transport::OrderMeta {
            liq_price_ticks: 0,
            ..liquidation_order_meta(user, sym("ETH_USDT"), Side::Sell, 100, 1.0)
        });
        assert!(!drained());
        assert!(commands.is_empty(), "a cancel must follow the order's acceptance");

        pending.remove(&40);
        assert!(!drained());
        let Some(AeronCmd::LiquidationCancel(batch)) = commands.pop() else { panic!("expected a liquidation cancel") };
        assert_eq!(batch[0].instrument_id, eth);
        assert_eq!(batch.iter().map(|req| req.order_id).collect::<Vec<_>>(), vec![40]);
        assert_eq!(runtime_meta(&live, 40).unwrap().cancel_reason, Some(OrderReason::LiquidationCanceled));
        assert_eq!(engine.stored_account_view(user).unwrap().order_margin, 20);
        assert!(!drained(), "enqueue is not a terminal response");
        remove_runtime_order(&live, 40, 40);
        assert!(!drained(), "the reserve still has to be released");
        engine.release_order_margin(user, 20);
        assert!(drained());
        engine.restore_close(user, 50, eth, Side::Sell, 10);
        assert!(!drained(), "a zero-margin close must drain before the local or external IOC");
        engine.release_close(user, 50, None);
        assert!(drained());
    }

    #[test]
    fn runtime_meta_survives_until_terminal_remove() {
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            10,
            7,
            73000.0,
            0.5,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::GTC,
            None,
        );

        assert_eq!(runtime_user_id(&cache, 10), 7);
        assert_eq!(runtime_user_id(&cache, 11), 0);
        let m = runtime_meta(&cache, 10).expect("meta present");
        assert_eq!(m.freeze_price, 73000.0);
        assert_eq!(m.quantity, 0.5);
        assert_eq!(m.side, Side::Buy);

        remove_runtime_order(&cache, 10, 10);
        assert_eq!(runtime_user_id(&cache, 10), 0);
        assert!(runtime_meta(&cache, 10).is_none());
    }

    #[test]
    fn runtime_meta_remaps_client_id_to_engine_order_id() {
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            10,
            7,
            100.0,
            1.0,
            Side::Sell,
            sym("BTC_USDT"),
            0,
            TimeInForce::GTC,
            None,
        );

        remap_runtime_order_id(&cache, 10, 99);

        assert_eq!(runtime_user_id(&cache, 10), 0);
        assert_eq!(runtime_user_id(&cache, 99), 7);
        let m = runtime_meta(&cache, 99).expect("meta present after remap");
        assert_eq!(m.freeze_price, 100.0);
        assert_eq!(m.side, Side::Sell);

        remove_runtime_order(&cache, 99, 10);
        assert_eq!(runtime_user_id(&cache, 99), 0);
    }

    #[test]
    fn runtime_bump_filled_updates_accumulator() {
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Buy,
            sym("X_Y"),
            0,
            TimeInForce::GTC,
            None,
        );
        assert_eq!(runtime_meta(&cache, 5).unwrap().filled, 0.0);
        runtime_bump_filled(&cache, 5, 0.5);
        assert_eq!(runtime_meta(&cache, 5).unwrap().filled, 0.5);
        runtime_bump_filled(&cache, 5, 1.5);
        assert_eq!(runtime_meta(&cache, 5).unwrap().filled, 1.5);
    }

    #[test]
    fn maker_projects_cumulative_fills_without_taker_account() {
        use crate::exchange_config::ExchangeConfig;
        use lightning_domain::risk::RiskEngine;

        let cache = OrderIndex::default();
        let symbol = sym("BTC_USDT");
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            5.0,
            Side::Buy,
            symbol,
            5_000_000_000,
            TimeInForce::GTC,
            None,
        );
        let users = Default::default();
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let risk = RiskEngine::new();
        risk.transfer_in(1, 100_000_000_000, |_| {}).unwrap();
        let config = ExchangeConfig::new();
        let first = SettleTradeEntry {
            sequence: 10,
            maker_id: 5,
            maker_uid: 1,
            taker_id: 7,
            taker_uid: 0,
            price: 100.0,
            qty: 2.0,
            side: Side::Sell,
            symbol,
        };
        let second = SettleTradeEntry {
            sequence: 11,
            taker_id: 8,
            qty: 1.0,
            ..first
        };
        let mut entries = [first; 64];
        entries[1] = second;
        entries[3] = SettleTradeEntry {
            sequence: 12,
            taker_id: 9,
            ..first
        };
        process_db_cmd(
            DbCmd::BatchSettleTrade { entries, count: 4 },
            &users,
            &persist,
            &risk,
            &config,
            &cache,
        );
        let fills: Vec<_> = std::iter::from_fn(|| persist.pop())
            .filter_map(|frame| frame.as_order_fill())
            .map(|payload| {
                (
                    payload.id,
                    payload.filled_atoms,
                    payload.status,
                    payload.reason,
                )
            })
            .collect();
        assert_eq!(
            fills,
            vec![
                (5, 200_000_000, 3, 0),
                (5, 300_000_000, 3, 0),
                (5, 500_000_000, 4, 0)
            ]
        );
        assert!(runtime_meta(&cache, 5).is_none());
    }

    /// The maker settles on the side recorded with its own order, not on
    /// the opposite of the trade's taker side byte.
    #[test]
    fn maker_settles_on_its_own_recorded_side() {
        use crate::exchange_config::ExchangeConfig;
        use lightning_domain::risk::{PositionSide, RiskEngine};

        let cache = OrderIndex::default();
        let symbol = sym("BTC_USDT");
        remember_runtime_order(false,
            lightning_model::MarginKind::Isolated,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Buy,
            symbol,
            5_000_000_000,
            TimeInForce::GTC,
            None,
        );
        let users = Default::default();
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let risk = RiskEngine::new();
        risk.transfer_in(1, 100_000_000_000, |_| {}).unwrap();
        let config = ExchangeConfig::new();
        // Inconsistent taker side (also buy): the maker must still go long.
        let fill = SettleTradeEntry {
            sequence: 10,
            maker_id: 5,
            maker_uid: 1,
            taker_id: 7,
            taker_uid: 0,
            price: 100.0,
            qty: 2.0,
            side: Side::Buy,
            symbol,
        };
        process_db_cmd(
            DbCmd::BatchSettleTrade {
                entries: [fill; 64],
                count: 1,
            },
            &users,
            &persist,
            &risk,
            &config,
            &cache,
        );
        let instrument = lightning_transport::wire::instruments::ensure(&symbol);
        assert!(!risk.positions.contains_key(&(1, instrument, lightning_model::MarginKind::Cross)));
        let side = risk.positions.get(&(1, instrument, lightning_model::MarginKind::Isolated)).map(|p| p.side);
        assert_eq!(side, Some(PositionSide::Long));
    }

    /// A single desk settles maker fills under the maker's user lock, the
    /// one transfers take (see transfer::service).
    #[test]
    fn desk_maker_settlement_waits_for_the_users_lock() {
        use crate::exchange_config::ExchangeConfig;
        use lightning_domain::risk::RiskEngine;

        let cache = OrderIndex::default();
        let symbol = sym("BTC_USDT");
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Buy,
            symbol,
            5_000_000_000,
            TimeInForce::GTC,
            None,
        );
        let users = Default::default();
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let risk = Arc::new(RiskEngine::new());
        risk.initialize_account(1, 100_000_000_000);
        let config = Arc::new(ExchangeConfig::new());
        let fill = SettleTradeEntry {
            sequence: 10,
            maker_id: 5,
            maker_uid: 1,
            taker_id: 7,
            taker_uid: 0,
            price: 100.0,
            qty: 2.0,
            side: Side::Sell,
            symbol,
        };
        let locks = crate::gateway_link::new_user_locks();

        let held = crate::gateway_link::user_state_lock(&locks, 1)
            .state
            .lock()
            .unwrap();
        std::thread::scope(|s| {
            let settled = s.spawn(|| {
                db_batch_settle_trade(
                    [fill; 64],
                    1,
                    &users,
                    &persist,
                    &risk,
                    &config,
                    &cache,
                    Some(&locks),
                );
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(
                risk.positions.get(&risk.legacy_key(1, lightning_transport::wire::instruments::ensure(&symbol))).is_none(),
                "settled while the lock was held"
            );
            drop(held);
            settled.join().unwrap();
        });
        assert!(risk.positions.get(&risk.legacy_key(1, lightning_transport::wire::instruments::ensure(&symbol))).is_some());
    }

    // ── Orders reserve margin in the trading account only ────────────────
    const ONE_USDT: i64 = 100_000_000;
    const BUY: &str = r#"{"type":"place_order","client_order_id":"c1","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","order_type":"limit","price":"50000","qty":"0.01"}"#;
    /// 50,000 × 0.01 at 10× leverage.
    const BUY_MARGIN: i64 = 50 * ONE_USDT;

    fn margin_state(uid: i64, trading_usdt: i64) -> AppState {
        let state = crate::entry::rest::test_state(uid);
        state
            .risk_engine
            .initialize_account(uid, trading_usdt * ONE_USDT);
        state
    }

    fn order_margin(state: &AppState, uid: i64) -> i64 {
        state
            .risk_engine
            .account_snapshot(uid)
            .unwrap()
            .order_margin
    }

    fn drain_frames(state: &AppState) -> Vec<PersistFrame> {
        let persist = state.persist_pub.as_ref().unwrap();
        std::iter::from_fn(|| persist.pop()).collect()
    }

    fn c1() -> lightning_model::ClientOrderId {
        lightning_model::ClientOrderId::parse("c1").unwrap()
    }

    async fn oms_command(
        state: &AppState,
        locks: &[crate::gateway_link::UserLock],
        uid: i64,
        json: &str,
    ) -> Option<Vec<u8>> {
        oms_command_with_replies(state, locks, uid, json).await.0
    }

    /// [`oms_command`], keeping the session's reply channel (the first
    /// engine reply arrives there).
    async fn oms_command_with_replies(
        state: &AppState,
        locks: &[crate::gateway_link::UserLock],
        uid: i64,
        json: &str,
    ) -> (Option<Vec<u8>>, tokio::sync::mpsc::Receiver<(Vec<u8>, u64)>) {
        let mut packet = vec![1u8];
        packet.extend_from_slice(json.as_bytes());
        oms_packet(state, locks, uid, &packet).await
    }

    /// One packet (format byte + frame) as the split worker hands it to
    /// the authenticated order handler.
    async fn oms_packet(
        state: &AppState,
        locks: &[crate::gateway_link::UserLock],
        uid: i64,
        packet: &[u8],
    ) -> (Option<Vec<u8>>, tokio::sync::mpsc::Receiver<(Vec<u8>, u64)>) {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let reply = lightning_transport::gateway_link::ws_reply::WsReplySender::Tokio(tx);
        let lock = crate::gateway_link::user_state_lock(locks, uid);
        (
            crate::entry::ws::handle_oms_order(
                uid,
                packet,
                state,
                &reply,
                lock,
            )
            .await,
            rx,
        )
    }

    #[tokio::test]
    async fn exhausted_order_ids_reject_before_enqueue_without_freezing_margin() {
        let state = margin_state(7, 1_000);
        state.next_order_id.exhaust_for_test();
        let locks = crate::gateway_link::new_user_locks();
        let reply = oms_command(&state, &locks, 7, BUY).await.unwrap();
        assert_eq!(reply[0], lightning_transport::wire::ws_sbe::ORDER_REJECTED);
        assert_eq!(reply[1], OrderReason::SystemBusy.code());
        assert_eq!(order_margin(&state, 7), 0);
        assert!(state.pending_meta.is_empty());
        assert!(state.aeron_cmd_tx.is_empty());
    }

    /// Client order ids are checked whole, never truncated: an invalid one
    /// is an ORDER_REJECTED invalid_client_order_id (29) before any id is
    /// allocated. Valid client IDs are reusable labels.
    #[tokio::test]
    async fn client_order_id_is_validated_not_truncated() {
        use lightning_transport::wire::ws_sbe;
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let next_id = state
            .next_order_id
            .load(std::sync::atomic::Ordering::Relaxed);
        for coid in ["a".repeat(33), "é".into(), String::new(), "a b".into()] {
            let order = BUY.replace(r#""c1""#, &serde_json::to_string(&coid).unwrap());
            let reply = oms_command(&state, &locks, 7, &order)
                .await
                .expect("a rejection");
            assert_eq!(reply[0], ws_sbe::ORDER_REJECTED, "{coid:?}");
            assert_eq!(reply[1], 29, "{coid:?}");
            assert_eq!(
                ws_sbe::decode_order_rejected(&reply),
                Some((OrderReason::InvalidClientOrderId, None))
            );
        }
        assert_eq!(
            state
                .next_order_id
                .load(std::sync::atomic::Ordering::Relaxed),
            next_id,
            "no id allocated"
        );
        assert!(state.aeron_cmd_tx.is_empty());
        assert_eq!(order_margin(&state, 7), 0);

        // A 32-character id is whole, not cut: the order is admitted with it.
        let longest = "b".repeat(32);
        oms_command(&state, &locks, 7, &BUY.replace("c1", &longest)).await;
        let meta = state
            .pending_meta
            .iter()
            .next()
            .map(|m| m.client_order_id)
            .unwrap();
        assert_eq!(meta.map(|c| c.as_str().to_owned()), Some(longest));
    }

    #[tokio::test]
    async fn repeated_json_client_order_ids_create_independent_orders() {
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let other = BUY.replace(r#""0.01""#, r#""0.02""#);
        for order in [BUY, BUY, &other] {
            oms_command(&state, &locks, 7, order).await;
        }
        assert_eq!(state.pending_meta.len(), 3);
        assert_eq!(state.aeron_cmd_tx.len(), 3);
        assert_eq!(order_margin(&state, 7), 4 * BUY_MARGIN);
    }

    /// A traced order that reached the engine hands its trace id to the engine
    /// reply: the immediate reply must not carry it too, or one chain would end
    /// twice. A refusal never reaches the engine, so its reply keeps the id.
    #[tokio::test]
    async fn only_an_order_that_reached_the_engine_takes_the_trace_id() {
        let locks = crate::gateway_link::new_user_locks();
        let handle = |state: AppState, json: &'static str| {
            let locks = locks.clone();
            async move {
                let mut packet = vec![1u8];
                packet.extend_from_slice(json.as_bytes());
                let (tx, _rx) = tokio::sync::mpsc::channel(8);
                let reply = lightning_transport::gateway_link::ws_reply::WsReplySender::Tokio(tx);
                let mut taken = false;
                let lock = crate::gateway_link::user_state_lock(&locks, 7);
                crate::entry::ws::handle_oms_order_traced(
                    7, &packet, &state, &reply, lock, 42, &mut taken,
                )
                .await;
                taken
            }
        };
        assert!(handle(margin_state(7, 1_000), BUY).await, "admitted order");
        assert!(
            !handle(margin_state(7, 1_000), r#"{"type":"nonsense"}"#).await,
            "unsupported command"
        );
        assert!(!handle(margin_state(7, 10), BUY).await, "refused for margin");
    }

    #[tokio::test]
    async fn split_worker_accepts_repeated_binary_client_order_ids() {
        use lightning_transport::wire::ws_sbe;
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        let (ticks, lots) = (
            rules.price_to_ticks(50_000.0).unwrap(),
            rules.quantity_to_lots(0.01).unwrap(),
        );
        let binary = |lots| {
            [
                &[0u8][..],
                &ws_sbe::encode_client_place_order(77, "BTC_USDT", 1, 1, ticks, lots, lightning_model::MarginKind::Cross, false),
            ]
            .concat()
        };

        for size in [lots, lots, 2 * lots] {
            oms_packet(&state, &locks, 7, &binary(size)).await;
        }
        assert_eq!(state.pending_meta.len(), 3);
        assert_eq!(state.aeron_cmd_tx.len(), 3);
    }

    #[tokio::test]
    async fn split_worker_accepts_repeated_batch_client_order_ids() {
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let order = |coid: &str, qty: &str| {
            format!(
                r#"{{"client_order_id":"{coid}","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","order_type":"limit","price":"50000","qty":"{qty}"}}"#
            )
        };
        let batch = |orders: &[String]| {
            [
                &[1u8][..],
                format!(
                    r#"{{"type":"place_orders","batch_id":"b","orders":[{}]}}"#,
                    orders.join(",")
                )
                .as_bytes(),
            ]
            .concat()
        };
        // (order id, status, reason) of each entry.
        let entries = |frame: Vec<u8>| -> Vec<(u64, u8, u8)> {
            frame[25..]
                .chunks(24)
                .map(|e| {
                    (
                        u64::from_le_bytes(e[8..16].try_into().unwrap()),
                        e[16],
                        e[17],
                    )
                })
                .collect()
        };

        let packet = batch(&[order("a", "0.01"), order("a", "0.01")]);
        let mut ids = std::collections::HashSet::new();
        for _ in 0..2 {
            let (reply, _rx) = oms_packet(&state, &locks, 7, &packet).await;
            let rows = entries(reply.unwrap());
            assert_eq!(rows.len(), 2);
            for (id, status, reason) in rows {
                assert_eq!((status, reason), (OrderStatus::Pending.code(), 0));
                assert!(id > 0 && ids.insert(id));
            }
        }
    }

    #[tokio::test]
    async fn batch_refused_order_leaves_its_client_order_id_free() {
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let order = |qty: &str| {
            format!(
                r#"{{"client_order_id":"x","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","order_type":"limit","price":"50000","qty":"{qty}"}}"#
            )
        };
        let packet = [
            &[1u8][..],
            format!(
                r#"{{"type":"place_orders","batch_id":"b","orders":[{},{}]}}"#,
                order("1"),
                order("0.01")
            )
            .as_bytes(),
        ]
        .concat();
        let (reply, _rx) = oms_packet(&state, &locks, 7, &packet).await;
        let reply = reply.unwrap();
        let entry = |i: usize| (reply[25 + 24 * i + 16], reply[25 + 24 * i + 17]);
        assert_eq!(
            entry(0),
            (
                OrderStatus::Rejected.code(),
                OrderReason::InsufficientMargin.code()
            )
        );
        assert_eq!(entry(1), (OrderStatus::Pending.code(), 0));
        assert_eq!(state.aeron_cmd_tx.len(), 1);
    }

    /// Every entry refusal names its reason: unlisted symbol 20, halted 21,
    /// insufficient margin 31, reduce-only increase 35, off-tick price 24.
    #[tokio::test]
    async fn entry_rejections_carry_reasons() {
        use lightning_transport::wire::ws_sbe;
        let locks = crate::gateway_link::new_user_locks();
        let reason_of = |reply: Option<Vec<u8>>| {
            ws_sbe::decode_order_rejected(&reply.expect("a rejection")).map(|(r, _)| r.code())
        };

        let state = margin_state(7, 1_000);
        let unlisted = oms_command(&state, &locks, 7, &BUY.replace("BTC_USDT", "ZZZ_USDT")).await;
        assert_eq!(reason_of(unlisted), Some(20));
        let off_tick = oms_command(
            &state,
            &locks,
            7,
            &BUY.replace(r#""50000""#, r#""50000.001""#),
        )
        .await;
        assert_eq!(reason_of(off_tick), Some(24));
        state.exchange_config.set(
            "BTC_USDT",
            crate::exchange_config::SymbolControl {
                trading_halted: true,
                ..Default::default()
            },
        );
        let halted = oms_command(&state, &locks, 7, BUY).await;
        assert_eq!(reason_of(halted), Some(21));

        let poor = margin_state(8, 10);
        let insufficient = oms_command(&poor, &locks, 8, BUY).await;
        assert_eq!(reason_of(insufficient), Some(31));

        // Reduce-only exists on REST: no position, so it would increase.
        let rest = margin_state(9, 1_000);
        let claims = lightning_domain::user::user_service::Claims {
            sub: 9,
            email: String::new(),
            exp: usize::MAX,
        };
        let req: crate::entry::rest::PlaceOrderRequest =
            serde_json::from_value(serde_json::json!({
                "symbol": "BTC_USDT", "side": "sell", "order_type": "limit",
                "price": "50000", "quantity": "0.01", "reduce_only": true, "margin_mode": "cross",
            }))
            .unwrap();
        let s = rest.clone();
        let response = tokio::spawn(lightning_transport::gateway_link::oms_rpc::with_principal(
            lightning_transport::gateway_link::oms_rpc::Principal::User(claims),
            async move {
                axum::response::IntoResponse::into_response(
                    crate::entry::rest::handle_place_order(
                        axum::extract::State(s),
                        axum::http::HeaderMap::new(),
                        Ok(axum::Json(req)),
                    )
                    .await,
                )
            },
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            OrderReason::from_name(body["reason"].as_str().unwrap()).map(|r| r.code()),
            Some(35)
        );

        for state in [&state, &poor, &rest] {
            assert!(state.aeron_cmd_tx.is_empty());
        }
    }

    /// A market order with no visible depth to price its margin is refused
    /// as price_out_of_band (28), alone or in a batch.
    #[tokio::test]
    async fn market_order_without_depth_is_price_out_of_band() {
        use lightning_transport::wire::ws_sbe;
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let market = r#"{"type":"place_order","client_order_id":"m1","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","order_type":"market","qty":"0.01"}"#;
        let reply = oms_command(&state, &locks, 7, market)
            .await
            .expect("a rejection");
        assert_eq!(
            ws_sbe::decode_order_rejected(&reply).map(|(r, _)| r),
            Some(OrderReason::PriceOutOfBand)
        );
        let batch = format!(
            r#"{{"type":"place_orders","batch_id":"b1","orders":[{}]}}"#,
            market.replace(r#""type":"place_order","#, ""),
        );
        let reply = oms_command(&state, &locks, 7, &batch)
            .await
            .expect("orders placed");
        assert_eq!(reply[0], ws_sbe::ORDERS_PLACED);
        // First entry: [coid u64][order_id u64][status][reason] after the 24-byte header.
        assert_eq!(
            (reply[1 + 24 + 16], reply[1 + 24 + 17]),
            (OrderStatus::Rejected.code(), 28)
        );
        assert!(state.aeron_cmd_tx.is_empty());
    }

    /// WS JSON prices and quantities are decimal strings only: a JSON
    /// number is refused before an id, with its field's reason.
    #[tokio::test]
    async fn ws_json_place_rejects_json_numbers() {
        use lightning_transport::wire::ws_sbe;
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let next_id = state
            .next_order_id
            .load(std::sync::atomic::Ordering::Relaxed);
        for (order, reason) in [
            (
                BUY.replace(r#""50000""#, "50000"),
                OrderReason::InvalidPrice,
            ),
            (
                BUY.replace(r#""0.01""#, "0.01"),
                OrderReason::InvalidQuantity,
            ),
        ] {
            let reply = oms_command(&state, &locks, 7, &order)
                .await
                .expect("a rejection");
            assert_eq!(
                ws_sbe::decode_order_rejected(&reply),
                Some((reason, Some(c1()))),
                "{order}"
            );
        }
        assert_eq!(
            state
                .next_order_id
                .load(std::sync::atomic::Ordering::Relaxed),
            next_id,
            "no id allocated"
        );
        assert!(state.aeron_cmd_tx.is_empty());
        assert_eq!(order_margin(&state, 7), 0);

        // The same order with strings is admitted.
        oms_command(&state, &locks, 7, BUY).await;
        assert_eq!(state.aeron_cmd_tx.len(), 1);
    }

    /// The first reply to an order the engine refused with a canceled-range
    /// reason (an IOC that found nothing: ioc_remainder) reads canceled /
    /// ioc_remainder, as its row does, with the order's id and client id.
    #[tokio::test]
    async fn first_reply_to_an_engine_refusal_carries_the_order_outcome() {
        use lightning_transport::wire::ws_sbe;
        let uid = 7;
        let state = margin_state(uid, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let ioc = BUY.replace(r#""order_type":"limit""#, r#""order_type":"ioc""#);
        let (reply, mut replies) = oms_command_with_replies(&state, &locks, uid, &ioc).await;
        assert_eq!(reply, None, "the first reply comes from the engine");
        let order_id = *state.pending_meta.iter().next().unwrap().key();

        let events = spawn_return(&state, Arc::new(OrderIndex::default()));
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Rejected.code(),
                reject_reason: lightning_transport::reject_wire::NOT_FILLED,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id: 0,
                client_order_id: order_id,
                participant_id: uid as u64,
                fill_price: 0.0,
                fill_qty: 0.0,
                remaining_qty: 0.0,
                timestamp: 1_700_000_000_123_000_000,
            }))
            .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (frame, tag) = loop {
            if let Ok(message) = replies.try_recv() {
                break message;
            }
            assert!(std::time::Instant::now() < deadline, "no first reply");
            std::thread::yield_now();
        };
        assert_eq!(tag, order_id);
        let update = ws_sbe::decode_order_update(&frame).expect("an ORDER_UPDATE");
        assert_eq!(update.order_id, order_id);
        assert_eq!(
            (update.status, update.reason),
            (OrderStatus::Canceled, Some(OrderReason::IocRemainder))
        );
        assert_eq!(update.client_order_id, Some(c1()));
        assert_eq!(update.ts_ms, 1_700_000_000_123, "Unix ms");
        wait_for("the reservation is released", || {
            order_margin(&state, uid) == 0
        });
    }

    #[tokio::test]
    async fn ws_order_reserves_trading_margin_and_leaves_the_wallet_alone() {
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        oms_command(&state, &locks, 7, BUY).await;

        assert_eq!(state.aeron_cmd_tx.len(), 1);
        assert_eq!(order_margin(&state, 7), BUY_MARGIN);
        assert!(
            drain_frames(&state)
                .iter()
                .all(|f| f.as_account_set().is_none())
        );
    }

    #[tokio::test]
    async fn ws_order_over_trading_margin_is_rejected_with_the_risk_reason() {
        let state = margin_state(7, 10);
        let locks = crate::gateway_link::new_user_locks();
        let reply = oms_command(&state, &locks, 7, BUY).await;

        assert_eq!(
            reply,
            Some(lightning_transport::wire::ws_sbe::encode_order_rejected(
                OrderReason::InsufficientMargin,
                Some(&c1())
            )),
        );
        assert!(state.aeron_cmd_tx.is_empty());
        assert_eq!(order_margin(&state, 7), 0);
    }

    /// An order for a well-formed symbol that is not listed is rejected,
    /// alone or in a batch, and reserves nothing.
    #[tokio::test]
    async fn ws_order_for_an_unlisted_symbol_is_rejected() {
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let unlisted = BUY.replace("BTC_USDT", "ZZZ_USDT");
        let reply = oms_command(&state, &locks, 7, &unlisted).await;
        assert_eq!(
            reply,
            Some(lightning_transport::wire::ws_sbe::encode_order_rejected(
                OrderReason::InvalidSymbol,
                Some(&c1())
            )),
        );

        let batch = format!(
            r#"{{"type":"place_orders","batch_id":"b1","orders":[{}]}}"#,
            unlisted.replace(r#""type":"place_order","#, ""),
        );
        oms_command(&state, &locks, 7, &batch).await;

        assert!(state.aeron_cmd_tx.is_empty());
        assert!(state.pending_meta.is_empty());
        assert_eq!(order_margin(&state, 7), 0);
    }

    #[tokio::test]
    async fn catalog_halt_blocks_single_and_batch_before_margin_reservation() {
        let mut state = margin_state(7, 1_000);
        state.catalog = crate::catalog::tests::view("HALTED");
        let locks = crate::gateway_link::new_user_locks();
        let reply = oms_command(&state, &locks, 7, BUY).await;
        assert_eq!(reply, Some(lightning_transport::wire::ws_sbe::encode_order_rejected(
            OrderReason::InstrumentNotTrading, Some(&c1()),
        )));
        let batch = format!(
            r#"{{"type":"place_orders","batch_id":"b1","orders":[{}]}}"#,
            BUY.replace(r#""type":"place_order","#, ""),
        );
        oms_command(&state, &locks, 7, &batch).await;
        assert!(state.aeron_cmd_tx.is_empty());
        assert!(state.pending_meta.is_empty());
        assert_eq!(order_margin(&state, 7), 0);
    }

    #[tokio::test]
    async fn ws_batch_reserves_trading_margin_and_leaves_the_wallet_alone() {
        let state = margin_state(7, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        let order = |coid: &str| {
            BUY.replace(r#""type":"place_order","#, "")
                .replace("c1", coid)
        };
        let batch = format!(
            r#"{{"type":"place_orders","batch_id":"b1","orders":[{},{}]}}"#,
            order("c1"),
            order("c2"),
        );
        oms_command(&state, &locks, 7, &batch).await;

        assert_eq!(state.pending_meta.len(), 2);
        assert_eq!(order_margin(&state, 7), 2 * BUY_MARGIN);
        assert!(
            drain_frames(&state)
                .iter()
                .all(|f| f.as_account_set().is_none())
        );
    }

    #[tokio::test]
    async fn cancel_releases_order_margin_without_wallet_frames() {
        let uid = 7;
        let state = margin_state(uid, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        oms_command(&state, &locks, uid, BUY).await;
        let order_id = *state.pending_meta.iter().next().unwrap().key();
        assert_eq!(order_margin(&state, uid), BUY_MARGIN);

        let (events, rx) = crossbeam_channel::unbounded();
        {
            let s = state.clone();
            let locks = locks.clone();
            // run_return_recv never returns; the thread ends with the test binary.
            std::thread::spawn(move || {
                run_return_recv(
                    true,
                    "test-return".into(),
                    s.persist_pub.clone().unwrap(),
                    s.user_tx.clone(),
                    s.risk_engine.clone(),
                    s.exchange_config.clone(),
                    Arc::new(OrderIndex::default()),
                    HashMap::new(),
                    None,
                    None,
                    s.desk_id as u64,
                    Some(rx),
                    Some(locks),
                    None,
                    s.pending_meta.clone(),
                    s.pending_orders.clone(),
                    Arc::new(DashMap::new()),
                    Arc::new(DashMap::new()),
                    Arc::new(DashMap::new()),
                    0,
                    None,
                )
            });
        }
        let engine_order_id = 1_001;
        let update = |kind| OrderUpdateMsg {
            kind,
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 0,
            order_id: engine_order_id,
            client_order_id: order_id,
            participant_id: uid as u64,
            fill_price: 0.0,
            fill_qty: 0.0,
            remaining_qty: 0.01,
            timestamp: 0,
        };
        events
            .send(OmsReturnEvent::order(update(
                OrderUpdateKind::Accepted.code(),
            )))
            .unwrap();
        events
            .send(OmsReturnEvent::order(update(
                OrderUpdateKind::Canceled.code(),
            )))
            .unwrap();

        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !frames.iter().any(|f: &PersistFrame| {
            f.as_order_fill().is_some_and(|u| {
                let (id, status, reason) = (u.id, u.status, u.reason);
                id == engine_order_id as i64
                    && status == OrderStatus::Canceled.code()
                    && reason == OrderReason::UserCanceled.code()
            })
        }) {
            assert!(std::time::Instant::now() < deadline, "no cancel frame");
            frames.extend(drain_frames(&state));
            std::thread::yield_now();
        }
        assert_eq!(order_margin(&state, uid), 0);
        assert!(frames.iter().all(|f| f.as_account_set().is_none()));
    }

    // ── Liquidation orders reserve no order margin ───────────────────────
    const LIQ_PRICE: f64 = 49_000.0;

    #[tokio::test]
    async fn cancel_rejection_reaches_orders_without_closing_or_releasing_margin() {
        use lightning_transport::wire::ws_sbe;
        let state = margin_state(7, 1_000);
        state.seed_cancel_order(7, 10, "BTC_USDT");
        state.risk_engine.check_and_reserve_margin(7, BUY_MARGIN).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        state.user_tx.register(7, tx);
        let events = spawn_return(&state, state.live_orders.clone());
        for (id, reason) in [(10, OrderReason::SystemBusy), (11, OrderReason::OrderNotLive)] {
            events.send(OmsReturnEvent::order(OrderUpdateMsg::cancel_rejected(id, 7, reason, 1))).unwrap();
            let (frame, order) = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await.unwrap().unwrap();
            assert_eq!(order, id);
            assert_eq!(frame, ws_sbe::encode_cancel_rejected(id, reason));
        }
        assert!(state.live_orders.contains_key(&10));
        assert!(!state.live_orders.contains_key(&11));
        assert_eq!(order_margin(&state, 7), BUY_MARGIN);
        assert!(drain_frames(&state).is_empty());
    }

    /// Run only against a disposable driver and an empty BTC-only matcher.
    #[tokio::test]
    #[ignore = "requires isolated OMS_CANCEL_TEST_AERON_DIR with BTC matcher and no ETH matcher"]
    async fn disconnected_eth_does_not_block_btc_cancel_or_its_rejection() {
        use lightning_transport::wire::ws_sbe;
        let dir = std::env::var("OMS_CANCEL_TEST_AERON_DIR").unwrap();
        let client = Arc::new(AeronClient::new(&dir).unwrap());
        let mut state = margin_state(7, 1_000);
        state.response_stream_id = 200;
        let mut updates = DeskOrderUpdateSubscriber::new(client.clone(), "aeron:ipc", 200).unwrap();
        let mut publishers = HashMap::new();
        for (id, sym, stream) in [(10, "ETH_USDT", 10001), (20, "BTC_USDT", 10000)] {
            state.seed_cancel_order(7, id, sym);
            publishers.insert(sym.to_string(), DeskOrderPublisher::new(client.clone(), "aeron:ipc", stream).unwrap());
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        state.user_tx.register(7, tx);
        let events = spawn_return(&state, state.live_orders.clone());
        for id in [10, 20] {
            let req = state.cancel_route(7, id).unwrap();
            if id == 20 {
                state.live_orders.remove(&20);
            }
            submit_cancel(req, &mut publishers, &state.user_tx);
        }
        assert_eq!(rx.try_recv().unwrap().0, ws_sbe::encode_cancel_rejected(10, OrderReason::EngineUnavailable));
        let start = std::time::Instant::now();
        loop {
            updates.do_work();
            if let Some(msg) = updates.poll() {
                assert_eq!(msg.kind(), Some(OrderUpdateKind::CancelRejected));
                assert_eq!({msg.order_id}, 20);
                events.send(OmsReturnEvent::order(msg)).unwrap();
                break;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(2));
        }
        let reply = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await.unwrap().unwrap();
        assert_eq!(reply.0, ws_sbe::encode_cancel_rejected(20, OrderReason::OrderNotLive));
        assert!(state.live_orders.contains_key(&10));
        assert!(drain_frames(&state).is_empty());
    }

    /// The return worker of the OMS binary, fed by the returned sender.
    fn spawn_return(
        state: &AppState,
        cache: Arc<crate::runtime::OrderIndex<OrderRuntimeMeta>>,
    ) -> crossbeam_channel::Sender<OmsReturnEvent> {
        let (events, rx) = crossbeam_channel::unbounded();
        let s = state.clone();
        let locks = crate::gateway_link::new_user_locks();
        // run_return_recv never returns; the thread ends with the test binary.
        std::thread::spawn(move || {
            run_return_recv(
                true,
                "test-return".into(),
                s.persist_pub.clone().unwrap(),
                s.user_tx.clone(),
                s.risk_engine.clone(),
                s.exchange_config.clone(),
                cache,
                HashMap::new(),
                None,
                None,
                s.desk_id as u64,
                Some(rx),
                Some(locks),
                None,
                s.pending_meta.clone(),
                s.pending_orders.clone(),
                Arc::new(DashMap::new()),
                Arc::new(DashMap::new()),
                Arc::new(DashMap::new()),
                0,
                None,
            )
        });
        events
    }

    /// The user's way out of an interrupted trigger child left pending by
    /// boot recovery: the boot preload restored its runtime meta and
    /// margin; the customer cancel reaches an engine that never got the
    /// child, which answers CANCELED qty 0 (unknown id). Split mode (owned
    /// through the runtime meta): the reserved margin is released exactly
    /// once, even if the reply came twice, and the row is closed canceled.
    #[tokio::test]
    async fn cancel_of_a_recovered_pending_child_releases_its_margin_once() {
        let user = 7;
        let state = margin_state(user, 1_000);
        let child = 9_001_u64;
        let cache = Arc::new(OrderIndex::default());
        // As preload_open_orders restores a pending GTC child.
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            child,
            user,
            50_000.0,
            0.01,
            Side::Buy,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        // The child's margin plus another live order's, as rebuilt at boot.
        cache.get_mut(&child).unwrap().recovered_pending_trigger = true;
        state
            .risk_engine
            .check_and_reserve_margin(user, 2 * BUY_MARGIN)
            .unwrap();
        let events = spawn_return(&state, cache.clone());
        let unknown_id_cancel =
            || OmsReturnEvent::order(OrderUpdateMsg::cancelled(child, 0, user as u64, 0.0, 1));
        events.send(unknown_id_cancel()).unwrap();
        events.send(unknown_id_cancel()).unwrap();

        let canceled = |frames: &[PersistFrame]| {
            frames
                .iter()
                .filter(|f| {
                    f.as_order_fill().is_some_and(|u| {
                        let (id, status, reason) = (u.id, u.status, u.reason);
                        id == child as i64
                            && status == OrderStatus::Canceled.code()
                            && reason == OrderReason::UserCanceled.code()
                    })
                })
                .count()
        };
        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while canceled(&frames) == 0 || !cache.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the cancel was not processed"
            );
            frames.extend(drain_frames(&state));
            std::thread::yield_now();
        }
        // Let the duplicate through too.
        std::thread::sleep(std::time::Duration::from_millis(200));
        frames.extend(drain_frames(&state));
        assert_eq!(
            order_margin(&state, user),
            BUY_MARGIN,
            "the child's margin is released once; the other order's stays"
        );
        assert!(canceled(&frames) >= 1, "the row is closed canceled");
    }

    /// Rows of `frames` that close `order_id` canceled with `reason`.
    fn closed_with(frames: &[PersistFrame], order_id: u64, reason: OrderReason) -> usize {
        frames
            .iter()
            .filter(|f| {
                f.as_order_fill().is_some_and(|u| {
                    let (id, status, code) = (u.id, u.status, u.reason);
                    id == order_id as i64
                        && status == OrderStatus::Canceled.code()
                        && code == reason.code()
                })
            })
            .count()
    }

    /// The engine's boot close of orders the OMS restored from PG at its
    /// own boot (no placement metadata, owned through the runtime meta): a
    /// resting GTC order whose margin was restored, and an IOC the preload
    /// restored with no margin. Each row closes canceled / admin_canceled,
    /// the GTC margin is released, the IOC releases nothing, and the
    /// customer gets an ORDER_UPDATE with that reason.
    #[tokio::test]
    async fn engine_boot_close_of_restored_orders_closes_them_admin_canceled() {
        use lightning_transport::wire::ws_sbe;
        let user = 7;
        let state = margin_state(user, 1_000);
        let (gtc, ioc) = (9_101_u64, 9_102_u64);
        let cache = Arc::new(OrderIndex::default());
        // As preload_open_orders restores them (an IOC holds no margin).
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            gtc,
            user,
            50_000.0,
            0.01,
            Side::Buy,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            ioc,
            user,
            50_000.0,
            0.01,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::IOC,
            None,
        );
        // The GTC order's margin plus another live order's, as rebuilt at boot.
        state
            .risk_engine
            .check_and_reserve_margin(user, 2 * BUY_MARGIN)
            .unwrap();
        let mut ws = crate::risk::account_push::tests::connect(&state.user_tx, user, 64);
        let events = spawn_return(&state, cache.clone());
        for id in [gtc, ioc] {
            // As the engine sends it: the stored remaining quantity.
            let close = OrderUpdateMsg::cancelled(id, 0, user as u64, 0.01, 1)
                .with_cancel_reason(OrderReason::AdminCanceled);
            events.send(OmsReturnEvent::order(close)).unwrap();
        }

        let frames = std::cell::RefCell::new(Vec::new());
        wait_for("both rows are closed", || {
            frames.borrow_mut().extend(drain_frames(&state));
            let frames = frames.borrow();
            closed_with(&frames, gtc, OrderReason::AdminCanceled) == 1
                && closed_with(&frames, ioc, OrderReason::AdminCanceled) == 1
        });
        assert!(cache.is_empty(), "both orders are forgotten");
        assert_eq!(
            order_margin(&state, user),
            BUY_MARGIN,
            "the GTC margin is released; the other order's stays"
        );
        let updates: Vec<(u64, OrderStatus, Option<OrderReason>)> =
            std::iter::from_fn(|| ws.try_recv().ok())
                .filter_map(|(frame, _)| ws_sbe::decode_order_update(&frame))
                .map(|u| (u.order_id, u.status, u.reason))
                .collect();
        let admin = Some(OrderReason::AdminCanceled);
        assert_eq!(
            updates,
            vec![
                (gtc, OrderStatus::Canceled, admin),
                (ioc, OrderStatus::Canceled, admin)
            ]
        );
    }

    /// The engine's boot close of an order this OMS placed and holds in
    /// memory (accepted in this lifetime, then the engine restarted): its
    /// margin is released and its row closes canceled / admin_canceled.
    #[tokio::test]
    async fn engine_boot_close_of_an_order_held_in_memory_closes_it_admin_canceled() {
        let uid = 7;
        let state = margin_state(uid, 1_000);
        let locks = crate::gateway_link::new_user_locks();
        oms_command(&state, &locks, uid, BUY).await;
        let order_id = *state.pending_meta.iter().next().unwrap().key();
        assert_eq!(order_margin(&state, uid), BUY_MARGIN);
        let cache = Arc::new(OrderIndex::default());
        let events = spawn_return(&state, cache.clone());
        let engine_order_id = 1_002;
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg::accepted(
                engine_order_id,
                order_id,
                uid as u64,
                0,
            )))
            .unwrap();
        wait_for("the order is accepted", || {
            cache.contains_key(&engine_order_id)
        });
        let close = OrderUpdateMsg::cancelled(engine_order_id, 0, uid as u64, 0.01, 1)
            .with_cancel_reason(OrderReason::AdminCanceled);
        events.send(OmsReturnEvent::order(close)).unwrap();

        let frames = std::cell::RefCell::new(Vec::new());
        wait_for("the row is closed", || {
            frames.borrow_mut().extend(drain_frames(&state));
            closed_with(
                &frames.borrow(),
                engine_order_id,
                OrderReason::AdminCanceled,
            ) == 1
        });
        assert_eq!(order_margin(&state, uid), 0);
        assert!(!cache.contains_key(&engine_order_id));
    }

    /// Several single desks, each preloading every user's open orders,
    /// all receive the engine's boot close (it goes on every stream): only
    /// the desk that owns the user releases the margin and closes the row,
    /// once; the others leave their state alone. The user is offline.
    #[tokio::test]
    async fn engine_boot_close_is_applied_once_by_the_owner_desk() {
        use lightning_domain::counter_shard::is_user_owned_by_desk;
        let user = 7;
        let order = 9_201_u64;
        // Desk ids picked by the production ownership rule, whatever shard
        // count the environment sets; with a single shard every desk owns
        // every user and there is nothing to dedupe.
        let owner = (0..64_u16)
            .find(|&desk| is_user_owned_by_desk(user, desk))
            .expect("some desk owns the user");
        let Some(other) = (0..64_u16).find(|&desk| !is_user_owned_by_desk(user, desk)) else {
            eprintln!("skip: one shard, every desk owns every user");
            return;
        };
        let mut desks = Vec::new();
        for desk_id in [owner, other] {
            let state = margin_state(user, 1_000);
            state
                .risk_engine
                .check_and_reserve_margin(user, BUY_MARGIN)
                .unwrap();
            let cache = Arc::new(OrderIndex::default());
            // As the desk boot preload restores it (every desk, every user).
            remember_runtime_order(false,
                lightning_model::MarginKind::Cross,
                &cache,
                order,
                user,
                50_000.0,
                0.01,
                Side::Buy,
                sym("BTC_USDT"),
                BUY_MARGIN,
                TimeInForce::GTC,
                None,
            );
            let (events, rx) = crossbeam_channel::unbounded();
            {
                let (s, cache) = (state.clone(), cache.clone());
                // run_return_recv never returns; the thread ends with the test binary.
                std::thread::spawn(move || {
                    run_return_recv(
                        false,
                        "test-return".into(),
                        s.persist_pub.clone().unwrap(),
                        s.user_tx.clone(),
                        s.risk_engine.clone(),
                        s.exchange_config.clone(),
                        cache,
                        HashMap::new(),
                        None,
                        None,
                        u64::from(desk_id),
                        Some(rx),
                        None,
                        None,
                        s.pending_meta.clone(),
                        s.pending_orders.clone(),
                        Arc::new(DashMap::new()),
                        Arc::new(DashMap::new()),
                        Arc::new(DashMap::new()),
                        0,
                        None,
                    )
                });
            }
            let close = OrderUpdateMsg::cancelled(order, 0, user as u64, 0.01, 1)
                .with_cancel_reason(OrderReason::AdminCanceled);
            events.send(OmsReturnEvent::order(close)).unwrap();
            desks.push((state, cache, events));
        }

        let (owner_state, owner_cache, _) = &desks[0];
        let frames = std::cell::RefCell::new(Vec::new());
        wait_for("the owner desk closes the row", || {
            frames.borrow_mut().extend(drain_frames(owner_state));
            closed_with(&frames.borrow(), order, OrderReason::AdminCanceled) == 1
        });
        assert_eq!(
            order_margin(owner_state, user),
            0,
            "the owner desk releases the margin"
        );
        assert!(owner_cache.is_empty());

        // The other desk drops it: wait for its thread to have seen it.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (other_state, other_cache, _) = &desks[1];
        assert!(
            drain_frames(other_state).is_empty(),
            "no frame from a desk that does not own the user"
        );
        assert_eq!(
            order_margin(other_state, user),
            BUY_MARGIN,
            "nothing released twice"
        );
        assert!(other_cache.contains_key(&order));
    }

    /// A liquidation sell of `qty` as the risk tick registers it. The
    /// margin is what the tick used to put there although it reserved
    /// nothing: the release sites must not trust it.
    fn register_liquidation(state: &AppState, order_id: u64, user: i64, qty: f64) {
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        state.pending_meta.insert(
            order_id,
            lightning_transport::OrderMeta {
                initial_margin_atoms: BUY_MARGIN,
                ..liquidation_order_meta(
                    user,
                    sym("BTC_USDT"),
                    Side::Sell,
                    rules.price_to_ticks(LIQ_PRICE).unwrap(),
                    qty,
                )
            },
        );
    }

    fn liq_update(
        kind: u8,
        order_id: u64,
        user: i64,
        fill_qty: f64,
        remaining_qty: f64,
    ) -> OmsReturnEvent {
        OmsReturnEvent::order(OrderUpdateMsg {
            kind,
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 0,
            order_id,
            client_order_id: order_id,
            participant_id: user as u64,
            fill_price: LIQ_PRICE,
            fill_qty,
            remaining_qty,
            timestamp: 0,
        })
    }

    /// An engine REJECTED with the coarse "not filled" code for an order
    /// whose placement metadata is gone: the runtime meta's time in force
    /// narrows it (FOK → fok_not_filled, a canceled-range reason: the row
    /// closes canceled). An order this OMS never knew gets no frame.
    #[tokio::test]
    async fn meta_less_reject_uses_the_runtime_time_in_force() {
        let user = 7;
        let state = margin_state(user, 1_000);
        let cache = Arc::new(OrderIndex::default());
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            77,
            user,
            FILL_PRICE,
            FILL_QTY,
            Side::Buy,
            sym("BTC_USDT"),
            0,
            TimeInForce::FOK,
            None,
        );
        let events = spawn_return(&state, cache.clone());
        let rejected = |id: u64| {
            OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Rejected.code(),
                reject_reason: lightning_transport::reject_wire::NOT_FILLED,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id: 0,
                client_order_id: id,
                participant_id: user as u64,
                fill_price: 0.0,
                fill_qty: 0.0,
                remaining_qty: 0.0,
                timestamp: 0,
            })
        };
        events.send(rejected(78)).unwrap(); // never known here
        events.send(rejected(77)).unwrap();

        let frames = std::cell::RefCell::new(Vec::new());
        wait_for("the known order's row is closed", || {
            frames.borrow_mut().extend(drain_frames(&state));
            frames
                .borrow()
                .iter()
                .any(|f| f.as_order_fill().is_some_and(|p| p.id == 77))
        });
        let frames = frames.into_inner();
        let rows: Vec<(i64, u8, u8)> = frames
            .iter()
            .filter_map(|f| f.as_order_fill().map(|p| (p.id, p.status, p.reason)))
            .chain(
                frames
                    .iter()
                    .filter_map(|f| f.as_order_upsert_v2().map(|p| (p.id, p.status, p.reason))),
            )
            .collect();
        let fok_not_filled = OrderReason::FokNotFilled.code();
        assert_eq!(
            rows,
            vec![(77, OrderStatus::Canceled.code(), fok_not_filled)]
        );
    }

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::yield_now();
        }
    }

    /// A liquidation IOC cancelled as its first event (no liquidity),
    /// tick after tick, leaves the user's resting order backed.
    #[tokio::test]
    async fn cancelled_liquidation_orders_release_no_order_margin() {
        use lightning_domain::risk::RiskStatus;
        let user = 7;
        let state = margin_state(user, 1_000);
        let cache = Arc::new(OrderIndex::default());
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            500,
            user,
            FILL_PRICE,
            FILL_QTY,
            Side::Buy,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(user, BUY_MARGIN)
            .unwrap();
        let before = state.risk_engine.account_view(user).unwrap();
        let events = spawn_return(&state, cache);

        for order_id in 900..903 {
            state
                .risk_engine
                .set_account_status(user, RiskStatus::Liquidating);
            register_liquidation(&state, order_id, user, FILL_QTY);
            events
                .send(liq_update(
                    OrderUpdateKind::Canceled.code(),
                    order_id,
                    user,
                    0.0,
                    FILL_QTY,
                ))
                .unwrap();
            wait_for("cancel handled", || {
                state.risk_engine.account_view(user).unwrap().status == RiskStatus::MarginCall
            });
        }
        let after = state.risk_engine.account_view(user).unwrap();
        assert_eq!(
            (after.order_margin, after.available, after.transferable),
            (before.order_margin, before.available, before.transferable),
        );
        assert_eq!(after.order_margin, BUY_MARGIN);
    }

    /// A filled liquidation order closes the position (on_fill releases
    /// its margin) and leaves the user's resting order backed.
    #[tokio::test]
    async fn filled_liquidation_order_releases_no_order_margin() {
        let user = 7;
        let state = margin_state(user, 1_000);
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        let lots = rules.quantity_to_lots(FILL_QTY).unwrap();
        state
            .risk_engine
            .check_and_reserve_margin(user, BUY_MARGIN)
            .unwrap();
        state.risk_engine.on_fill(
            user,
            lightning_transport::wire::instruments::ensure(&sym("BTC_USDT")),
            Side::Buy,
            rules.price_to_ticks(FILL_PRICE).unwrap(),
            lots,
            BUY_MARGIN,
            rules.notional_scale,
            rules.default_leverage,
            rules.maintenance_rate_bps,
            0,
        );
        let cache = Arc::new(OrderIndex::default());
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            500,
            user,
            FILL_PRICE,
            FILL_QTY,
            Side::Buy,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(user, BUY_MARGIN)
            .unwrap();
        assert_eq!(
            state.risk_engine.account_view(user).unwrap().used_margin,
            BUY_MARGIN
        );
        let events = spawn_return(&state, cache.clone());

        let order_id = 950;
        state
            .risk_engine
            .set_account_status(user, lightning_domain::risk::RiskStatus::Liquidating);
        register_liquidation(&state, order_id, user, FILL_QTY);
        events
            .send(liq_update(
                OrderUpdateKind::Accepted.code(),
                order_id,
                user,
                0.0,
                FILL_QTY,
            ))
            .unwrap();
        events
            .send(liq_update(
                OrderUpdateKind::Filled.code(),
                order_id,
                user,
                FILL_QTY,
                0.0,
            ))
            .unwrap();
        wait_for("liquidation settled", || {
            state
                .risk_engine
                .positions
                .get(&state.risk_engine.legacy_key(user, lightning_transport::wire::instruments::ensure(&sym("BTC_USDT"))))
                .is_none()
                && !cache.contains_key(&order_id)
        });

        let view = state.risk_engine.account_view(user).unwrap();
        assert_eq!((view.used_margin, view.order_margin), (0, BUY_MARGIN));
    }

    // ── Fills settle in the trading accounts only ────────────────────────
    const TAKER: i64 = 7;
    const MAKER: i64 = 8;
    const MAKER_ORDER: u64 = 500;
    const FILL_PRICE: f64 = 50_000.0;
    const FILL_QTY: f64 = 0.01;

    /// Taker 7 and maker 8, each with a trading account.
    fn fill_state() -> AppState {
        let state = crate::entry::rest::test_state(TAKER);
        for uid in [TAKER, MAKER] {
            state.risk_engine.initialize_account(uid, 1_000 * ONE_USDT);
        }
        state
    }

    /// Resting sell of the maker, as the entry path would have left it.
    fn rest_maker_order(state: &AppState, cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>) {
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            cache,
            MAKER_ORDER,
            MAKER,
            FILL_PRICE,
            FILL_QTY,
            Side::Sell,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(MAKER, BUY_MARGIN)
            .unwrap();
    }

    fn spawn_market_recv(
        state: &AppState,
        cache: Arc<crate::runtime::OrderIndex<OrderRuntimeMeta>>,
        oms_mode: bool,
        public_market_data: bool,
        trades: crossbeam_channel::Receiver<lightning_transport::wire::sbe::TradeNotification>,
        desk_id: u64,
    ) {
        let s = state.clone();
        let rt = tokio::runtime::Handle::current();
        // run_market_recv never returns; the thread ends with the test binary.
        std::thread::spawn(move || {
            run_market_recv(
                "test-market".into(),
                None,
                None,
                Some(trades),
                cache,
                desk_id,
                oms_mode,
                s.persist_pub.clone().unwrap(),
                public_market_data,
                s.market_fanout.clone(),
                s.last_trade_price.clone(),
                s.last_ticker.clone(),
                s.user_tx.clone(),
                s.risk_engine.clone(),
                s.exchange_config.clone(),
                None,
                50,
                Arc::new(DashMap::new()),
                Arc::new(AtomicU64::new(0)),
                s.last_depth.clone(),
                rt,
                None,
            )
        });
    }

    fn trade_notification() -> lightning_transport::wire::sbe::TradeNotification {
        lightning_transport::wire::sbe::TradeNotification {
            sequence: 1,
            taker_order_id: 600,
            maker_order_id: MAKER_ORDER,
            price: FILL_PRICE,
            quantity: FILL_QTY,
            side: lightning_transport::side_to_wire(Side::Buy),
            _pad: [0; 7],
            symbol: sym("BTC_USDT"),
        }
    }

    /// Drains frames until `done` holds, then for 100 ms more so a late
    /// wallet write would still be seen.
    fn frames_until(state: &AppState, done: impl Fn(&[PersistFrame]) -> bool) -> Vec<PersistFrame> {
        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done(&frames) {
            assert!(std::time::Instant::now() < deadline, "fill never settled");
            frames.extend(drain_frames(state));
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        frames.extend(drain_frames(state));
        frames
    }

    fn position_frame_for(frames: &[PersistFrame], uid: i64) -> bool {
        frames.iter().any(|f| {
            f.as_position_upsert().is_some_and(|p| {
                let user_id = p.user_id;
                user_id == uid
            })
        })
    }

    fn assert_settled_in_trading_accounts_only(state: &AppState, frames: &[PersistFrame]) {
        for uid in [TAKER, MAKER] {
            assert!(
                state
                    .risk_engine
                    .positions
                    .get(&state.risk_engine.legacy_key(uid, lightning_transport::wire::instruments::ensure(&sym("BTC_USDT"))))
                    .is_some()
            );
        }
        assert_eq!(order_margin(state, MAKER), 0);
        assert!(
            frames.iter().all(|f| f.as_account_set().is_none()),
            "wallet frame published"
        );
    }

    /// OMS binary: the taker's fill arrives as its order update, the
    /// maker's as a trade on the return worker. The market-data flag no
    /// longer reaches the return worker; with it on, the public thread
    /// also sees the trade, as in async_main. Each side gets one push of
    /// its trading account after the fill.
    #[tokio::test]
    async fn oms_fills_leave_both_wallets_alone() {
        use crate::risk::account_push::tests::{as_pushed, connect, pushed};
        for public_market_data in [false, true] {
            let state = fill_state();
            let mut taker_rx = connect(&state.user_tx, TAKER, 64);
            let mut maker_rx = connect(&state.user_tx, MAKER, 64);
            let locks = crate::gateway_link::new_user_locks();
            oms_command(&state, &locks, TAKER, BUY).await;
            let order_id = *state.pending_meta.iter().next().unwrap().key();
            let meta_cache = Arc::new(OrderIndex::default());
            rest_maker_order(&state, &meta_cache);

            let (events, rx) = crossbeam_channel::unbounded();
            let (public, public_rx) = crossbeam_channel::unbounded();
            if public_market_data {
                spawn_market_recv(
                    &state,
                    meta_cache.clone(),
                    true,
                    true,
                    public_rx,
                    state.desk_id as u64,
                );
            }
            {
                let s = state.clone();
                let locks = locks.clone();
                let meta_cache = meta_cache.clone();
                // run_return_recv never returns; the thread ends with the test binary.
                std::thread::spawn(move || {
                    run_return_recv(
                        true,
                        "test-return".into(),
                        s.persist_pub.clone().unwrap(),
                        s.user_tx.clone(),
                        s.risk_engine.clone(),
                        s.exchange_config.clone(),
                        meta_cache,
                        HashMap::new(),
                        None,
                        None,
                        s.desk_id as u64,
                        Some(rx),
                        Some(locks),
                        None,
                        s.pending_meta.clone(),
                        s.pending_orders.clone(),
                        Arc::new(DashMap::new()),
                        Arc::new(DashMap::new()),
                        Arc::new(DashMap::new()),
                        0,
                        None,
                    )
                });
            }
            let engine_order_id = 600;
            let update = |kind, fill_qty, remaining_qty| OrderUpdateMsg {
                kind,
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id: engine_order_id,
                client_order_id: order_id,
                participant_id: TAKER as u64,
                fill_price: FILL_PRICE,
                fill_qty,
                remaining_qty,
                timestamp: 0,
            };
            events
                .send(OmsReturnEvent::order(update(
                    OrderUpdateKind::Accepted.code(),
                    0.0,
                    FILL_QTY,
                )))
                .unwrap();
            events
                .send(OmsReturnEvent::Trade(SettleTradeEntry {
                    sequence: 1,
                    taker_id: engine_order_id as i64,
                    maker_id: MAKER_ORDER as i64,
                    taker_uid: TAKER,
                    maker_uid: MAKER,
                    price: FILL_PRICE,
                    qty: FILL_QTY,
                    side: Side::Buy,
                    symbol: sym("BTC_USDT"),
                }))
                .unwrap();
            public.send(trade_notification()).unwrap();
            events
                .send(OmsReturnEvent::order(update(
                    OrderUpdateKind::Filled.code(),
                    FILL_QTY,
                    0.0,
                )))
                .unwrap();

            let frames = frames_until(&state, |frames| {
                position_frame_for(frames, TAKER) && position_frame_for(frames, MAKER)
            });
            assert_settled_in_trading_accounts_only(&state, &frames);
            let view = |uid| as_pushed(state.risk_engine.stored_account_view(uid).unwrap());
            assert_eq!(pushed(&mut taker_rx), vec![view(TAKER)]);
            assert_eq!(pushed(&mut maker_rx), vec![view(MAKER)]);
        }
    }

    /// The fills of one OMS-mode cross, both sides keyed by the engine's
    /// trade id: the taker's from its TAKER_EXECUTION, the maker's from the
    /// trade. Each carries the fee charge_fee took from that side; together
    /// they are what the insurance fund received.
    #[tokio::test]
    async fn fill_frames_carry_the_trade_id_and_the_fees_charged() {
        use lightning_transport::wire::ws_sbe;
        let state = fill_state();
        let locks = crate::gateway_link::new_user_locks();
        let (_, mut replies) = oms_command_with_replies(&state, &locks, TAKER, BUY).await;
        let order_id = *state.pending_meta.iter().next().unwrap().key();
        let meta_cache = Arc::new(OrderIndex::default());
        rest_maker_order(&state, &meta_cache);
        let fund_before = state
            .risk_engine
            .insurance_fund_atoms
            .load(Ordering::Relaxed);

        let (events, rx) = crossbeam_channel::unbounded();
        {
            let s = state.clone();
            let locks = locks.clone();
            // run_return_recv never returns; the thread ends with the test binary.
            std::thread::spawn(move || {
                run_return_recv(
                    true,
                    "test-return".into(),
                    s.persist_pub.clone().unwrap(),
                    s.user_tx.clone(),
                    s.risk_engine.clone(),
                    s.exchange_config.clone(),
                    meta_cache,
                    HashMap::new(),
                    None,
                    None,
                    s.desk_id as u64,
                    Some(rx),
                    Some(locks),
                    None,
                    s.pending_meta.clone(),
                    s.pending_orders.clone(),
                    Arc::new(DashMap::new()),
                    Arc::new(DashMap::new()),
                    Arc::new(DashMap::new()),
                    0,
                    None,
                )
            });
        }
        // As the engine sends a crossing order: its execution against the
        // maker (trade 31), then its terminal update, both under the OMS
        // order id.
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg::taker_execution(
                order_id,
                MAKER_ORDER,
                TAKER as u64,
                FILL_PRICE,
                FILL_QTY,
                0,
                31,
            )))
            .unwrap();
        events
            .send(OmsReturnEvent::Trade(SettleTradeEntry {
                sequence: 31,
                taker_id: order_id as i64,
                maker_id: MAKER_ORDER as i64,
                taker_uid: TAKER,
                maker_uid: MAKER,
                price: FILL_PRICE,
                qty: FILL_QTY,
                side: Side::Buy,
                symbol: sym("BTC_USDT"),
            }))
            .unwrap();
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Filled.code(),
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id,
                client_order_id: order_id,
                participant_id: TAKER as u64,
                fill_price: FILL_PRICE,
                fill_qty: FILL_QTY,
                remaining_qty: 0.0,
                timestamp: 1_700_000_000_123_000_000,
            }))
            .unwrap();

        let fill_of = |frames: &[PersistFrame], liquidity: lightning_model::Liquidity| {
            frames
                .iter()
                .filter_map(|f| f.as_fill_insert())
                .find(|p| p.liquidity == liquidity.code())
        };
        let frames = frames_until(&state, |frames| {
            fill_of(frames, lightning_model::Liquidity::Taker).is_some()
                && fill_of(frames, lightning_model::Liquidity::Maker).is_some()
        });
        assert_eq!(
            frames
                .iter()
                .filter(|f| f.as_fill_insert().is_some())
                .count(),
            2,
            "one fill per side"
        );
        let taker = fill_of(&frames, lightning_model::Liquidity::Taker).unwrap();
        let maker = fill_of(&frames, lightning_model::Liquidity::Maker).unwrap();
        let (t_trade, t_order, t_user, t_side, t_fee, t_pnl, t_ts) = (
            taker.trade_id,
            taker.order_id,
            taker.user_id,
            taker.side,
            taker.fee_atoms,
            taker.realized_pnl_atoms,
            taker.ts_ms,
        );
        assert_eq!(
            (t_trade, t_order, t_user, t_side),
            (31, order_id as i64, TAKER, Side::Buy.code())
        );
        assert_eq!(
            (t_pnl, t_ts),
            (0, 1_700_000_000_123),
            "an opening fill realizes nothing; engine time in ms"
        );
        let (m_trade, m_order, m_user, m_side, m_fee) = (
            maker.trade_id,
            maker.order_id,
            maker.user_id,
            maker.side,
            maker.fee_atoms,
        );
        assert_eq!(
            (m_trade, m_order, m_user, m_side),
            (31, MAKER_ORDER as i64, MAKER, Side::Sell.code())
        );
        for fill in [taker, maker] {
            let (symbol, price, qty) = (lightning_transport::wire::instruments::symbol_of(fill.instrument_id).unwrap(), fill.price_atoms, fill.quantity_atoms);
            assert_eq!(
                (symbol, price, qty),
                (sym("BTC_USDT"), 5_000_000_000_000, 1_000_000)
            );
        }
        assert_eq!(t_fee, fee_of_one_fill(&state, true));
        assert_eq!(m_fee, fee_of_one_fill(&state, false));
        assert!(t_fee > 0 && m_fee > 0, "fees under the default rates");
        let fund_after = state
            .risk_engine
            .insurance_fund_atoms
            .load(Ordering::Relaxed);
        assert_eq!(fund_after - fund_before, t_fee + m_fee);
        // The trade row from both sides' paths: the same row but for the
        // publisher's own time.
        let trades: Vec<_> = frames
            .iter()
            .filter_map(|f| f.as_trade_insert_v2())
            .collect();
        assert_eq!(
            trades.len(),
            2,
            "the taker's and the maker's paths each publish it"
        );
        let content = |p: &lightning_transport::wire::persist_event::TradeInsertV2Payload| {
            (
                lightning_transport::wire::instruments::symbol_of(p.instrument_id),
                p.trade_id,
                p.buy_order_id,
                p.sell_order_id,
                p.price_atoms,
                p.quantity_atoms,
                p.taker_side,
            )
        };
        assert_eq!(content(&trades[0]), content(&trades[1]));
        assert_eq!(
            content(&trades[0]),
            (
                Some(sym("BTC_USDT")),
                31,
                order_id as i64,
                MAKER_ORDER as i64,
                5_000_000_000_000,
                1_000_000,
                Side::Buy.code()
            ),
        );

        // The taker's ORDER_UPDATE names the trade.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let update = loop {
            if let Ok((frame, _)) = replies.try_recv()
                && let Some(update) = ws_sbe::decode_order_update(&frame)
            {
                break update;
            }
            assert!(std::time::Instant::now() < deadline, "no order update");
            std::thread::yield_now();
        };
        assert_eq!((update.status, update.trade_id), (OrderStatus::Filled, 31));
    }

    /// A taker sweeping three makers at three prices: fill i carries trade
    /// id i and its own price, quantity and fee, and each trade gets its
    /// row from the taker's path.
    #[tokio::test]
    async fn taker_sweep_publishes_one_fill_per_trade() {
        let state = fill_state();
        let locks = crate::gateway_link::new_user_locks();
        oms_command(&state, &locks, TAKER, BUY).await;
        let order_id = *state.pending_meta.iter().next().unwrap().key();
        let events = spawn_return(&state, Arc::new(OrderIndex::default()));
        // (maker order, price, qty, trade id); quantities add up to 0.01.
        let sweep = [
            (501u64, 49_990.0, 0.003, 1u64),
            (502, 50_000.0, 0.003, 2),
            (503, 50_010.0, 0.004, 3),
        ];
        for (maker, price, qty, trade_id) in sweep {
            events
                .send(OmsReturnEvent::order(OrderUpdateMsg::taker_execution(
                    order_id,
                    maker,
                    TAKER as u64,
                    price,
                    qty,
                    0,
                    trade_id,
                )))
                .unwrap();
        }
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Filled.code(),
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id,
                client_order_id: order_id,
                participant_id: TAKER as u64,
                fill_price: 50_010.0,
                fill_qty: FILL_QTY,
                remaining_qty: 0.0,
                timestamp: 0,
            }))
            .unwrap();

        let frames = frames_until(&state, |frames| {
            frames
                .iter()
                .filter(|f| f.as_fill_insert().is_some())
                .count()
                == 3
        });
        let fills: Vec<_> = frames.iter().filter_map(|f| f.as_fill_insert()).collect();
        let trades: Vec<_> = frames
            .iter()
            .filter_map(|f| f.as_trade_insert_v2())
            .collect();
        assert_eq!((fills.len(), trades.len()), (3, 3));
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        let (_, taker_rate) = state.exchange_config.fee_rates_e6("BTC_USDT");
        for (i, (maker, price, qty, trade_id)) in sweep.into_iter().enumerate() {
            let notional = lightning_domain::risk::calc::calc_notional_atoms(
                rules.price_to_ticks(price).unwrap(),
                rules.quantity_to_lots(qty).unwrap(),
                rules.notional_scale,
            );
            let fee = lightning_domain::risk::calc::fee_atoms_e6(notional, taker_rate);
            let f = fills[i];
            let (id, liquidity, order, user, price_atoms, qty_atoms, fee_atoms) = (
                f.trade_id,
                f.liquidity,
                f.order_id,
                f.user_id,
                f.price_atoms,
                f.quantity_atoms,
                f.fee_atoms,
            );
            assert_eq!(
                (id, liquidity, order, user),
                (trade_id, 2, order_id as i64, TAKER),
                "fill {i}"
            );
            assert_eq!(
                (price_atoms, qty_atoms, fee_atoms),
                (
                    (price * 1e8).round() as i64,
                    (qty * 1e8).round() as i64,
                    fee
                ),
                "fill {i}",
            );
            assert!(fee > 0, "fill {i}");
            let t = trades[i];
            let (id, buy, sell, t_price) =
                (t.trade_id, t.buy_order_id, t.sell_order_id, t.price_atoms);
            assert_eq!(
                (id, buy, sell, t_price),
                (trade_id, order_id as i64, maker as i64, price_atoms),
                "trade {i}"
            );
        }
    }

    /// An engine that predates trade ids sends TAKER_EXECUTION without one:
    /// the taker still settles and pays its fee, but no fill row is
    /// published under an invented id; the skip is counted.
    #[tokio::test]
    async fn taker_fill_without_a_trade_id_is_counted_not_invented() {
        let state = fill_state();
        let locks = crate::gateway_link::new_user_locks();
        oms_command(&state, &locks, TAKER, BUY).await;
        let order_id = *state.pending_meta.iter().next().unwrap().key();
        let fund_before = state
            .risk_engine
            .insurance_fund_atoms
            .load(Ordering::Relaxed);
        let missing_before = fill_missing_trade_id_count();
        let events = spawn_return(&state, Arc::new(OrderIndex::default()));
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg::taker_execution(
                order_id,
                MAKER_ORDER,
                TAKER as u64,
                FILL_PRICE,
                FILL_QTY,
                0,
                0,
            )))
            .unwrap();
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Filled.code(),
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id,
                client_order_id: order_id,
                participant_id: TAKER as u64,
                fill_price: FILL_PRICE,
                fill_qty: FILL_QTY,
                remaining_qty: 0.0,
                timestamp: 0,
            }))
            .unwrap();

        let frames = frames_until(&state, |frames| position_frame_for(frames, TAKER));
        assert!(
            frames.iter().all(|f| f.as_fill_insert().is_none()),
            "no fill row without a trade id"
        );
        assert!(
            state
                .risk_engine
                .positions
                .get(&state.risk_engine.legacy_key(TAKER, lightning_transport::wire::instruments::ensure(&sym("BTC_USDT"))))
                .is_some(),
            "the fill settled"
        );
        let fund_after = state
            .risk_engine
            .insurance_fund_atoms
            .load(Ordering::Relaxed);
        assert_eq!(
            fund_after - fund_before,
            fee_of_one_fill(&state, true),
            "the fee was charged"
        );
        assert!(
            fill_missing_trade_id_count() > missing_before,
            "the skipped row is counted"
        );
    }

    /// A maker fill publishes the maker's fill row and the trade row, both
    /// under the trade's id, and tells the maker the trade id.
    #[test]
    fn maker_settlement_publishes_fill_and_trade() {
        use crate::exchange_config::ExchangeConfig;
        use crate::risk::account_push::tests::connect;
        use lightning_domain::risk::RiskEngine;
        use lightning_transport::wire::ws_sbe;

        let cache = OrderIndex::default();
        let symbol = sym("BTC_USDT");
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Sell,
            symbol,
            0,
            TimeInForce::GTC,
            None,
        );
        let users = crate::entry::rest::UserTxRegistry::new();
        let mut rx = connect(&users, 1, 8);
        let risk = Arc::new(RiskEngine::new());
        risk.initialize_account(1, 100_000_000_000);
        let config = Arc::new(ExchangeConfig::new());
        let fill = SettleTradeEntry {
            sequence: 17,
            maker_id: 5,
            maker_uid: 1,
            taker_id: 7,
            taker_uid: 2,
            price: 100.0,
            qty: 2.0,
            side: Side::Buy,
            symbol,
        };
        let persist = Arc::new(crossbeam_queue::ArrayQueue::new(64));

        db_batch_settle_trade(
            [fill; 64], 1, &users, &persist, &risk, &config, &cache, None,
        );

        let frames: Vec<PersistFrame> = std::iter::from_fn(|| persist.pop()).collect();
        let fills: Vec<_> = frames.iter().filter_map(|f| f.as_fill_insert()).collect();
        assert_eq!(fills.len(), 1);
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        let notional = lightning_domain::risk::calc::calc_notional_atoms(
            rules.price_to_ticks(100.0).unwrap(),
            rules.quantity_to_lots(2.0).unwrap(),
            rules.notional_scale,
        );
        let expected_fee =
            lightning_domain::risk::calc::fee_atoms_e6(notional, config.fee_rates_e6("BTC_USDT").0);
        let f = fills[0];
        let (trade_id, liquidity, side, order, user, fee, pnl) = (
            f.trade_id,
            f.liquidity,
            f.side,
            f.order_id,
            f.user_id,
            f.fee_atoms,
            f.realized_pnl_atoms,
        );
        assert_eq!(
            (trade_id, liquidity, side, order, user),
            (17, 1, Side::Sell.code(), 5, 1)
        );
        assert_eq!((fee, pnl), (expected_fee, 0));
        let (price, qty) = (f.price_atoms, f.quantity_atoms);
        assert_eq!((price, qty), (10_000_000_000, 200_000_000));
        let trades: Vec<_> = frames
            .iter()
            .filter_map(|f| f.as_trade_insert_v2())
            .collect();
        assert_eq!(trades.len(), 1);
        let (trade_id, taker_side, buy, sell) = (
            trades[0].trade_id,
            trades[0].taker_side,
            trades[0].buy_order_id,
            trades[0].sell_order_id,
        );
        assert_eq!(
            (trade_id, taker_side, buy, sell),
            (17, Side::Buy.code(), 7, 5)
        );
        let update = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|(frame, _)| ws_sbe::decode_order_update(&frame))
            .expect("the maker's ORDER_UPDATE");
        assert_eq!((update.order_id, update.trade_id), (5, 17));
    }

    /// A maker closing fill carries the PnL its settlement realized.
    #[test]
    fn maker_closing_fill_carries_the_realized_pnl() {
        use crate::exchange_config::ExchangeConfig;
        use lightning_domain::risk::RiskEngine;

        let cache = OrderIndex::default();
        let symbol = sym("BTC_USDT");
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Sell,
            symbol,
            0,
            TimeInForce::GTC,
            None,
        );
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            6,
            1,
            90.0,
            2.0,
            Side::Buy,
            symbol,
            0,
            TimeInForce::GTC,
            None,
        );
        let users = crate::entry::rest::UserTxRegistry::new();
        let risk = Arc::new(RiskEngine::new());
        risk.initialize_account(1, 100_000_000_000);
        let config = Arc::new(ExchangeConfig::new());
        let open = SettleTradeEntry {
            sequence: 1,
            maker_id: 5,
            maker_uid: 1,
            taker_id: 7,
            taker_uid: 2,
            price: 100.0,
            qty: 2.0,
            side: Side::Buy,
            symbol,
        };
        let close = SettleTradeEntry {
            sequence: 2,
            maker_id: 6,
            taker_id: 8,
            price: 90.0,
            side: Side::Sell,
            ..open
        };
        let persist = Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let mut entries = [open; 64];
        entries[1] = close;

        db_batch_settle_trade(entries, 2, &users, &persist, &risk, &config, &cache, None);

        let fills: Vec<_> = std::iter::from_fn(|| persist.pop())
            .filter_map(|f| f.as_fill_insert())
            .collect();
        let pnl: Vec<(u64, i64)> = fills
            .iter()
            .map(|f| (f.trade_id, f.realized_pnl_atoms))
            .collect();
        // Short 2 at 100, bought back at 90: +20 USDT.
        assert_eq!(pnl, vec![(1, 0), (2, 20 * ONE_USDT)]);
    }

    /// A full personal channel drops the maker's push; the fill settles.
    #[test]
    fn maker_settlement_with_a_full_channel_still_settles() {
        use crate::exchange_config::ExchangeConfig;
        use crate::risk::account_push::tests::{connect, pushed};
        use lightning_domain::risk::RiskEngine;

        let cache = OrderIndex::default();
        let symbol = sym("BTC_USDT");
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Buy,
            symbol,
            5_000_000_000,
            TimeInForce::GTC,
            None,
        );
        let users = crate::entry::rest::UserTxRegistry::new();
        let mut rx = connect(&users, 1, 1);
        users.get(1).unwrap().try_send((vec![0], 0)).unwrap();
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let risk = Arc::new(RiskEngine::new());
        risk.initialize_account(1, 100_000_000_000);
        let config = Arc::new(ExchangeConfig::new());
        let fill = SettleTradeEntry {
            sequence: 10,
            maker_id: 5,
            maker_uid: 1,
            taker_id: 7,
            taker_uid: 0,
            price: 100.0,
            qty: 2.0,
            side: Side::Sell,
            symbol,
        };

        db_batch_settle_trade(
            [fill; 64], 1, &users, &persist, &risk, &config, &cache, None,
        );

        assert!(risk.positions.get(&risk.legacy_key(1, lightning_transport::wire::instruments::ensure(&symbol))).is_some());
        assert_eq!(pushed(&mut rx), vec![]);
    }

    /// desk-server binary: the public thread settles the maker with both
    /// users' order metadata at hand.
    #[tokio::test]
    async fn desk_fills_leave_both_wallets_alone() {
        for public_market_data in [false, true] {
            let state = fill_state();
            let meta_cache = Arc::new(OrderIndex::default());
            rest_maker_order(&state, &meta_cache);
            remember_runtime_order(false,
                lightning_model::MarginKind::Cross,
                &meta_cache,
                600,
                TAKER,
                FILL_PRICE,
                FILL_QTY,
                Side::Buy,
                sym("BTC_USDT"),
                0,
                TimeInForce::GTC,
                None,
            );

            let (public, public_rx) = crossbeam_channel::unbounded();
            let desk_id = lightning_domain::counter_shard::owner_shard_for_user_id(MAKER) as u64;
            spawn_market_recv(
                &state,
                meta_cache,
                false,
                public_market_data,
                public_rx,
                desk_id,
            );
            public.send(trade_notification()).unwrap();

            let frames = frames_until(&state, |frames| {
                position_frame_for(frames, MAKER)
                    && frames.iter().any(|f| f.as_trade_insert_v2().is_some())
            });
            assert!(
                state
                    .risk_engine
                    .positions
                    .get(&state.risk_engine.legacy_key(MAKER, lightning_transport::wire::instruments::ensure(&sym("BTC_USDT"))))
                    .is_some()
            );
            assert_eq!(order_margin(&state, MAKER), 0);
            assert!(
                frames.iter().all(|f| f.as_account_set().is_none()),
                "wallet frame published"
            );
        }
    }

    // ── Fills conserve equity whatever the order had reserved ────────────
    /// What a sell reserved 5% under the price it then fills at.
    const LOW_RESERVE: i64 = BUY_MARGIN * 95 / 100;

    fn fee_of_one_fill(state: &AppState, taker: bool) -> i64 {
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        let notional = lightning_domain::risk::calc::calc_notional_atoms(
            rules.price_to_ticks(FILL_PRICE).unwrap(),
            rules.quantity_to_lots(FILL_QTY).unwrap(),
            rules.notional_scale,
        );
        let (maker_rate, taker_rate) = state.exchange_config.fee_rates_e6("BTC_USDT");
        lightning_domain::risk::calc::fee_atoms_e6(
            notional,
            if taker { taker_rate } else { maker_rate },
        )
    }

    /// A fired sell trigger-market is reserved under the mark and fills
    /// near it: the fill needs more margin than the order reserved. Equity
    /// moves by the fee only and the user's other order stays backed.
    #[tokio::test]
    async fn taker_fill_above_its_reservation_conserves_equity() {
        let user = 7;
        let state = margin_state(user, 1_000);
        let cache = Arc::new(OrderIndex::default());
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            500,
            user,
            FILL_PRICE,
            FILL_QTY,
            Side::Buy,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(user, BUY_MARGIN)
            .unwrap();
        state
            .risk_engine
            .check_and_reserve_margin(user, LOW_RESERVE)
            .unwrap();
        let order_id = 900;
        state.pending_meta.insert(
            order_id,
            lightning_transport::OrderMeta {
                user_id: user,
                symbol: sym("BTC_USDT"),
                side: Side::Sell,
                terms: test_terms(
                    lightning_model::OrderType::Market,
                    TimeInForce::IOC,
                    lightning_model::OrderSource::Trigger,
                ),
                created_at_ms: 1,
                parent_order_id: Some(899),
                price: None,
                qty: FILL_QTY,
                client_order_id: None,
                freeze_price: FILL_PRICE * 0.95,
                initial_margin_atoms: LOW_RESERVE,
                first_reply_slot: None,
                liq_price_ticks: 0,
            },
        );
        let before = state.risk_engine.stored_account_view(user).unwrap();
        let events = spawn_return(&state, cache.clone());
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Filled.code(),
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id,
                client_order_id: order_id,
                participant_id: user as u64,
                fill_price: FILL_PRICE,
                fill_qty: FILL_QTY,
                remaining_qty: 0.0,
                timestamp: 0,
            }))
            .unwrap();
        wait_for("fill settled", || {
            state
                .risk_engine
                .positions
                .get(&state.risk_engine.legacy_key(user, lightning_transport::wire::instruments::ensure(&sym("BTC_USDT"))))
                .is_some()
                && !cache.contains_key(&order_id)
        });

        let after = state.risk_engine.stored_account_view(user).unwrap();
        assert_eq!(after.equity, before.equity - fee_of_one_fill(&state, true));
        assert_eq!(
            (after.order_margin, after.used_margin),
            (BUY_MARGIN, BUY_MARGIN)
        );
    }

    /// A fired sell trigger-market, the account's only order, filled above
    /// the price it was reserved at: no other reservation absorbs the
    /// shortfall, so a fill that created margin would raise equity.
    #[tokio::test]
    async fn fired_sell_trigger_filled_above_its_reservation_creates_no_equity() {
        let user = 7;
        let state = margin_state(user, 1_000);
        let cache = Arc::new(OrderIndex::default());
        let order_id = 901;
        // As inject_trigger_order leaves it: reserved at mark − 5 %.
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            order_id,
            user,
            FILL_PRICE * 0.95,
            FILL_QTY,
            Side::Sell,
            sym("BTC_USDT"),
            LOW_RESERVE,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(user, LOW_RESERVE)
            .unwrap();
        state.pending_meta.insert(
            order_id,
            lightning_transport::OrderMeta {
                user_id: user,
                symbol: sym("BTC_USDT"),
                side: Side::Sell,
                terms: test_terms(
                    lightning_model::OrderType::Market,
                    TimeInForce::IOC,
                    lightning_model::OrderSource::Trigger,
                ),
                created_at_ms: 1,
                parent_order_id: Some(900),
                price: Some(FILL_PRICE * 0.95),
                qty: FILL_QTY,
                client_order_id: None,
                freeze_price: FILL_PRICE * 0.95,
                initial_margin_atoms: LOW_RESERVE,
                first_reply_slot: None,
                liq_price_ticks: 0,
            },
        );
        let before = state.risk_engine.stored_account_view(user).unwrap();
        let events = spawn_return(&state, cache.clone());
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Filled.code(),
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id,
                client_order_id: order_id,
                participant_id: user as u64,
                fill_price: FILL_PRICE,
                fill_qty: FILL_QTY,
                remaining_qty: 0.0,
                timestamp: 0,
            }))
            .unwrap();
        wait_for("fill settled", || {
            state
                .risk_engine
                .positions
                .get(&state.risk_engine.legacy_key(user, lightning_transport::wire::instruments::ensure(&sym("BTC_USDT"))))
                .is_some()
                && !cache.contains_key(&order_id)
        });

        let after = state.risk_engine.stored_account_view(user).unwrap();
        assert_eq!(after.equity, before.equity - fee_of_one_fill(&state, true));
        assert_eq!((after.order_margin, after.used_margin), (0, BUY_MARGIN));
    }

    /// The same for a resting sell that fills above the price it was
    /// reserved at, on the maker path of both thread layouts.
    #[tokio::test]
    async fn maker_fill_above_its_reservation_conserves_equity() {
        let state = fill_state();
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            501,
            MAKER,
            FILL_PRICE,
            FILL_QTY,
            Side::Buy,
            sym("BTC_USDT"),
            BUY_MARGIN,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(MAKER, BUY_MARGIN)
            .unwrap();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            MAKER_ORDER,
            MAKER,
            FILL_PRICE * 0.95,
            FILL_QTY,
            Side::Sell,
            sym("BTC_USDT"),
            LOW_RESERVE,
            TimeInForce::GTC,
            None,
        );
        state
            .risk_engine
            .check_and_reserve_margin(MAKER, LOW_RESERVE)
            .unwrap();
        let before = state.risk_engine.stored_account_view(MAKER).unwrap();
        let fill = SettleTradeEntry {
            sequence: 1,
            taker_id: 600,
            maker_id: MAKER_ORDER as i64,
            taker_uid: 0,
            maker_uid: MAKER,
            price: FILL_PRICE,
            qty: FILL_QTY,
            side: Side::Buy,
            symbol: sym("BTC_USDT"),
        };

        db_batch_settle_trade(
            [fill; 64],
            1,
            &state.user_tx,
            state.persist_pub.as_ref().unwrap(),
            &state.risk_engine,
            &state.exchange_config,
            &cache,
            None,
        );

        let after = state.risk_engine.stored_account_view(MAKER).unwrap();
        assert_eq!(after.equity, before.equity - fee_of_one_fill(&state, false));
        assert_eq!(
            (after.order_margin, after.used_margin),
            (BUY_MARGIN, BUY_MARGIN)
        );
        assert!(!cache.contains_key(&MAKER_ORDER));
    }

    #[test]
    fn runtime_fill_consumes_only_remaining_order_margin() {
        let cache = OrderIndex::default();
        remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &cache,
            5,
            1,
            100.0,
            2.0,
            Side::Buy,
            sym("X_Y"),
            1_000,
            TimeInForce::GTC,
            None,
        );

        assert_eq!(runtime_consume_fill_margin(&cache, 5, 0.5, 300), Some(300));
        let m = runtime_meta(&cache, 5).unwrap();
        assert_eq!(m.filled, 0.5);
        assert_eq!(m.remaining_margin_atoms, 700);

        assert_eq!(runtime_consume_fill_margin(&cache, 5, 1.5, 900), Some(700));
        let m = runtime_meta(&cache, 5).unwrap();
        assert_eq!(m.filled, 2.0);
        assert_eq!(m.remaining_margin_atoms, 0);
    }

    /// Single desk funding: the users' equity moves by their deltas in
    /// memory and the residue stays out of the engine's unpublished fund
    /// changes (pg-writer posts it once, from the FundingSettled frame).
    #[test]
    fn desk_funding_applies_the_deltas_and_leaves_the_residue_to_pg_writer() {
        use lightning_domain::risk::funding::{FundingDelta, FundingSettlement};
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.initialize_account(1, 1_000);
        engine.initialize_account(2, 1_000);
        let settlement = FundingSettlement {
            deltas: vec![
                FundingDelta {
                    margin_mode: lightning_model::MarginKind::Cross,
                    user_id: 1,
                    equity_delta_atoms: -7,
                },
                FundingDelta {
                    margin_mode: lightning_model::MarginKind::Cross,
                    user_id: 2,
                    equity_delta_atoms: 6,
                },
            ],
            long_paid_atoms: 7,
            short_received_atoms: 6,
            residue_atoms: 1,
        };

        apply_desk_funding(
            &engine,
            &crate::entry::rest::UserTxRegistry::new(),
            &settlement,
        );

        let equity = |uid| engine.stored_account_view(uid).unwrap().equity;
        assert_eq!((equity(1), equity(2)), (993, 1_006));
        let marker = crate::risk::risk_persist::margin_state_frames(&engine, 1, &sym("BTC_USDT"))
            .pop()
            .unwrap();
        assert!(
            crate::risk::risk_persist::fund_frame_for_publish(&engine, marker).is_none(),
            "no fund delta from the desk: the residue is pg-writer's",
        );
    }

    // ── Open orders restored at boot (PostgreSQL) ────────────────────────
    /// A shard count no other test uses, so other tests' open orders stay
    /// out of the preload.
    const BOOT_SHARDS: u16 = 65_519;

    async fn try_pg() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    fn boot_shard(user: i64) -> Option<(u16, u16)> {
        Some(((user % i64::from(BOOT_SHARDS)) as u16, BOOT_SHARDS))
    }

    /// Unique per call across parallel tests (macOS clocks tick in µs).
    fn nanos() -> u128 {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            + u128::from(CALLS.fetch_add(1, Ordering::Relaxed))
    }

    async fn boot_user(pg: &sqlx::PgPool) -> i64 {
        sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id")
            .bind(format!("oms_preload_{}@lightning.test", nanos()))
            .fetch_one(pg)
            .await
            .unwrap()
    }

    /// Order ids far above the live sequence, distinct per call.
    fn boot_order_id() -> i64 {
        9_000_000_000_000_000 + (nanos() % 1_000_000_000_000_000) as i64
    }

    /// A BTC_USDT limit GTC buy at 50,000 as the entry path persists it.
    async fn insert_order(
        pg: &sqlx::PgPool,
        id: i64,
        user: i64,
        status: lightning_model::OrderStatus,
        qty_atoms: i64,
        filled_atoms: i64,
    ) {
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                 price_atoms, quantity_atoms, filled_atoms, flags)
             VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 2, $3, $4, $5, $6, 2)",
        )
        .bind(id)
        .bind(user)
        .bind(i16::from(status.code()))
        .bind(50_000 * ONE_USDT)
        .bind(qty_atoms)
        .bind(filled_atoms)
        .execute(pg)
        .await
        .unwrap();
    }

    async fn insert_buy_trade(pg: &sqlx::PgPool, order: i64, price_atoms: i64, qty_atoms: i64) {
        sqlx::query(
            "INSERT INTO trades (instrument_id, trade_id, buy_order_id, sell_order_id, taker_side,
                                 price_atoms, quantity_atoms)
             VALUES (instrument_id_of('BTC_USDT'), $1, $1, 0, 1, $2, $3)",
        )
        .bind(order)
        .bind(price_atoms)
        .bind(qty_atoms)
        .execute(pg)
        .await
        .unwrap();
    }

    async fn cleanup_boot_user(pg: &sqlx::PgPool, user: i64) {
        for sql in [
            "DELETE FROM trades WHERE buy_order_id IN (SELECT id FROM orders WHERE user_id = $1)",
            "DELETE FROM orders WHERE user_id = $1",
            "DELETE FROM risk_accounts WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(pg).await;
        }
    }

    /// Single desk: a restored open order carries its reserved margin, so
    /// the engine's cancel after the restart releases it.
    #[tokio::test]
    async fn dual_margin_restores_order_mode_without_reading_current_preference() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let cross = boot_order_id();
        let iso = boot_order_id();
        for order in [cross, iso] {
            insert_order(&pg, order, user, lightning_model::OrderStatus::Open, ONE_USDT / 100, 0).await;
        }
        sqlx::query("UPDATE orders_active SET flags=5 WHERE id=$1").bind(iso).execute(&pg).await.unwrap();
        let cache = OrderIndex::default();
        preload_open_orders(&mut *pg.acquire().await.unwrap(), boot_shard(user), &cache).await.unwrap();
        let mut restored = cache.ids(user);
        restored.sort_unstable();
        assert_eq!(restored.as_slice(), &[cross as u64, iso as u64]);
        let a = runtime_meta(&cache, cross as u64).unwrap();
        let b = runtime_meta(&cache, iso as u64).unwrap();
        assert_eq!((a.margin_mode, a.reduce_only), (lightning_model::MarginKind::Cross, false));
        assert_eq!((b.margin_mode, b.reduce_only, b.remaining_margin_atoms), (lightning_model::MarginKind::Isolated, true, 0));
        sqlx::query("UPDATE orders_active SET flags=0 WHERE id=$1").bind(iso).execute(&pg).await.unwrap();
        let err = preload_open_orders(&mut *pg.acquire().await.unwrap(), boot_shard(user), &OrderIndex::default()).await.unwrap_err();
        assert!(err.to_string().contains("missing valid margin mode"));
        cleanup_boot_user(&pg, user).await;
    }

    #[tokio::test]
    async fn desk_preload_restores_open_order_margin_and_cancel_releases_it() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let order = boot_order_id();
        insert_order(
            &pg,
            order,
            user,
            lightning_model::OrderStatus::Open,
            ONE_USDT / 100,
            0,
        )
        .await;

        let cache = Arc::new(OrderIndex::default());
        preload_open_orders(&mut *pg.acquire().await.unwrap(), boot_shard(user), &cache)
            .await
            .unwrap();
        assert_eq!(
            runtime_meta(&cache, order as u64)
                .unwrap()
                .remaining_margin_atoms,
            BUY_MARGIN
        );

        // The hydrated account holds that order's margin. The user is
        // connected: a desk handles only its own users' order updates.
        let state = margin_state(user, 1_000);
        state
            .risk_engine
            .check_and_reserve_margin(user, BUY_MARGIN)
            .unwrap();
        let _session = crate::risk::account_push::tests::connect(&state.user_tx, user, 64);
        let (events, rx) = crossbeam_channel::unbounded();
        {
            let s = state.clone();
            let cache = cache.clone();
            // run_return_recv never returns; the thread ends with the test binary.
            std::thread::spawn(move || {
                run_return_recv(
                    false,
                    "test-return".into(),
                    s.persist_pub.clone().unwrap(),
                    s.user_tx.clone(),
                    s.risk_engine.clone(),
                    s.exchange_config.clone(),
                    cache,
                    HashMap::new(),
                    None,
                    None,
                    s.desk_id as u64,
                    Some(rx),
                    None,
                    None,
                    s.pending_meta.clone(),
                    s.pending_orders.clone(),
                    Arc::new(DashMap::new()),
                    Arc::new(DashMap::new()),
                    Arc::new(DashMap::new()),
                    0,
                    None,
                )
            });
        }
        // The engine cancels the restored order.
        events
            .send(OmsReturnEvent::order(OrderUpdateMsg {
                kind: OrderUpdateKind::Canceled.code(),
                reject_reason: 0,
                exact_reason: 0,
                _pad1: [0; 5],
                sequence: 0,
                order_id: order as u64,
                client_order_id: order as u64,
                participant_id: user as u64,
                fill_price: 0.0,
                fill_qty: 0.0,
                remaining_qty: 0.01,
                timestamp: 0,
            }))
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while order_margin(&state, user) != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "cancel released nothing"
            );
            std::thread::yield_now();
        }
        cleanup_boot_user(&pg, user).await;
    }

    /// Closed order rows stay in PostgreSQL. The boot preload, read in
    /// the hydrate's REPEATABLE READ snapshot, restores only the open ones
    /// and checks only their fills against trades: a closed row whose
    /// fills disagree with its trades must not refuse a split-mode boot,
    /// and closed rows hold no margin.
    #[tokio::test]
    async fn boot_preload_ignores_closed_rows_and_restores_open_margin() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let (open, filled, cancelled, rejected) = (
            boot_order_id(),
            boot_order_id(),
            boot_order_id(),
            boot_order_id(),
        );
        insert_order(
            &pg,
            open,
            user,
            lightning_model::OrderStatus::Open,
            ONE_USDT / 100,
            0,
        )
        .await;
        // Filled 0.01 but only 0.005 in trades.
        insert_order(
            &pg,
            filled,
            user,
            lightning_model::OrderStatus::Filled,
            ONE_USDT / 100,
            ONE_USDT / 100,
        )
        .await;
        insert_buy_trade(&pg, filled, 50_000 * ONE_USDT, ONE_USDT / 200).await;
        // Partly filled with no trade rows at all.
        insert_order(
            &pg,
            cancelled,
            user,
            lightning_model::OrderStatus::Canceled,
            2 * ONE_USDT / 100,
            ONE_USDT / 100,
        )
        .await;
        insert_order(
            &pg,
            rejected,
            user,
            lightning_model::OrderStatus::Rejected,
            ONE_USDT / 100,
            0,
        )
        .await;

        let engine = lightning_domain::risk::RiskEngine::new();
        let restored = OrderIndex::default();
        let shard = boot_shard(user);
        crate::risk::risk_persist::hydrate_with_pending_transfers(
            &engine,
            &pg,
            shard,
            shard.unwrap(),
            &restored,
            false,
        )
        .await
        .expect("closed rows must not refuse the boot");

        let ids: std::collections::HashSet<u64> = restored.iter().map(|e| *e.key()).collect();
        assert_eq!(ids, std::collections::HashSet::from([open as u64]));
        assert_eq!(
            runtime_meta(&restored, open as u64)
                .unwrap()
                .remaining_margin_atoms,
            BUY_MARGIN
        );
        assert_eq!(
            order_margin_by_user(&restored),
            HashMap::from([(user, BUY_MARGIN)])
        );
        cleanup_boot_user(&pg, user).await;
    }

    /// A partly filled open order comes back with the margin its unfilled
    /// part needs at its stored price. A buy that took 0.01 at 49,000 on
    /// arrival held 1 USDT more before the restart (margin at 50,000 for
    /// the whole order, less the fill's margin at 49,000); that surplus
    /// would only have been released by the cancel, and the boot sets the
    /// account's order margin to the restored sum.
    #[tokio::test]
    async fn desk_preload_restores_the_unfilled_part_of_a_partial_fill() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let order = boot_order_id();
        // 0.02 at 50,000; 0.01 filled at 49,000.
        insert_order(
            &pg,
            order,
            user,
            lightning_model::OrderStatus::PartiallyFilled,
            2 * ONE_USDT / 100,
            ONE_USDT / 100,
        )
        .await;
        insert_buy_trade(&pg, order, 49_000 * ONE_USDT, ONE_USDT / 100).await;

        let restored = Arc::new(OrderIndex::default());
        preload_open_orders(
            &mut *pg.acquire().await.unwrap(),
            boot_shard(user),
            &restored,
        )
        .await
        .unwrap();

        // 0.01 left at 50,000.
        assert_eq!(
            runtime_meta(&restored, order as u64)
                .unwrap()
                .remaining_margin_atoms,
            BUY_MARGIN
        );
        cleanup_boot_user(&pg, user).await;
    }

    /// An order in flight at the crash that can never rest (a market order
    /// with no price or a cap, an IOC or FOK limit) is live in PostgreSQL.
    /// It holds no margin after the restart (the engine boot cancels it
    /// and seeds only GTC / post-only limits), and it must not refuse a
    /// split-mode boot.
    #[tokio::test]
    async fn preload_restores_unrestable_orders_with_no_margin() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let (uncapped, capped, ioc, fok, gtc) = (
            boot_order_id(),
            boot_order_id(),
            boot_order_id(),
            boot_order_id(),
            boot_order_id(),
        );
        // (id, order_type, time_in_force, price)
        let price = Some(50_000 * ONE_USDT);
        for (id, order_type, tif, price) in [
            (uncapped, 2, 2, None),
            (capped, 2, 2, price),
            (ioc, 1, 2, price),
            (fok, 1, 3, price),
            (gtc, 1, 1, price),
        ] {
            sqlx::query(
                "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                     price_atoms, quantity_atoms, flags)
                 VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, $3, $4, 1, 1, $5, $6, 2)",
            )
            .bind(id)
            .bind(user)
            .bind(order_type as i16)
            .bind(tif as i16)
            .bind(price)
            .bind(ONE_USDT / 100)
            .execute(&pg)
            .await
            .unwrap();
        }

        let restored = OrderIndex::default();
        let result = preload_open_orders(
            &mut *pg.acquire().await.unwrap(),
            boot_shard(user),
            &restored,
        )
        .await;
        cleanup_boot_user(&pg, user).await;
        result.expect("an order in flight must not refuse the boot");
        for id in [uncapped, capped, ioc, fok] {
            assert_eq!(
                runtime_meta(&restored, id as u64)
                    .unwrap()
                    .remaining_margin_atoms,
                0,
                "order {id}"
            );
        }
        assert_eq!(
            runtime_meta(&restored, gtc as u64)
                .unwrap()
                .remaining_margin_atoms,
            BUY_MARGIN
        );
    }

    /// A fired trigger-limit order rests with the margin reserved at its
    /// execution price; its row stores that price (the child of the
    /// trigger: pending, source trigger, parent = trigger id) and its
    /// runtime meta carries it as the freeze price, so a restart restores
    /// the same margin.
    #[tokio::test]
    async fn fired_trigger_limit_order_keeps_its_margin_price() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let order = boot_order_id();
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.initialize_account(user, 1_000 * ONE_USDT);
        let pending = Arc::new(OrderIndex::default());
        let live = OrderIndex::default();
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        let price_ticks = rules.price_to_ticks(50_000.0).unwrap();
        let qty_lots = rules.quantity_to_lots(0.01).unwrap();
        let trigger = boot_order_id();
        // The untriggered row: buy 0.01 limit 50,000, rising at 51,000.
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, price_atoms,
                                 quantity_atoms, trigger_price_atoms, trigger_direction, status, flags)
             VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, $3, $4, $5, 1, 7, 2)",
        )
        .bind(trigger)
        .bind(user)
        .bind(50_000 * ONE_USDT)
        .bind(ONE_USDT / 100)
        .bind(51_000 * ONE_USDT)
        .execute(&pg)
        .await
        .unwrap();
        inject_trigger_order(
            lightning_model::MarginKind::Cross,
            &crate::catalog::View::Standalone,
            &crate::catalog::LeverageLimits::Desk(Vec::new()),
            &Arc::new(pg.clone()),
            &engine,
            &Some(Arc::new(PriorityOrders::new(1))),
            &pending,
            &live,
            0,
            trigger,
            order,
            user,
            "BTC_USDT",
            Side::Buy,
            false,
            Some(price_ticks),
            qty_lots,
        )
        .await;
        let parent: (i16, Option<i16>) =
            sqlx::query_as("SELECT status, reason FROM orders WHERE id = $1")
                .bind(trigger)
                .fetch_one(&pg)
                .await
                .unwrap();
        assert_eq!(
            parent,
            (5, Some(9)),
            "the trigger ends canceled / triggered"
        );

        assert_eq!(engine.account_view(user).unwrap().order_margin, BUY_MARGIN);
        let stored: (Option<i64>, i16, i16, i16, i16, i16, Option<i64>, i16) = sqlx::query_as(
            "SELECT price_atoms, side, order_type, time_in_force, source, status, parent_order_id, filled_atoms::smallint
               FROM orders WHERE id = $1",
        )
        .bind(order)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert_eq!(
            stored,
            (Some(50_000 * ONE_USDT), 1, 1, 1, 3, 1, Some(trigger), 0)
        );
        assert_eq!(
            runtime_meta(&live, order as u64).unwrap().freeze_price,
            50_000.0
        );
        assert_eq!(pending.get(&(order as u64)).unwrap().freeze_price, 50_000.0);

        let restored = OrderIndex::default();
        preload_open_orders(
            &mut *pg.acquire().await.unwrap(),
            boot_shard(user),
            &restored,
        )
        .await
        .unwrap();
        assert_eq!(
            runtime_meta(&restored, order as u64)
                .unwrap()
                .remaining_margin_atoms,
            BUY_MARGIN
        );
        assert!(
            runtime_meta(&restored, trigger as u64).is_none(),
            "a trigger row is never a live order"
        );
        cleanup_boot_user(&pg, user).await;
    }

    /// Both modes: an open order whose fills disagree with its trades rows
    /// (as after a PG-seeded engine reused trade ids) does not stop the
    /// boot. It is restored with its full initial margin (never below what
    /// it still holds) and counted; the others as usual.
    #[tokio::test]
    async fn preload_restores_an_inconsistent_order_with_its_full_margin() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let (broken, fine) = (boot_order_id(), boot_order_id());
        // 0.01 of 0.02 filled, but no trades row.
        insert_order(
            &pg,
            broken,
            user,
            lightning_model::OrderStatus::PartiallyFilled,
            2 * ONE_USDT / 100,
            ONE_USDT / 100,
        )
        .await;
        insert_order(
            &pg,
            fine,
            user,
            lightning_model::OrderStatus::Open,
            ONE_USDT / 100,
            0,
        )
        .await;

        let counted = crate::runtime::orders::ORDERS_RESTORED_WITH_FULL_MARGIN
            .load(std::sync::atomic::Ordering::Relaxed);
        let restored = OrderIndex::default();
        let result = preload_open_orders(
            &mut *pg.acquire().await.unwrap(),
            boot_shard(user),
            &restored,
        )
        .await;
        cleanup_boot_user(&pg, user).await;
        result.expect("an inconsistent order must not refuse the boot");
        assert_eq!(
            runtime_meta(&restored, broken as u64)
                .unwrap()
                .remaining_margin_atoms,
            2 * BUY_MARGIN
        );
        assert_eq!(
            runtime_meta(&restored, fine as u64)
                .unwrap()
                .remaining_margin_atoms,
            BUY_MARGIN
        );
        assert!(
            crate::runtime::orders::ORDERS_RESTORED_WITH_FULL_MARGIN
                .load(std::sync::atomic::Ordering::Relaxed)
                > counted,
            "the fallback is counted"
        );
    }

    /// An open order in a symbol this build does not list refuses the boot
    /// in both modes: its margin and its fills cannot be computed.
    #[tokio::test]
    async fn preload_refuses_an_open_order_in_an_unlisted_symbol() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let order = boot_order_id();
        insert_order(
            &pg,
            order,
            user,
            lightning_model::OrderStatus::Open,
            ONE_USDT / 100,
            0,
        )
        .await;
        sqlx::query("INSERT INTO symbols (symbol, base_asset, quote_asset, active) VALUES ('ZZZ_USDT', 'X', 'USDT', FALSE) ON CONFLICT (symbol) DO NOTHING").execute(&pg).await.unwrap();
        sqlx::query("UPDATE orders SET instrument_id = instrument_id_of('ZZZ_USDT') WHERE id = $1")
            .bind(order)
            .execute(&pg)
            .await
            .unwrap();

        let error = preload_open_orders(
            &mut *pg.acquire().await.unwrap(),
            boot_shard(user),
            &OrderIndex::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("ZZZ_USDT") && error.contains(&order.to_string()),
            "{error}"
        );
        cleanup_boot_user(&pg, user).await;
    }

    /// The persisted trading account of `user`: `cash` with `order_margin`
    /// reserved, at `version`.
    async fn insert_risk_account(
        pg: &sqlx::PgPool,
        user: i64,
        cash: i64,
        order_margin: i64,
        version: i64,
    ) {
        sqlx::query(
            "INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms,
                                        status, cash_atoms, version)
             VALUES ($1, $2, 0, $3, 'normal', $2, $4)",
        )
        .bind(user)
        .bind(cash)
        .bind(order_margin)
        .bind(version)
        .execute(pg)
        .await
        .unwrap();
    }

    /// The boot sequence of async_main: hydrate, restore the open orders
    /// and re-deliver the Pending transfers.
    async fn boot_user_shard(
        pg: &sqlx::PgPool,
        user: i64,
    ) -> (
        Arc<lightning_domain::risk::RiskEngine>,
        crossbeam_queue::ArrayQueue<PersistFrame>,
    ) {
        let engine = lightning_domain::risk::RiskEngine::new();
        let queue = crossbeam_queue::ArrayQueue::new(16);
        let transfers = crate::transfer::TransferService::new(
            crate::gateway_link::new_user_locks(),
            Default::default(),
        );
        let shard = boot_shard(user);
        crate::transfer::sweep::hydrate_and_redeliver(
            &engine,
            pg,
            shard,
            shard.unwrap(),
            &transfers,
            &queue,
            &OrderIndex::default(),
            false,
        )
        .await
        .unwrap();
        (engine, queue)
    }

    /// Order 1 is open, order 2 was cancelled in PostgreSQL by the engine
    /// with no event; the account was persisted with both reserved. Boot
    /// keeps only order 1's margin, persists that with a newer version,
    /// and only then re-delivers a Pending transfer out that needs it.
    #[tokio::test]
    async fn boot_rebuilds_order_margin_from_the_restored_open_orders() {
        use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        let (open, cancelled) = (boot_order_id(), boot_order_id());
        insert_order(
            &pg,
            open,
            user,
            lightning_model::OrderStatus::Open,
            ONE_USDT / 100,
            0,
        )
        .await;
        insert_order(
            &pg,
            cancelled,
            user,
            lightning_model::OrderStatus::Canceled,
            ONE_USDT / 100,
            0,
        )
        .await;
        insert_risk_account(&pg, user, 100 * ONE_USDT, 2 * BUY_MARGIN, 5).await;
        sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 0, 0)")
            .bind(user)
            .execute(&pg)
            .await
            .unwrap();
        // Transferable is 0 with both orders' margin and 50 with order 1's.
        let Begin::Created(transfer) = TransferRepository::new(&pg)
            .begin_to_funding(user, 30 * ONE_USDT, "boot-margin-1")
            .await
            .unwrap()
        else {
            panic!("expected a new transfer row");
        };

        let (engine, queue) = boot_user_shard(&pg, user).await;

        let view = engine.account_view(user).unwrap();
        assert_eq!(view.order_margin, BUY_MARGIN);
        assert_eq!(
            (view.available, view.transferable),
            (20 * ONE_USDT, 20 * ONE_USDT)
        );
        let frames: Vec<_> = std::iter::from_fn(|| queue.pop()).collect();
        assert_eq!(frames.len(), 2, "account snapshot, then the transfer");
        let snapshot = frames[0]
            .as_risk_account_set()
            .expect("account snapshot first");
        let (uid, order_margin, cash, version) = (
            snapshot.user_id,
            snapshot.order_margin_atoms,
            snapshot.cash_atoms,
            snapshot.version,
        );
        assert_eq!(
            (uid, order_margin, cash, version),
            (user, BUY_MARGIN, 100 * ONE_USDT, 6)
        );
        let applied = frames[1]
            .as_transfer_applied()
            .expect("transfer re-delivered");
        let (tid, order_margin, version) = (
            applied.transfer_id,
            applied.account.order_margin_atoms,
            applied.account.version,
        );
        assert_eq!((tid, order_margin, version), (transfer.id, BUY_MARGIN, 7));

        let _ = sqlx::query("DELETE FROM transfers WHERE user_id = $1")
            .bind(user)
            .execute(&pg)
            .await;
        let _ = sqlx::query("DELETE FROM accounts WHERE user_id = $1")
            .bind(user)
            .execute(&pg)
            .await;
        cleanup_boot_user(&pg, user).await;
    }

    /// A quick restart: pg-writer lands the dead process's order row after
    /// the open orders were read but before the hydrate (the account
    /// snapshot that reserves its margin came first). Boot must keep it.
    #[tokio::test]
    async fn boot_keeps_an_order_row_that_lands_before_the_hydrate() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        insert_risk_account(&pg, user, 100 * ONE_USDT, BUY_MARGIN, 2).await;
        // Lands where async_main used to have read the open orders already.
        insert_order(
            &pg,
            boot_order_id(),
            user,
            lightning_model::OrderStatus::Open,
            ONE_USDT / 100,
            0,
        )
        .await;

        let (engine, _) = boot_user_shard(&pg, user).await;
        let order_margin = engine.account_view(user).unwrap().order_margin;
        cleanup_boot_user(&pg, user).await;
        assert_eq!(order_margin, BUY_MARGIN);
    }

    /// Several desks each hydrate every account, but a desk rebuilds and
    /// persists only the accounts it owns (the owner rule of the Pending
    /// transfers); another desk's account keeps what was hydrated.
    #[tokio::test]
    async fn boot_rebuilds_only_the_accounts_this_process_owns() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        // Shard counts no other test uses; 2n fits the u16 owner count.
        const N: u16 = 30_011;
        let n = i64::from(N);
        let owned = boot_user(&pg).await;
        // Same hydrate shard (mod n), the other owner (mod 2n).
        let other = owned + n;
        sqlx::query("INSERT INTO users (id, email, password_hash) VALUES ($1, $2, 'x')")
            .bind(other)
            .bind(format!("oms_preload_other_{}@lightning.test", nanos()))
            .execute(&pg)
            .await
            .unwrap();
        for user in [owned, other] {
            insert_risk_account(&pg, user, 100 * ONE_USDT, 40 * ONE_USDT, 3).await;
        }

        let engine = lightning_domain::risk::RiskEngine::new();
        let queue = crossbeam_queue::ArrayQueue::new(16);
        let transfers = crate::transfer::TransferService::new(
            crate::gateway_link::new_user_locks(),
            Default::default(),
        );
        let shard = ((owned % n) as u16, N);
        let owner = ((owned % (2 * n)) as u16, 2 * N);
        crate::transfer::sweep::hydrate_and_redeliver(
            &engine,
            &pg,
            Some(shard),
            owner,
            &transfers,
            &queue,
            &OrderIndex::default(),
            false,
        )
        .await
        .unwrap();

        let order_margin = |user| engine.account_view(user).unwrap().order_margin;
        let snapshots: Vec<i64> = std::iter::from_fn(|| queue.pop())
            .filter_map(|f| f.as_risk_account_set().map(|a| a.user_id))
            .collect();
        for user in [owned, other] {
            cleanup_boot_user(&pg, user).await;
        }
        assert_eq!(
            (order_margin(owned), order_margin(other)),
            (0, 40 * ONE_USDT)
        );
        assert_eq!(snapshots, vec![owned]);
    }

    /// No open order left: a stale persisted order margin goes to 0.
    #[tokio::test]
    async fn boot_clears_a_stale_order_margin_without_open_orders() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = boot_user(&pg).await;
        insert_order(
            &pg,
            boot_order_id(),
            user,
            lightning_model::OrderStatus::Canceled,
            ONE_USDT / 100,
            0,
        )
        .await;
        insert_risk_account(&pg, user, 100 * ONE_USDT, 40 * ONE_USDT, 3).await;

        let (engine, queue) = boot_user_shard(&pg, user).await;

        let view = engine.account_view(user).unwrap();
        assert_eq!((view.order_margin, view.available), (0, 100 * ONE_USDT));
        let snapshot = queue
            .pop()
            .and_then(|f| f.as_risk_account_set())
            .expect("account snapshot");
        let (order_margin, version) = (snapshot.order_margin_atoms, snapshot.version);
        assert_eq!((order_margin, version), (0, 4));
        assert!(queue.is_empty());
        cleanup_boot_user(&pg, user).await;
    }
}

/// Whether the 10 ms tick may run ADL for the symbol now. ADL closes
/// counterparties at the bankruptcy price, so for a posted mark it waits
/// while that mark is stale or disputed (plain liquidation keeps using
/// it). Once it may run, bankrupt holders that are solvent again at the
/// current posted mark are first moved back to MarginCall, so a deferral
/// never deleverages on the old verdict. Depth marks are not gated.
fn adl_ready(engine: &lightning_domain::risk::RiskEngine, symbol: &[u8; 16]) -> bool {
    if !engine.mark_is_posted(lightning_transport::wire::instruments::ensure(&symbol)) {
        return !engine.has_feed_marks();
    }
    if engine.liquidation_mark_ticks(lightning_transport::wire::instruments::ensure(&symbol), std::time::Duration::MAX).is_none() {
        return false;
    }
    engine.reprieve_solvent_bankrupts(lightning_transport::wire::instruments::ensure(&*symbol));
    true
}

/// Why the 10 ms risk tick must not send a liquidation order, if it must
/// not. B4 (no `INDEX_SOURCES`) and B5 (depth mark older than
/// `MARK_FREEZE_THRESHOLD_SECS`) guard marks taken from the depth mid. A
/// posted mark is the index itself, so neither applies; a stale posted
/// mark keeps liquidating on its last value (deliberate; the tick logs it).
fn liquidation_gate(
    posted: bool,
    index_sources_empty: bool,
    depth_mark_stale: bool,
) -> Option<&'static str> {
    if posted {
        None
    } else if index_sources_empty {
        // B4: no real index price source — raw mid is untrustworthy.
        Some("liquidation skipped: INDEX_SOURCES is empty, mark price unreliable")
    } else if depth_mark_stale {
        // B5: stale mark price — avoid triggering at an outdated price.
        Some("mark price frozen for symbol -- skipping liquidation check")
    } else {
        None
    }
}

/// Single desk: apply a funding settlement of this engine's positions in
/// memory and push the changed accounts. Only the per-user deltas: the
/// residue is posted to the fund by pg-writer with the FundingSettled
/// frame, and adding it to the engine's unpublished fund changes would
/// post it twice.
fn apply_desk_funding(
    engine: &lightning_domain::risk::RiskEngine,
    user_tx: &crate::entry::rest::UserTxRegistry,
    settlement: &lightning_domain::risk::funding::FundingSettlement,
) {
    for (user_id, amount) in settlement.account_totals() {
        lightning_domain::risk::funding::apply_delta_in_memory(engine, user_id, amount);
        crate::risk::account_push::push_stored(user_tx, engine, user_id);
    }
}

pub fn run(oms: Option<crate::gateway_link::Config>) -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    lightning_infra::util::install_panic_hook();
    // Before any thread starts (see os::pin_malloc_thresholds).
    pin_malloc_thresholds();
    raise_nofile_limit();
    // A 40K run usually starts 4 desk-server processes on one host. Defaulting
    // each process to 8 Tokio workers creates 32 scheduler threads before the
    // Aeron spin threads even start, which preempts the matching thread. Keep
    // the default small; override with TOKIO_WORKER_THREADS when a desk owns
    // more cores.
    let worker_threads: usize = std::env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2);
    // event_interval: how many task polls between I/O driver checks (default 61).
    // Lower values reduce WS frame wake latency at the cost of more epoll syscalls.
    // 7 is a practical balance; set to 1 for minimum latency on a dedicated server.
    let event_interval: u32 = std::env::var("TOKIO_EVENT_INTERVAL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(7);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .event_interval(event_interval)
        .enable_all()
        .build()?;
    runtime.block_on(async_main(oms))
}

async fn async_main(oms: Option<crate::gateway_link::Config>) -> anyhow::Result<()> {
    let persist_config = redpandalink::persist::Config::load()?;
    let external_funding = oms.is_some() && std::env::var_os("FUNDING_CONFIG").is_some();
    // Order, funding, ADL, mark and depth paths look up every configured
    // symbol with SymbolRules::for_symbol: refuse to start without rules.
    let mut catalog = match &oms {
        Some(config) => crate::catalog::Orders::start(config.worker_count()).await?,
        None => None,
    };
    let risk_tiers = Arc::new(crate::catalog::LeverageLimits::load(
        catalog.as_ref().map(|c| c.approved.as_ref()),
    )?);
    let configured = match &catalog {
        Some(c) => c.approved.listed_instruments()
            .map(|i| i.symbol.as_str()).collect::<Vec<_>>().join(","),
        None => std::env::var("SYMBOLS").unwrap_or_else(|_| "ETH_USDT,BTC_USDT,SOL_USDT".to_string()),
    };
    if let Some(symbol) = lightning_domain::symbol_rules::first_unlisted(
        configured
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        anyhow::bail!("SYMBOLS lists {symbol:?}, which has no symbol rules");
    }
    let database_url = db::database_url_from_env()
        .unwrap_or_else(|| "postgres://user:password@localhost:5432/mydb".to_string());
    let port = std::env::var("DESK_PORT").unwrap_or_else(|_| "4003".to_owned());
    let oms_mode = oms.is_some();
    let fund = lightning_storage::pg::insurance::Policy::load()?;
    if oms_mode && fund.is_none() {
        lightning_domain::risk::adl_guard::require_from_env(&["LIQUIDATOR_VALIDATE_ADL", "LIQUIDATOR_PREPARE_ADL"])
            .map_err(|message| anyhow::anyhow!(message))?;
    }
    anyhow::ensure!(fund.is_none() || oms_mode, "insurance control requires OMS");
    let external_adl = fund.is_some() || oms_mode
        && std::env::var("LIQUIDATOR_VALIDATE_ADL").as_deref() == Ok("1")
        && std::env::var("LIQUIDATOR_PREPARE_ADL").as_deref() == Ok("1");
    anyhow::ensure!(!external_adl || (
        std::env::var("LIQUIDATOR_COMMAND_CHANNEL").is_ok_and(|channel| !channel.trim().is_empty())),
        "ADL preparation requires external liquidation");
    let oms_shard = oms
        .as_ref()
        .map(|config| (config.shard, config.shard_count));
    let owns_user = move |uid| {
        oms_shard.is_none_or(|(shard, count)| uid > 0 && uid % i64::from(count) == i64::from(shard))
    };
    let desk_id = match &oms {
        Some(config) => u64::from(config.shard),
        None => std::env::var("DESK_ID").map_or(Ok(0), |id| id.parse::<u64>())?,
    };
    let id_owner = crate::order_ids::lock(&database_url, desk_id).await?;
    let public_market_data_enabled = std::env::var("DESK_PUBLIC_MARKET_DATA")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    tracing::info!("Connecting to database…");
    let pool = db::create_pool(&database_url).await?;
    db::run_migrations(&pool).await?;
    lightning_domain::counter_shard::check_directory(&pool).await?;
    // The persist frames name an instrument by id: every configured symbol needs one.
    let instrument_rows = match &catalog {
        Some(c) => c.approved.instruments().iter()
            .map(|i| (i.instrument_id as i32, i.symbol.clone())).collect(),
        None => db::load_instrument_rows(&pool).await?,
    };
    lightning_transport::wire::instruments::install_rows(instrument_rows)
        .map_err(|e| anyhow::anyhow!("instrument ids: {e}"))?;
    for symbol in configured.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        anyhow::ensure!(
            lightning_transport::wire::instruments::id_of(&lightning_transport::wire::persist_event::pack_str(symbol)) != 0,
            "SYMBOLS lists {symbol:?}, which has no symbols.instrument_id"
        );
    }
    if let Some((shard, _)) = oms_shard {
        liquidator_link::invalidate_old_adl_preparations(&pool, shard).await?;
    }
    lightning_storage::pg::insurance::configure(&pool, fund).await?;
    tracing::info!("Migrations applied");

    // Ensure the market-maker robot account and its API key exist.
    if oms_shard.is_none_or(|(shard, _)| shard == 0) {
        let robot_api_key = std::env::var("ROBOT_API_KEY")
            .unwrap_or_else(|_| "robot_ak_2026_lightningx".to_string());
        match lightning_domain::user::user_service::ensure_robot_api_key(
            &pool,
            "robot@lightningx.exchange",
            "robot_secret_2026",
            &robot_api_key,
            "Market Maker Robot",
        )
        .await
        {
            Ok(uid) => {
                tracing::info!("Robot account ready (user_id={uid}, api_key={robot_api_key})")
            }
            Err(e) => tracing::warn!("Robot account setup failed: {e}"),
        }
    }

    // Pre-sized so they do not rehash on the order threads (see hot_maps).
    // Only a single desk forwards orders between counter shards.
    let forwarded_capacity = if oms_mode {
        0
    } else {
        hot_maps::HOT_MAP_CAPACITY
    };
    // Filled by the boot hydrate, from the same snapshot as the accounts.
    let open_order_meta: std::sync::Arc<crate::runtime::OrderIndex<OrderRuntimeMeta>> =
        std::sync::Arc::new(OrderIndex::with_capacity(hot_maps::HOT_MAP_CAPACITY));
    let forwarded_order_origin: std::sync::Arc<DashMap<u64, u16>> =
        std::sync::Arc::new(DashMap::with_capacity(forwarded_capacity));
    let forwarded_public_to_engine: std::sync::Arc<DashMap<u64, u64>> =
        std::sync::Arc::new(DashMap::with_capacity(forwarded_capacity));
    let forwarded_engine_to_public: std::sync::Arc<DashMap<u64, u64>> =
        std::sync::Arc::new(DashMap::with_capacity(forwarded_capacity));
    // ── Aeron setup ───────────────────────────────────────────────────────────
    let client = Arc::new(
        AeronClient::new(&aeron_dir())
            .map_err(|e| anyhow::anyhow!("Aeron init failed: {:?}", e))?,
    );
    let counter_forward_cmd_client = Arc::new(
        AeronClient::new(&aeron_dir())
            .map_err(|e| anyhow::anyhow!("CounterForward cmd Aeron init failed: {:?}", e))?,
    );
    let counter_forward_resp_client = Arc::new(
        AeronClient::new(&aeron_dir())
            .map_err(|e| anyhow::anyhow!("CounterForward resp Aeron init failed: {:?}", e))?,
    );
    let response_stream_id = order_update_stream_for_desk(desk_id as u16);

    // PR2 dual-write: every DB-worker mutation also publishes the
    // corresponding PersistEvent to the persist Aeron stream, so the
    // (independent) redis-writer consumer keeps Redis L1 in sync.
    let risk_engine = lightning_domain::risk::RiskEngine::new();
    let marks = Arc::new(if oms.is_some() {
        crate::mgmt::Marks::load(&configured, &risk_engine, catalog.as_ref()).await?
    } else {
        crate::mgmt::Marks::new(&configured)
    });
    let persist_queue_cap: usize = std::env::var("PERSIST_QUEUE_CAP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1 << 20); // 1_048_576
    let persist_pub: Arc<crossbeam_queue::ArrayQueue<PersistFrame>> =
        Arc::new(crossbeam_queue::ArrayQueue::new(persist_queue_cap));
    {
        let persist_rx = persist_pub.clone();
        let insurance_changes = Arc::clone(&risk_engine);
        use lightning_transport::wire::persist_event::{PersistKind, FRAME_SIZE};
        let mut batch = persist_config.batch(FRAME_SIZE);
        let secondary = persist_config.multi_partition() && desk_id != 0;
        let redpanda = persist_config
            .sender(desk_id as u16, oms_shard.map_or(1, |(_, count)| count))?
            .map(Arc::new);
        if let Some(sender) = redpanda.clone() {
            tracing::warn!("Redpanda persistence disables stream 30 updates to redis-writer and liquidator");
            let queue = Arc::clone(&persist_pub);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    tracing::info!(
                        queue_depth = queue.len(),
                        redpanda_in_flight = sender.in_flight(),
                        "OMS persistence backlog"
                    );
                }
            });
        }
        let mut aeron_publisher = if persist_config.aeron() {
            let persist_client = if oms_mode {
                Arc::new(AeronClient::new(&aeron_dir())?)
            } else {
                client.clone()
            };
            Some(PersistPublisher::with_session(
                persist_client, PERSIST_CHANNEL, PERSIST_STREAM, oms_mode,
            ).map_err(|e| anyhow::anyhow!("PersistPublisher: {}", e))?)
        } else {
            None
        };
        tracing::info!(aeron = aeron_publisher.is_some(), redpanda = redpanda.is_some(), "OMS persistence outputs");
        let funding_pub = if oms_shard.is_some_and(|(id, _)| id == 0) && !external_funding {
            let funding_client = AeronClient::new(&aeron_dir())?;
            let publisher = funding_client.add_exclusive_publication(
                "aeron:ipc",
                lightning_transport::aeron::aeron_channels::OMS_FUNDING_STREAM,
            )?;
            Some((funding_client, publisher))
        } else {
            None
        };
        let persist_spin = std::env::var("PERSIST_SPIN")
            .map(|v| v == "1")
            .unwrap_or(false);
        let thread_name_persist = format!("d{desk_id}-persist");
        std::thread::Builder::new()
            .name(thread_name_persist.clone())
            .spawn(move || {
                pin_current_thread_to_core("DESK_PERSIST_CORE", &thread_name_persist);
                // Journal: record the persist stream on the Aeron Archive
                // when EXCHANGE_ARCHIVE_CONTROL is set. Uses a DEDICATED
                // AeronClient owned by this thread (repo convention: one
                // client per thread) so the archive control session never
                // races another thread's conductor (see aeron-wrapper
                // archive threading contract). Control traffic happens only
                // here at startup; the recording itself is maintained by the
                // archive driver. The handle must stay alive.
                let mut _journal_recorder =
                    match lightning_transport::aeron::journal::archive_config_from_env() {
                        Some(cfg) => {
                            let journal_client = std::sync::Arc::new(
                                aeron_wrapper::AeronClient::new(&aeron_dir())
                                    .expect("journal AeronClient"),
                            );
                            match lightning_transport::aeron::journal::JournalRecorder::start(
                                &journal_client,
                                &cfg,
                                PERSIST_CHANNEL,
                                PERSIST_STREAM,
                            ) {
                                // Keep the dedicated client alive alongside the recorder.
                                Ok(r) => Some((r, journal_client)),
                                Err(e) => {
                                    // Journaling was explicitly requested:
                                    // silently degrading durability is worse
                                    // than failing loudly.
                                    panic!("journal recording requested but failed: {e}");
                                }
                            }
                        }
                        None => None,
                    };
                let mut idle_us: u64 = 10;
                let journal_retention =
                    lightning_transport::aeron::journal::retention_hours_from_env();
                let mut last_journal_purge = std::time::Instant::now();
                // Per-publisher monotonic sequence, assigned here — the single
                // drain point — so consumers can checkpoint (publisher_id, seq)
                // and dedup on replay/restart.
                //
                // Seeded from wall-clock nanos so a restarted desk always
                // resumes ABOVE its previous range (frames/sec << ns/sec by
                // many orders of magnitude): a fresh process can never emit
                // sequences the consumers' checkpoints would discard as dups.
                // Consumers treat a huge forward jump as a publisher restart,
                // not a loss gap.
                let mut persist_publish_retries = 0u64;
                let seed: u64 = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(1);
                let mut sequences = [seed; 4];
                let mut last_idle_notice = std::time::Instant::now();
                loop {
                    if oms_mode && let Some(persist_publisher) = aeron_publisher.as_mut() {
                        persist_publisher.do_work();
                    }
                    if let Some((funding_client, _)) = funding_pub.as_ref() {
                        funding_client.do_work();
                    }
                    let mut did_work = false;
                    while let Some(frame) = persist_rx.pop() {
                        did_work = true;
                        let Some(mut sequenced) = crate::risk::risk_persist::fund_frame_for_publish(
                            &insurance_changes,
                            frame,
                        ) else {
                            continue;
                        };
                        // Each independently consumed group has its own sequence floor.
                        let group = if redpanda.is_some() {
                            sequenced.kind().expect("typed OMS persistence frame").group()
                        } else {
                            lightning_model::PersistGroup::Ledger
                        };
                        let refresh = sequenced.kind == PersistKind::LiquidatorRefresh as u8;
                        if refresh && redpanda.is_some() {
                            continue;
                        }
                        let marker = secondary && sequenced.as_funding_settled().is_some();
                        let seq = &mut sequences[group as usize];
                        if !marker && !refresh {
                            *seq += 1;
                        }
                        sequenced.publisher_id = if redpanda.is_some() {
                            group.publisher(desk_id as u16)
                        } else {
                            desk_id as u16
                        };
                        sequenced.seq = if refresh { 0 } else { *seq };
                        if let (Some(sender), Some(batch)) = (&redpanda, &mut batch) {
                            let standalone = matches!(sequenced.kind(), Some(PersistKind::FundingSettled | PersistKind::AdlPrepare));
                            if let Err(error) = batch.push(group, sequenced.as_bytes(), standalone, &mut |g, b| sender.send(g, b)) {
                                tracing::error!(%error, persist_seq = *seq, "fatal Redpanda persistence error");
                                std::process::exit(1);
                            }
                        } else if let Some(persist_publisher) = aeron_publisher.as_mut() {
                            loop {
                                use lightning_transport::TransportError;
                                match persist_publisher.publish(&sequenced) {
                                    Ok(()) => break,
                                    Err(
                                        err @ (TransportError::BackPressured
                                        | TransportError::Disconnected),
                                    ) => {
                                        if oms_mode {
                                            persist_publisher.do_work();
                                        }
                                        persist_publish_retries += 1;
                                        if persist_publish_retries == 1
                                            || persist_publish_retries % 10_000 == 0
                                        {
                                            tracing::warn!(
                                                ?err,
                                                retries = persist_publish_retries,
                                                "waiting to publish persisted frame"
                                            );
                                        }
                                        std::thread::sleep(std::time::Duration::from_micros(50));
                                    }
                                    Err(TransportError::Closed) => panic!("persist publication closed"),
                                }
                            }
                        }
                        if let Some((funding_client, publisher)) = funding_pub.as_ref()
                            && sequenced.as_funding_settled().is_some()
                        {
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_secs(2);
                            let frame_bytes = sequenced.as_bytes();
                            while let Err(error) = publisher.claim_and_write(frame_bytes.len(), |claim| {
                                claim.copy_from_slice(frame_bytes);
                            }) {
                                if std::time::Instant::now() >= deadline {
                                    panic!(
                                        "funding decision could not reach OMS subscribers: {error}"
                                    );
                                }
                                funding_client.do_work();
                                std::thread::sleep(std::time::Duration::from_micros(50));
                            }
                        }
                    }
                    if did_work && let (Some(sender), Some(batch)) = (&redpanda, &mut batch)
                        && let Err(error) = batch.flush(&mut |g, b| sender.send(g, b))
                    {
                        tracing::error!(%error, "fatal Redpanda batch publish error");
                        std::process::exit(1);
                    }
                    // Journal retention: purge stopped recordings beyond the
                    // horizon, hourly, on this (archive-owning) thread.
                    if let (Some(hours), Some((recorder, _))) =
                        (journal_retention, _journal_recorder.as_mut())
                    {
                        if last_journal_purge.elapsed().as_secs() >= 3600 {
                            last_journal_purge = std::time::Instant::now();
                            let cutoff = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0)
                                - (hours as i64) * 3_600_000;
                            match recorder.purge_stopped_before("ipc", PERSIST_STREAM, cutoff) {
                                Ok((0, _)) => {}
                                Ok((n, seg)) => tracing::info!(
                                    "journal retention: purged {n} recording(s), {seg} segment(s)"
                                ),
                                Err(e) => tracing::warn!("journal retention failed: {e}"),
                            }
                        }
                    }
                    if !did_work {
                        // Idle shards have no next durable frame to reveal their
                        // sequence. A lost watermark is replaced on the next tick.
                        if oms_mode && let Some(publisher) = aeron_publisher.as_mut()
                            && last_idle_notice.elapsed() >= std::time::Duration::from_secs(1)
                        {
                            last_idle_notice = std::time::Instant::now();
                            let last = sequences[lightning_model::PersistGroup::Ledger as usize];
                            let notice = PersistFrame::idle_watermark(desk_id as u16, if last == seed { 0 } else { last });
                            let _ = publisher.publish(&notice);
                        }
                        if persist_spin {
                            std::hint::spin_loop();
                        } else {
                            std::thread::sleep(std::time::Duration::from_micros(idle_us));
                            idle_us = (idle_us * 2).min(500);
                        }
                    } else {
                        idle_us = 10;
                    }
                }
            })?;
    }

    // Per-symbol order publishers: each symbol routes to its own Aeron stream so the
    // matching threads never share a stream and there is zero HOL blocking between symbols.
    let symbols_env = &configured;
    let order_client = if oms_mode {
        Arc::new(AeronClient::new(&aeron_dir())?)
    } else {
        client.clone()
    };
    let order_pubs: std::collections::HashMap<String, DeskOrderPublisher> = symbols_env
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|sym| {
            let stream = orders_stream_for_symbol(&sym);
            let pub_ = DeskOrderPublisher::new(order_client.clone(), &orders_channel(), stream)
                .unwrap_or_else(|e| panic!("DeskOrderPublisher({sym}): {e}"));
            (sym, pub_)
        })
        .collect();

    let return_client = if oms_mode {
        Arc::new(AeronClient::new(&aeron_dir())?)
    } else {
        client.clone()
    };
    let mut order_update_sub = Some(
        DeskOrderUpdateSubscriber::new(
            return_client.clone(),
            &order_update_channel(),
            response_stream_id,
        )
        .map_err(|e| anyhow::anyhow!("DeskOrderUpdateSubscriber: {}", e))?,
    );

    let counter_forward_cmd_sub = if oms_mode {
        None
    } else {
        Some(
            CounterForwardSubscriber::new(
                counter_forward_cmd_client.clone(),
                &counter_forward_channel(),
                counter_forward_cmd_stream_for_desk(desk_id as u16),
            )
            .map_err(|e| anyhow::anyhow!("CounterForward cmd subscriber: {}", e))?,
        )
    };
    let mut counter_forward_resp_sub = if oms_mode {
        None
    } else {
        Some(
            CounterForwardSubscriber::new(
                counter_forward_resp_client.clone(),
                &counter_forward_channel(),
                counter_forward_resp_stream_for_desk(desk_id as u16),
            )
            .map_err(|e| anyhow::anyhow!("CounterForward resp subscriber: {}", e))?,
        )
    };

    let mut trade_sub = Some(
        DeskTradeSubscriber::new(return_client, &trade_channel(), TRADE_STREAM)
            .map_err(|e| anyhow::anyhow!("DeskTradeSubscriber: {e}"))?,
    );
    let depth_sub = if public_market_data_enabled {
        Some(
            DeskDepthSubscriber::new(
                client.clone(),
                &depth_channel(),
                DEPTH_STREAM,
                DEPTH50_STREAM,
                LEVEL2_STREAM,
            )
            .map_err(|e| anyhow::anyhow!("DeskDepthSubscriber: {}", e))?,
        )
    } else {
        tracing::info!("desk-server public market-data path disabled; use market-data-gateway");
        None
    };

    tracing::info!("Aeron subscribers and publisher created");

    // ── Latency tracer (optional — disabled if is not running) ────────
    // Gated by TRACER_ENABLED env (default = off). Each hot-path call site
    // pays one `if let Some` check either way, but when the env is "0" we
    // never spawn the Aeron publisher + drain thread + per-msg mpsc send.
    // At 400K conns the live tracer drove desk-server recv-spin into a
    // 300×-slower regime (see exchange_engine.rs comment); leaving it off
    // by default and flipping on for diagnosis.
    lightning_transport::trace::start(lightning_transport::trace::Role::Oms);
    // The per-order path tracing above (`TRACER_ENABLED`) replaces this beacon
    // client; the old one now needs its own switch so the two never share an
    // instance id.
    let tracer = if std::env::var("LEGACY_TRACER_ENABLED")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        spawn_tracer(
            &aeron_dir(),
            METRICS_CHANNEL,
            METRICS_STREAM,
            DESK_INSTANCE_ID,
        )
        .map(Arc::new)
    } else {
        None
    };
    if tracer.is_some() {
        tracing::info!(
            "Exchange tracer connected (instance_id={})",
            DESK_INSTANCE_ID
        );
    }

    // ── Command channel: async WS handlers → Aeron spin thread ───────────────
    // Lock-free MPMC bounded ring. AeronCmd is ~2 KB (SmallVec inline storage),
    // so 65 536 slots = ~128 MB — enough to absorb a 10 K-connection burst
    // while still bounded. Old default was 5 M × 2 KB = 9.8 GB (!).
    // Override via AERON_CMD_CAP env.
    let aeron_cmd_cap: usize = std::env::var("AERON_CMD_CAP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(65_536);
    let aeron_cmd_ring: std::sync::Arc<crossbeam_queue::ArrayQueue<AeronCmd>> =
        std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(aeron_cmd_cap));
    let aeron_cmd_tx = aeron_cmd_ring.clone();
    let aeron_cmd_rx = aeron_cmd_ring;
    // Clone for DB worker so it can cancel orders when fund freeze fails post-ACCEPTED.
    let db_worker_aeron_tx = aeron_cmd_tx.clone();

    let liquidation_transport = if oms_shard.is_some() {
        liquidator_link::CommandTransport::configured(catalog.as_ref())?
    } else {
        None
    };
    // Keep enough room for the burst carried by one incoming command term.
    let priority_slots = liquidation_transport.as_ref().map_or(aeron_cmd_cap, |input| input.slots);
    let liq_cmd_ring = Arc::new(PriorityOrders::new(priority_slots));
    tracing::info!(slots = priority_slots,
        payload_bytes = priority_slots * size_of::<lightning_transport::NewOrderRequest>(),
        "OMS priority order backlog allocated");
    let liq_cmd_tx = liq_cmd_ring.clone();
    let liq_cmd_rx = liq_cmd_ring;

    let counter_forward_cap: usize = std::env::var("COUNTER_FORWARD_CAP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(65_536);
    let counter_forward_ring: std::sync::Arc<
        crossbeam_queue::ArrayQueue<lightning_transport::aeron::counter_forward::CounterForwardMsg>,
    > = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(counter_forward_cap));
    let counter_forward_tx = counter_forward_ring.clone();
    let counter_forward_rx = counter_forward_ring;

    let next_order_id = crate::order_ids::start(id_owner, desk_id, pool.clone()).await?;

    // ── Shared state ──────────────────────────────────────────────────────────
    // read_pool must be created first: its market_senders() initialise MarketFanout.
    let read_pool = std::sync::Arc::new(crate::conn::read_actor::ReadActorPool::new());
    let market_fanout = std::sync::Arc::new(crate::entry::rest::MarketFanout::new_with_actors(
        read_pool.market_senders(),
    ));

    let valid_symbols: std::collections::HashSet<String> = order_pubs.keys().cloned().collect();

    // Redis L1: cheap multiplexed conn for REST read fallback. If REDIS_URL is
    // unreachable at boot, leave it as None — handlers transparently fall
    // back to the existing PG path. We do NOT block startup on Redis.
    let redis_conn: Option<redis::aio::MultiplexedConnection> = {
        let url =
            std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
        match redis::Client::open(url.clone()) {
            Ok(client) => match client.get_multiplexed_async_connection().await {
                Ok(mut c) => match redis::cmd("PING").query_async::<String>(&mut c).await {
                    Ok(_) => {
                        tracing::info!("Redis L1 reader attached: {url}");
                        Some(c)
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Redis PING failed at {url}: {e} — REST will fall back to PG"
                        );
                        None
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        "Redis connect failed at {url}: {e} — REST will fall back to PG"
                    );
                    None
                }
            },
            Err(e) => {
                tracing::warn!("Invalid REDIS_URL '{url}': {e} — REST will fall back to PG");
                None
            }
        }
    };

    // S1.4: trading accounts are never seeded from the wallet; at boot they
    // come only from durable margin state. Rows in
    // risk_accounts/positions are authoritative — a desk that died with
    // open positions comes back field-equivalent (mark price re-converges
    // within one tick). Refusing to start on hydrate failure is deliberate:
    // trading against silently-forgotten positions is the one unrecoverable
    // mistake here.
    // Startup-race guard: let pg-writer finish catching up the journal
    // tail before reading the margin tables (stale hydrate = trading
    // against forgotten fills). Quiet floors twice in a row ≈ caught up.
    if !crate::risk::risk_persist::wait_for_writer_quiesce(
        &pool,
        std::time::Duration::from_millis(500),
        std::time::Duration::from_secs(10),
    )
    .await
    {
        tracing::warn!(
            "pg-writer checkpoints still advancing after 10s — hydrating anyway              (reconcile will flag any staleness)"
        );
    }
    // Fill/cancel settlement and transfers for one user take the same lock.
    // Split mode shares its workers' table; a single desk gets its own.
    let user_locks = oms
        .as_ref()
        .map_or_else(crate::gateway_link::new_user_locks, |config| {
            config.user_locks()
        });
    // The customers' WebSocket channels; transfers push account updates.
    let user_tx = Arc::new(crate::entry::rest::UserTxRegistry::new());
    let transfers = Arc::new(crate::transfer::TransferService::new(
        user_locks.clone(),
        user_tx.clone(),
    ));
    // The users whose transfers this process finishes: its OMS shard, or
    // the counter shard of this desk.
    let transfer_owner = oms_shard.unwrap_or((
        lightning_domain::counter_shard::counter_shard_for_desk_id(desk_id as u16),
        lightning_domain::counter_shard::counter_shard_count(),
    ));
    let external_margin = liquidation_transport.is_some() && external_adl;
    if !external_margin {
        let has_isolated = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM positions WHERE margin_mode=2 AND mod(user_id,$1::bigint)=$2)
                 OR EXISTS (SELECT 1 FROM orders_active WHERE (flags & 6)=4 AND mod(user_id,$1::bigint)=$2)",
        ).bind(i64::from(transfer_owner.1)).bind(i64::from(transfer_owner.0)).fetch_one(&pool).await?;
        anyhow::ensure!(!has_isolated, "isolated orders and positions require external liquidation and ADL");
    }
    let isolated = sqlx::query_as::<_, (i64, String)>(
        "SELECT user_id, symbol FROM isolated_margin_markets_readable WHERE mod(user_id, $1::bigint) = $2",
    ).bind(i64::from(transfer_owner.1)).bind(i64::from(transfer_owner.0)).fetch_all(&pool).await?;
    if !isolated.is_empty() {
        anyhow::ensure!(oms_mode && std::env::var("LIQUIDATOR_COMMAND_CHANNEL").is_ok(),
            "isolated margin requires the external liquidator");
        let mut markets = Vec::with_capacity(isolated.len());
        for (uid, symbol) in isolated {
            anyhow::ensure!(configured.split(',').any(|s| s.trim() == symbol),
                "isolated margin market {symbol} is not configured");
            markets.push((uid, lightning_transport::wire::instruments::ensure(&pack_str(&symbol))));
        }
        risk_engine.set_isolated_markets(markets).map_err(anyhow::Error::msg)?;
    }
    // Hydrate, restore the open orders and re-deliver the Pending transfers
    // of the same snapshot, before anything is served (see
    // transfer::sweep::hydrate_and_redeliver).
    match crate::transfer::sweep::hydrate_and_redeliver(
        &risk_engine,
        &pool,
        oms_shard,
        transfer_owner,
        &transfers,
        &persist_pub,
        &open_order_meta,
        external_adl,
    )
    .await
    {
        Ok(stats) => tracing::info!(
            "Risk engine hydrated: {} accounts, {} positions, {} open orders, insurance fund {} cents",
            stats.accounts,
            stats.positions,
            open_order_meta.len(),
            stats.insurance_fund_atoms
        ),
        Err(e) => panic!("risk hydrate failed — refusing to trade blind: {e}"),
    }

    crate::entry::rest::controls::restore(&pool, &risk_engine, &user_locks, transfer_owner).await?;
    // Per-user order-entry rate limiter (WS_RL_* env; off by default).
    // Restore persisted buckets so a restart doesn't mint fresh budgets,
    // and snapshot them back to Redis every 2s.
    let rate_limiter = std::sync::Arc::new(crate::entry::rate_limit::SharedRateLimiter::from_env());
    if rate_limiter.is_enabled() {
        if let Some(conn) = redis_conn.clone() {
            let mut conn_restore = conn.clone();
            match lightning_storage::redis_store::load_rate_buckets(&mut conn_restore).await {
                Ok(entries) if !entries.is_empty() => {
                    rate_limiter.restore(&entries);
                    tracing::info!("rate limiter: restored {} buckets", entries.len());
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("rate limiter: restore failed: {e}"),
            }
            let limiter_snap = rate_limiter.clone();
            let mut conn_snap = conn;
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
                loop {
                    tick.tick().await;
                    let snapshot = limiter_snap.snapshot();
                    if let Err(e) = lightning_storage::redis_store::store_rate_buckets(
                        &mut conn_snap,
                        &snapshot,
                    )
                    .await
                    {
                        tracing::warn!("rate limiter: snapshot failed: {e}");
                    }
                }
            });
        } else {
            tracing::warn!("rate limiter enabled but Redis unavailable — buckets are memory-only");
        }
    }

    // Revocation propagation: refresh the in-memory revoked set from Redis
    // every 30s (auth checks stay synchronous and IO-free).
    if let Some(conn) = redis_conn.clone() {
        let mut conn = conn;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tick.tick().await;
                if let Err(e) =
                    lightning_domain::user::user_service::refresh_revocations(&mut conn).await
                {
                    tracing::warn!("revocation refresh failed: {e}");
                }
            }
        });
    }

    // A5: periodic conservation check — logs SUM(balance_atoms) every 5 min.
    // Operators compare this to total_deposits - withdrawals - fees to verify
    // zero-sum invariant. A divergence indicates a double-credit/double-debit bug.
    {
        let pool_c = pool.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                tick.tick().await;
                match lightning_storage::pg::account_repository::AccountRepository::new(&pool_c)
                    .sum_all_balance_atoms()
                    .await
                {
                    Ok((sum_bal, sum_frz, rows)) => tracing::info!(
                        "conservation check: sum_balance_atoms={} sum_frozen_atoms={} account_rows={}",
                        sum_bal,
                        sum_frz,
                        rows
                    ),
                    Err(e) => tracing::warn!("conservation check failed: {e}"),
                }
            }
        });
    }

    // ── S4: index aggregation (external sources → median, outlier-
    //    rejected; below quorum → mark freezes). No INDEX_SOURCES env →
    //    None → raw-mid marks (dev mode). ──────────────────────────────
    let (index_agg, mark_frozen_count): (
        Option<Arc<crate::risk::index_price::IndexAggregator>>,
        Arc<std::sync::atomic::AtomicU64>,
    ) = {
        let symbols: Vec<String> = configured.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let sources = crate::risk::index_price::spawn_http_pollers(symbols);
        let agg = if sources.is_empty() {
            tracing::warn!(
                "INDEX_SOURCES is empty -- using raw book mid; liquidations disabled until real mark arrives"
            );
            None
        } else {
            tracing::info!("S4: index aggregation over {} source(s)", sources.len());
            Some(Arc::new(crate::risk::index_price::IndexAggregator::new(
                sources,
            )))
        };
        (agg, Arc::new(std::sync::atomic::AtomicU64::new(0)))
    };
    // B4: flag shared with the risk-tick task; true when INDEX_SOURCES is empty.
    let index_sources_empty = index_agg.is_none();
    // B5: track last mark update time per symbol (spin thread writes, risk tick reads).
    let last_mark_update: Arc<DashMap<[u8; 16], std::time::Instant>> = Arc::new(DashMap::new());
    let mark_freeze_threshold_secs: u64 = std::env::var("MARK_FREEZE_THRESHOLD_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    // S4.5: index/mark health on /metrics — the runbook alarms on
    // index_frozen_total and mark_update_frozen_total growth.
    if let Some(agg) = &index_agg {
        let a = agg.clone();
        lightning_infra::metrics::register_gauge("index_aggregations_ok_total", move || {
            a.health.ok.load(std::sync::atomic::Ordering::Relaxed) as f64
        });
        let a = agg.clone();
        lightning_infra::metrics::register_gauge("index_frozen_total", move || {
            a.health.frozen.load(std::sync::atomic::Ordering::Relaxed) as f64
        });
        let a = agg.clone();
        lightning_infra::metrics::register_gauge("index_outliers_dropped_total", move || {
            a.health
                .outliers_dropped
                .load(std::sync::atomic::Ordering::Relaxed) as f64
        });
    }
    {
        let c = mark_frozen_count.clone();
        lightning_infra::metrics::register_gauge("mark_update_frozen_total", move || {
            c.load(std::sync::atomic::Ordering::Relaxed) as f64
        });
    }

    // ── T2: runtime exchange controls (halt/fees), hydrated from PG ───
    let exchange_config = if let Some(c) = &mut catalog {
        crate::exchange_config::ExchangeConfig::from_catalog(std::mem::take(&mut c.fees))
    } else {
        let exchange_config = crate::exchange_config::ExchangeConfig::new();
        match exchange_config.hydrate(&pool).await {
            Ok(n) => tracing::info!("exchange_config hydrated: {n} symbol control row(s)"),
            Err(e) => tracing::warn!("exchange_config hydrate failed: {e}"),
        }
        exchange_config
    };

    // ── S5: trigger-order books (hydrated + fired by the task below,
    //    after AppState exists so it can reach the cmd queue) ───────────
    let trigger_books: Arc<DashMap<String, parking_lot::Mutex<crate::risk::trigger::TriggerBook>>> =
        Arc::new(DashMap::new());

    // ── S3: funding scheduler/sampler task ────────────────────────────
    // Durable schedule anchor = funding_state (advanced by pg-writer in
    // the settlement transaction); the desk resumes from it on startup.
    let funding_view: Arc<DashMap<String, (i64, i64, i64)>> = Arc::new(DashMap::new());
    if !external_funding && oms_shard.is_none_or(|(id, _)| id == 0) {
        use lightning_domain::risk::funding::{
            FundingConfig, FundingScheduler, PremiumTracker, compute_settlement,
            load_funding_schedule,
        };
        let cfg = FundingConfig::from_env()
            .expect("invalid FUNDING_CLAMP_E9 or FUNDING_INTEREST_E9 env var");
        let persisted = load_funding_schedule(&pool).await.unwrap_or_default();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let sample_secs: u64 = std::env::var("FUNDING_SAMPLE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(60);
        let symbols: Vec<String> = configured.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut books: Vec<(String, [u8; 16], FundingScheduler, PremiumTracker)> = symbols
            .iter()
            .map(|sym| {
                let sched = FundingScheduler::new(persisted.get(sym).copied(), now_ms, &cfg);
                (
                    sym.clone(),
                    lightning_transport::wire::persist_event::pack_str(sym),
                    sched,
                    PremiumTracker::default(),
                )
            })
            .collect();
        for (sym, _, sched, _) in &books {
            funding_view.insert(sym.clone(), (sched.next_settlement_at_ms, 0, 0));
        }
        let view = funding_view.clone();
        let index_agg_f = index_agg.clone();
        let engine_f = risk_engine.clone();
        let persist_f = persist_pub.clone();
        let user_tx_f = user_tx.clone();
        let max_funding_mark_age = std::time::Duration::from_millis(crate::mgmt::mark_stale_ms());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_sample = std::time::Instant::now();
            loop {
                tick.tick().await;
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let do_sample = last_sample.elapsed().as_secs() >= sample_secs;
                if do_sample {
                    last_sample = std::time::Instant::now();
                }
                for (sym, sym16, sched, tracker) in books.iter_mut() {
                    let mark = if oms_mode {
                        engine_f.liquidation_mark_ticks(lightning_transport::wire::instruments::ensure(sym16), max_funding_mark_age)
                    } else {
                        engine_f.mark_price_ticks(lightning_transport::wire::instruments::ensure(sym16))
                    };
                    let Some(mark) = mark else {
                        continue; // no market yet — nothing to sample/settle
                    };
                    if do_sample {
                        // S4: real index when configured; without it the
                        // mark doubles as index → premium 0, interest-only
                        // funding (dev mode). Frozen index → skip sample.
                        let index = match index_agg_f.as_ref() {
                            Some(agg) => {
                                use lightning_domain::risk::funding::IndexPriceSource;
                                match agg.index_price_ticks(lightning_transport::wire::instruments::ensure(sym16)) {
                                    Some(i) => i,
                                    None => continue, // frozen — never guess
                                }
                            }
                            None => mark,
                        };
                        tracker.sample(mark, index);
                        if let Some(mut v) = view.get_mut(sym) {
                            v.2 = tracker.twap_e9();
                        }
                    }
                    while let Some(boundary_ms) = sched.due(now_ms) {
                        let cfg = FundingConfig::from_env().unwrap_or_else(|e| {
                            tracing::error!("FundingConfig::from_env failed: {e}; using defaults");
                            FundingConfig {
                                period_secs: 28_800,
                                interest_e9: 100_000,
                                clamp_e9: 7_500_000,
                            }
                        });
                        let rate_e9 = tracker.close_period(&cfg);
                        // Listed: SYMBOLS, checked at boot.
                        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym);
                        // Settlement set = this engine's positions NOW;
                        // pg-writer recomputes over the table at the same
                        // sequence point — identical by construction.
                        let positions: Vec<_> = engine_f
                            .positions
                            .iter()
                            .filter(|e| e.key().1 == lightning_transport::wire::instruments::ensure(sym16))
                            .map(|e| (e.key().0, e.key().2, e.value().side, e.value().qty_lots))
                            .collect();
                        let settlement = compute_settlement(
                            positions.into_iter(),
                            mark,
                            rules.notional_scale,
                            rate_e9,
                        );
                        if !oms_mode {
                            apply_desk_funding(&engine_f, &user_tx_f, &settlement);
                        }
                        let frame =
                            lightning_transport::wire::persist_event::PersistFrame::funding_settled(
                                lightning_transport::wire::persist_event::FundingSettledPayload {
                                    instrument_id: lightning_transport::wire::instruments::ensure(&*sym16),
                                    rate_e9,
                                    mark_price_ticks: mark,
                                    notional_scale: rules.notional_scale,
                                    settled_at_ms: boundary_ms,
                                    next_settlement_at_ms: sched.next_settlement_at_ms,
                                },
                            );
                        publish_frame(&persist_f, &frame);
                        view.insert(sym.clone(), (sched.next_settlement_at_ms, rate_e9, 0));
                        tracing::info!(
                            "funding settled: {} rate_e9={} users={} residue={} next={}",
                            sym,
                            rate_e9,
                            settlement.deltas.len(),
                            settlement.residue_atoms,
                            sched.next_settlement_at_ms
                        );
                    }
                }
            }
        });
    }

    let desk_user_locks = (!oms_mode).then(|| user_locks.clone());
    let state = AppState {
        external_margin,
        db: Arc::new(pool),
        rate_limiter: rate_limiter.clone(),
        market_fanout: market_fanout.clone(),
        public_market_data_enabled,
        response_stream_id,
        desk_id: desk_id as u16,
        user_tx,
        next_order_id,
        aeron_cmd_tx,
        counter_forward_tx: (!oms_mode).then_some(counter_forward_tx),
        liq_cmd_tx: Some(liq_cmd_tx),
        // Pre-sized so they do not rehash on the order threads (see hot_maps).
        live_orders: open_order_meta.clone(),
        pending_meta: Arc::new(OrderIndex::with_capacity(hot_maps::PENDING_MAP_CAPACITY)),
        pending_orders: Arc::new(DashMap::with_capacity(hot_maps::PENDING_MAP_CAPACITY)),
        last_depth: Arc::new(DashMap::new()),
        last_ticker: Arc::new(DashMap::new()),
        last_trade_price: Arc::new(DashMap::new()),
        tracer: tracer.clone(),
        valid_symbols: Arc::new(valid_symbols),
        redis: redis_conn,
        persist_pub: Some(persist_pub.clone()),
        funding_view: funding_view.clone(),
        trigger_books: trigger_books.clone(),
        catalog: catalog.as_ref().map(|c| c.view.clone()).unwrap_or_default(),
        exchange_config: exchange_config.clone(),
        write_pool: Arc::new(crate::conn::write_actor::WriteActorPool::new()),
        read_pool,
        risk_engine: risk_engine.clone(),
        risk_tiers,
        transfers,
    };
    open_order_meta.watch_growth("open_order_meta");
    state.pending_meta.watch_growth("pending_meta");
    hot_maps::watch_growth("pending_orders", state.pending_orders.clone());
    if !oms_mode {
        hot_maps::watch_growth("forwarded_order_origin", forwarded_order_origin.clone());
        hot_maps::watch_growth(
            "forwarded_public_to_engine",
            forwarded_public_to_engine.clone(),
        );
        hot_maps::watch_growth(
            "forwarded_engine_to_public",
            forwarded_engine_to_public.clone(),
        );
    }

    // DB worker thread removed. PR5 took every PG SQL call out of
    // process_db_cmd; what's left (publish_frame + DashMap updates +
    // user_tx.try_send) is all sync µs-scale work that's now called
    // directly from the recv-spin thread. Saves one thread + one rtrb hop.
    let _ = db_worker_aeron_tx; // legacy cancel route; kept for ABI parity.

    // The send and recv threads busy-spin by default for lowest latency on
    // dedicated cores. DESK_SPIN=false switches them to backoff idle
    // (EC2/CPU-constrained hosts); see lightning_infra::idle.

    // ── Aeron SEND spin: single thread, owns the Publishers directly ─────────
    // Phase 2 experiment (N parallel send-spins behind Mutex<Publisher>)
    // reverted: shards=4 made things WORSE at 400K conn × 1 op/s on macOS
    // (place avg 345 ms → 499 ms). Mutex contention + CPU starvation of
    // MM/pressure tokio workers outweighed the parallelism. Bottleneck
    // is somewhere else (likely OS scheduler tail + WS/TCP overhead at
    // 350 K parked conns). Future shard experiment lives in git history.

    // Pre-create all counter-forward publications here, before any spin thread
    // starts. This serializes aeronmd registration requests (no concurrent
    // add_publication from multiple threads), and prevents the SIGSEGV that
    // occurred when the spin thread called add_publication while other Aeron
    // I/O was in flight on the same client.
    let cf_channel = counter_forward_channel();
    let counter_count = if oms_mode {
        0
    } else {
        lightning_domain::counter_shard::counter_shard_count()
    };
    let send_cf_cmd_pubs: HashMap<u16, CounterForwardPublisher> = (0..counter_count)
        .map(|desk| {
            let stream = counter_forward_cmd_stream_for_desk(desk);
            let pub_ = new_counter_forward_publisher_with_retry(
                counter_forward_cmd_client.clone(),
                &cf_channel,
                stream,
                "cmd",
            );
            (desk, pub_)
        })
        .collect();
    let send_cf_resp_pubs: HashMap<u16, CounterForwardPublisher> = (0..counter_count)
        .map(|desk| {
            let stream = counter_forward_resp_stream_for_desk(desk);
            let pub_ = new_counter_forward_publisher_with_retry(
                counter_forward_cmd_client.clone(),
                &cf_channel,
                stream,
                "send-resp",
            );
            (desk, pub_)
        })
        .collect();

    {
        let aeron_cmd_rx = aeron_cmd_rx.clone();
        let liq_cmd_rx = liq_cmd_rx.clone();
        let order_pubs = order_pubs;
        let order_meta_cache = open_order_meta.clone();
        let forward_origin_send = forwarded_order_origin.clone();
        let public_to_engine_send = forwarded_public_to_engine.clone();
        let pending_meta = state.pending_meta.clone();
        let pending_orders = state.pending_orders.clone();
        let persist_local_rejection = persist_pub.clone();
        let user_tx = state.user_tx.clone();
        let risk_engine_send = state.risk_engine.clone();
        let counter_forward_channel_send = cf_channel.clone();
        let spin_tracer = tracer.clone();
        let queue_metrics = std::env::var("DESK_QUEUE_METRICS")
            .map(|v| v == "1")
            .unwrap_or(false);
        let counter_forward_drain_budget: usize = std::env::var("COUNTER_FORWARD_DRAIN_BUDGET")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(256);
        let exchange_config_send = exchange_config.clone();
        let risk_tiers_send = state.risk_tiers.clone();
        let counter_forward_cmd_pubs = send_cf_cmd_pubs;
        let counter_forward_resp_pubs = send_cf_resp_pubs;
        let thread_name_send = if oms_mode {
            format!("o{desk_id}-order-send")
        } else {
            format!("d{desk_id}-send")
        };
        std::thread::Builder::new()
            .name(thread_name_send.clone())
            .spawn(move || {
                run_order_send(
                    thread_name_send,
                    oms_mode,
                    order_meta_cache,
                    pending_orders,
                    pending_meta,
                    risk_engine_send,
                    user_tx,
                    persist_local_rejection,
                    counter_forward_cmd_sub,
                    order_client,
                    queue_metrics,
                    aeron_cmd_rx,
                    liq_cmd_rx,
                    order_pubs,
                    counter_forward_drain_budget,
                    desk_id,
                    counter_forward_resp_pubs,
                    exchange_config_send,
                    risk_tiers_send,
                    forward_origin_send,
                    public_to_engine_send,
                    counter_forward_rx,
                    counter_forward_cmd_pubs,
                )
            })?;
    }

    let (return_workers, public_trade_rx, oms_user_locks) = if let Some(config) = oms.as_ref() {
        let (senders, receivers): (Vec<_>, Vec<_>) = (0..config.worker_count())
            .map(|_| {
                let (tx, rx) = crossbeam_channel::bounded(4096);
                (tx, Some(rx))
            })
            .unzip();
        let (public_tx, public_rx) = if public_market_data_enabled {
            let (tx, rx) = crossbeam_channel::bounded(4096);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let mut orders = order_update_sub.take().unwrap();
        let mut trades = trade_sub.take().unwrap();
        let cache = open_order_meta.clone();
        let routing = config.clone();
        let name = format!("o{desk_id}-return-recv");
        std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                pin_current_thread_to_core("DESK_RECV_CORE", &name);
                let mut fence = OrderUpdateFence::new();
                let mut idle = lightning_infra::idle::Idle::from_env("OMS_AERON_SPIN");
                loop {
                    orders.do_work();
                    if senders.iter().any(|sender| sender.is_full())
                        || public_tx.as_ref().is_some_and(|sender| sender.is_full())
                    {
                        std::hint::spin_loop();
                        continue;
                    }
                    let order = orders.poll();
                    let received = if order.is_some() && lightning_transport::trace::order_timings() {
                        lightning_transport::trace::timestamp()
                    } else { 0 };
                    // A fill can arrive on the trade stream before a private cancel
                    // for the maker. Poll that source before dispatching the cancel.
                    let mut did_work = order.is_some();
                    for _ in 0..64 {
                        let Some(trade) = trades.poll() else { break };
                        did_work = true;
                        let maker_id = trade.maker_order_id as i64;
                        let taker_id = trade.taker_order_id as i64;
                        let maker_uid = runtime_user_id(&cache, maker_id as u64);
                        let taker_uid = runtime_user_id(&cache, taker_id as u64);
                        let mut symbol = [0; 16];
                        symbol.copy_from_slice(&trade.symbol[..16]);
                        let Some(side) = lightning_transport::side_from_wire(trade.side) else {
                            count_unknown_side_trade(trade.sequence, trade.side);
                            continue;
                        };
                        let event = SettleTradeEntry {
                            sequence: trade.sequence,
                            maker_id,
                            maker_uid: if owns_user(maker_uid) { maker_uid } else { 0 },
                            taker_id,
                            taker_uid,
                            price: trade.price,
                            qty: trade.quantity,
                            side,
                            symbol,
                        };
                        let route_id = if event.maker_uid != 0 {
                            event.maker_uid
                        } else {
                            taker_id & i64::MAX
                        };
                        send_oms_return(
                            &senders[routing.worker_index(route_id)],
                            OmsReturnEvent::Trade(event),
                        );
                        if let Some(tx) = &public_tx {
                            send_oms_return(tx, trade);
                        }
                        if senders.iter().any(|sender| sender.is_full())
                            || public_tx.as_ref().is_some_and(|sender| sender.is_full())
                        {
                            break;
                        }
                    }
                    if let Some(order) = order {
                        let user_id = order.participant_id as i64;
                        if fence.observe(order.source(), order.sequence, desk_id) && owns_user(user_id) {
                            send_oms_return(
                                &senders[routing.worker_index(user_id)],
                                OmsReturnEvent::Order(order, received),
                            );
                        }
                    }
                    idle.idle(did_work);
                }
            })?;
        (receivers, public_rx, Some(config.user_locks()))
    } else {
        (vec![None], None, None)
    };

    // ── Aeron RECV "public" thread: trade + depth (broadcast market data) ────
    // Public market data (trade tape + depth snapshots) is independent of
    // private order updates. OKX/Binance split these onto separate WS
    // endpoints precisely because public data tolerates ms-scale latency
    // while private order acks need <1ms. Running them on the SAME thread
    // means processing a 256-msg depth burst stalls OrderUpdate routing
    // and pumps Aeron-outbound transit from <100µs to ~300µs.
    if !oms_mode || public_market_data_enabled {
        let trade_sub = trade_sub.take();
        let market_fanout = state.market_fanout.clone();
        let user_tx_pub = state.user_tx.clone();
        let last_depth = state.last_depth.clone();
        let last_trade_price = state.last_trade_price.clone();
        let last_ticker = state.last_ticker.clone();
        let persist_pub_pub = persist_pub.clone();
        let rt_pub = tokio::runtime::Handle::current();
        let desk_user_locks = desk_user_locks.clone();
        let order_meta_cache_pub = open_order_meta.clone();
        let risk_engine_pub = state.risk_engine.clone();
        let exchange_config_pub = state.exchange_config.clone();
        let index_agg_pub = index_agg.clone();
        let mark_frozen_pub = mark_frozen_count.clone();
        let last_mark_update_pub = last_mark_update.clone();
        let mark_clamp_bps: i64 = std::env::var("MARK_CLAMP_BPS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(50);
        let thread_name_recv_pub = format!("d{desk_id}-recv-pub");
        std::thread::Builder::new()
            .name(thread_name_recv_pub.clone())
            .spawn(move || {
                run_market_recv(
                    thread_name_recv_pub,
                    trade_sub,
                    depth_sub,
                    public_trade_rx,
                    order_meta_cache_pub,
                    desk_id,
                    oms_mode,
                    persist_pub_pub,
                    public_market_data_enabled,
                    market_fanout,
                    last_trade_price,
                    last_ticker,
                    user_tx_pub,
                    risk_engine_pub,
                    exchange_config_pub,
                    index_agg_pub,
                    mark_clamp_bps,
                    last_mark_update_pub,
                    mark_frozen_pub,
                    last_depth,
                    rt_pub,
                    desk_user_locks,
                )
            })?;
    }

    // Legacy desks poll private Aeron returns directly. OMS workers consume
    // the ordered matching events sent by the dedicated receive thread.
    for (group, oms_return_rx) in return_workers.into_iter().enumerate() {
        let oms_user_locks = oms_user_locks.clone();
        let desk_user_locks = desk_user_locks.clone();
        let order_update_sub = order_update_sub.take();
        let counter_forward_resp_sub = counter_forward_resp_sub.take();
        let market_fanout = state.market_fanout.clone();
        let pending_orders = state.pending_orders.clone();
        let pending_meta = state.pending_meta.clone();
        let user_tx = state.user_tx.clone();
        let last_depth = state.last_depth.clone();
        let last_trade_price = state.last_trade_price.clone();
        let last_ticker = state.last_ticker.clone();
        let persist_pub = persist_pub.clone();
        let rt = tokio::runtime::Handle::current();
        let spin_tracer = tracer.clone();
        let order_meta_cache = open_order_meta.clone();
        let forward_origin_recv = forwarded_order_origin.clone();
        let public_to_engine_recv = forwarded_public_to_engine.clone();
        let engine_to_public_recv = forwarded_engine_to_public.clone();
        let recv_cf_resp_pubs: HashMap<u16, CounterForwardPublisher> = (0..counter_count)
            .map(|desk| {
                let stream = counter_forward_resp_stream_for_desk(desk);
                let pub_ = new_counter_forward_publisher_with_retry(
                    counter_forward_resp_client.clone(),
                    &cf_channel,
                    stream,
                    "recv-resp",
                );
                (desk, pub_)
            })
            .collect();
        let risk_engine = state.risk_engine.clone();
        let exchange_config_recv = state.exchange_config.clone();

        let thread_name_recv = if oms_mode {
            format!("o{desk_id}-return-{group}")
        } else {
            format!("d{desk_id}-recv")
        };
        std::thread::Builder::new()
            .name(thread_name_recv.clone())
            .spawn(move || {
                run_return_recv(
                    oms_mode,
                    thread_name_recv,
                    persist_pub,
                    user_tx,
                    risk_engine,
                    exchange_config_recv,
                    order_meta_cache,
                    recv_cf_resp_pubs,
                    order_update_sub,
                    counter_forward_resp_sub,
                    desk_id,
                    oms_return_rx,
                    oms_user_locks,
                    desk_user_locks,
                    pending_meta,
                    pending_orders,
                    forward_origin_recv,
                    public_to_engine_recv,
                    engine_to_public_recv,
                    response_stream_id,
                    spin_tracer,
                )
            })?;
    }

    if let Some((shard, count)) = oms_shard {
        anyhow::ensure!(liquidation_transport.is_none() || std::env::var("RISK_FEED_GRPC_URL").is_ok(),
            "external liquidation requires RISK_FEED_GRPC_URL");
        state.risk_engine.set_mark_stale_after_ms(crate::mgmt::mark_stale_ms());
        crate::mgmt::start_mark_feed(state.risk_engine.clone(), marks.clone(), liquidation_transport.is_some())?;
        let mark_age = std::time::Duration::from_secs(mark_freeze_threshold_secs);
        liquidator_link::start_adl_revalidation(state.catalog.clone(), state.db.clone(), state.risk_engine.clone(),
            user_locks.clone(), state.user_tx.clone(), shard, count, &configured, mark_age,
            state.pending_meta.clone(), open_order_meta.clone(), persist_pub.clone())?;
    }

    // ── 10ms risk tick: mark-to-market account status check + liquidation ────
    {
        let risk_engine_tick = state.risk_engine.clone();
        let admission_in_projection = marks.has_feed();
        let external = match (oms_shard, liquidation_transport) {
            (Some((shard, count)), Some(transport)) => Some(liquidator_link::CommandInput::start(
                transport, shard, count, &configured, std::time::Duration::from_secs(mark_freeze_threshold_secs),
            ).await?),
            _ => None,
        };
        anyhow::ensure!(fund.is_none() || external.is_some(), "insurance requires external liquidation");
        let fund_pool = (*state.db).clone();
        let open_orders_tick = open_order_meta.clone();
        let next_order_id_tick = state.next_order_id.clone();
        let pending_meta_tick = state.pending_meta.clone();
        let liq_cmd_tick = Arc::clone(&liq_cmd_rx);
        let order_cmd_tick = aeron_cmd_rx.clone();
        let persist_pub_tick = persist_pub.clone();
        let user_tx_tick = state.user_tx.clone();
        let user_locks_tick = user_locks.clone();
        let symbols_tick: Vec<String> = configured.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let tracer_liq = state.tracer.clone();
        // B4: skip liquidation when no real index price source is configured.
        let index_sources_empty_tick = index_sources_empty;
        // B5: last mark timestamp per symbol (written by the public spin thread).
        let last_mark_update_tick = last_mark_update.clone();
        let mark_freeze_threshold_tick = std::time::Duration::from_secs(mark_freeze_threshold_secs);
        tokio::spawn(async move {
            let maintenance_period = std::time::Duration::from_millis(10);
            let mut interval = tokio::time::interval(maintenance_period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut maintenance_at = tokio::time::Instant::now();
            let mut liquidation_sequences = liquidator_link::LiquidationSequences::new(
                external.as_ref().is_some_and(|input| input.batched),
            );
            let mut stale_logged = std::collections::HashMap::<[u8; 16], std::time::Instant>::new();
            let mut canceling = HashMap::<i64, (liquidator::command::LiquidationCommand, tokio::time::Instant)>::new();
            let mut permits = HashMap::<i64, tokio::sync::oneshot::Receiver<insurance::Permit>>::new();
            let mut forced = HashMap::<i64, (u64, u16, lightning_model::MarginKind)>::new();
            let mut reassess = Vec::new();
            let mut resume_cancels = VecDeque::new();
            // A partial close is re-evaluated before submitting the next tranche.
            let tranche_bps = std::env::var("LIQ_TRANCHE_BPS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_000);
            let mut maintain = || {
                // S6.2 — ADL sweep: clear any bankrupt position whose
                // liquidation IOC couldn't fill (rare; cold path).
                for sym in symbols_tick.iter().filter(|_| !external_adl) {
                    let sym16 = lightning_transport::wire::persist_event::pack_str(sym);
                    if !adl_ready(&risk_engine_tick, &sym16) {
                        continue;
                    }
                    // Listed: SYMBOLS, checked at boot.
                    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym);
                    let adl = risk_engine_tick.run_adl(
                        lightning_transport::wire::instruments::ensure(&sym16),
                        rules.notional_scale,
                        rules.default_leverage,
                        rules.maintenance_rate_bps,
                        // Each leg under its user's lock, like fill settlement.
                        |uid| {
                            crate::gateway_link::user_state_lock(&user_locks_tick, uid)
                                .state
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                        },
                    );
                    for ev in adl {
                        tracing::warn!(
                            "ADL: bankrupt {} deleveraged against {} ({} lots @ {} ticks)",
                            ev.bankrupt_user_id,
                            ev.counterparty_user_id,
                            ev.qty_lots,
                            ev.price_ticks
                        );
                        for uid in [ev.bankrupt_user_id, ev.counterparty_user_id] {
                            for frame in crate::risk::risk_persist::margin_state_frames(
                                &risk_engine_tick,
                                uid,
                                &sym16,
                            ) {
                                publish_frame(&persist_pub_tick, &frame);
                            }
                            crate::risk::account_push::push_stored(
                                &user_tx_tick,
                                &risk_engine_tick,
                                uid,
                            );
                        }
                    }
                }
                // A stale posted mark still drives liquidation; say so at
                // most once a minute per symbol.
                for sym in symbols_tick.iter() {
                    let sym16 = lightning_transport::wire::persist_event::pack_str(sym);
                    if risk_engine_tick.posted_mark_is_stale(lightning_transport::wire::instruments::ensure(&sym16))
                        && stale_logged
                            .get(&sym16)
                            .is_none_or(|at: &std::time::Instant| {
                                at.elapsed() >= std::time::Duration::from_secs(60)
                            })
                    {
                        stale_logged.insert(sym16, std::time::Instant::now());
                        tracing::error!(
                            symbol = sym.as_str(),
                            "posted mark price is stale (MARK_STALE_MS); liquidation keeps using the last mark"
                        );
                    }
                }
                if external.is_some() && !admission_in_projection {
                    risk_engine_tick.update_external_admission();
                }
            };

            loop {
                let maintenance = if let Some(input) = &external {
                    tokio::select! {
                        biased;
                        _ = interval.tick() => true,
                        _ = input.ready.notified() => false,
                    }
                } else {
                    interval.tick().await;
                    true
                };
                if maintenance {
                    maintain();
                    if let Some(ext) = &external {
                        forced.retain(|&user, (id, instrument, mode)| {
                            if pending_meta_tick.contains_key(id) || open_orders_tick.contains_key(id) {
                                return true;
                            }
                            let lock = crate::gateway_link::user_state_lock(&user_locks_tick, user);
                            let _guard = lock.state.lock().unwrap_or_else(|poison| poison.into_inner());
                            if pending_meta_tick.contains_key(id) || open_orders_tick.contains_key(id) {
                                return true;
                            }
                            if ext.finish_ioc(&risk_engine_tick, (user, *instrument, *mode)) {
                                reassess.push(user);
                            }
                            false
                        });
                        for user in reassess.drain(..) {
                            let lock = crate::gateway_link::user_state_lock(&user_locks_tick, user);
                            crate::risk::risk_persist::refresh_liquidator(
                                &risk_engine_tick, &persist_pub_tick, &lock.state, user, None,
                            ).await;
                        }
                        if resume_cancels.is_empty() {
                            resume_cancels.extend(canceling.values().map(|(cmd, _)| *cmd));
                        }
                        maintenance_at = tokio::time::Instant::now() + maintenance_period;
                        interval.reset_at(maintenance_at);
                    }
                }
                enum Input {
                    Local(lightning_domain::risk::LiquidationEvent),
                    External(liquidator::command::LiquidationCommand, bool),
                }
                let mut local_events = if external.is_none() {
                    risk_engine_tick.run_risk_tick()
                } else {
                    Vec::new()
                }.into_iter();
                loop {
                    let next = if let Some(input) = &external {
                        tokio::task::consume_budget().await;
                        let now = tokio::time::Instant::now();
                        if now >= maintenance_at { break; }
                        let mut waiting = resume_cancels.pop_front();
                        let resuming = waiting.is_some();
                        input.next_before_maintenance(&mut waiting, now, maintenance_at)
                            .map(|cmd| Input::External(cmd, resuming))
                    } else {
                        local_events.next().map(Input::Local)
                    };
                    let Some(input) = next else { break };
                    let mut refused_frames = None;
                    'admit: {
                    let _owner_guard;
                    let (evt, submission) = match input {
                        Input::Local(evt) => {
                            let user = evt.user_id;
                            _owner_guard = crate::gateway_link::user_state_lock(&user_locks_tick, user)
                                .state.lock().unwrap_or_else(|poison| poison.into_inner());
                            if !liquidation_orders_drained(user, &risk_engine_tick, &pending_meta_tick,
                                &open_orders_tick, &order_cmd_tick, response_stream_id, true)
                                || risk_engine_tick.positions.get(&(user, evt.instrument_id, evt.margin_mode)).is_none_or(|p|
                                    p.qty_lots != evt.qty_lots || p.side != evt.side || p.liquidation_price_ticks != evt.liq_price_ticks)
                            {
                                use lightning_domain::risk::RiskStatus;
                                risk_engine_tick.set_account_status_if(user, RiskStatus::LiquidationPending, RiskStatus::MarginCall);
                                break 'admit;
                            }
                            (evt, None)
                        }
                        Input::External(cmd, resuming) => {
                            let user = cmd.user_id;
                            if !resuming && (!liquidation_sequences.accept(cmd)
                                || canceling.contains_key(&user) || forced.contains_key(&user)) { break 'admit; }
                            _owner_guard = crate::gateway_link::user_state_lock(&user_locks_tick, cmd.user_id)
                                .state.lock().unwrap_or_else(|poison| poison.into_inner());
                            let ext = external.as_ref().expect("external liquidation input");
                            let now = tokio::time::Instant::now();
                            if !resuming {
                                if risk_engine_tick.accounts.get(&user).is_some_and(|a| a.liquidation_blocked)
                                    || ext.recheck(&risk_engine_tick, &cmd).is_none() { break 'admit; }
                                risk_engine_tick.set_liquidation_blocked(user, true);
                                canceling.insert(user, (cmd, now));
                            }
                            let Some((_, retry_at)) = canceling.get_mut(&user) else { break 'admit };
                            let send_cancels = now >= *retry_at;
                            if !liquidation_orders_drained(
                                user, &risk_engine_tick, &pending_meta_tick, &open_orders_tick,
                                &order_cmd_tick, response_stream_id, send_cancels,
                            ) {
                                if send_cancels { *retry_at = now + std::time::Duration::from_millis(50); }
                                break 'admit;
                            }
                            let Some(evt) = ext.recheck_after_cancel(&risk_engine_tick, &cmd) else {
                                permits.remove(&user);
                                canceling.remove(&user);
                                ext.release_liquidation(&risk_engine_tick, user);
                                break 'admit;
                            };
                            let Some(slot) = liq_cmd_tick.try_reserve() else { break 'admit };
                            (evt, Some((cmd, slot)))
                        }
                    };
                    use lightning_domain::risk::PositionSide;
                    use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
                    // Guard: zero liq_price_ticks means position data is stale — skip
                    // rather than sending a zero-price order that would be rejected and
                    // leave the account permanently stuck in Liquidating.
                    if evt.liq_price_ticks == 0 {
                        if submission.is_some() {
                            permits.remove(&evt.user_id);
                            canceling.remove(&evt.user_id);
                            external.as_ref().unwrap().release_liquidation(&risk_engine_tick, evt.user_id);
                        }
                        tracing::warn!(
                            user_id = evt.user_id,
                            "liquidation skipped: zero liq_price_ticks"
                        );
                        break 'admit;
                    }

                    // B4 / B5, for depth-fed marks only (see liquidation_gate).
                    {
                        let evt_symbol = lightning_transport::wire::instruments::symbol_bytes(evt.instrument_id);
                        let sym_str_end = evt_symbol.iter().position(|&b| b == 0).unwrap_or(16);
                        let sym_str_b5 =
                            std::str::from_utf8(&evt_symbol[..sym_str_end]).unwrap_or("?");
                        let is_stale = match last_mark_update_tick.get(&evt_symbol) {
                            Some(last) => last.elapsed() > mark_freeze_threshold_tick,
                            None => true,
                        };
                        let posted = risk_engine_tick.mark_is_posted(lightning_transport::wire::instruments::ensure(&evt_symbol));
                        if let Some(reason) =
                            liquidation_gate(posted, index_sources_empty_tick, is_stale)
                        {
                            if submission.is_some() {
                                permits.remove(&evt.user_id);
                                canceling.remove(&evt.user_id);
                                external.as_ref().unwrap().release_liquidation(&risk_engine_tick, evt.user_id);
                            }
                            tracing::warn!(user_id = evt.user_id, symbol = sym_str_b5, "{reason}");
                            break 'admit;
                        }
                    }

                    // D12: no liquidation order (no id) while the persist
                    // queue is near full; the account is not marked, so a
                    // later tick retries.
                    let persist_ready = if submission.is_some() {
                        persist_has_headroom(&persist_pub_tick)
                    } else {
                        persist_admits(Some(&persist_pub_tick))
                    };
                    if !persist_ready {
                        break 'admit;
                    }
                    let order_id;
                    if let Some(policy) = fund {
                        let uid = evt.user_id;
                        let symbol = lightning_transport::wire::instruments::symbol_bytes(evt.instrument_id);
                        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(
                            lightning_transport::unpack_str16(&symbol).unwrap());
                        let Some(projection) = risk_engine_tick.preview_close_for((uid, evt.instrument_id, evt.margin_mode),
                            evt.side, evt.qty_lots, evt.liq_price_ticks, true,
                            rules.notional_scale, rules.maintenance_rate_bps) else { break 'admit };
                        let (cost, previous) = {
                            let Some(pos) = risk_engine_tick.positions.get(&(uid, evt.instrument_id, evt.margin_mode)) else { break 'admit };
                            (pos.cost_atoms, pos.liquidation_remainder)
                        };
                        let worst = projection.insurance_delta_atoms.saturating_neg().saturating_add(
                            insurance::rounding_buffer(evt.side == PositionSide::Long, evt.liq_price_ticks,
                                evt.qty_lots, rules.notional_scale, cost));
                        let Some(rx) = permits.get_mut(&uid) else {
                            let Some(id) = next_order_id_tick.take() else { break 'admit };
                            permits.insert(uid, insurance::Permit::request(fund_pool.clone(), policy,
                                id, uid, evt.instrument_id, worst));
                            break 'admit;
                        };
                        let permit = match rx.try_recv() {
                            Ok(p) => p,
                            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => break 'admit,
                            Err(_) => {
                                permits.remove(&uid);
                                canceling.remove(&uid);
                                external.as_ref().unwrap().release_liquidation(&risk_engine_tick, uid);
                                break 'admit;
                            }
                        };
                        permits.remove(&uid);
                        if permit.worst != worst { break 'admit; }
                        order_id = permit.order;
                        if !permit.approved {
                            // Keep the active ADL source stable across repeated budget checks.
                            let order_id = previous.map_or(order_id, |p| p.order_id);
                            risk_engine_tick.record_remainder_for((uid, evt.instrument_id, evt.margin_mode), evt.side,
                                lightning_domain::risk::LiquidationRemainder { order_id, qty_lots: evt.qty_lots });
                            liquidation_sequences.record_submitted(canceling.remove(&uid).unwrap().0);
                            external.as_ref().unwrap().release_liquidation(&risk_engine_tick, uid);
                            let staged = StagedPersistFrames::default();
                            for frame in crate::risk::risk_persist::margin_state_frames_for(&risk_engine_tick, (uid, evt.instrument_id, evt.margin_mode)) {
                                publish_frame(&staged, &frame);
                            }
                            refused_frames = Some(staged);
                            break 'admit;
                        }
                        risk_engine_tick.begin_insured_ioc(uid, order_id);
                        permit.issued();
                    } else {
                        let Some(id) = next_order_id_tick.take() else { break 'admit };
                        order_id = id;
                    }
                    if let Some(ref t) = tracer_liq {
                        t.record_sym(MS_LIQ_TICK_EMIT, evt.user_id as u64, &lightning_transport::wire::instruments::symbol_bytes(evt.instrument_id));
                    }

                    // Mark account as Liquidating immediately so no new orders can be placed.
                    if let Some(mut acct) = risk_engine_tick.accounts.get_mut(&evt.user_id) {
                        acct.status = lightning_domain::risk::RiskStatus::Liquidating;
                    }

                    let evt_symbol = lightning_transport::wire::instruments::symbol_bytes(evt.instrument_id);
                    let sym_str_end = evt_symbol.iter().position(|&b| b == 0).unwrap_or(16);
                    let sym_str =
                        std::str::from_utf8(&evt_symbol[..sym_str_end]).unwrap_or("BTC_USDT");
                    // Listed: a position's symbol (see for_symbol).
                    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);

                    // Liquidation side is opposite to position side.
                    let liq_side = if evt.side == PositionSide::Long {
                        Side::Sell
                    } else {
                        Side::Buy
                    };

                    // Liquidation order is a limit IOC at the liquidation price.
                    // This is deliberately aggressive (well into the book), so it
                    // fills at market while the user is settled at liq_price_ticks.
                    let tranche_lots = lightning_domain::risk::calc::liquidation_tranche_lots(
                        evt.qty_lots,
                        tranche_bps,
                    );
                    let sbe_req = SbeNewOrder {
                        client_order_id: order_id,
                        participant_id: evt.user_id as u64,
                        price_ticks: evt.liq_price_ticks,
                        quantity_lots: tranche_lots,
                        side: lightning_transport::side_to_wire(liq_side),
                        time_in_force: lightning_transport::tif_to_wire(TimeInForce::IOC),
                        response_stream_id,
                        reduce_only: 0,
                        _pad: [0; 9],
                        symbol: evt_symbol,
                    };

                    // Register metadata so on_fill can settle user at liq_price_ticks
                    // and credit the spread to the insurance fund. A
                    // liquidation order reserves no order margin; on_fill
                    // settles the position's own margin.
                    let mut meta = liquidation_order_meta(evt.user_id, evt_symbol, liq_side,
                        evt.liq_price_ticks, rules.lots_to_quantity(tranche_lots));
                    meta.terms.flags = meta.terms.flags.with_margin_mode(evt.margin_mode);
                    pending_meta_tick.insert(order_id, meta);

                    let queued = if let Some((command, slot)) = submission {
                        slot.commit(sbe_req);
                        liquidation_sequences.record_submitted(command);
                        canceling.remove(&evt.user_id);
                        forced.insert(evt.user_id, (order_id, evt.instrument_id, evt.margin_mode));
                        true
                    } else {
                        liq_cmd_tick.push(sbe_req).is_ok()
                    };
                    if !queued {
                        // The order has an id: its row records the refusal,
                        // and the account is re-armed (set Liquidating
                        // above) so the next tick retries.
                        if let Some((_, meta)) = pending_meta_tick.remove(&order_id) {
                            let staged = StagedPersistFrames::default();
                            release_rejected_reservation(
                                order_id,
                                &meta,
                                &risk_engine_tick,
                                &staged,
                                OrderReason::SystemBusy,
                            );
                            refused_frames = Some(staged);
                        }
                        tracing::warn!(
                            user_id = evt.user_id,
                            "liquidation order dropped: ring full"
                        );
                    } else {
                        if let Some(ref t) = tracer_liq {
                            t.record_sym(MS_LIQ_ORDER_SENT, order_id, &evt_symbol);
                        }
                        if external.is_none() {
                            tracing::warn!(
                                user_id = evt.user_id,
                                order_id,
                                qty_lots = evt.qty_lots,
                                sym = sym_str,
                                "liquidation order queued"
                            );
                        }
                    }
                    }
                    if let Some(staged) = refused_frames {
                        publish_owed(Some(&persist_pub_tick), staged).await;
                    }
                }
            }
        });
    }

    // ── Periodic depth broadcaster ───────────────────────────────────────────
    // Live ticker/kline/agg is generated from Aeron trade events. This
    // periodic task is off by default and only handles depth snapshots.
    // ── S5: trigger hydrate + recovery + firing task ───────────────────
    {
        use crate::risk::trigger::firing_margin_atoms;
        use lightning_transport::{AeronCmd, OrderMeta, pack_str16};
        let pool_t = state.db.clone();
        let runtime_meta_t = open_order_meta.clone();
        let books = trigger_books.clone();
        let trigger_catalog = state.catalog.clone();
        let trigger_tiers = state.risk_tiers.clone();
        let engine_t = state.risk_engine.clone();
        let cmd_tx_t = state.liq_cmd_tx.clone();
        let next_id_t = state.next_order_id.clone();
        let pending_meta_t = state.pending_meta.clone();
        let resp_stream_t = state.response_stream_id;
        let persist_t = state.persist_pub.clone();
        tokio::spawn(async move {
            // Hydrate the untriggered rows into the firing books.
            // Only this shard's users (split mode): see load_untriggered.
            let rows = load_untriggered(pool_t.as_ref(), oms_shard)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!("trigger hydrate failed: {e}");
                    Vec::new()
                });
            let hydrated = rows.len();
            for (symbol, direction, trigger) in rows {
                books
                    .entry(symbol)
                    .or_default()
                    .lock()
                    .insert(direction, trigger);
            }
            // Children of fired triggers the engine never answered (the
            // desk died between the firing commit and the answer) are left
            // pending, never re-sent and never closed: see
            // interrupted_children. Only counted and logged.
            let interrupted = note_interrupted_children(pool_t.as_ref(), owns_user).await;
            tracing::info!(
                "trigger hydrate: {} untriggered; {} interrupted trigger child(ren) left pending (never re-sent; the user cancels)",
                hydrated,
                interrupted
            );

            // Firing loop: 50ms mark polling per symbol book.
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(50));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // The book that starts the sweep moves one place per tick, so
            // one symbol cannot take the persist headroom (D12) every tick.
            let mut first_book: usize = 0;
            let max_mark_age = std::time::Duration::from_millis(crate::mgmt::mark_stale_ms());
            loop {
                tick.tick().await;
                first_book = first_book.wrapping_add(1);
                let start = first_book % books.len().max(1);
                // Pass 0 visits books start.., pass 1 books ..start.
                for pass in 0..2 {
                    for (i, entry) in books.iter().enumerate() {
                        if (pass == 0) != (i >= start) {
                            continue;
                        }
                        let symbol = entry.key().clone();
                        let sym16 = lightning_transport::wire::persist_event::pack_str(&symbol);
                        let mark = if oms_mode {
                            engine_t.liquidation_mark_ticks(lightning_transport::wire::instruments::ensure(&sym16), max_mark_age)
                        } else {
                            engine_t.mark_price_ticks(lightning_transport::wire::instruments::ensure(&sym16))
                        };
                        let Some(mark) = mark else {
                            continue;
                        };
                        let fired = {
                            let mut book = entry.value().lock();
                            if book.is_empty() {
                                continue;
                            }
                            // D12: checked per symbol per tick, before any
                            // trigger leaves the book.
                            due_if_admitted(&mut book, mark, persist_t.as_deref())
                        };
                        for (direction, t) in fired {
                            let Some(id) = next_id_t.take() else {
                                entry.value().lock().insert(direction, t);
                                continue;
                            };
                            let oid = id as i64;
                            let back_to_book = inject_trigger_order(
                                t.margin_mode,
                                &trigger_catalog,
                                &trigger_tiers,
                                &pool_t,
                                &engine_t,
                                &cmd_tx_t,
                                &pending_meta_t,
                                &runtime_meta_t,
                                resp_stream_t,
                                t.id,
                                oid,
                                t.user_id,
                                &symbol,
                                t.side,
                                t.is_market,
                                t.price_ticks,
                                t.qty_lots,
                            )
                            .await;
                            // Still untriggered in PG: fires on a later tick
                            // (with a fresh child id), not only after a restart.
                            if back_to_book {
                                entry.value().lock().insert(direction, t);
                            }
                        }
                    }
                }
            }
        });
    }

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    if let Some(config) = oms {
        anyhow::ensure!(
            config.shard_count == lightning_domain::counter_shard::counter_shard_count(),
            "OMS shard routing mismatch"
        );
        // Transfers reach the workers through their management queues.
        let mgmt = crate::mgmt::MgmtQueues::new(config.worker_count());
        let admission = crate::gateway_link::start(
            config.clone(), state.clone(), mgmt.clone(), persist_config.multi_partition(),
            catalog.as_mut().map(|c| std::mem::take(&mut c.workers)),
        ).await?;
        crate::mgmt::start(config, state, mgmt, database_url, marks)?;
        tokio::signal::ctrl_c().await?;
        admission.save().await?;
        return Ok(());
    }
    // Single desk: the periodic transfer sweep applies directly, like the
    // REST route.
    {
        let state = state.clone();
        let persist = persist_pub.clone();
        tokio::spawn(async move {
            let exec = crate::transfer::Executor::Direct {
                engine: &state.risk_engine,
                queue: &persist,
            };
            crate::transfer::sweep::run(&state.transfers, &state.db, &exec, transfer_owner).await;
        });
    }
    let app = router(state).layer(cors);
    let addr_str = format!("0.0.0.0:{port}");
    let tcp_nodelay = !matches!(
        std::env::var("DESK_TCP_NODELAY").as_deref(),
        Ok("0" | "false")
    );
    tracing::info!(%addr_str, tcp_nodelay, "Desk Server listening");

    use hyper_util::rt::{TokioExecutor, TokioIo};
    use hyper_util::server::conn::auto::Builder as ConnBuilder;
    use tower_service::Service;

    let listener = TcpListener::bind(&addr_str).await?;

    loop {
        let (stream, peer) = match listener.accept().await {
            Ok((s, p)) => {
                let _ = s.set_nodelay(tcp_nodelay);
                (s, p)
            }
            Err(e) => {
                tracing::warn!("accept error: {e}");
                continue;
            }
        };

        let app_per_conn = app.clone();
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let builder = ConnBuilder::new(TokioExecutor::new());
            let svc_fn = hyper::service::service_fn(move |req| {
                let mut svc = app_per_conn.clone();
                async move { svc.call(req).await }
            });
            let conn = builder.serve_connection_with_upgrades(io, svc_fn);
            if let Err(e) = conn.await {
                tracing::debug!("conn from {peer} ended: {e}");
            }
        });
    }
}
