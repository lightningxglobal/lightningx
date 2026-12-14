use super::*;
use crate::config::example as config;
use lightning_model::OrderStatus::*;
use serde_json::Value;
const BID: i64 = 5_000_000_000_000;
const TICK: i64 = 1_000_000;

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
