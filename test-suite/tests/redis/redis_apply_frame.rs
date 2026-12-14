//! Integration test for `redis_store::apply_frame` — exercises the wire
//! format from publisher (encode) through subscriber (decode) into the
//! Redis HASH state, without needing a running Aeron driver.
//!
//! Requires Redis (REDIS_URL env or default localhost:6379/0). Skips
//! gracefully when Redis is unreachable.

use lightning_model::{OrderReason, OrderSource, OrderStatus, OrderType, Side, TimeInForce};
use lightning_storage::redis_store::{
    KEY_ACTIVE_ORDERS, apply_frame, key_account, key_order, key_order_closed, key_user_coid,
    key_user_orders,
};
use lightning_transport::wire::persist_event::{
    AccountSetPayload, OrderFillV2Payload, OrderUpsertV2Payload, PersistFrame, pack_str,
};
use redis::AsyncCommands;
use std::collections::HashMap;

async fn try_redis() -> Option<redis::aio::MultiplexedConnection> {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    let client = redis::Client::open(url).ok()?;
    let mut conn = client.get_multiplexed_async_connection().await.ok()?;
    let _: String = redis::cmd("PING").query_async(&mut conn).await.ok()?;
    Some(conn)
}

/// A limit GTC buy of 0.05 BTC_USDT at 73,000.5 from the WS API.
fn upsert_v2(id: i64, user_id: i64, status: u8, filled_atoms: i64, coid: &str) -> PersistFrame {
    PersistFrame::order_upsert_v2(OrderUpsertV2Payload {
        id,
        user_id,
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
        trading_account_no: 2,
        side: Side::Buy.code(),
        order_type: OrderType::Limit.code(),
        time_in_force: TimeInForce::GTC.code(),
        flags: 0,
        source: OrderSource::ApiWs.code(),
        status,
        reason: 0,
        client_order_id_len: coid.len() as u8,
        price_atoms: 7_300_050_000_000,
        quantity_atoms: 5_000_000,
        filled_atoms,
        parent_order_id: 0,
        client_order_id: pack_str(coid),
        created_at_ms: 1_700_000_000_000,
    })
}

fn fill_v2(id: i64, filled_atoms: i64, status: u8, reason: u8) -> PersistFrame {
    PersistFrame::order_fill_v2(OrderFillV2Payload {
        id,
        filled_atoms,
        status,
        reason,
        _pad: [0; 6],
    })
}

async fn clear(conn: &mut redis::aio::MultiplexedConnection, user_id: i64, ids: &[i64]) {
    for &id in ids {
        let _: i64 = conn.del(key_order(id)).await.unwrap_or(0);
        let _: i64 = conn.del(key_order_closed(id)).await.unwrap_or(0);
        let _: i64 = conn.srem(KEY_ACTIVE_ORDERS, id).await.unwrap_or(0);
        let _: i64 = conn.srem(key_user_orders(user_id), id).await.unwrap_or(0);
    }
    let _: i64 = conn.del(key_user_coid(user_id)).await.unwrap_or(0);
}

async fn is_held(conn: &mut redis::aio::MultiplexedConnection, user_id: i64, id: i64) -> bool {
    let hash: bool = conn.exists(key_order(id)).await.unwrap();
    let active: bool = conn.sismember(KEY_ACTIVE_ORDERS, id).await.unwrap();
    let user: bool = conn.sismember(key_user_orders(user_id), id).await.unwrap();
    assert_eq!(
        (hash, active),
        (user, user),
        "{id}: hash and both sets agree"
    );
    hash
}

