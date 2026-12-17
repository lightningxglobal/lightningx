//! Integration test for `pg_store::PgWriteBatch` — exercises the wire-format
//! to PG path without running Aeron. Verifies row count, status, fill, and
//! account writes survive a flush.
//!
//! Requires PG at DATABASE_URL (defaults to
//! postgres://user:password@localhost:5432/mydb). Skips gracefully when PG
//! is unreachable.

use lightning_model::{
    Liquidity, MatchingEventKind, OrderFlags, OrderReason, OrderSource, OrderType, Side,
    TimeInForce,
};
use lightning_storage::pg::pg_store::PgWriteBatch;
use lightning_transport::wire::persist_event::{
    AccountSetPayload, FillInsertPayload, MatchingEventPayload, OrderFillV2Payload,
    OrderFillV3Payload, OrderUpsertV2Payload, PersistFrame, RiskAccountSetPayload, TradeInsertV2Payload, pack_str,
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
    register_symbol(&pg, "BTC_USDT").await;
    Some(pg)
}

/// The symbol's `symbols` row exists and the process id table equals the database's,
/// so frames built with `instruments::ensure` carry ids the foreign keys accept.
async fn register_symbol(pg: &PgPool, symbol: &str) {
    lightning_infra::db::register_instrument(pg, symbol).await.expect("register symbol");
    lightning_transport::wire::instruments::install_rows(
        lightning_infra::db::load_instrument_rows(pg).await.expect("instrument rows"),
    )
    .expect("install instruments");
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
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
        trading_account_no: 0,
        side: Side::Buy.code(),
        order_type: OrderType::Limit.code(),
        time_in_force: TimeInForce::GTC.code(),
        flags: 0,
        source: OrderSource::ApiRest.code(),
        status,
        reason: 0,
        client_order_id_len: 0,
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
    PersistFrame::order_fill_v2(OrderFillV2Payload {
        id,
        filled_atoms,
        status,
        reason,
        _pad: [0; 6],
    })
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
    let (id, parent, market) = (
        order_id(user_id, 1),
        order_id(user_id, 2),
        order_id(user_id, 3),
    );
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
           FROM orders_readable WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pg)
    .await
    .expect("row codes");
    assert_eq!(
        codes,
        (user_id, 3, "BTC_USDT".into(), 2, 1, 4, 1, 3, 3, None, None)
    );
    let rest: (
        Option<i64>,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<String>,
        i64,
    ) = sqlx::query_as(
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
        (
            Some(7_000_000_000_000),
            QTY,
            4_000_000,
            None,
            Some(parent),
            Some("mm-7.a:b_c".into()),
            1_700_000_000_000
        )
    );
    let market_row: (i16, i16, i16, Option<i64>, i16, Option<i16>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT order_type, time_in_force, source, price_atoms, status, reason, parent_order_id, client_order_id
           FROM orders WHERE id = $1",
    )
    .bind(market)
    .fetch_one(&pg)
    .await
    .expect("market row");
    assert_eq!(
        market_row,
        (2, 2, 4, None, 5, Some(3), None, None),
        "0 price / parent / id stored as NULL"
    );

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
    assert_eq!(
        order_state(&pg, id).await,
        None,
        "nothing to insert from a fill frame"
    );
    let parked: (i16, Option<i16>, i64) = sqlx::query_as(
        "SELECT status, reason, filled_atoms FROM order_parked_updates WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pg)
    .await
    .expect("parked row");
    assert_eq!(parked, (5, Some(1), 0));

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush late insert");
    assert_eq!(order_state(&pg, id).await, Some((5, Some(1), 0)));
    assert_eq!(
        parked_count(&pg, &[id]).await,
        0,
        "an applied parked update is consumed"
    );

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
    batch
        .flush(&pg)
        .await
        .expect("flush insert and early overfill");
    assert!(batch.push(&fill(id, QTY + 5, FILLED, 0)));
    batch
        .flush(&pg)
        .await
        .expect("an overfill must not fail the flush");
    assert!(batch.is_empty(), "nothing left to retry");
    assert_eq!(order_state(&pg, id).await, Some((4, None, QTY)));
    assert_eq!(batch.fill_clamps, 1);

    assert!(batch.push(&upsert(parked, user_id, OPEN)));
    batch
        .flush(&pg)
        .await
        .expect("an overfill applied from parking must not fail the flush");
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
        "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, price_atoms,
                             quantity_atoms, trigger_price_atoms, trigger_direction, status)
         VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, 7000000000000, $3, 7100000000000, 1, 7)",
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
    assert!(
        batch.push(&PersistFrame::order_upsert_v2(with_client_order_id(
            upsert_payload(id, user_id, OPEN),
            "a b"
        )))
    );
    assert!(
        batch.push(&PersistFrame::order_upsert_v2(with_client_order_id(
            upsert_payload(good, user_id, OPEN),
            "a-b"
        )))
    );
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
    assert_eq!(
        coids,
        vec![
            (id, None),
            (good, Some("a-b".into())),
            (order_id(user_id, 3), None)
        ]
    );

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
    assert!(batch.push(&fill(
        id_a,
        0,
        REJECTED,
        OrderReason::EngineUnavailable.code()
    )));
    assert_eq!(batch.flush(&pg).await.expect("flush reject"), 1);
    assert_eq!(order_state(&pg, id_a).await, Some((6, Some(41), 4_000_000)));
    assert_eq!(order_state(&pg, id_b).await, Some((1, None, 0)));

    cleanup(&pg, user_id).await;
}

