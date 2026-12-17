use super::*;
use lightning_domain::money::AmountAtoms;
use lightning_model::OrderReason;
use lightning_transport::wire::persist_event::pack_str;

fn upsert_payload(id: i64) -> OrderUpsertV2Payload {
    OrderUpsertV2Payload {
        id,
        user_id: 7,
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
        trading_account_no: 0,
        side: Side::Buy.code(),
        order_type: OrderType::Limit.code(),
        time_in_force: TimeInForce::GTC.code(),
        flags: 0,
        source: OrderSource::ApiWs.code(),
        status: OrderStatus::Pending.code(),
        reason: 0,
        client_order_id_len: 0,
        price_atoms: 7_000_000_000_000,
        quantity_atoms: 10_000_000,
        filled_atoms: 0,
        parent_order_id: 0,
        client_order_id: [0; 32],
        created_at_ms: 1_700_000_000_000,
    }
}

fn upsert_frame(id: i64) -> PersistFrame {
    PersistFrame::order_upsert_v2(upsert_payload(id))
}

#[test]
fn push_decodes_upsert_into_row() {
    let mut b = PgWriteBatch::new();
    assert!(b.push(&upsert_frame(42)));
    assert_eq!(b.upserts.len(), 1);
    let row = &b.upserts[0];
    assert_eq!(
        (row.id, row.user_id, row.instrument_id),
        (42, 7, lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")) as i32)
    );
    assert_eq!(
        (row.side, row.order_type, row.time_in_force, row.source),
        (1, 1, 1, 2)
    );
    assert_eq!((row.status, row.reason), (1, None));
    assert_eq!(
        (row.price_atoms, row.quantity_atoms, row.filled_atoms),
        (Some(7_000_000_000_000), 10_000_000, 0)
    );
    assert_eq!(
        (row.parent_order_id, row.client_order_id.as_deref()),
        (None, None)
    );
}

#[test]
fn upsert_with_zero_price_becomes_null() {
    let mut p = upsert_payload(99);
    p.price_atoms = 0;
    let mut b = PgWriteBatch::new();
    assert!(b.push(&PersistFrame::order_upsert_v2(p)));
    assert_eq!(b.upserts[0].price_atoms, None, "zero sentinel → NULL");
}

#[test]
fn upsert_with_unknown_status_is_skipped() {
    let mut p = upsert_payload(1);
    p.status = 99;
    let mut b = PgWriteBatch::new();
    assert!(!b.push(&PersistFrame::order_upsert_v2(p)));
    assert_eq!((b.skipped(), b.skip_counts().upsert_bad_code), (1, 1));
    assert!(b.is_empty());
}

/// Amounts the table's CHECKs would refuse are skipped here instead of
/// failing the whole batch on every retry.
#[test]
fn upsert_with_impossible_amounts_is_skipped() {
    let mutations: [fn(&mut OrderUpsertV2Payload); 4] = [
        |p| p.quantity_atoms = 0,
        |p| p.price_atoms = -1,
        |p| p.filled_atoms = -1,
        |p| p.filled_atoms = p.quantity_atoms + 1,
    ];
    let mut b = PgWriteBatch::new();
    for mutate in mutations {
        let mut p = upsert_payload(1);
        mutate(&mut p);
        assert!(!b.push(&PersistFrame::order_upsert_v2(p)));
    }
    assert_eq!((b.skipped(), b.skip_counts().amount_atoms_invalid), (4, 4));
    let mut p = upsert_payload(1);
    p.instrument_id = 0;
    assert!(!b.push(&PersistFrame::order_upsert_v2(p)));
    assert_eq!(b.skip_counts().upsert_empty_string, 1);
    assert!(b.is_empty());
}

/// A trading account number the SMALLINT column cannot hold is a bad code.
#[test]
fn upsert_with_out_of_range_trading_account_is_skipped() {
    let mut p = upsert_payload(1);
    p.trading_account_no = u16::MAX;
    let mut b = PgWriteBatch::new();
    assert!(!b.push(&PersistFrame::order_upsert_v2(p)));
    assert_eq!(b.skip_counts().upsert_bad_code, 1);
}

/// A frame of a retired order kind (1 = upsert, 2 = delete, 5 = fill
/// update) as an old process sent it: kind byte plus the order id.
fn retired_frame(kind: u8, id: i64) -> PersistFrame {
    let mut f = PersistFrame::zero();
    f.kind = kind;
    f.payload[..8].copy_from_slice(&id.to_ne_bytes());
    f
}

/// The retired kinds are unknown; nothing is staged.
#[test]
fn retired_order_kinds_are_unknown() {
    let mut b = PgWriteBatch::new();
    for frame in [1, 2, 5].map(|kind| retired_frame(kind, 1)) {
        assert!(!b.push(&frame));
    }
    assert_eq!((b.skipped(), b.skip_counts().unknown_kind), (3, 3));
    assert!(b.is_empty());
}

#[test]
fn absolute_wallet_and_fund_frames_are_refused() {
    use lightning_transport::wire::persist_event::{AccountSetPayload, InsuranceFundSetPayload};
    let wallet = PersistFrame::account_set(AccountSetPayload {
        user_id: 3,
        asset: pack_str("USDT"),
        balance: 1.0,
        frozen: 0.0,
        balance_atoms: 100_000_000,
        frozen_atoms: 0,
    });
    let fund = PersistFrame::insurance_fund_set(InsuranceFundSetPayload { balance_atoms: 5 });
    let mut b = PgWriteBatch::new();
    assert!(!b.push(&wallet));
    assert!(!b.push(&fund));
    assert_eq!((b.skipped(), b.skip_counts().refused_absolute), (2, 2));
    assert!(b.is_empty());
}

#[test]
fn fill_frame_carries_status_and_reason() {
    let f = PersistFrame::order_fill_v2(OrderFillV2Payload {
        id: 17,
        filled_atoms: 3,
        status: OrderStatus::Rejected.code(),
        reason: OrderReason::PriceOutOfBand.code(),
        _pad: [0; 6],
    });
    let mut b = PgWriteBatch::new();
    assert!(b.push(&f));
    assert_eq!(b.fills.len(), 1);
    let row = &b.fills[0];
    assert_eq!(
        (row.id, row.status, row.reason, row.filled_atoms),
        (17, 6, Some(28), 3)
    );
    assert_eq!(b.skip_counts().terminal_without_reason, 0);
}

#[test]
fn v3_fill_frame_keeps_the_user_and_v2_has_none() {
    use lightning_transport::wire::persist_event::OrderFillV3Payload;
    let mut b = PgWriteBatch::new();
    assert!(b.push(&PersistFrame::order_fill_v3(OrderFillV3Payload {
        id: 17,
        user_id: 5,
        filled_atoms: 3,
        status: OrderStatus::Rejected.code(),
        reason: OrderReason::PriceOutOfBand.code(),
        _pad: [0; 6],
    })));
    assert!(b.push(&PersistFrame::order_fill_v2(OrderFillV2Payload {
        id: 18,
        filled_atoms: 0,
        status: OrderStatus::Rejected.code(),
        reason: OrderReason::PriceOutOfBand.code(),
        _pad: [0; 6],
    })));
    assert_eq!(
        (b.fills[0].id, b.fills[0].user_id, b.fills[0].status, b.fills[0].reason),
        (17, Some(5), 6, Some(28))
    );
    assert_eq!((b.fills[1].id, b.fills[1].user_id), (18, None));
}

#[test]
fn dedup_keeps_the_most_advanced_order_state() {
    fn fill(id: i64, status: i16, filled_atoms: i64) -> FillRow {
        FillRow {
            id,
            user_id: None,
            filled_atoms,
            status,
            reason: None,
        }
    }
    let rows = vec![
        fill(1, 4, 10),
        fill(1, 3, 4), // late open frame after the terminal one
        fill(2, 3, 6),
        fill(2, 3, 3), // late smaller fill
        fill(3, 3, 2),
        fill(3, 5, 2),
        fill(4, 2, 0),
        fill(4, 1, 0), // late pending after open
    ];
    let kept = dedup_most_advanced_indices(&rows, |r| (r.id, r.status, r.filled_atoms));
    let picked: Vec<(i64, i16, i64)> = kept
        .iter()
        .map(|&i| (rows[i].id, rows[i].status, rows[i].filled_atoms))
        .collect();
    assert_eq!(picked, vec![(1, 4, 10), (2, 3, 6), (3, 5, 2), (4, 2, 0)]);
}

#[test]
fn dedup_keep_last_keeps_last_occurrence() {
    #[derive(Clone)]
    struct R {
        id: i64,
        tag: u8,
    }
    let rows = vec![
        R { id: 1, tag: 10 },
        R { id: 2, tag: 20 },
        R { id: 1, tag: 11 }, // overrides id=1
        R { id: 3, tag: 30 },
        R { id: 2, tag: 21 }, // overrides id=2
    ];
    let out = dedup_keep_last_by_id(rows, |r| r.id);
    // Order: positions kept = indices 2,3,4 ⇒ ids [1,3,2] with last tags.
    let ids: Vec<i64> = out.iter().map(|r| r.id).collect();
    let tags: Vec<u8> = out.iter().map(|r| r.tag).collect();
    assert_eq!(ids, vec![1, 3, 2]);
    assert_eq!(tags, vec![11, 30, 21]);
}

#[test]
fn dedup_accounts_keeps_last_per_user_asset() {
    fn account_row(user_id: i64, asset: &str, balance: f64, frozen: f64) -> AccountRow {
        AccountRow {
            user_id,
            asset: asset.into(),
            balance_atoms: AmountAtoms::from_f64_round(balance).unwrap().atoms(),
            frozen_atoms: AmountAtoms::from_f64_round(frozen).unwrap().atoms(),
        }
    }

    let rows = vec![
        account_row(1, "USDT", 100.0, 0.0),
        account_row(2, "USDT", 200.0, 0.0),
        account_row(1, "USDT", 150.0, 5.0), // overrides user=1,USDT
        account_row(1, "BTC", 0.1, 0.0),
    ];
    let out = dedup_accounts_keep_last(rows);
    assert_eq!(out.len(), 3);
    // The "last (user=1, USDT)" row must have balance=150 not 100.
    let usdt_user1 = out
        .iter()
        .find(|r| r.user_id == 1 && r.asset == "USDT")
        .expect("user=1 USDT present");
    assert_eq!(usdt_user1.balance_atoms, 15_000_000_000);
    assert_eq!(usdt_user1.frozen_atoms, 500_000_000);
}

#[test]
fn fill_with_unknown_status_skipped() {
    // OrderStatus codes are 1..=7; 0 and 99 are not statuses.
    let mut b = PgWriteBatch::new();
    for status in [0, 99] {
        let f = PersistFrame::order_fill_v2(OrderFillV2Payload {
            id: 5,
            filled_atoms: 1,
            status,
            reason: 0,
            _pad: [0; 6],
        });
        assert!(!b.push(&f));
    }
    assert_eq!((b.skipped(), b.skip_counts().fill_bad_status), (2, 2));
}

#[test]
fn order_frames_route_by_order_id() {
    let fill = PersistFrame::order_fill_v2(OrderFillV2Payload {
        id: 7,
        filled_atoms: 0,
        status: 2,
        reason: 0,
        _pad: [0; 6],
    });
    assert_eq!(lane_of(&upsert_frame(7), 4), 3);
    assert_eq!(lane_of(&fill, 4), 3);
    assert_eq!(lane_of(&upsert_frame(8), 4), 0);
}

/// A trade and both its fills share the lane of their trade id, whatever
/// the order ids are.
#[test]
fn trade_frames_route_by_trade_id() {
    let trade = |trade_id: u64| {
        PersistFrame::trade_insert_v2(TradeInsertV2Payload {
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
            trade_id,
            buy_order_id: 8,
            sell_order_id: 13,
            price_atoms: 1,
            quantity_atoms: 1,
            taker_side: 1,
            ts_ms: 0,
        })
    };
    let fill = |trade_id: u64, order_id: i64| {
        PersistFrame::fill_insert(FillInsertPayload {
            margin_mode: 1,
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
            trade_id,
            order_id,
            user_id: 5,
            trading_account_no: 0,
            side: 1,
            liquidity: 1,
            price_atoms: 1,
            quantity_atoms: 1,
            fee_atoms: 0,
            realized_pnl_atoms: 0,
            ts_ms: 0,
        })
    };
    assert_eq!(lane_of(&trade(7), 4), 3);
    assert_eq!(lane_of(&fill(7, 8), 4), 3);
    assert_eq!(lane_of(&fill(7, 13), 4), 3);
    assert_eq!(lane_of(&trade(9), 4), 1);
}

fn transfer_applied_frame(transfer_id: i64, user_id: i64, direction: u8) -> PersistFrame {
    use lightning_transport::wire::persist_event::{RiskAccountSetPayload, TransferAppliedPayload};
    PersistFrame::transfer_applied(TransferAppliedPayload {
        transfer_id,
        user_id,
        amount_atoms: 500,
        direction,
        _pad: 0,
        trading_account_no: 0,
        _pad2: [0; 4],
        account: RiskAccountSetPayload {
            user_id,
            equity_atoms: 1_000,
            used_margin_atoms: 0,
            order_margin_atoms: 0,
            status: 0,
            _pad: 0,
            trading_account_no: 0,
            _pad2: [0; 4],
            cash_atoms: 1_000,
            version: 3,
        },
    })
}

#[test]
fn transfer_applied_keeps_its_snapshot_with_the_transfer() {
    let mut b = PgWriteBatch::new();
    assert!(b.push(&transfer_applied_frame(11, 7, 2)));
    assert_eq!(b.transfers.len(), 1);
    assert_eq!(b.transfers[0].transfer_id, 11);
    // The snapshot rides with the transfer: written only if the row moves.
    assert!(b.risk_accounts.is_empty());
    assert_eq!(
        (
            b.transfers[0].account.user_id,
            b.transfers[0].account.version
        ),
        (7, 3)
    );
    assert_eq!(b.len(), 1);
    // Unknown direction code: the frame is malformed and skipped whole.
    assert!(!b.push(&transfer_applied_frame(12, 7, 9)));
    assert_eq!(b.len(), 1);
    assert_eq!(b.skipped(), 1);
}

#[test]
fn transfer_applied_routes_by_user() {
    let frame = transfer_applied_frame(11, 7, 1);
    assert_eq!(lane_of(&frame, 4), 3);
}
