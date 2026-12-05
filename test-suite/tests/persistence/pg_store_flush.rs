//! Integration test for `pg_store::PgWriteBatch` — exercises the wire-format
//! to PG path without running Aeron. Verifies row count, status, fill, and
//! account writes survive a flush.
//!
//! Requires PG at DATABASE_URL (defaults to
//! postgres://user:password@localhost:5432/mydb). Skips gracefully when PG
//! is unreachable.

use lightning_model::{
    MatchingEventKind, OrderFlags, OrderReason, OrderSource, OrderType, Side, TimeInForce,
};
use lightning_storage::pg::pg_store::PgWriteBatch;
use lightning_transport::wire::persist_event::{
    AccountSetPayload, MatchingEventPayload,
    OrderFillV2Payload, OrderUpsertV2Payload, PersistFrame,
    RiskAccountSetPayload, TradeInsertPayload, TradeSidePnlPayload, pack_str,
};
use sqlx::{PgPool, Row};
use uuid::Uuid;

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .ok()?;
    lightning_infra::db::run_migrations(&pg).await.ok()?;
    Some(pg)
}

async fn make_user(pg: &PgPool) -> Option<i64> {
    let email = format!("pgwriter_{}@lightning.test", Uuid::new_v4());
    let row = sqlx::query("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(email)
        .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
        .fetch_one(pg)
        .await
        .ok()?;
    let id: i64 = row.try_get("id").ok()?;
    Some(id)
}

async fn cleanup(pg: &PgPool, user_id: i64) {
    let _ = sqlx::query("DELETE FROM trades WHERE buy_order_id IN (SELECT id FROM orders WHERE user_id=$1) OR sell_order_id IN (SELECT id FROM orders WHERE user_id=$1)")
        .bind(user_id)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM order_parked_updates WHERE id BETWEEN $1 AND $1 + 99")
        .bind(980_000_000_000 + user_id * 100)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM orders WHERE user_id=$1")
        .bind(user_id)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM accounts WHERE user_id=$1")
        .bind(user_id)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(user_id)
        .execute(pg)
        .await;
}

const PENDING: u8 = 1;
const OPEN: u8 = 2;
const PARTIALLY_FILLED: u8 = 3;
const FILLED: u8 = 4;
const CANCELED: u8 = 5;
const REJECTED: u8 = 6;

/// 0.1 BTC in atoms.
const QTY: i64 = 10_000_000;

/// A limit GTC buy of 0.1 BTC_USDT at 70,000 from the REST API.
fn upsert_payload(id: i64, user_id: i64, status: u8) -> OrderUpsertV2Payload {
    OrderUpsertV2Payload {
        id,
        user_id,
        symbol: pack_str("BTC_USDT"),
        trading_account_no: 0,
        side: Side::Buy.code(),
        order_type: OrderType::Limit.code(),
        time_in_force: TimeInForce::GTC.code(),
        flags: 0,
        source: OrderSource::ApiRest.code(),
        status,
        reason: 0,
        client_order_id_len: 0,
        _pad: [0; 6],
        price_atoms: 7_000_000_000_000,
        quantity_atoms: QTY,
        filled_atoms: 0,
        parent_order_id: 0,
        client_order_id: [0; 32],
        created_at_ms: 1_700_000_000_000,
    }
}

fn upsert(id: i64, user_id: i64, status: u8) -> PersistFrame {
    PersistFrame::order_upsert_v2(upsert_payload(id, user_id, status))
}

/// Order ids of one test user: rows are never deleted by the writer, so
/// fixed ids would collide with rows a failed earlier run left behind.
fn order_id(user_id: i64, n: i64) -> i64 {
    980_000_000_000 + user_id * 100 + n
}

fn upsert_filled(id: i64, user_id: i64, status: u8, filled_atoms: i64) -> PersistFrame {
    let mut p = upsert_payload(id, user_id, status);
    p.filled_atoms = filled_atoms;
    PersistFrame::order_upsert_v2(p)
}

fn with_client_order_id(mut p: OrderUpsertV2Payload, coid: &str) -> OrderUpsertV2Payload {
    p.client_order_id = pack_str(coid);
    p.client_order_id_len = coid.len() as u8;
    p
}

fn fill(id: i64, filled_atoms: i64, status: u8, reason: u8) -> PersistFrame {
    PersistFrame::order_fill_v2(OrderFillV2Payload { id, filled_atoms, status, reason, _pad: [0; 6] })
}

/// (status, reason, filled_atoms) of the row.
async fn order_state(pg: &PgPool, id: i64) -> Option<(i16, Option<i16>, i64)> {
    sqlx::query_as("SELECT status, reason, filled_atoms FROM orders WHERE id=$1")
        .bind(id)
        .fetch_optional(pg)
        .await
        .expect("select order")
}

async fn parked_count(pg: &PgPool, ids: &[i64]) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM order_parked_updates WHERE id = ANY($1::bigint[])")
        .bind(ids)
        .fetch_one(pg)
        .await
        .expect("count parked")
}