fn fill_v3(id: i64, user_id: i64, filled_atoms: i64, status: u8, reason: u8) -> PersistFrame {
    PersistFrame::order_fill_v3(OrderFillV3Payload {
        id,
        user_id,
        filled_atoms,
        status,
        reason,
        _pad: [0; 6],
    })
}

/// The tier an order sits in: `active` or `recent`, with its closed_at.
async fn order_tier(pg: &PgPool, id: i64) -> Vec<&'static str> {
    let mut tiers = Vec::new();
    for (name, table) in [("active", "orders_active"), ("recent", "orders_recent")] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE id = $1"))
            .bind(id)
            .fetch_one(pg)
            .await
            .expect("count tier");
        if n > 0 {
            tiers.push(name);
        }
    }
    tiers
}

/// A live order sits in the active tier; a finishing status frame (V3 with
/// the user, or V2 without) moves it to the recent tier with the final state.
#[tokio::test]
async fn finishing_an_order_moves_it_from_active_to_recent() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let (via_v3, via_v2) = (order_id(user_id, 1), order_id(user_id, 2));
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(via_v3, user_id, OPEN)));
    assert!(batch.push(&upsert(via_v2, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush upserts");
    assert_eq!(order_tier(&pg, via_v3).await, ["active"]);

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill_v3(via_v3, user_id, 4_000_000, PARTIALLY_FILLED, 0)));
    batch.flush(&pg).await.expect("flush partial");
    assert_eq!(order_tier(&pg, via_v3).await, ["active"]);
    assert_eq!(order_state(&pg, via_v3).await, Some((3, None, 4_000_000)));

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&fill_v3(via_v3, user_id, QTY, FILLED, 0)));
    assert!(batch.push(&fill(via_v2, 0, CANCELED, OrderReason::UserCanceled.code())));
    assert_eq!(batch.flush(&pg).await.expect("flush finish"), 2);
    assert_eq!(order_tier(&pg, via_v3).await, ["recent"]);
    assert_eq!(order_tier(&pg, via_v2).await, ["recent"]);
    assert_eq!(order_state(&pg, via_v3).await, Some((4, None, QTY)));
    assert_eq!(order_state(&pg, via_v2).await, Some((5, Some(1), 0)));
    let closed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM orders_recent WHERE id = ANY($1) AND closed_at IS NOT NULL",
    )
    .bind(vec![via_v3, via_v2])
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(closed, 2);

    cleanup(&pg, user_id).await;
}

/// Replaying an insert frame or a status frame for a finished order changes
/// nothing: the order stays in the recent tier, is not copied back to the
/// active tier, and nothing is parked.
#[tokio::test]
async fn replayed_frames_do_not_bring_a_finished_order_back() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make_user");
        return;
    };
    let id = order_id(user_id, 1);
    for frame in [upsert(id, user_id, OPEN), fill_v3(id, user_id, QTY, FILLED, 0)] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&frame));
        batch.flush(&pg).await.expect("flush");
    }
    assert_eq!(order_tier(&pg, id).await, ["recent"]);

    for frame in [
        upsert(id, user_id, PENDING),
        upsert(id, user_id, OPEN),
        fill_v3(id, user_id, 0, CANCELED, OrderReason::UserCanceled.code()),
        fill(id, 0, REJECTED, OrderReason::PriceOutOfBand.code()),
    ] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&frame));
        batch.flush(&pg).await.expect("replay");
        assert_eq!(order_tier(&pg, id).await, ["recent"]);
        assert_eq!(order_state(&pg, id).await, Some((4, None, QTY)));
    }
    assert_eq!(parked_count(&pg, &[id]).await, 0);

    cleanup(&pg, user_id).await;
}

