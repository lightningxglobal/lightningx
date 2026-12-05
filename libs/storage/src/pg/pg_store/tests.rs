use super::*;
use lightning_transport::wire::persist_event::pack_str;

fn upsert_frame(id: i64) -> PersistFrame {
    PersistFrame::order_upsert(OrderUpsertPayload {
        id,
        user_id: 7,
        symbol: pack_str("BTC_USDT"),
        side: 0,
        status: 0, // PENDING (DbOrderStatus::Pending = 0)
        _pad: [0; 6],
        order_type: pack_str("limit"),
        price: 70000.0,
        qty: 0.1,
        filled: 0.0,
        freeze_price: 70000.0,
        client_order_id: pack_str(""),
        created_at_ms: 1_700_000_000_000,
    })
}

#[test]
fn push_decodes_upsert_into_row() {
    let mut b = PgWriteBatch::new();
    assert!(b.push(&upsert_frame(42)));
    assert_eq!(b.upserts.len(), 1);
    assert_eq!(b.upserts[0].id, 42);
    assert_eq!(b.upserts[0].symbol, "BTC_USDT");
    assert_eq!(b.upserts[0].status, "PENDING");
    assert_eq!(b.upserts[0].price, Some(70000.0));
}

#[test]
fn upsert_with_zero_price_becomes_null() {
    let mut f = upsert_frame(99);
    if let Some(mut p) = f.as_order_upsert() {
        p.price = 0.0;
        f = PersistFrame::order_upsert(p);
    }
    let mut b = PgWriteBatch::new();
    assert!(b.push(&f));
    assert_eq!(b.upserts[0].price, None, "zero sentinel → NULL");
}

#[test]
fn upsert_with_unknown_status_is_skipped() {
    let mut f = upsert_frame(1);
    if let Some(mut p) = f.as_order_upsert() {
        p.status = 99;
        f = PersistFrame::order_upsert(p);
    }
    let mut b = PgWriteBatch::new();
    assert!(!b.push(&f));
    assert_eq!(b.skipped(), 1);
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
fn delete_frame_closes_the_order_as_rejected() {
    let f = PersistFrame::order_delete(OrderDeletePayload { id: 17 });
    let mut b = PgWriteBatch::new();
    assert!(b.push(&f));
    assert_eq!(b.fills.len(), 1);
    assert_eq!((b.fills[0].id, b.fills[0].status, b.fills[0].filled_atoms), (17, "REJECTED", 0));
}

#[test]
fn dedup_keeps_the_most_advanced_order_state() {
    fn fill(id: i64, status: &'static str, filled_atoms: i64) -> FillRow {
        FillRow { id, filled: 0.0, filled_atoms, status }
    }
    let rows = vec![
        fill(1, "COMPLETED", 10),
        fill(1, "TRADING", 4), // late open frame after the terminal one
        fill(2, "TRADING", 6),
        fill(2, "TRADING", 3), // late smaller fill
        fill(3, "TRADING", 2),
        fill(3, "CANCELED", 2),
    ];
    let kept = dedup_most_advanced_indices(&rows, |r| (r.id, r.status, r.filled_atoms));
    let picked: Vec<(i64, &str, i64)> =
        kept.iter().map(|&i| (rows[i].id, rows[i].status, rows[i].filled_atoms)).collect();
    assert_eq!(picked, vec![(1, "COMPLETED", 10), (2, "TRADING", 6), (3, "CANCELED", 2)]);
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
    // Wire encoding is 0..=4 (DbOrderStatus). 99 is out-of-range.
    let f = PersistFrame::order_fill_update(OrderFillUpdatePayload {
        id: 5,
        filled: 0.1,
        status: 99,
        _pad: [0; 7],
    });
    let mut b = PgWriteBatch::new();
    assert!(!b.push(&f));
    assert_eq!(b.skipped(), 1);
}

/// A3: push_upsert_row must return false (not silently store 0 atoms)
/// when the quantity is non-finite (NaN / infinity).
#[test]
fn push_upsert_row_skips_nonfinite() {
    use chrono::Utc;
    let mut b = PgWriteBatch::new();
    let ok = b.push_upsert_row(
        1,
        7,
        "BTC_USDT".to_string(),
        "buy",
        "limit".to_string(),
        Some(70000.0),
        f64::NAN, // non-finite quantity
        0.0,
        "PENDING",
        70000.0,
        None,
        Utc::now(),
    );
    assert!(!ok, "push_upsert_row should return false for NaN quantity");
    assert!(b.upserts.is_empty(), "no row must be staged when quantity is NaN");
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
    assert_eq!((b.transfers[0].account.user_id, b.transfers[0].account.version), (7, 3));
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