/// An upsert stores every column of the frame, as codes and atoms.
#[tokio::test]
async fn upsert_v2_inserts_full_row() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let (id, parent, market) = (order_id(user_id, 1), order_id(user_id, 2), order_id(user_id, 3));
    let mut p = with_client_order_id(upsert_payload(id, user_id, PARTIALLY_FILLED), "mm-7.a:b_c");
    p.trading_account_no = 3;
    p.side = Side::Sell.code();
    p.time_in_force = TimeInForce::PostOnly.code();
    p.flags = OrderFlags::REDUCE_ONLY;
    p.source = OrderSource::Trigger.code();
    p.filled_atoms = 4_000_000;
    p.parent_order_id = parent;
    let mut m = upsert_payload(market, user_id, CANCELED);
    m.order_type = OrderType::Market.code();
    m.time_in_force = TimeInForce::IOC.code();
    m.source = OrderSource::Liquidation.code();
    m.price_atoms = 0;
    m.reason = OrderReason::IocRemainder.code();
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&PersistFrame::order_upsert_v2(p)));
    assert!(batch.push(&PersistFrame::order_upsert_v2(m)));
    assert_eq!(batch.flush(&pg).await.expect("flush"), 2);

    let codes: (i64, i16, String, i16, i16, i16, i16, i16, i16, Option<i16>, Option<i16>) = sqlx::query_as(
        "SELECT user_id, trading_account_no, symbol, side, order_type, time_in_force, flags, source,
                status, reason, trigger_direction
           FROM orders WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pg)
    .await
    .expect("row codes");
    assert_eq!(codes, (user_id, 3, "BTC_USDT".into(), 2, 1, 4, 1, 3, 3, None, None));
    let rest: (Option<i64>, i64, i64, Option<i64>, Option<i64>, Option<String>, i64) = sqlx::query_as(
        "SELECT price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, parent_order_id,
                client_order_id, (EXTRACT(EPOCH FROM created_at) * 1000)::bigint
           FROM orders WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pg)
    .await
    .expect("row amounts");
    assert_eq!(
        rest,
        (Some(7_000_000_000_000), QTY, 4_000_000, None, Some(parent), Some("mm-7.a:b_c".into()), 1_700_000_000_000)
    );
    let market_row: (i16, i16, i16, Option<i64>, i16, Option<i16>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT order_type, time_in_force, source, price_atoms, status, reason, parent_order_id, client_order_id
           FROM orders WHERE id = $1",
    )
    .bind(market)
    .fetch_one(&pg)
    .await
    .expect("market row");
    assert_eq!(market_row, (2, 2, 4, None, 5, Some(3), None, None), "0 price / parent / id stored as NULL");

    cleanup(&pg, user_id).await;
}

/// A terminal fill frame that overtakes its insert is parked with its
/// reason, and the insert lands the row already terminal.
#[tokio::test]
async fn fill_before_insert_is_parked_with_reason() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let id = order_id(user_id, 1);
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill(id, 0, CANCELED, OrderReason::UserCanceled.code())));
    batch.flush(&pg).await.expect("flush early cancel");
    assert_eq!(order_state(&pg, id).await, None, "nothing to insert from a fill frame");
    let parked: (i16, Option<i16>, i64) =
        sqlx::query_as("SELECT status, reason, filled_atoms FROM order_parked_updates WHERE id = $1")
            .bind(id)
            .fetch_one(&pg)
            .await
            .expect("parked row");
    assert_eq!(parked, (5, Some(1), 0));

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush late insert");
    assert_eq!(order_state(&pg, id).await, Some((5, Some(1), 0)));
    assert_eq!(parked_count(&pg, &[id]).await, 0, "an applied parked update is consumed");

    cleanup(&pg, user_id).await;
}

/// A fill frame past the order's quantity (a publisher bug) is clamped to
/// the quantity and counted: the CHECK would otherwise fail the flush and
/// the lane would retry it forever. Same for a parked fill applied when
/// the insert lands.
#[tokio::test]
async fn overfill_is_clamped_and_counted() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let (id, parked) = (order_id(user_id, 1), order_id(user_id, 2));
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, OPEN)));
    assert!(batch.push(&fill(parked, QTY + 7, FILLED, 0)));
    batch.flush(&pg).await.expect("flush insert and early overfill");
    assert!(batch.push(&fill(id, QTY + 5, FILLED, 0)));
    batch.flush(&pg).await.expect("an overfill must not fail the flush");
    assert!(batch.is_empty(), "nothing left to retry");
    assert_eq!(order_state(&pg, id).await, Some((4, None, QTY)));
    assert_eq!(batch.fill_clamps, 1);

    assert!(batch.push(&upsert(parked, user_id, OPEN)));
    batch.flush(&pg).await.expect("an overfill applied from parking must not fail the flush");
    assert_eq!(order_state(&pg, parked).await, Some((4, None, QTY)));
    assert_eq!(batch.fill_clamps, 2);

    cleanup(&pg, user_id).await;
}

/// A late `pending` frame never replaces `open`, in later batches and in
/// the same batch.
#[tokio::test]
async fn late_pending_does_not_regress_open() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let (id, same_batch) = (order_id(user_id, 1), order_id(user_id, 2));
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush open");
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, PENDING)));
    batch.flush(&pg).await.expect("flush late pending");
    assert_eq!(order_state(&pg, id).await, Some((2, None, 0)));

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(same_batch, user_id, OPEN)));
    assert!(batch.push(&upsert(same_batch, user_id, PENDING)));
    batch.flush(&pg).await.expect("flush both");
    assert_eq!(order_state(&pg, same_batch).await, Some((2, None, 0)));

    // Pending never replaces partially_filled either, and a live frame with
    // fewer fills keeps the row's status.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill(id, 3_000_000, PARTIALLY_FILLED, 0)));
    batch.flush(&pg).await.expect("flush partial");
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill(id, 3_000_000, PENDING, 0)));
    assert!(batch.push(&upsert_filled(id, user_id, OPEN, 1_000_000)));
    batch.flush(&pg).await.expect("flush late frames");
    assert_eq!(order_state(&pg, id).await, Some((3, None, 3_000_000)));

    cleanup(&pg, user_id).await;
}