/// A V3 status frame that arrives before its insert is parked with its user
/// and applied when the insert lands; a finishing one moves the order.
#[tokio::test]
async fn v3_fill_before_insert_is_parked_then_moves_the_order() {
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
    assert!(batch.push(&fill_v3(id, user_id, QTY, FILLED, 0)));
    batch.flush(&pg).await.expect("flush early fill");
    assert_eq!(order_tier(&pg, id).await, Vec::<&str>::new());
    assert_eq!(parked_count(&pg, &[id]).await, 1);
    let parked_user: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM order_parked_updates WHERE id = $1")
            .bind(id)
            .fetch_one(&pg)
            .await
            .unwrap();
    assert_eq!(parked_user, Some(user_id));

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&upsert(id, user_id, OPEN)));
    batch.flush(&pg).await.expect("flush insert");
    assert_eq!(order_tier(&pg, id).await, ["recent"]);
    assert_eq!(order_state(&pg, id).await, Some((4, None, QTY)));
    assert_eq!(parked_count(&pg, &[id]).await, 0);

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

#[tokio::test]
async fn repeated_client_ids_survive_within_and_across_batches() {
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
        let mut f = PersistFrame::order_upsert_v2(with_client_order_id(
            upsert_payload(id, user_id, PENDING),
            coid,
        ));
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
    batch
        .flush(&pg)
        .await
        .expect("a duplicate client id must not fail the flush");

    let coids: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, client_order_id FROM orders WHERE user_id = $1 ORDER BY id")
            .bind(user_id)
            .fetch_all(&pg)
            .await
            .unwrap();
    assert_eq!(
        coids,
        vec![
            (first, Some("K".into())),
            (second, Some("K".into())),
            (third, Some("K2".into())),
            (fourth, Some("K2".into())),
        ]
    );

    // The lane keeps going and the checkpoint follows.
    assert!(batch.push(&with_coid(fifth, "K3", 5)));
    batch.flush(&pg).await.expect("flush after reuse");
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
async fn reused_client_id_survives_replay_and_account_boundaries() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let owner = make_user(&pg).await.unwrap();
    let other = make_user(&pg).await.unwrap();
    let original = order_id(owner, 1);
    let duplicate = order_id(owner, 2);
    let independent = order_id(other, 1);
    let frame = |id, user| {
        PersistFrame::order_upsert_v2(with_client_order_id(upsert_payload(id, user, OPEN), "K"))
    };
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&frame(original, owner)));
    assert!(batch.push(&fill(original, 0, CANCELED, OrderReason::UserCanceled.code())));
    batch.flush(&pg).await.unwrap();

    assert!(batch.push(&frame(original, owner)));
    batch.flush(&pg).await.unwrap();

    assert!(batch.push(&frame(duplicate, owner)));
    assert!(batch.push(&frame(independent, other)));
    batch.flush(&pg).await.unwrap();
    let rows: Vec<(i64, i16, Option<String>)> = sqlx::query_as(
        "SELECT id, status, client_order_id FROM orders WHERE user_id IN ($1, $2) ORDER BY id",
    )
    .bind(owner)
    .bind(other)
    .fetch_all(&pg)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (original, CANCELED.into(), Some("K".into())),
            (duplicate, OPEN.into(), Some("K".into())),
            (independent, OPEN.into(), Some("K".into())),
        ]
    );
    cleanup(&pg, owner).await;
    cleanup(&pg, other).await;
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
    assert!(
        !batch.push(&frame),
        "the refused frame is behind the checkpoint"
    );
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

fn trade_v2(symbol: &str, trade_id: u64, buy: i64, sell: i64) -> PersistFrame {
    PersistFrame::trade_insert_v2(TradeInsertV2Payload {
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str(symbol)),
        trade_id,
        buy_order_id: buy,
        sell_order_id: sell,
        price_atoms: 7_000_000_000_000,
        quantity_atoms: 1_000_000,
        taker_side: Side::Sell.code(),
        ts_ms: 1_700_000_001_000,
    })
}