#[serial_test::serial]
#[tokio::test]
async fn upsert_then_fill_then_cancel_via_frames() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let id: i64 = 990_000_000_000_001;
    let user_id: i64 = 4242;
    clear(&mut conn, user_id, &[id]).await;

    // 1) The full row lands as a HASH of codes and atoms.
    apply_frame(
        &mut conn,
        &upsert_v2(id, user_id, OrderStatus::Open.code(), 0, "rht-upsert-frame"),
    )
    .await
    .expect("upsert");
    let fields: HashMap<String, String> = conn.hgetall(key_order(id)).await.unwrap();
    let get = |f: &HashMap<String, String>, k: &str| f.get(k).cloned().unwrap_or_default();
    assert_eq!(
        [
            "user_id",
            "trading_account_no",
            "symbol",
            "side",
            "order_type",
            "time_in_force",
            "flags",
            "source",
            "price_atoms",
            "quantity_atoms",
            "filled_atoms",
            "parent_order_id",
            "status",
            "reason",
            "client_order_id",
            "created_at_ms",
        ]
        .map(|k| get(&fields, k)),
        [
            "4242",
            "2",
            "BTC_USDT",
            "1",
            "1",
            "1",
            "0",
            "2",
            "7300050000000",
            "5000000",
            "0",
            "0",
            "2",
            "0",
            "rht-upsert-frame",
            "1700000000000",
        ]
        .map(String::from),
    );
    assert!(is_held(&mut conn, user_id, id).await);
    let owner: Option<i64> = conn
        .hget(key_user_coid(user_id), "rht-upsert-frame")
        .await
        .unwrap();
    assert_eq!(owner, Some(id));

    // 2) A fill changes filled, status and reason only.
    apply_frame(
        &mut conn,
        &fill_v2(id, 3_000_000, OrderStatus::PartiallyFilled.code(), 0),
    )
    .await
    .expect("fill");
    let fields: HashMap<String, String> = conn.hgetall(key_order(id)).await.unwrap();
    assert_eq!(
        [
            "status",
            "reason",
            "filled_atoms",
            "price_atoms",
            "quantity_atoms",
            "side"
        ]
        .map(|k| get(&fields, k)),
        ["3", "0", "3000000", "7300050000000", "5000000", "1"].map(String::from),
    );

    // 3) A cancel closes it: HASH, sets and client order id entry go.
    apply_frame(
        &mut conn,
        &fill_v2(
            id,
            3_000_000,
            OrderStatus::Canceled.code(),
            OrderReason::UserCanceled.code(),
        ),
    )
    .await
    .expect("cancel");
    assert!(!is_held(&mut conn, user_id, id).await);
    let owner: Option<i64> = conn
        .hget(key_user_coid(user_id), "rht-upsert-frame")
        .await
        .unwrap();
    assert_eq!(owner, None);
}

/// Redis holds an order while its status is live (pending, open,
/// partially_filled) and drops it, client order id entry included, when
/// the status is terminal; an insert frame that is already terminal adds
/// nothing. The row lives on in PG.
#[serial_test::serial]
#[tokio::test]
async fn upsert_v2_live_kept_terminal_dropped() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let user_id: i64 = 4243;
    let base: i64 = 990_000_000_000_020;
    let statuses: Vec<OrderStatus> = (1..=u8::MAX).filter_map(OrderStatus::from_code).collect();
    let ids: Vec<i64> = (0..statuses.len() as i64).map(|n| base + n).collect();
    clear(&mut conn, user_id, &ids).await;

    for (&id, status) in ids.iter().zip(&statuses) {
        let coid = format!("k-{id}");
        let filled = if *status == OrderStatus::Filled {
            5_000_000
        } else {
            0
        };
        apply_frame(
            &mut conn,
            &upsert_v2(id, user_id, status.code(), filled, &coid),
        )
        .await
        .expect("upsert");
        let held = is_held(&mut conn, user_id, id).await;
        assert_eq!(held, status.is_live(), "{status:?}");
        let owner: Option<i64> = conn.hget(key_user_coid(user_id), &coid).await.unwrap();
        assert_eq!(
            owner.is_some(),
            status.is_live(),
            "{status:?}: client order id entry"
        );
        if held {
            let stored: String = conn.hget(key_order(id), "status").await.unwrap();
            assert_eq!(stored, status.code().to_string());
        }
    }

    // A live order closed by any terminal upsert or fill is dropped.
    for (n, terminal) in [
        OrderStatus::Filled,
        OrderStatus::Canceled,
        OrderStatus::Rejected,
    ]
    .into_iter()
    .enumerate()
    {
        let id = ids[n];
        apply_frame(
            &mut conn,
            &upsert_v2(id, user_id, OrderStatus::Open.code(), 0, ""),
        )
        .await
        .expect("open");
        assert!(is_held(&mut conn, user_id, id).await);
        let filled = if terminal == OrderStatus::Filled {
            5_000_000
        } else {
            0
        };
        let frame = if n % 2 == 0 {
            fill_v2(id, filled, terminal.code(), 0)
        } else {
            upsert_v2(id, user_id, terminal.code(), filled, "")
        };
        apply_frame(&mut conn, &frame).await.expect("close");
        assert!(!is_held(&mut conn, user_id, id).await, "{terminal:?}");
    }
    clear(&mut conn, user_id, &ids).await;
}