/// Once terminal, a row never changes: not by a parked terminal state
/// applied at insert, not by later live or replayed frames.
#[tokio::test]
async fn terminal_row_never_reopens() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let id = order_id(user_id, 1);
    let band = OrderReason::PriceOutOfBand.code();
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill(id, 0, REJECTED, band)));
    batch.flush(&pg).await.expect("flush reject");
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush insert");
    assert_eq!(order_state(&pg, id).await, Some((6, Some(28), 0)));

    for frame in [
        upsert(id, user_id, OPEN),
        upsert_filled(id, user_id, PARTIALLY_FILLED, 5_000_000),
        fill(id, QTY, FILLED, 0),
        fill(id, 0, CANCELED, OrderReason::UserCanceled.code()),
    ] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&frame));
        batch.flush(&pg).await.expect("flush later frame");
        assert_eq!(order_state(&pg, id).await, Some((6, Some(28), 0)));
    }

    // A filled row stays filled whatever arrives in the same batch.
    let other = order_id(user_id, 2);
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(other, user_id, PENDING)));
    assert!(batch.push(&fill(other, QTY, FILLED, 0)));
    assert!(batch.push(&fill(other, 2_000_000, PARTIALLY_FILLED, 0)));
    assert!(batch.push(&upsert(other, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush disordered batch");
    assert_eq!(order_state(&pg, other).await, Some((4, None, QTY)));
    assert_eq!(parked_count(&pg, &[id, other]).await, 0);

    cleanup(&pg, user_id).await;
}

/// An untriggered (7) trigger row belongs to the OMS trigger SQL: no
/// frame for its id (an id collision) ever moves it, and nothing is parked.
#[tokio::test]
async fn untriggered_row_is_never_moved_by_frames() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let id = order_id(user_id, 1);
    sqlx::query(
        "INSERT INTO orders (id, user_id, symbol, side, order_type, time_in_force, source, price_atoms,
                             quantity_atoms, trigger_price_atoms, trigger_direction, status)
         VALUES ($1, $2, 'BTC_USDT', 1, 1, 1, 1, 7000000000000, $3, 7100000000000, 1, 7)",
    )
    .bind(id)
    .bind(user_id)
    .bind(QTY)
    .execute(&pg)
    .await
    .expect("insert untriggered row");

    for frame in [
        upsert(id, user_id, PENDING),
        upsert(id, user_id, OPEN),
        upsert_filled(id, user_id, PARTIALLY_FILLED, 5_000_000),
        fill(id, QTY, FILLED, 0),
        fill(id, 0, CANCELED, OrderReason::UserCanceled.code()),
        fill(id, 0, REJECTED, OrderReason::PriceOutOfBand.code()),
    ] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&frame));
        batch.flush(&pg).await.expect("flush frame");
        assert_eq!(order_state(&pg, id).await, Some((7, None, 0)));
    }
    assert_eq!(parked_count(&pg, &[id]).await, 0);

    cleanup(&pg, user_id).await;
}

/// A canceled or rejected state without a reason is stored with a NULL
/// reason and counted.
#[tokio::test]
async fn terminal_without_reason_is_counted() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let id = order_id(user_id, 1);
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, CANCELED)));
    assert_eq!(batch.skip_counts().terminal_without_reason, 1);
    assert_eq!(batch.skipped(), 0, "the frame is stored, not skipped");
    batch.flush(&pg).await.expect("flush");
    assert_eq!(order_state(&pg, id).await, Some((5, None, 0)));

    // A fill frame counts the same way; filled needs no reason.
    let other = order_id(user_id, 2);
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(other, user_id, OPEN)));
    assert!(batch.push(&fill(other, QTY, FILLED, 0)));
    assert_eq!(batch.skip_counts().terminal_without_reason, 0);
    let rejected = order_id(user_id, 3);
    assert!(batch.push(&upsert(rejected, user_id, OPEN)));
    assert!(batch.push(&fill(rejected, 0, REJECTED, 0)));
    assert_eq!(batch.skip_counts().terminal_without_reason, 1);
    batch.flush(&pg).await.expect("flush");
    assert_eq!(order_state(&pg, rejected).await, Some((6, None, 0)));

    cleanup(&pg, user_id).await;
}

/// A client order id that `ClientOrderId::parse` refuses is stored as NULL
/// and counted; the order itself is stored.
#[tokio::test]
async fn invalid_client_order_id_is_stored_null() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let (id, good) = (order_id(user_id, 1), order_id(user_id, 2));
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&PersistFrame::order_upsert_v2(with_client_order_id(upsert_payload(id, user_id, OPEN), "a b"))));
    assert!(batch.push(&PersistFrame::order_upsert_v2(with_client_order_id(upsert_payload(good, user_id, OPEN), "a-b"))));
    assert_eq!(batch.skip_counts().upsert_bad_client_order_id, 1);
    // A length byte beyond the field is refused the same way.
    let mut long = with_client_order_id(upsert_payload(order_id(user_id, 3), user_id, OPEN), "x");
    long.client_order_id_len = 33;
    assert!(batch.push(&PersistFrame::order_upsert_v2(long)));
    assert_eq!(batch.skip_counts().upsert_bad_client_order_id, 2);
    batch.flush(&pg).await.expect("flush");

    let coids: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, client_order_id FROM orders WHERE user_id = $1 ORDER BY id")
            .bind(user_id)
            .fetch_all(&pg)
            .await
            .unwrap();
    assert_eq!(coids, vec![(id, None), (good, Some("a-b".into())), (order_id(user_id, 3), None)]);

    cleanup(&pg, user_id).await;
}

/// Unknown codes skip the upsert (`upsert_bad_code`); nothing is written.
#[test]
fn upsert_with_unknown_code_is_skipped() {
    let mutations: [fn(&mut OrderUpsertV2Payload); 6] = [
        |p| p.status = 0,
        |p| p.status = 8,
        |p| p.side = 0,
        |p| p.order_type = 3,
        |p| p.time_in_force = 5,
        |p| p.source = 7,
    ];
    let mut batch = PgWriteBatch::new();
    for mutate in mutations {
        let mut p = upsert_payload(1, 7, OPEN);
        mutate(&mut p);
        assert!(!batch.push(&PersistFrame::order_upsert_v2(p)));
    }
    assert_eq!(batch.skip_counts().upsert_bad_code, 6);
    assert_eq!(batch.skipped(), 6);
    assert!(batch.is_empty());
}

/// A frame of a retired order kind (1 = upsert, 2 = delete, 5 = fill
/// update) as an old process sent it: kind byte plus the order id.
fn retired_frame(kind: u8, id: i64) -> PersistFrame {
    let mut f = PersistFrame::zero();
    f.kind = kind;
    f.payload[..8].copy_from_slice(&id.to_ne_bytes());
    f
}

/// The retired order kinds 1 (upsert), 2 (delete) and 5 (fill update) are
/// counted as unknown and write nothing.
#[tokio::test]
async fn retired_kinds_are_unknown() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let id = order_id(user_id, 1);
    let mut batch = PgWriteBatch::new();
    for frame in [1, 2, 5].map(|kind| retired_frame(kind, id)) {
        assert!(!batch.push(&frame));
    }
    assert_eq!(batch.skip_counts().unknown_kind, 3);
    assert!(batch.is_empty());
    batch.flush(&pg).await.expect("flush");
    assert_eq!(order_state(&pg, id).await, None);
    assert_eq!(parked_count(&pg, &[id]).await, 0);

    cleanup(&pg, user_id).await;
}