/// One side of trade `trade_id`: 0.01 at 70,000, fee 35_000 atoms
/// (taker) or a -7_000 rebate (maker).
fn fill_frame(
    symbol: &str,
    trade_id: u64,
    order_id: i64,
    user_id: i64,
    side: Side,
    liquidity: Liquidity,
) -> PersistFrame {
    PersistFrame::fill_insert(FillInsertPayload {
        margin_mode: if liquidity == Liquidity::Maker { 1 } else { 2 },
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str(symbol)),
        trade_id,
        order_id,
        user_id,
        trading_account_no: 2,
        side: side.code(),
        liquidity: liquidity.code(),
        price_atoms: 7_000_000_000_000,
        quantity_atoms: 1_000_000,
        fee_atoms: if liquidity == Liquidity::Taker {
            35_000
        } else {
            -7_000
        },
        realized_pnl_atoms: if side == Side::Sell { -1_234 } else { 0 },
        ts_ms: 1_700_000_001_000,
    })
}

/// Removes every trade and fill row of a test's own symbol.
async fn clear_symbol(pg: &PgPool, symbol: &str) {
    register_symbol(pg, symbol).await;
    for table in ["trades", "fills"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE instrument_id = instrument_id_of($1)"))
            .bind(symbol)
            .execute(pg)
            .await
            .expect("clear symbol");
    }
}

/// (liquidity, order_id, user_id, trading_account_no, side, price, qty,
/// fee, realized PnL) of every fill of `symbol`, by trade id then liquidity.
#[allow(clippy::type_complexity)]
async fn fill_rows(
    pg: &PgPool,
    symbol: &str,
) -> Vec<(i64, i16, i64, i64, i16, i16, i64, i64, i64, i64)> {
    sqlx::query_as(
        "SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side,
                price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms
           FROM fills_readable WHERE symbol = $1 ORDER BY trade_id, liquidity",
    )
    .bind(symbol)
    .fetch_all(pg)
    .await
    .expect("select fills")
}

/// Both sides of a trade land as one row each, every column from the
/// frame; the same frames again write nothing.
#[tokio::test]
async fn fill_insert_rows_and_idempotent_replay() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    const SYMBOL: &str = "PGWT_FILLS";
    clear_symbol(&pg, SYMBOL).await;
    let frames = [
        fill_frame(SYMBOL, 5, 101, 7, Side::Buy, Liquidity::Maker),
        fill_frame(SYMBOL, 5, 102, 8, Side::Sell, Liquidity::Taker),
    ];
    let mut batch = PgWriteBatch::new();
    for f in &frames {
        assert!(batch.push(f));
    }
    assert_eq!(batch.len(), 2);
    assert_eq!(batch.flush(&pg).await.expect("flush fills"), 2);
    let expected = vec![
        (5, 1, 101, 7, 2, 1, 7_000_000_000_000, 1_000_000, -7_000, 0),
        (
            5,
            2,
            102,
            8,
            2,
            2,
            7_000_000_000_000,
            1_000_000,
            35_000,
            -1_234,
        ),
    ];
    assert_eq!(fill_rows(&pg, SYMBOL).await, expected);
    let created: Vec<i64> = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM created_at) * 1000)::bigint FROM fills_readable WHERE symbol = $1",
    )
    .bind(SYMBOL)
    .fetch_all(&pg)
    .await
    .unwrap();
    assert_eq!(created, vec![1_700_000_001_000; 2]);

    // Replay: the same frames again.
    for f in &frames {
        assert!(batch.push(f));
    }
    assert_eq!(
        batch.flush(&pg).await.expect("replay"),
        0,
        "a replay writes nothing"
    );
    assert_eq!(fill_rows(&pg, SYMBOL).await, expected);
    assert_eq!(batch.trade_id_collisions, 0);
    clear_symbol(&pg, SYMBOL).await;
}

