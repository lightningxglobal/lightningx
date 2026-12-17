use super::*;
use crate::config::example as config;
use lightning_model::OrderStatus::*;
use serde_json::Value;
use serde_json::json;
const BID: i64 = 5_000_000_000_000;
const TICK: i64 = 1_000_000;

fn encode(pair: &crate::config::Pair, command: crate::book::Command) -> Value {
    let mut frames = protocol::frames(pair, command);
    assert_eq!(frames.len(), 1);
    frames.pop().unwrap()
}

fn placed(request: &Value) -> Vec<u8> {
    let results = request["orders"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, _)| (0, i as u64 + 1, Pending, None))
        .collect::<Vec<_>>();
    ws_sbe::encode_orders_placed(request["batch_id"].as_str().unwrap(), &results)
}

#[test]
fn restore_ignores_other_clients_retires_old_size_and_duplicates() {
    let cfg = config();
    let pair = &cfg.pairs[0];
    let rows = [
        (10, "manual", "0.001"),
        (11, "mm-bot-a", "0.001"),
        (12, "mm-bot-b", "0.001"),
        (13, "mm-bot-c", "0.002"),
    ]
    .map(|(id, key, qty)| {
        serde_json::from_value(json!({
            "order_id": id.to_string(), "client_order_id":key,
            "price":"50000","side":"buy","quantity":qty
        }))
        .unwrap()
    });
    let mut book = Book::default();
    protocol::restore(&mut book, pair, rows.into()).unwrap();
    let mut seq = 9;
    let cancel = encode(
        pair,
        book.reconcile(pair, Some((BID, BID + TICK)), &mut seq)
            .unwrap()
            .unwrap(),
    );
    assert_eq!(cancel["order_ids"], json!([12, 13]));
    for id in [12, 13] {
        book.update(None, id, Canceled);
    }

    assert_eq!(
        encode(pair, book.reconcile(pair, None, &mut seq).unwrap().unwrap())["order_ids"],
        json!([11])
    );
}

#[test]
fn independent_pairs_ignore_repeats_and_replenish_only_filled_side() {
    let cfg = config();
    let mut books = [Book::default(), Book::default()];
    let mut seq = 1;
    let prices = Some((BID, BID + TICK));
    let mut requests = Vec::new();
    for (pair, book) in cfg.pairs.iter().zip(&mut books) {
        requests.push(encode(
            pair,
            book.reconcile(pair, prices, &mut seq).unwrap().unwrap(),
        ));
    }
    for request in requests.iter().rev() {
        handle(&mut books, &placed(request)).unwrap();
    }
    for (pair, book) in cfg.pairs.iter().zip(&mut books) {
        assert!(book.reconcile(pair, prices, &mut seq).unwrap().is_none());
        assert!(book.reconcile(pair, prices, &mut seq).unwrap().is_none());
    }
    let client = requests[0]["orders"][0]["client_order_id"]
        .as_str()
        .unwrap();
    let fill = ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
        margin_mode: Some(lightning_model::MarginKind::Cross),
        order_id: 1,
        client_order_id: Some(lightning_model::ClientOrderId::parse(client).unwrap()),
        status: Filled,
        reason: None,
        filled_qty: 0.001,
        last_fill_price: 50000.0,
        ts_ms: 1,
        trade_id: 1,
    });
    handle(&mut books, &fill).unwrap();
    let add = books[0]
        .reconcile(&cfg.pairs[0], prices, &mut seq)
        .unwrap()
        .unwrap();
    let add = encode(&cfg.pairs[0], add);
    assert_eq!(add["orders"].as_array().unwrap().len(), 1);
    assert_eq!(add["orders"][0]["side"], "buy");
    assert!(
        books[1]
            .reconcile(&cfg.pairs[1], prices, &mut seq)
            .unwrap()
            .is_none()
    );
    let cancel = books[1]
        .reconcile(&cfg.pairs[1], None, &mut seq)
        .unwrap()
        .unwrap();
    let cancel = encode(&cfg.pairs[1], cancel);
    assert_eq!(cancel["order_ids"].as_array().unwrap().len(), 40);
}

#[test]
fn startup_cancels_owned_orders_across_symbols_even_if_prices_overlap() {
    let rows = [
        ("BTC_USDT", Some("mm-bot-123")),
        ("ETH_USDT", Some("mm-bot-124")),
        ("SOL_USDT", Some("manual")),
        ("BTC_USDT", None),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (symbol, client))| {
        serde_json::from_value(json!({
            "order_id":(index+1).to_string(),"client_order_id":client,"symbol":symbol,
            "side":"buy","price":"50000","quantity":"0.001"
        }))
        .unwrap()
    })
    .collect();
    let ids = startup::owned_ids(rows).unwrap();
    assert_eq!(ids, [1, 2]);
}

#[test]
fn startup_waits_for_every_terminal_and_ignores_batch_acceptance() {
    let mut pending = std::collections::HashSet::from([1, 2]);
    startup::on_reply(&mut pending, &ws_sbe::encode_batch_cancel_ok(2)).unwrap();
    for (id, status, left) in [
        (1, PartiallyFilled, 2),
        (1, Canceled, 1),
        (3, Filled, 1),
        (2, Filled, 0),
    ] {
        let reply = ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
            margin_mode: Some(lightning_model::MarginKind::Cross),
            order_id: id,
            status,
            reason: None,
            client_order_id: None,
            filled_qty: 0.0,
            last_fill_price: 0.0,
            ts_ms: 1,
            trade_id: 1,
        });
        startup::on_reply(&mut pending, &reply).unwrap();
        assert_eq!(pending.len(), left);
    }
}