#[tokio::test]
async fn upsert_then_fill_then_reject_round_trips_through_pg() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };

    let id_a = order_id(user_id, 1);
    let id_b = order_id(user_id, 2);

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id_a, user_id, PENDING)));
    assert!(batch.push(&upsert(id_b, user_id, PENDING)));
    let written = batch.flush(&pg).await.expect("flush upserts");
    assert_eq!(written, 2);
    assert_eq!(order_state(&pg, id_a).await, Some((1, None, 0)));

    // Apply a fill update — only status, reason and filled may change.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill(id_a, 4_000_000, PARTIALLY_FILLED, 0)));
    batch.flush(&pg).await.expect("flush fill");
    assert_eq!(order_state(&pg, id_a).await, Some((3, None, 4_000_000)));
    // Other order untouched.
    assert_eq!(order_state(&pg, id_b).await, Some((1, None, 0)));

    // A rejection closes the row and keeps it, with the fill it had.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill(id_a, 0, REJECTED, OrderReason::EngineUnavailable.code())));
    assert_eq!(batch.flush(&pg).await.expect("flush reject"), 1);
    assert_eq!(order_state(&pg, id_a).await, Some((6, Some(41), 4_000_000)));
    assert_eq!(order_state(&pg, id_b).await, Some((1, None, 0)));

    cleanup(&pg, user_id).await;
}

/// A first-event insert (taker filled on arrival) lands terminal.
#[tokio::test]
async fn first_event_insert_lands_terminal() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let taker = order_id(user_id, 1);
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert_filled(taker, user_id, FILLED, QTY)));
    batch.flush(&pg).await.expect("flush taker");
    assert_eq!(order_state(&pg, taker).await, Some((4, None, QTY)));
    cleanup(&pg, user_id).await;
}

/// A second order with a client order id another order already holds must
/// not stop the lane: the unique (user_id, client_order_id) index would
/// fail every retry of the batch forever. The newcomer is stored without
/// a client id, counted, and the lane and its checkpoint move on.
#[tokio::test]
async fn duplicate_client_order_id_does_not_wedge_the_lane() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    const PUBLISHER: u16 = 64_062;
    let _ = sqlx::query("DELETE FROM persist_checkpoints WHERE publisher_id = $1")
        .bind(i32::from(PUBLISHER))
        .execute(&pg)
        .await;
    let with_coid = |id: i64, coid: &str, seq: u64| {
        let mut f = PersistFrame::order_upsert_v2(with_client_order_id(upsert_payload(id, user_id, PENDING), coid));
        f.publisher_id = PUBLISHER;
        f.seq = seq;
        f
    };
    let (first, second, third, fourth, fifth) = (
        order_id(user_id, 1),
        order_id(user_id, 2),
        order_id(user_id, 3),
        order_id(user_id, 4),
        order_id(user_id, 5),
    );
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_coid(first, "K", 1)));
    batch.flush(&pg).await.expect("flush first");

    // Taken by another order already in PG, and twice inside one batch.
    assert!(batch.push(&with_coid(second, "K", 2)));
    assert!(batch.push(&with_coid(third, "K2", 3)));
    assert!(batch.push(&with_coid(fourth, "K2", 4)));
    batch.flush(&pg).await.expect("a duplicate client id must not fail the flush");
    assert_eq!(batch.coid_conflicts, 2);

    let coids: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT id, client_order_id FROM orders WHERE user_id = $1 ORDER BY id",
    )
    .bind(user_id)
    .fetch_all(&pg)
    .await
    .unwrap();
    assert_eq!(
        coids,
        vec![
            (first, Some("K".into())),
            (second, None),
            (third, Some("K2".into())),
            (fourth, None),
        ]
    );

    // The lane keeps going and the checkpoint follows.
    assert!(batch.push(&with_coid(fifth, "K3", 5)));
    batch.flush(&pg).await.expect("flush after the conflict");
    let checkpoint: i64 =
        sqlx::query_scalar("SELECT last_seq FROM persist_checkpoints WHERE publisher_id = $1")
            .bind(i32::from(PUBLISHER))
            .fetch_one(&pg)
            .await
            .unwrap();
    assert_eq!(checkpoint, 5);

    let _ = sqlx::query("DELETE FROM persist_checkpoints WHERE publisher_id = $1")
        .bind(i32::from(PUBLISHER))
        .execute(&pg)
        .await;
    cleanup(&pg, user_id).await;
}

#[tokio::test]
async fn account_set_is_refused_and_changes_nothing() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 500, 0)")
        .bind(user_id)
        .execute(&pg)
        .await
        .expect("wallet row");

    let mut frame = PersistFrame::account_set(AccountSetPayload {
        user_id,
        asset: pack_str("USDT"),
        balance: 1000.0,
        frozen: 100.0,
        balance_atoms: 100_000_000_000,
        frozen_atoms: 10_000_000_000,
    });
    // A publisher id of its own: the checkpoint row is removed below.
    frame.publisher_id = 64_061;
    frame.seq = 1;
    let mut batch = PgWriteBatch::new();
    assert!(!batch.push(&frame), "an AccountSet frame must be refused");
    assert!(batch.is_empty());
    assert_eq!(batch.skip_counts().refused_absolute, 1);
    // The flush still moves the checkpoint past the refused frame.
    batch.flush(&pg).await.expect("flush");
    assert!(!batch.push(&frame), "the refused frame is behind the checkpoint");
    assert_eq!(batch.skip_counts().refused_absolute, 1);

    let row: (i64, i64) = sqlx::query_as(
        "SELECT balance_atoms, frozen_atoms FROM accounts WHERE user_id=$1 AND asset='USDT'",
    )
    .bind(user_id)
    .fetch_one(&pg)
    .await
    .expect("wallet row");
    assert_eq!(row, (500, 0), "the wallet must not change");
    let _ = sqlx::query("DELETE FROM persist_checkpoints WHERE publisher_id = 64061")
        .execute(&pg)
        .await;

    cleanup(&pg, user_id).await;
}