/// A self-trade (one user on both sides) keeps both fills: they differ by
/// liquidity.
#[tokio::test]
async fn self_trade_keeps_both_fills() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    const SYMBOL: &str = "PGWT_SELF";
    clear_symbol(&pg, SYMBOL).await;
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&trade_v2(SYMBOL, 9, 201, 202)));
    assert!(batch.push(&fill_frame(SYMBOL, 9, 201, 7, Side::Buy, Liquidity::Maker)));
    assert!(batch.push(&fill_frame(SYMBOL, 9, 202, 7, Side::Sell, Liquidity::Taker)));
    assert_eq!(batch.flush(&pg).await.expect("flush"), 3);
    let rows = fill_rows(&pg, SYMBOL).await;
    assert_eq!(rows.len(), 2);
    let sides: Vec<(i16, i64, i64, i16)> = rows.iter().map(|r| (r.1, r.2, r.3, r.5)).collect();
    assert_eq!(sides, vec![(1, 201, 7, 1), (2, 202, 7, 2)]);
    let modes: Vec<i16> = sqlx::query_scalar(
        "SELECT margin_mode FROM fills_readable WHERE symbol=$1 ORDER BY liquidity")
        .bind(SYMBOL).fetch_all(&pg).await.unwrap();
    assert_eq!(modes, [1, 2]);
    let mut bad = fill_frame(SYMBOL, 10, 203, 7, Side::Buy, Liquidity::Maker).as_fill_insert().unwrap();
    bad.margin_mode = 3;
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&PersistFrame::fill_insert(bad)));
    assert!(batch.flush(&pg).await.is_err());
    assert_eq!(fill_rows(&pg, SYMBOL).await.len(), 2);
    let trades: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM trades_readable WHERE symbol = $1")
        .bind(SYMBOL)
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(trades, 1);
    clear_symbol(&pg, SYMBOL).await;
}

/// A trade lands with every column; a second frame with the same
/// (symbol, trade_id) but other content keeps the first row and is
/// counted, whether it arrives in a later flush or the same one. An
/// identical replay is not a collision.
#[tokio::test]
async fn trade_v2_insert_and_collision_is_counted() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    const SYMBOL: &str = "PGWT_COLLIDE";
    clear_symbol(&pg, SYMBOL).await;
    let stored = |trade_id: i64| {
        let pg = pg.clone();
        async move {
            sqlx::query_as::<_, (i64, i64, i16, i64, i64, f64, f64)>(
                "SELECT buy_order_id, sell_order_id, taker_side, price_atoms, quantity_atoms, price, quantity
                   FROM trades_readable WHERE symbol = $1 AND trade_id = $2",
            )
            .bind(SYMBOL)
            .bind(trade_id)
            .fetch_all(&pg)
            .await
            .unwrap()
        }
    };

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&trade_v2(SYMBOL, 1, 11, 12)));
    assert_eq!(batch.flush(&pg).await.expect("flush trade"), 1);
    assert_eq!(
        stored(1).await,
        vec![(11, 12, 2, 7_000_000_000_000, 1_000_000, 70_000.0, 0.01)]
    );
    let created: i64 = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM created_at) * 1000)::bigint FROM trades_readable WHERE symbol = $1",
    )
    .bind(SYMBOL)
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(created, 1_700_000_001_000);

    // Same key, other orders: the first row stays, the frame is counted.
    assert!(batch.push(&trade_v2(SYMBOL, 1, 21, 22)));
    assert_eq!(
        batch
            .flush(&pg)
            .await
            .expect("a collision must not fail the flush"),
        0
    );
    assert_eq!(batch.trade_id_collisions, 1);
    assert_eq!(stored(1).await.len(), 1);
    assert_eq!((stored(1).await[0].0, stored(1).await[0].1), (11, 12));

    // An identical replay is not a collision.
    assert!(batch.push(&trade_v2(SYMBOL, 1, 11, 12)));
    assert_eq!(batch.flush(&pg).await.expect("replay"), 0);
    assert_eq!(batch.trade_id_collisions, 1);

    // Both inside one flush: the first frame wins, the second is counted.
    assert!(batch.push(&trade_v2(SYMBOL, 2, 31, 32)));
    assert!(batch.push(&trade_v2(SYMBOL, 2, 41, 42)));
    assert!(batch.push(&trade_v2(SYMBOL, 2, 31, 32)));
    assert_eq!(batch.flush(&pg).await.expect("flush"), 1);
    assert_eq!(batch.trade_id_collisions, 2);
    let second = stored(2).await;
    assert_eq!((second.len(), second[0].0, second[0].1), (1, 31, 32));
    clear_symbol(&pg, SYMBOL).await;
}

/// The retired trade kinds 4 (trade insert) and 12 (trade side PnL) are
/// counted as unknown and write nothing.
#[test]
fn retired_trade_kinds_are_unknown() {
    let mut batch = PgWriteBatch::new();
    for kind in [4u8, 12] {
        // An old OMS's frame: the kind byte, a payload the writer never reads.
        let mut bytes = PersistFrame::zero().as_bytes().to_vec();
        bytes[0] = kind;
        bytes[16..24].copy_from_slice(&1i64.to_le_bytes());
        let frame = PersistFrame::from_bytes(&bytes).expect("a whole frame");
        assert_eq!(frame.kind, kind);
        assert!(frame.kind().is_none());
        assert!(!batch.push(&frame), "kind {kind}");
    }
    assert_eq!(batch.skip_counts().unknown_kind, 2);
    assert_eq!(batch.skipped(), 2);
    assert!(batch.is_empty());
}

