use super::*;
use crate::config::example;
use lightning_model::{OrderStatus::*, Side::*};

const BID: i64 = 5_000_000_000_000;
const TICK: i64 = 1_000_000;

fn placed(count: u64) -> Vec<(u64, OrderStatus)> {
    (1..=count).map(|id| (id, Pending)).collect()
}

#[test]
fn shift_keeps_38_ids_and_waits_for_terminals() {
    let cfg = example();
    let pair = &cfg.pairs[0];
    let mut book = Book::default();
    let mut seq = 1;
    let first = Some((BID, BID + TICK));
    let shift = Some((BID + TICK, BID + 2 * TICK));
    let Some(Command::Place { orders, .. }) = book.reconcile(pair, first, &mut seq).unwrap() else {
        panic!()
    };
    assert_eq!(orders.len(), 40);
    assert!(book.reconcile(pair, shift, &mut seq).unwrap().is_none());
    book.ack("0000000000000001", placed(40)).unwrap();
    assert!(book.reconcile(pair, first, &mut seq).unwrap().is_none());
    let Some(Command::Cancel(ids)) = book.reconcile(pair, shift, &mut seq).unwrap() else {
        panic!()
    };
    assert_eq!(ids, [2, 39]);
    assert!(book.reconcile(pair, shift, &mut seq).unwrap().is_none());
    book.update(None, 2, Canceled);
    assert!(book.reconcile(pair, shift, &mut seq).unwrap().is_none());
    book.update(None, 39, Filled);
    let Some(Command::Place { orders, .. }) = book.reconcile(pair, shift, &mut seq).unwrap() else {
        panic!()
    };
    assert_eq!(orders.len(), 2);
    assert_eq!(orders[0].1, (Buy, BID + TICK));
    assert_eq!(orders[1].1, (Sell, BID + 21 * TICK));
    assert_eq!(book.orders.values().filter(|o| o.id.is_some()).count(), 38);
}

#[test]
fn early_fill_does_not_revive_and_partial_keeps_priority() {
    let levels = [(Buy, BID), (Sell, BID + TICK)];
    let mut book = Book::default();
    let mut seq = 1;
    let Some(Command::Place { orders, .. }) = book.diff(&levels, &mut seq) else {
        panic!()
    };
    book.update(Some(&orders[0].0), 1, Filled);
    book.ack("0000000000000001", placed(2)).unwrap();
    book.update(None, 2, PartiallyFilled);
    let Some(Command::Place { orders, .. }) = book.diff(&levels, &mut seq) else {
        panic!()
    };
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].1, (Buy, BID));
}

#[test]
fn reject_does_not_block_cancelling_other_side() {
    let mut book = Book::default();
    let mut seq = 1;
    let levels = [(Buy, BID), (Sell, BID + TICK)];
    book.diff(&levels, &mut seq).unwrap();
    book.ack("0000000000000001", vec![(0, Rejected), (42, Pending)])
        .unwrap();
    assert!(book.diff(&levels, &mut seq).is_none());
    let Some(Command::Cancel(ids)) = book.diff(&[], &mut seq) else {
        panic!()
    };
    assert_eq!(ids, [42]);
}

#[test]
fn newer_bbo_supersedes_intermediate_levels_while_canceling() {
    let mut book = Book::default();
    let mut seq = 1;
    book.diff(&[(Buy, BID)], &mut seq).unwrap();
    book.ack("0000000000000001", placed(1)).unwrap();
    assert!(book.diff(&[(Buy, BID + TICK)], &mut seq).is_some());
    let latest = [(Buy, BID + 2 * TICK)];
    assert!(book.diff(&latest, &mut seq).is_none());
    book.update(None, 1, Canceled);
    let Some(Command::Place { orders, .. }) = book.diff(&latest, &mut seq) else {
        panic!()
    };
    assert_eq!(orders[0].1, latest[0]);
}