#[tokio::test]
async fn failed_flush_retains_batch_for_retry() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };

    // No such user: the risk_accounts row fails its foreign key.
    let f = risk_snapshot(-9_999_999_001, 100, 1);
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&f));
    assert_eq!(batch.len(), 1);

    let err = batch.flush(&pg).await.expect_err("flush must fail on FK");
    assert!(
        err.to_string().contains("risk_accounts_user_id_fkey")
            || err.to_string().contains("foreign key"),
        "unexpected error: {err}"
    );
    assert_eq!(batch.len(), 1, "failed flush must keep accepted frames");
}

#[tokio::test]
async fn trade_insert_lands() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };

    let buy_id: i64 = 980_000_200_001;
    let sell_id: i64 = 980_000_200_002;
    // The (buy, sell) pair is now UNIQUE (migration 019): clear residue from
    // previous runs or the idempotent insert reports 0 rows.
    let _ = sqlx::query("DELETE FROM trades WHERE buy_order_id=$1 AND sell_order_id=$2")
        .bind(buy_id)
        .bind(sell_id)
        .execute(&pg)
        .await;
    let f = PersistFrame::trade_insert(TradeInsertPayload {
        buy_order_id: buy_id,
        sell_order_id: sell_id,
        symbol: pack_str("BTC_USDT"),
        price: 70123.5,
        qty: 0.0123,
        ts_ms: 1_700_000_001_000,
    });
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&f));
    let n = batch.flush(&pg).await.expect("flush trade");
    assert_eq!(n, 1);

    let row: (String, i64, i64, f64, f64) = sqlx::query_as(
        "SELECT symbol, buy_order_id, sell_order_id, price, quantity FROM trades WHERE buy_order_id=$1 AND sell_order_id=$2",
    )
    .bind(buy_id)
    .bind(sell_id)
    .fetch_one(&pg)
    .await
    .expect("select trade");
    assert_eq!(row.0, "BTC_USDT");
    assert!((row.3 - 70123.5).abs() < 1e-9);
    assert!((row.4 - 0.0123).abs() < 1e-9);

    cleanup(&pg, user_id).await;
}

fn trade_frame(buy_id: i64, sell_id: i64) -> PersistFrame {
    PersistFrame::trade_insert(TradeInsertPayload {
        buy_order_id: buy_id,
        sell_order_id: sell_id,
        symbol: pack_str("BTC_USDT"),
        price: 70_000.0,
        qty: 0.01,
        ts_ms: 1_700_000_001_000,
    })
}

fn side_frame(buy_id: i64, sell_id: i64, order_id: i64, fee_atoms: i64) -> PersistFrame {
    PersistFrame::trade_side_pnl(TradeSidePnlPayload {
        buy_order_id: buy_id,
        sell_order_id: sell_id,
        order_id,
        realized_pnl_atoms: 0,
        fee_atoms,
    })
}

async fn trade_fees(pg: &PgPool, buy_id: i64, sell_id: i64) -> (i64, i64) {
    sqlx::query_as(
        "SELECT buy_fee_atoms, sell_fee_atoms FROM trades WHERE buy_order_id=$1 AND sell_order_id=$2",
    )
    .bind(buy_id)
    .bind(sell_id)
    .fetch_one(pg)
    .await
    .expect("select trade fees")
}

async fn clear_trade(pg: &PgPool, buy_id: i64, sell_id: i64) {
    for table in ["trades", "trade_side_pnl"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE buy_order_id=$1 AND sell_order_id=$2"))
            .bind(buy_id)
            .bind(sell_id)
            .execute(pg)
            .await
            .expect("clear trade");
    }
}

/// Each side's fee lands on the trade row, whichever batch carries the
/// trade and whichever carries the side: the taker and maker sides are
/// published by different threads. A maker rebate is stored negative.
#[tokio::test]
async fn trade_row_carries_both_sides_fees() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let (buy_fee, sell_fee) = (35_000, -7_000);
    // Batches, in order, by frame: T = trade, B = buy side, S = sell side.
    let orders: [&[&[char]]; 4] = [
        &[&['T', 'B', 'S']],
        &[&['B', 'S'], &['T']],
        &[&['T'], &['S'], &['B']],
        &[&['B'], &['T'], &['S']],
    ];
    for (n, batches) in orders.iter().enumerate() {
        let buy_id = 980_000_210_001 + 10 * n as i64;
        let sell_id = buy_id + 1;
        clear_trade(&pg, buy_id, sell_id).await;
        for frames in batches.iter() {
            let mut batch = PgWriteBatch::new();
            for f in frames.iter() {
                let frame = match f {
                    'T' => trade_frame(buy_id, sell_id),
                    'B' => side_frame(buy_id, sell_id, buy_id, buy_fee),
                    _ => side_frame(buy_id, sell_id, sell_id, sell_fee),
                };
                assert!(batch.push(&frame));
            }
            batch.flush(&pg).await.expect("flush");
        }
        assert_eq!(
            trade_fees(&pg, buy_id, sell_id).await,
            (buy_fee, sell_fee),
            "batches {batches:?}"
        );
        clear_trade(&pg, buy_id, sell_id).await;
    }
}

/// Drops a scratch database however the test ends.
struct DropDatabase(String);

impl Drop for DropDatabase {
    fn drop(&mut self) {
        let name = self.0.clone();
        // Own thread and runtime: drop may run inside the test's runtime.
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                if let Some(admin) = try_pg().await {
                    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                        .execute(&admin)
                        .await;
                }
            });
        })
        .join();
    }
}