/// Frames the table CHECKs would refuse (and so fail every retry of the
/// flush) are skipped and counted instead.
#[test]
fn invalid_trade_frames_are_skipped() {
    let mut batch = PgWriteBatch::new();
    let mutate_trade: [fn(&mut TradeInsertV2Payload); 5] = [
        |p| p.trade_id = 0,
        |p| p.trade_id = u64::MAX,
        |p| p.taker_side = 0,
        |p| p.price_atoms = 0,
        |p| p.quantity_atoms = -1,
    ];
    for mutate in mutate_trade {
        let mut p = trade_v2("BTC_USDT", 1, 1, 2).as_trade_insert_v2().unwrap();
        mutate(&mut p);
        assert!(!batch.push(&PersistFrame::trade_insert_v2(p)));
    }
    let mutate_fill: [fn(&mut FillInsertPayload); 4] = [
        |p| p.liquidity = 3,
        |p| p.side = 0,
        |p| p.trading_account_no = u16::MAX,
        |p| p.instrument_id = 0,
    ];
    for mutate in mutate_fill {
        let mut p = fill_frame("BTC_USDT", 1, 1, 7, Side::Buy, Liquidity::Maker)
            .as_fill_insert()
            .unwrap();
        mutate(&mut p);
        assert!(!batch.push(&PersistFrame::fill_insert(p)));
    }
    let counts = batch.skip_counts();
    assert_eq!(
        (
            counts.trade_bad_code,
            counts.amount_atoms_invalid,
            counts.trade_empty_symbol
        ),
        (6, 2, 1)
    );
    assert_eq!(batch.skipped(), 9);
    assert!(batch.is_empty());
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
    sqlx::query("DELETE FROM matching_events WHERE response_stream_id=$1 AND sequence=$2")
        .bind(response_stream_id)
        .bind(sequence)
        .execute(&pg)
        .await
        .ok();

    let f = PersistFrame::matching_event(MatchingEventPayload {
        sequence: sequence as u64,
        response_stream_id,
        event_kind: MatchingEventKind::Accepted.code(),
        order_id: 980_000_300_001,
        client_order_id: 980_000_300_000,
        participant_id: user_id,
        counterparty_order_id: 0,
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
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
         FROM matching_events_readable WHERE response_stream_id=$1 AND sequence=$2",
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
#[ignore = "requires an isolated PostgreSQL database"]
async fn matching_events_with_equal_sequences_survive_per_symbol_and_stream() {
    assert!(std::env::var_os("DATABASE_URL").is_some());
    let pg = try_pg().await.expect("isolated PostgreSQL");
    let sequence = Uuid::new_v4().as_u128() as u64 & i64::MAX as u64;
    let mut batch = PgWriteBatch::new();
    for symbol in ["BTC_USDT", "ETH_USDT"] {
        for (stream, kind) in [(200, MatchingEventKind::Rejected), (3, MatchingEventKind::Trade)] {
            let frame = PersistFrame::matching_event(MatchingEventPayload {
                sequence, response_stream_id: stream, event_kind: kind.code(),
                order_id: 8, client_order_id: 8, participant_id: 1, counterparty_order_id: 0,
                instrument_id: lightning_transport::wire::instruments::ensure(&pack_str(symbol)), price_ticks: 0, quantity_lots: 0, remaining_lots: 0,
                ts_ns: 10,
            });
            assert!(batch.push(&frame));
            assert!(batch.push(&frame));
        }
    }
    let inserted = batch.flush(&pg).await.unwrap();
    let stored: Vec<(String, i32)> = sqlx::query_as(
        "DELETE FROM matching_events WHERE sequence=$1 AND response_stream_id IN (200,3) RETURNING (SELECT symbol FROM symbols WHERE instrument_id = matching_events.instrument_id), response_stream_id")
        .bind(sequence as i64).fetch_all(&pg).await.unwrap();
    assert_eq!(inserted, 4);
    assert_eq!(stored.into_iter().collect::<std::collections::BTreeSet<_>>(), [
        ("BTC_USDT".into(), 3), ("BTC_USDT".into(), 200),
        ("ETH_USDT".into(), 3), ("ETH_USDT".into(), 200)].into());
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
    sqlx::query("DELETE FROM matching_events WHERE response_stream_id=$1 AND sequence=$2")
        .bind(response_stream_id)
        .bind(sequence)
        .execute(&pg)
        .await
        .ok();

    let mut batch = PgWriteBatch::new();
    assert!(
        batch.push(&PersistFrame::matching_event(MatchingEventPayload {
            sequence: sequence as u64,
            response_stream_id,
            event_kind: MatchingEventKind::Accepted.code(),
            order_id: 980_000_300_002,
            client_order_id: 980_000_300_000,
            participant_id: -1,
            counterparty_order_id: 0,
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
            price_ticks: 7_000_000,
            quantity_lots: 12_345,
            remaining_lots: 12_345,
            ts_ns: 1_700_000_001_000_000_000,
        }))
    );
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
    register_symbol(&pg, &symbol).await;
    let boundary = 1_800_000_100_000_i64;
    let frame = PersistFrame::funding_settled(
        lightning_transport::wire::persist_event::FundingSettledPayload {
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str(&symbol)),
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
    let settlements: i64 =
        sqlx::query_scalar("SELECT count(*) FROM funding_history_readable WHERE symbol=$1")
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
    assert_eq!(
        risk_row(&pg, user_id).await,
        (100, Some(100), 5),
        "older version must not overwrite"
    );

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

fn transfer_applied(
    transfer_id: i64,
    user_id: i64,
    amount_atoms: i64,
    direction: u8,
    version: u64,
) -> PersistFrame {
    transfer_applied_with(
        transfer_id,
        user_id,
        amount_atoms,
        direction,
        1_000,
        version,
    )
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
    let account = risk_snapshot(user_id, equity_atoms, version)
        .as_risk_account_set()
        .expect("risk account");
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
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM fund_audit WHERE user_id=$1 AND kind='transfer_in_w' AND ref_id=$2",
    )
    .bind(user_id)
    .bind(id)
    .fetch_one(pg)
    .await
    .expect("audit count")
}

async fn cleanup_transfers(pg: &PgPool, user_id: i64) {
    for sql in [
        "DELETE FROM transfers WHERE user_id=$1",
        "DELETE FROM risk_accounts WHERE user_id=$1",
    ] {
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
    let Begin::Created(row) = repo
        .begin_to_funding(user_id, 400, "tf-1")
        .await
        .expect("begin")
    else {
        panic!("expected a new row");
    };
    let to_funding = TransferDirection::ToFunding.code();
    // No wallet row yet: the credit must create it.
    assert_eq!(wallet_atoms(&pg, user_id).await, None);

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(
        transfer_applied(row.id, user_id, 400, to_funding, 5),
        1
    )));
    batch.flush(&pg).await.expect("flush first delivery");
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400));
    assert_eq!(
        transfer_status(&pg, row.id).await,
        (TransferStatus::Done.code() as i16, true)
    );
    assert_eq!(
        risk_row(&pg, user_id).await,
        (1_000, Some(1_000), 5),
        "embedded account applied"
    );

    // Replay after a restart: same transfer, a new sequence number.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(
        transfer_applied(row.id, user_id, 400, to_funding, 5),
        2
    )));
    batch.flush(&pg).await.expect("flush replay");
    // Two copies inside one batch.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(
        transfer_applied(row.id, user_id, 400, to_funding, 5),
        3
    )));
    assert!(batch.push(&with_seq(
        transfer_applied(row.id, user_id, 400, to_funding, 5),
        4
    )));
    batch.flush(&pg).await.expect("flush double");
    assert_eq!(
        wallet_atoms(&pg, user_id).await,
        Some(400),
        "credited exactly once"
    );
    assert_eq!(transfer_in_audits(&pg, user_id, row.id).await, 1);

    // A reject arriving after the frame changes nothing.
    assert!(
        !repo
            .reject(row.id, TransferRejectReason::AccountRestricted)
            .await
            .expect("late reject")
    );
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400));
    assert_eq!(
        transfer_status(&pg, row.id).await.0,
        TransferStatus::Done.code() as i16
    );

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
    let Begin::Created(row) = repo
        .begin_to_trading(user_id, 600, "tt-1")
        .await
        .expect("begin")
    else {
        panic!("expected a new row");
    };
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(400));

    let to_trading = TransferDirection::ToTrading.code();
    for seq in [1, 2] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&with_seq(
            transfer_applied(row.id, user_id, 600, to_trading, 2),
            seq
        )));
        batch.flush(&pg).await.expect("flush");
    }
    assert_eq!(
        transfer_status(&pg, row.id).await,
        (TransferStatus::Done.code() as i16, true)
    );
    assert_eq!(
        wallet_atoms(&pg, user_id).await,
        Some(400),
        "wallet was debited at begin only"
    );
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
    let Begin::Created(row) = repo
        .begin_to_funding(user_id, 300, "tr-1")
        .await
        .expect("begin")
    else {
        panic!("expected a new row");
    };
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_snapshot(user_id, 500, 3)));
    batch.flush(&pg).await.expect("flush account v3");
    // The reject lands first; the frame (and its replay) must not credit,
    // and its newer account snapshot (the OMS that sent it no longer has
    // that state) must not be written either.
    assert!(
        repo.reject(row.id, TransferRejectReason::InsufficientTransferable)
            .await
            .expect("reject")
    );
    let to_funding = TransferDirection::ToFunding.code();
    for seq in [1, 2] {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&with_seq(
            transfer_applied(row.id, user_id, 300, to_funding, 4),
            seq
        )));
        batch.flush(&pg).await.expect("flush");
    }
    assert_eq!(
        transfer_status(&pg, row.id).await.0,
        TransferStatus::Rejected.code() as i16
    );
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(1000));
    assert_eq!(transfer_in_audits(&pg, user_id, row.id).await, 0);
    assert_eq!(
        risk_row(&pg, user_id).await,
        (500, Some(500), 3),
        "account unchanged"
    );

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
    let Begin::Created(first) = begin("tm-1").await.expect("begin") else {
        panic!("new row")
    };

    // Two copies in one batch: the first moves the row and writes its
    // snapshot; the second (even with a newer version) writes nothing.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(
        transfer_applied_with(first.id, user_id, 100, to_funding, 900, 5),
        1
    )));
    assert!(batch.push(&with_seq(
        transfer_applied_with(first.id, user_id, 100, to_funding, 600, 6),
        2
    )));
    batch.flush(&pg).await.expect("flush two copies");
    assert_eq!(
        transfer_status(&pg, first.id).await.0,
        TransferStatus::Done.code() as i16
    );
    assert_eq!(risk_row(&pg, user_id).await, (900, Some(900), 5));
    assert_eq!(wallet_atoms(&pg, user_id).await, Some(100));

    // Replay of a Done row in a later batch: nothing changes.
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&with_seq(
        transfer_applied_with(first.id, user_id, 100, to_funding, 111, 8),
        3
    )));
    batch.flush(&pg).await.expect("flush replay");
    assert_eq!(
        risk_row(&pg, user_id).await,
        (900, Some(900), 5),
        "replay writes no snapshot"
    );
    assert_eq!(
        wallet_atoms(&pg, user_id).await,
        Some(100),
        "replay credits nothing"
    );

    // A moving transfer and plain snapshots of the same user in one batch:
    // the highest version wins, whichever kind and order.
    for (client, (plain, transfer), plain_first, expected) in [
        ("tm-2", ((333, 9), (444, 10)), true, (444, 10)),
        ("tm-3", ((666, 12), (555, 11)), false, (666, 12)),
        ("tm-4", ((777, 14), (888, 13)), true, (777, 14)),
    ] {
        let Begin::Created(row) = begin(client).await.expect("begin") else {
            panic!("new row")
        };
        let plain = risk_snapshot(user_id, plain.0, plain.1);
        let moving =
            transfer_applied_with(row.id, user_id, 100, to_funding, transfer.0, transfer.1);
        let frames = if plain_first {
            [plain, moving]
        } else {
            [moving, plain]
        };
        let mut batch = PgWriteBatch::new();
        for frame in &frames {
            assert!(batch.push(frame));
        }
        batch.flush(&pg).await.expect("flush mixed batch");
        assert_eq!(
            transfer_status(&pg, row.id).await.0,
            TransferStatus::Done.code() as i16
        );
        let (equity, version) = expected;
        assert_eq!(
            risk_row(&pg, user_id).await,
            (equity, Some(equity), version),
            "{client}"
        );
    }
    assert_eq!(
        wallet_atoms(&pg, user_id).await,
        Some(400),
        "each transfer credited once"
    );

    cleanup_transfers(&pg, user_id).await;
    println!("DONE transfer_snapshot_is_written_only_by_the_frame_that_moves_the_row");
}