/// The retired kinds change nothing in Redis.
/// A frame of a retired order kind (1 = upsert, 2 = delete, 5 = fill
/// update) as an old process sent it: kind byte plus the order id.
fn retired_frame(kind: u8, id: i64) -> PersistFrame {
    let mut f = PersistFrame::zero();
    f.kind = kind;
    f.payload[..8].copy_from_slice(&id.to_ne_bytes());
    f
}

#[serial_test::serial]
#[tokio::test]
async fn retired_order_kinds_are_ignored() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let id: i64 = 990_000_000_000_031;
    let user_id: i64 = 4244;
    clear(&mut conn, user_id, &[id]).await;
    let unknown = lightning_storage::redis_store::unknown_kind_frames();
    apply_frame(&mut conn, &retired_frame(1, id))
        .await
        .expect("old upsert is skipped, not an error");
    assert!(!is_held(&mut conn, user_id, id).await);

    apply_frame(
        &mut conn,
        &upsert_v2(id, user_id, OrderStatus::Open.code(), 0, ""),
    )
    .await
    .expect("upsert");
    apply_frame(&mut conn, &retired_frame(5, id))
        .await
        .expect("old fill");
    apply_frame(&mut conn, &retired_frame(2, id))
        .await
        .expect("old delete");
    assert!(
        is_held(&mut conn, user_id, id).await,
        "old frames neither close nor change it"
    );
    assert_eq!(
        lightning_storage::redis_store::unknown_kind_frames() - unknown,
        3
    );
    let status: String = conn.hget(key_order(id), "status").await.unwrap();
    assert_eq!(status, "2");
    clear(&mut conn, user_id, &[id]).await;
}

#[serial_test::serial]
#[tokio::test]
async fn account_set_is_refused_and_changes_nothing() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let user_id: i64 = 4242;
    let asset = "USDT";
    let _: i64 = conn.del(key_account(user_id, asset)).await.unwrap_or(0);
    let refused = lightning_storage::redis_store::refused_account_set_frames();

    let f = PersistFrame::account_set(AccountSetPayload {
        user_id,
        asset: pack_str(asset),
        balance: 100.5,
        frozen: 10.0,
        balance_atoms: 10_050_000_000,
        frozen_atoms: 1_000_000_000,
    });
    // Ok, so the redis-writer cursor moves past the frame.
    apply_frame(&mut conn, &f).await.unwrap();

    let exists: bool = conn.exists(key_account(user_id, asset)).await.unwrap();
    assert!(!exists, "an AccountSet frame wrote a wallet hash");
    assert!(lightning_storage::redis_store::refused_account_set_frames() > refused);
}

#[serial_test::serial]
#[tokio::test]
async fn fill_update_on_missing_id_is_noop() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let id: i64 = 990_000_000_000_777;
    let _: i64 = conn.del(key_order(id)).await.unwrap_or(0);

    apply_frame(
        &mut conn,
        &fill_v2(id, 1_000_000, OrderStatus::PartiallyFilled.code(), 0),
    )
    .await
    .unwrap();
    // Must NOT create a partial hash from the fill update — we lack
    // the schema fields, so applying to a non-existent id is a no-op.
    let exists: bool = conn.exists(key_order(id)).await.unwrap();
    assert!(!exists, "fill update must not create a partial HASH");
}

/// A close that overtakes the order's live upsert (the fill or cancel
/// frame lands first, e.g. after a dropped insert or on a cold start)
/// leaves no open order behind: the late live upsert does not recreate it.
#[serial_test::serial]
#[tokio::test]
async fn late_live_upsert_does_not_resurrect_a_closed_order() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let user_id: i64 = 993_004;
    let (overtaken, open) = (990_000_000_004_001_i64, 990_000_000_004_003_i64);
    clear(&mut conn, user_id, &[overtaken, open]).await;

    apply_frame(
        &mut conn,
        &fill_v2(
            overtaken,
            0,
            OrderStatus::Canceled.code(),
            OrderReason::UserCanceled.code(),
        ),
    )
    .await
    .unwrap();
    apply_frame(
        &mut conn,
        &upsert_v2(overtaken, user_id, OrderStatus::Open.code(), 0, "late-1"),
    )
    .await
    .unwrap();
    assert!(
        !is_held(&mut conn, user_id, overtaken).await,
        "a canceled order stays closed"
    );
    let coid: Option<i64> = conn.hget(key_user_coid(user_id), "late-1").await.unwrap();
    assert_eq!(coid, None, "no client order id entry for a closed order");

    // An order never closed is still stored.
    apply_frame(
        &mut conn,
        &upsert_v2(open, user_id, OrderStatus::Open.code(), 0, ""),
    )
    .await
    .unwrap();
    assert!(is_held(&mut conn, user_id, open).await);

    clear(&mut conn, user_id, &[overtaken, open]).await;
}