/// (inserts, updates) on `trades` in `url`'s database, once the statistics
/// show `inserts` rows: a backend reports its counts when it exits.
async fn trade_row_writes(url: &str, inserts: i64) -> (i64, i64) {
    let pg = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(url).await.unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        sqlx::query("SELECT pg_stat_clear_snapshot()").execute(&pg).await.unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT n_tup_ins, n_tup_upd FROM pg_stat_user_tables WHERE relname = 'trades'",
        )
        .fetch_one(&pg)
        .await
        .unwrap();
        if counts.0 >= inserts || std::time::Instant::now() > deadline {
            pg.close().await;
            return counts;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// The common case, a trade and both its sides in one flush, writes the
/// trade row once with its fees; replaying them writes nothing. A trade
/// stored in an earlier flush is updated once when its sides arrive.
/// Counted in a scratch database so no other test's writes interfere.
#[tokio::test]
async fn same_flush_trade_is_inserted_with_fees_and_never_updated() {
    let Some(admin) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let name = format!("trade_fee_writes_{}", std::process::id());
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name}")).execute(&admin).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.unwrap();
    let _drop_database = DropDatabase(name.clone());
    let base = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let url = format!("{}/{name}", base.rsplit_once('/').unwrap().0);
    let connect = || sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&url);
    let pg = connect().await.unwrap();
    lightning_infra::db::run_migrations(&pg).await.unwrap();
    pg.close().await;
    let (buy_fee, sell_fee) = (35_000, -7_000);
    let flush = |frames: Vec<PersistFrame>| async move {
        let pg = connect().await.unwrap();
        let mut batch = PgWriteBatch::new();
        for f in &frames {
            assert!(batch.push(f));
        }
        batch.flush(&pg).await.expect("flush");
        pg.close().await;
    };
    let all = |buy: i64, sell: i64| {
        vec![trade_frame(buy, sell), side_frame(buy, sell, buy, buy_fee), side_frame(buy, sell, sell, sell_fee)]
    };

    let (buy, sell) = (1, 2);
    flush(all(buy, sell)).await;
    flush(all(buy, sell)).await; // replay
    let pg = connect().await.unwrap();
    assert_eq!(trade_fees(&pg, buy, sell).await, (buy_fee, sell_fee));
    pg.close().await;
    assert_eq!(trade_row_writes(&url, 1).await, (1, 0), "one insert, no update");

    let (buy, sell) = (3, 4);
    flush(vec![trade_frame(buy, sell)]).await;
    flush(all(buy, sell)[1..].to_vec()).await;
    flush(all(buy, sell)[1..].to_vec()).await; // replay
    let pg = connect().await.unwrap();
    assert_eq!(trade_fees(&pg, buy, sell).await, (buy_fee, sell_fee));
    pg.close().await;
    assert_eq!(trade_row_writes(&url, 2).await, (2, 1), "earlier trade updated once");
}

#[tokio::test]
async fn matching_event_lands_idempotently() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };

    // No service uses stream 9999 (engines answer on 200 + shard): a live
    // engine run can neither collide with this row nor clear it.
    let response_stream_id = 9999;
    let sequence: i64 = 42;
    sqlx::query(
        "DELETE FROM matching_events WHERE response_stream_id=$1 AND sequence=$2",
    )
    .bind(response_stream_id)
    .bind(sequence)
    .execute(&pg)
    .await
    .ok();

    let f = PersistFrame::matching_event(MatchingEventPayload {
        sequence: sequence as u64,
        response_stream_id,
        event_kind: MatchingEventKind::Accepted.code(),
        _pad: [0; 3],
        order_id: 980_000_300_001,
        client_order_id: 980_000_300_000,
        participant_id: user_id,
        counterparty_order_id: 0,
        symbol: pack_str("BTC_USDT"),
        price_ticks: 7_000_000,
        quantity_lots: 12_345,
        remaining_lots: 12_345,
        ts_ns: 1_700_000_001_000_000_000,
    });
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&f));
    assert!(batch.push(&f));
    let n = batch.flush(&pg).await.expect("flush matching event");
    assert_eq!(n, 1);

    let row: (i16, i64, i64, i64, String) = sqlx::query_as(
        "SELECT event_kind, order_id, participant_id, price_ticks, symbol
         FROM matching_events WHERE response_stream_id=$1 AND sequence=$2",
    )
    .bind(response_stream_id)
    .bind(sequence)
    .fetch_one(&pg)
    .await
    .expect("select matching_event");
    assert_eq!(row.0, MatchingEventKind::Accepted.code() as i16);
    assert_eq!(row.1, 980_000_300_001);
    assert_eq!(row.2, user_id);
    assert_eq!(row.3, 7_000_000);
    assert_eq!(row.4, "BTC_USDT");

    sqlx::query("DELETE FROM matching_events WHERE response_stream_id=$1 AND sequence=$2")
        .bind(response_stream_id)
        .bind(sequence)
        .execute(&pg)
        .await
        .expect("remove the test's matching event");
    cleanup(&pg, user_id).await;
}

#[tokio::test]
async fn failed_flush_rolls_back_matching_event() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };

    // Off the real streams (200 + shard), like matching_event_lands_idempotently.
    let response_stream_id = 9998;
    let sequence: i64 = 43;
    sqlx::query(
        "DELETE FROM matching_events WHERE response_stream_id=$1 AND sequence=$2",
    )
    .bind(response_stream_id)
    .bind(sequence)
    .execute(&pg)
    .await
    .ok();

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&PersistFrame::matching_event(MatchingEventPayload {
        sequence: sequence as u64,
        response_stream_id,
        event_kind: MatchingEventKind::Accepted.code(),
        _pad: [0; 3],
        order_id: 980_000_300_002,
        client_order_id: 980_000_300_000,
        participant_id: -1,
        counterparty_order_id: 0,
        symbol: pack_str("BTC_USDT"),
        price_ticks: 7_000_000,
        quantity_lots: 12_345,
        remaining_lots: 12_345,
        ts_ns: 1_700_000_001_000_000_000,
    })));
    assert!(batch.push(&risk_snapshot(-1, 100, 1)));

    let err = batch.flush(&pg).await.expect_err("flush must fail on FK");
    assert!(
        err.to_string().contains("foreign key") || err.to_string().contains("violates"),
        "unexpected error: {err}"
    );
    assert_eq!(batch.len(), 2, "failed transaction must keep frames");

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM matching_events WHERE response_stream_id=$1 AND sequence=$2",
    )
    .bind(response_stream_id)
    .bind(sequence)
    .fetch_one(&pg)
    .await
    .expect("count matching events");
    assert_eq!(count, 0, "matching event must roll back with failed batch");
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database"]
async fn repeated_funding_boundary_is_applied_once() {
    assert!(std::env::var_os("DATABASE_URL").is_some());
    let pg = try_pg().await.expect("isolated PostgreSQL");
    let symbol = format!("FUND_{}", &Uuid::new_v4().simple().to_string()[..8]);
    let boundary = 1_800_000_100_000_i64;
    let frame = PersistFrame::funding_settled(
        lightning_transport::wire::persist_event::FundingSettledPayload {
            symbol: pack_str(&symbol),
            rate_e9: 10_000,
            mark_price_ticks: 100_000,
            notional_scale: 100,
            settled_at_ms: boundary,
            next_settlement_at_ms: boundary + 1000,
        },
    );
    for _ in 0..2 {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&frame));
        batch.flush(&pg).await.unwrap();
    }
    let settlements: i64 = sqlx::query_scalar("SELECT count(*) FROM funding_history WHERE symbol=$1")
        .bind(symbol)
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(settlements, 1);
}