#[test]
fn twenty_one_levels_split_and_ack_in_reverse_order() {
    let mut cfg = config();
    let p = &mut cfg.pairs[0];
    p.levels_per_side = 21;
    let mut book = Book::default();
    let mut seq = 1;
    let prices = Some((BID, BID + TICK));
    let request = book.reconcile(p, prices, &mut seq).unwrap().unwrap();
    let frames = protocol::frames(p, request);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["orders"].as_array().unwrap().len(), 40);
    assert_eq!(frames[1]["orders"].as_array().unwrap().len(), 2);
    for frame in frames.iter().rev() {
        handle(std::slice::from_mut(&mut book), &placed(frame)).unwrap();
        assert!(book.reconcile(p, prices, &mut seq).unwrap().is_none());
    }
    let cancel = book.reconcile(p, None, &mut seq).unwrap().unwrap();
    let canceled: usize = protocol::frames(p, cancel)
        .iter()
        .map(|v| v["order_ids"].as_array().unwrap().len())
        .sum();
    assert_eq!(canceled, 42);
}

#[test]
fn quote_interval_waits_for_latest_bbo_but_does_not_hold_stale_cancels() {
    let start = Instant::now();
    let due = start + Duration::from_millis(100);
    let mut schedule = Schedule::new(2);
    schedule.record(0, start, 100);
    assert_eq!(schedule.next_deadline(start), Some(due));
    assert!(schedule.waiting(0, start, true));
    assert!(!schedule.waiting(1, start, true));
    assert!(!schedule.waiting(0, start, false));
    assert!(!schedule.waiting(0, due, true));
    assert_eq!(schedule.next_deadline(due), None);
}

#[test]
fn below_minimum_bbo_withdraws_both_early_and_late_batches() {
    let mut cfg = config();
    let pair = &mut cfg.pairs[0];
    pair.levels_per_side = 21;
    let mut book = Book::default();
    let mut seq = 1;
    let request = book
        .reconcile(pair, Some((BID, BID + TICK)), &mut seq)
        .unwrap()
        .unwrap();
    let frames = protocol::frames(pair, request);
    let now = Instant::now();
    let mut schedule = Schedule::new(1);
    schedule.record(0, now, 60000);
    let prices = pair.quotable(Some((100 * TICK, 101 * TICK)));
    assert_eq!(prices, None);
    assert!(!schedule.waiting(0, now, prices.is_some()));
    for (frame, count) in frames.iter().zip([40, 2]) {
        handle(std::slice::from_mut(&mut book), &placed(frame)).unwrap();
        let cancel = book.reconcile(pair, prices, &mut seq).unwrap().unwrap();
        assert_eq!(
            encode(pair, cancel)["order_ids"].as_array().unwrap().len(),
            count
        );
    }
}

#[test]
fn measures_first_open_and_each_accepted_entry_even_when_ack_arrives_last() {
    use super::latency::Receipt;
    let cfg = config();
    let pair = &cfg.pairs[0];
    let mut books = [Book::default()];
    let mut seq = 1;
    let req = encode(
        pair,
        books[0]
            .reconcile(pair, Some((BID, BID + TICK)), &mut seq)
            .unwrap()
            .unwrap(),
    );
    let sent = std::time::Instant::now();
    let batch = req["batch_id"].as_str().unwrap();
    books[0].sent(batch, sent);
    let open = ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
        margin_mode: Some(lightning_model::MarginKind::Cross),
        order_id: 1,
        client_order_id: Some(
            lightning_model::ClientOrderId::parse(
                req["orders"][0]["client_order_id"].as_str().unwrap(),
            )
            .unwrap(),
        ),
        status: Open,
        reason: None,
        filled_qty: 0.0,
        last_fill_price: 0.0,
        ts_ms: 1,
        trade_id: 0,
    });
    assert_eq!(
        handle(&mut books, &open).unwrap(),
        Some(Receipt::OrderNew(sent))
    );
    assert!(handle(&mut books, &open).unwrap().is_none());
    let mut entries: Vec<_> = (1..40).map(|i| (0, i, Pending, None)).collect();
    entries.push((0, 0, Rejected, None));
    let reply = ws_sbe::encode_orders_placed(batch, &entries);
    assert_eq!(
        handle(&mut books, &reply).unwrap(),
        Some(Receipt::Ack {
            sent,
            accepted: 39,
            rejected: 1
        })
    );
    assert!(handle(&mut books, &reply).unwrap().is_none());
    assert!(handle(&mut books, &open).unwrap().is_none());
}

#[test]
fn halt_between_batches_preserves_only_sent_orders() {
    let mut cfg = config();
    let pair = &mut cfg.pairs[0];
    pair.levels_per_side = 21;
    let mut book = Book::default();
    let mut seq = 1;
    let request = book
        .reconcile(pair, Some((BID, BID + TICK)), &mut seq)
        .unwrap()
        .unwrap();
    let frames = protocol::frames(pair, request);
    book.sent(
        frames[0]["batch_id"].as_str().unwrap(),
        std::time::Instant::now(),
    );
    pair.market = Default::default();
    assert!(!book.can_continue_placing(pair));
    assert!(!book.pending_batch(frames[1]["batch_id"].as_str().unwrap()));
    handle(std::slice::from_mut(&mut book), &placed(&frames[0])).unwrap();
    let cancel = book.reconcile(pair, None, &mut seq).unwrap().unwrap();
    assert_eq!(
        encode(pair, cancel)["order_ids"].as_array().unwrap().len(),
        40
    );
}