/// The usual close (the order is in Redis; or its first frame is already
/// terminal) leaves no marker behind: a marker is written only for the
/// anomaly above, so Redis does not grow with every closed order.
#[serial_test::serial]
#[tokio::test]
async fn normal_close_writes_no_marker() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let user_id: i64 = 993_005;
    let (filled, cancelled, closed_on_arrival) = (
        990_000_000_005_001_i64,
        990_000_000_005_002_i64,
        990_000_000_005_003_i64,
    );
    clear(&mut conn, user_id, &[filled, cancelled, closed_on_arrival]).await;

    for id in [filled, cancelled] {
        apply_frame(
            &mut conn,
            &upsert_v2(id, user_id, OrderStatus::Open.code(), 0, ""),
        )
        .await
        .unwrap();
    }
    apply_frame(
        &mut conn,
        &fill_v2(filled, 5_000_000, OrderStatus::Filled.code(), 0),
    )
    .await
    .unwrap();
    apply_frame(
        &mut conn,
        &fill_v2(
            cancelled,
            0,
            OrderStatus::Canceled.code(),
            OrderReason::UserCanceled.code(),
        ),
    )
    .await
    .unwrap();
    apply_frame(
        &mut conn,
        &upsert_v2(
            closed_on_arrival,
            user_id,
            OrderStatus::Filled.code(),
            5_000_000,
            "",
        ),
    )
    .await
    .unwrap();
    for id in [filled, cancelled, closed_on_arrival] {
        assert!(!is_held(&mut conn, user_id, id).await, "{id} closed");
        let marker: bool = conn.exists(key_order_closed(id)).await.unwrap();
        assert!(!marker, "{id}: no marker for a normal close");
    }

    clear(&mut conn, user_id, &[filled, cancelled, closed_on_arrival]).await;
}

/// The live upsert runs as a server-side script loaded once; after a
/// script cache flush (a Redis restart, SCRIPT FLUSH) it is reloaded and
/// the upsert still lands, and a closed order is still not recreated.
#[serial_test::serial]
#[tokio::test]
async fn live_upsert_survives_a_script_cache_flush() {
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let user_id: i64 = 993_006;
    let (open, overtaken) = (990_000_000_006_001_i64, 990_000_000_006_002_i64);
    clear(&mut conn, user_id, &[open, overtaken]).await;

    let _: () = redis::cmd("SCRIPT")
        .arg("FLUSH")
        .query_async(&mut conn)
        .await
        .unwrap();
    apply_frame(
        &mut conn,
        &upsert_v2(open, user_id, OrderStatus::Open.code(), 0, "flush-1"),
    )
    .await
    .unwrap();
    assert!(is_held(&mut conn, user_id, open).await);
    let fields: HashMap<String, String> = conn.hgetall(key_order(open)).await.unwrap();
    assert_eq!(fields.get("status").map(String::as_str), Some("2"));
    assert_eq!(
        fields.get("client_order_id").map(String::as_str),
        Some("flush-1")
    );
    let coid: Option<i64> = conn.hget(key_user_coid(user_id), "flush-1").await.unwrap();
    assert_eq!(coid, Some(open));

    let _: () = redis::cmd("SCRIPT")
        .arg("FLUSH")
        .query_async(&mut conn)
        .await
        .unwrap();
    apply_frame(
        &mut conn,
        &fill_v2(
            overtaken,
            0,
            OrderStatus::Canceled.code(),
            OrderReason::UserCanceled.code(),
        ),
    )
    .await
    .unwrap();
    apply_frame(
        &mut conn,
        &upsert_v2(overtaken, user_id, OrderStatus::Open.code(), 0, ""),
    )
    .await
    .unwrap();
    assert!(!is_held(&mut conn, user_id, overtaken).await);

    clear(&mut conn, user_id, &[open, overtaken]).await;
}