fn risk_snapshot(user_id: i64, equity_atoms: i64, version: u64) -> PersistFrame {
    PersistFrame::risk_account_set(RiskAccountSetPayload {
        user_id,
        equity_atoms,
        used_margin_atoms: 0,
        order_margin_atoms: 0,
        status: 0,
        _pad: 0,
        trading_account_no: 0,
        _pad2: [0; 4],
        cash_atoms: equity_atoms,
        version,
    })
}

async fn risk_row(pg: &PgPool, user_id: i64) -> (i64, Option<i64>, i64) {
    sqlx::query_as("SELECT equity_atoms, cash_atoms, version FROM risk_accounts WHERE user_id=$1")
        .bind(user_id)
        .fetch_one(pg)
        .await
        .expect("risk account row")
}

#[tokio::test]
async fn stale_risk_snapshot_is_ignored() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_snapshot(user_id, 100, 5)));
    batch.flush(&pg).await.expect("flush v5");
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_snapshot(user_id, 999, 4)));
    batch.flush(&pg).await.expect("flush v4");
    assert_eq!(risk_row(&pg, user_id).await, (100, Some(100), 5), "older version must not overwrite");

    // Same batch, newest first: the batch must keep the newer frame too.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_snapshot(user_id, 300, 7)));
    assert!(batch.push(&risk_snapshot(user_id, 200, 6)));
    batch.flush(&pg).await.expect("flush v7+v6");
    assert_eq!(risk_row(&pg, user_id).await, (300, Some(300), 7));

    // Version 0 is a legacy frame: applied unconditionally, cash unknown,
    // stored version kept so later versioned frames still compare right.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_snapshot(user_id, 50, 0)));
    batch.flush(&pg).await.expect("flush legacy");
    assert_eq!(risk_row(&pg, user_id).await, (50, None, 7));

    let _ = sqlx::query("DELETE FROM risk_accounts WHERE user_id=$1")
        .bind(user_id)
        .execute(&pg)
        .await;
    cleanup(&pg, user_id).await;
    println!("DONE stale_risk_snapshot_is_ignored");
}

// ── TransferApplied: the wallet is credited at most once per transfer ──────

fn transfer_applied(transfer_id: i64, user_id: i64, amount_atoms: i64, direction: u8, version: u64) -> PersistFrame {
    transfer_applied_with(transfer_id, user_id, amount_atoms, direction, 1_000, version)
}

/// A `TransferApplied` frame whose account snapshot has `equity_atoms` at
/// `version`.
fn transfer_applied_with(
    transfer_id: i64,
    user_id: i64,
    amount_atoms: i64,
    direction: u8,
    equity_atoms: i64,
    version: u64,
) -> PersistFrame {
    use lightning_transport::wire::persist_event::TransferAppliedPayload;
    let account = risk_snapshot(user_id, equity_atoms, version).as_risk_account_set().expect("risk account");
    PersistFrame::transfer_applied(TransferAppliedPayload {
        transfer_id,
        user_id,
        amount_atoms,
        direction,
        _pad: 0,
        trading_account_no: 0,
        _pad2: [0; 4],
        account,
    })
}

fn with_seq(mut frame: PersistFrame, seq: u64) -> PersistFrame {
    frame.publisher_id = 61;
    frame.seq = seq;
    frame
}

async fn transfer_status(pg: &PgPool, id: i64) -> (i16, bool) {
    let (status, finished): (i16, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT status, finished_at FROM transfers WHERE id=$1")
            .bind(id)
            .fetch_one(pg)
            .await
            .expect("transfer row");
    (status, finished.is_some())
}

async fn wallet_atoms(pg: &PgPool, user_id: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT balance_atoms FROM accounts WHERE user_id=$1 AND asset='USDT'")
        .bind(user_id)
        .fetch_optional(pg)
        .await
        .expect("wallet")
}

async fn transfer_in_audits(pg: &PgPool, user_id: i64, id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM fund_audit WHERE user_id=$1 AND kind='transfer_in_w' AND ref_id=$2")
        .bind(user_id)
        .bind(id)
        .fetch_one(pg)
        .await
        .expect("audit count")
}

async fn cleanup_transfers(pg: &PgPool, user_id: i64) {
    for sql in ["DELETE FROM transfers WHERE user_id=$1", "DELETE FROM risk_accounts WHERE user_id=$1"] {
        let _ = sqlx::query(sql).bind(user_id).execute(pg).await;
    }
    cleanup(pg, user_id).await;
}

#[tokio::test]
async fn transfer_applied_to_funding_credits_wallet_once() {
    use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let repo = TransferRepository::new(&pg);
    let Begin::Created(row) = repo.begin_to_funding(user_id, 400, "tf-1").await.expect("begin") else {
        panic!("expected a new row");
    };
    let to_funding = TransferDirection::ToFunding.code();
    // No wallet row yet: the credit must create it.
    assert_eq!(wallet_atoms(&pg, user_id).await, None);

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(transfer_applied(row.id, user_id, 400, to_funding, 5), 1)));
    batch.flush(&pg).await.expect("flush first delivery");
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400));
    assert_eq!(transfer_status(&pg, row.id).await, (TransferStatus::Done.code() as i16, true));
    assert_eq!(risk_row(&pg, user_id).await, (1_000, Some(1_000), 5), "embedded account applied");

    // Replay after a restart: same transfer, a new sequence number.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(transfer_applied(row.id, user_id, 400, to_funding, 5), 2)));
    batch.flush(&pg).await.expect("flush replay");
    // Two copies inside one batch.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(transfer_applied(row.id, user_id, 400, to_funding, 5), 3)));
    assert!(batch.push(&with_seq(transfer_applied(row.id, user_id, 400, to_funding, 5), 4)));
    batch.flush(&pg).await.expect("flush double");
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400), "credited exactly once");
    assert_eq!(transfer_in_audits(&pg, user_id, row.id).await, 1);

    // A reject arriving after the frame changes nothing.
    assert!(!repo.reject(row.id, TransferRejectReason::AccountRestricted).await.expect("late reject"));
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400));
    assert_eq!(transfer_status(&pg, row.id).await.0, TransferStatus::Done.code() as i16);

    cleanup_transfers(&pg, user_id).await;
    println!("DONE transfer_applied_to_funding_credits_wallet_once");
}

#[tokio::test]
async fn transfer_applied_to_trading_marks_done_without_touching_wallet() {
    use lightning_model::{TransferDirection, TransferStatus};
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 1000, 0)")
        .bind(user_id)
        .execute(&pg)
        .await
        .expect("fund wallet");
    let repo = TransferRepository::new(&pg);
    let Begin::Created(row) = repo.begin_to_trading(user_id, 600, "tt-1").await.expect("begin") else {
        panic!("expected a new row");
    };
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400));

    let to_trading = TransferDirection::ToTrading.code();
    for seq in [1, 2] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&with_seq(transfer_applied(row.id, user_id, 600, to_trading, 2), seq)));
        batch.flush(&pg).await.expect("flush");
    }
    assert_eq!(transfer_status(&pg, row.id).await, (TransferStatus::Done.code() as i16, true));
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400), "wallet was debited at begin only");
    assert_eq!(transfer_in_audits(&pg, user_id, row.id).await, 0);
    assert_eq!(risk_row(&pg, user_id).await, (1_000, Some(1_000), 2));

    cleanup_transfers(&pg, user_id).await;
    println!("DONE transfer_applied_to_trading_marks_done_without_touching_wallet");
}

#[tokio::test]
async fn transfer_applied_for_rejected_row_does_nothing() {
    use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 1000, 0)")
        .bind(user_id)
        .execute(&pg)
        .await
        .expect("fund wallet");
    let repo = TransferRepository::new(&pg);
    let Begin::Created(row) = repo.begin_to_funding(user_id, 300, "tr-1").await.expect("begin") else {
        panic!("expected a new row");
    };
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_snapshot(user_id, 500, 3)));
    batch.flush(&pg).await.expect("flush account v3");
    // The reject lands first; the frame (and its replay) must not credit,
    // and its newer account snapshot (the OMS that sent it no longer has
    // that state) must not be written either.
    assert!(repo.reject(row.id, TransferRejectReason::InsufficientTransferable).await.expect("reject"));
    let to_funding = TransferDirection::ToFunding.code();
    for seq in [1, 2] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&with_seq(transfer_applied(row.id, user_id, 300, to_funding, 4), seq)));
        batch.flush(&pg).await.expect("flush");
    }
    assert_eq!(transfer_status(&pg, row.id).await.0, TransferStatus::Rejected.code() as i16);
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(1000));
    assert_eq!(transfer_in_audits(&pg, user_id, row.id).await, 0);
    assert_eq!(risk_row(&pg, user_id).await, (500, Some(500), 3), "account unchanged");

    cleanup_transfers(&pg, user_id).await;
    println!("DONE transfer_applied_for_rejected_row_does_nothing");
}

#[tokio::test]
async fn transfer_snapshot_is_written_only_by_the_frame_that_moves_the_row() {
    use lightning_model::{TransferDirection, TransferStatus};
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let repo = TransferRepository::new(&pg);
    let to_funding = TransferDirection::ToFunding.code();
    let begin = |client: &'static str| repo.begin_to_funding(user_id, 100, client);
    let Begin::Created(first) = begin("tm-1").await.expect("begin") else { panic!("new row") };

    // Two copies in one batch: the first moves the row and writes its
    // snapshot; the second (even with a newer version) writes nothing.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(transfer_applied_with(first.id, user_id, 100, to_funding, 900, 5), 1)));
    assert!(batch.push(&with_seq(transfer_applied_with(first.id, user_id, 100, to_funding, 600, 6), 2)));
    batch.flush(&pg).await.expect("flush two copies");
    assert_eq!(transfer_status(&pg, first.id).await.0, TransferStatus::Done.code() as i16);
    assert_eq!(risk_row(&pg, user_id).await, (900, Some(900), 5));
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(100));

    // Replay of a Done row in a later batch: nothing changes.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(transfer_applied_with(first.id, user_id, 100, to_funding, 111, 8), 3)));
    batch.flush(&pg).await.expect("flush replay");
    assert_eq!(risk_row(&pg, user_id).await, (900, Some(900), 5), "replay writes no snapshot");
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(100), "replay credits nothing");

    // A moving transfer and plain snapshots of the same user in one batch:
    // the highest version wins, whichever kind and order.
    for (client, (plain, transfer), plain_first, expected) in [
        ("tm-2", ((333, 9), (444, 10)), true, (444, 10)),
        ("tm-3", ((666, 12), (555, 11)), false, (666, 12)),
        ("tm-4", ((777, 14), (888, 13)), true, (777, 14)),
    ] {
        let Begin::Created(row) = begin(client).await.expect("begin") else { panic!("new row") };
        let plain = risk_snapshot(user_id, plain.0, plain.1);
        let moving = transfer_applied_with(row.id, user_id, 100, to_funding, transfer.0, transfer.1);
        let frames = if plain_first { [plain, moving] } else { [moving, plain] };
        let mut batch = PgWriteBatch::new();
        for frame in &frames {
            assert!(batch.push(frame));
        }
        batch.flush(&pg).await.expect("flush mixed batch");
        assert_eq!(transfer_status(&pg, row.id).await.0, TransferStatus::Done.code() as i16);
        let (equity, version) = expected;
        assert_eq!(risk_row(&pg, user_id).await, (equity, Some(equity), version), "{client}");
    }
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400), "each transfer credited once");

    cleanup_transfers(&pg, user_id).await;
    println!("DONE transfer_snapshot_is_written_only_by_the_frame_that_moves_the_row");
}
