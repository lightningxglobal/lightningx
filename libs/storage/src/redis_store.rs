//! Redis L1 storage for `orders` and `accounts`.
//!
//! Data model:
//!
//! - `HASH order:{id}` — full row of a live (pending / open /
//!   partially_filled) order, see [`order_hash_fields`]: model codes and
//!   atoms as decimal strings.
//! - `SET active_orders` — global index of order ids (for full scans / cold
//!   hydrate checks).
//! - `SET user_orders:{user_id}` — per-user index for `/api/orders?status=open`.
//! - `HASH acct:{user_id}:{asset}` — fields: balance, frozen,
//!   balance_atoms, frozen_atoms.
//! - `SET user_assets:{user_id}` — assets a user holds (for HMGET fanout).
//! - `HASH user_coid:{user_id}` — `client_order_id → order_id` (idempotency).
//!
//! The data model is HASH-per-record (not JSON blobs) so writers can use
//! field-level atomic ops like `HINCRBYFLOAT` for balance/frozen, and so
//! readers can `HMGET` specific fields without parsing.
//!
//! This module is **infra-only**: it owns the data model and the cold
//! hydrate routine. Writers / readers are layered on top.

use redis::AsyncCommands;
use sqlx::PgPool;

pub const KEY_ACTIVE_ORDERS: &str = "active_orders";
/// The live order statuses (pending, open, partially_filled) as an SQL
/// list.
const LIVE_STATUS_SQL: &str = "(1, 2, 3)";
/// HASH publisher_id → last applied persist seq (redis-writer checkpoint).
pub const KEY_PERSIST_FLOORS: &str = "persist:floors";

/// Load redis-writer checkpoint floors (HASH field = publisher_id).
pub async fn load_persist_floors(
    conn: &mut redis::aio::MultiplexedConnection,
) -> anyhow::Result<std::collections::HashMap<u16, u64>> {
    let raw: std::collections::HashMap<String, u64> = conn.hgetall(KEY_PERSIST_FLOORS).await?;
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| k.parse::<u16>().ok().map(|id| (id, v)))
        .collect())
}

/// Persist all floors in one HSET (called periodically, not per frame).
pub async fn store_persist_floors(
    conn: &mut redis::aio::MultiplexedConnection,
    floors: &std::collections::HashMap<u16, u64>,
) -> anyhow::Result<()> {
    if floors.is_empty() {
        return Ok(());
    }
    let items: Vec<(String, u64)> = floors
        .iter()
        .map(|(&id, &seq)| (id.to_string(), seq))
        .collect();
    let _: () = conn.hset_multiple(KEY_PERSIST_FLOORS, &items).await?;
    Ok(())
}

/// HASH "user_id:op" → "tokens:last_update" (SharedRateLimiter persistence).
pub const KEY_RATE_BUCKETS: &str = "ratelimit:buckets";

/// Load persisted rate-limit buckets (process restart).
pub async fn load_rate_buckets(
    conn: &mut redis::aio::MultiplexedConnection,
) -> anyhow::Result<Vec<(i64, u8, f64, u64)>> {
    let raw: std::collections::HashMap<String, String> = conn.hgetall(KEY_RATE_BUCKETS).await?;
    let mut out = Vec::with_capacity(raw.len());
    for (k, v) in raw {
        let (Some((uid, op)), Some((tokens, ts))) = (k.split_once(':'), v.split_once(':')) else {
            continue;
        };
        let (Ok(uid), Ok(op), Ok(tokens), Ok(ts)) = (
            uid.parse::<i64>(),
            op.parse::<u8>(),
            tokens.parse::<f64>(),
            ts.parse::<u64>(),
        ) else {
            continue;
        };
        out.push((uid, op, tokens, ts));
    }
    Ok(out)
}

/// Persist rate-limit buckets (periodic snapshot). TTL keeps the key from
/// outliving a decommissioned desk.
pub async fn store_rate_buckets(
    conn: &mut redis::aio::MultiplexedConnection,
    buckets: &[(i64, u8, f64, u64)],
) -> anyhow::Result<()> {
    if buckets.is_empty() {
        return Ok(());
    }
    let items: Vec<(String, String)> = buckets
        .iter()
        .map(|&(uid, op, tokens, ts)| (format!("{uid}:{op}"), format!("{tokens}:{ts}")))
        .collect();
    let _: () = redis::pipe()
        .hset_multiple(KEY_RATE_BUCKETS, &items)
        .expire(KEY_RATE_BUCKETS, 3600)
        .query_async(conn)
        .await?;
    Ok(())
}

pub fn key_order(id: i64) -> String {
    format!("order:{id}")
}
/// Marker of an order whose close reached Redis before its live insert
/// (an anomaly: a dropped insert frame, or a cold start; one OMS worker
/// publishes all frames of an order, insert first). The late live upsert
/// must not recreate it. Written only for that case, so Redis does not
/// grow with every closed order. Expires after [`CLOSED_ORDER_TTL_SECS`].
pub fn key_order_closed(id: i64) -> String {
    format!("order_closed:{id}")
}
/// How long a closed-order marker lives: far longer than any reordering
/// between two frames of one order.
pub const CLOSED_ORDER_TTL_SECS: u64 = 600;
pub fn key_user_orders(user_id: i64) -> String {
    format!("user_orders:{user_id}")
}
pub fn key_account(user_id: i64, asset: &str) -> String {
    format!("acct:{user_id}:{asset}")
}
pub fn key_user_assets(user_id: i64) -> String {
    format!("user_assets:{user_id}")
}
pub fn key_user_coid(user_id: i64) -> String {
    format!("user_coid:{user_id}")
}

/// Fields of `HASH order:{id}`, every value a decimal string: the columns
/// of the `orders` row, enums as `lightning_model` codes, amounts in atoms.
/// `price_atoms`, `parent_order_id` and `reason` are 0 for none,
/// `client_order_id` is empty for none.
pub fn order_hash_fields(
    p: &lightning_transport::wire::persist_event::OrderUpsertV2Payload,
    symbol: &str,
    updated_at_ms: i64,
) -> [(&'static str, String); 17] {
    let (user_id, price, qty, filled, parent, created) = (
        p.user_id,
        p.price_atoms,
        p.quantity_atoms,
        p.filled_atoms,
        p.parent_order_id,
        p.created_at_ms,
    );
    let account_no = p.trading_account_no;
    [
        ("user_id", user_id.to_string()),
        ("trading_account_no", account_no.to_string()),
        ("symbol", symbol.to_owned()),
        ("side", p.side.to_string()),
        ("order_type", p.order_type.to_string()),
        ("time_in_force", p.time_in_force.to_string()),
        ("flags", p.flags.to_string()),
        ("source", p.source.to_string()),
        ("price_atoms", price.to_string()),
        ("quantity_atoms", qty.to_string()),
        ("filled_atoms", filled.to_string()),
        ("parent_order_id", parent.to_string()),
        ("status", p.status.to_string()),
        ("reason", p.reason.to_string()),
        (
            "client_order_id",
            payload_client_order_id(p).unwrap_or_default().to_owned(),
        ),
        ("created_at_ms", created.to_string()),
        ("updated_at_ms", updated_at_ms.to_string()),
    ]
}

/// The payload's client order id if `ClientOrderId::parse` accepts it.
fn payload_client_order_id(
    p: &lightning_transport::wire::persist_event::OrderUpsertV2Payload,
) -> Option<&str> {
    let bytes = p
        .client_order_id
        .get(..usize::from(p.client_order_id_len))?;
    let text = std::str::from_utf8(bytes).ok()?;
    lightning_model::ClientOrderId::parse(text)
        .ok()
        .map(|_| text)
}

/// Decode `HASH order:{id}` (see [`order_hash_fields`]) back into the frame
/// payload. None when a field is missing or does not parse: an incomplete
/// hash is never filled in with invented values.
pub fn order_payload_from_hash(
    id: i64,
    h: &std::collections::HashMap<String, String>,
) -> Option<lightning_transport::wire::persist_event::OrderUpsertV2Payload> {
    let symbol = h.get("symbol")?;
    if symbol.is_empty() || symbol.len() > 16 {
        return None;
    }
    let instrument_id = lightning_transport::wire::instruments::id_of(
        &lightning_transport::wire::persist_event::pack_str(symbol),
    );
    (instrument_id != 0).then_some(())?;
    order_payload_with_instrument(id, h, instrument_id)
}

/// The payload of a hash, with the instrument id the caller resolved.
/// Readers that only need the row (not a frame) pass 0 and take the
/// symbol text from the hash.
fn order_payload_with_instrument(
    id: i64,
    h: &std::collections::HashMap<String, String>,
    instrument_id: u16,
) -> Option<lightning_transport::wire::persist_event::OrderUpsertV2Payload> {
    fn field<T: std::str::FromStr>(
        h: &std::collections::HashMap<String, String>,
        name: &str,
    ) -> Option<T> {
        h.get(name)?.parse().ok()
    }
    let coid = h.get("client_order_id")?;
    let mut client_order_id = [0u8; 32];
    let client_order_id_len = if coid.is_empty() {
        0
    } else {
        let parsed = lightning_model::ClientOrderId::parse(coid).ok()?;
        client_order_id[..parsed.as_bytes().len()].copy_from_slice(parsed.as_bytes());
        parsed.as_bytes().len() as u8
    };
    Some(
        lightning_transport::wire::persist_event::OrderUpsertV2Payload {
            id,
            user_id: field(h, "user_id")?,
            instrument_id,
            trading_account_no: field(h, "trading_account_no")?,
            side: field(h, "side")?,
            order_type: field(h, "order_type")?,
            time_in_force: field(h, "time_in_force")?,
            flags: field(h, "flags")?,
            source: field(h, "source")?,
            status: field(h, "status")?,
            reason: field(h, "reason")?,
            client_order_id_len,
            price_atoms: field(h, "price_atoms")?,
            quantity_atoms: field(h, "quantity_atoms")?,
            filled_atoms: field(h, "filled_atoms")?,
            parent_order_id: field(h, "parent_order_id")?,
            client_order_id,
            created_at_ms: field(h, "created_at_ms")?,
        },
    )
}

/// True if Redis already has a non-empty `active_orders` set, meaning a
/// previous instance hydrated it. False means cold (empty) → we should
/// rehydrate from PG.
pub async fn is_hydrated(conn: &mut redis::aio::MultiplexedConnection) -> anyhow::Result<bool> {
    let n: u64 = conn.scard(KEY_ACTIVE_ORDERS).await?;
    Ok(n > 0)
}

// ── Frame application (used by redis-writer subscriber loop) ────────────────

use lightning_domain::money::AmountAtoms;
use lightning_model::OrderStatus;
use lightning_transport::wire::persist_event::{
    OrderFillV2Payload, OrderUpsertV2Payload, PersistFrame, PersistKind, unpack_str,
};

static REFUSED_ACCOUNT_SET_FRAMES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// `AccountSet` frames [`apply_frame`] has refused in this process.
pub fn refused_account_set_frames() -> u64 {
    REFUSED_ACCOUNT_SET_FRAMES.load(std::sync::atomic::Ordering::Relaxed)
}

static UNKNOWN_KIND_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Frames [`apply_frame`] skipped as an unknown kind in this process,
/// the retired order kinds 1, 2 and 5 included.
pub fn unknown_kind_frames() -> u64 {
    UNKNOWN_KIND_FRAMES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Apply one PersistFrame to Redis L1. Idempotent and safe to replay
/// (subscriber may see duplicates after Aeron lag recovery).
pub async fn apply_frame(
    conn: &mut redis::aio::MultiplexedConnection,
    frame: &PersistFrame,
) -> anyhow::Result<()> {
    match frame.kind() {
        Some(PersistKind::OrderUpsertV2) => {
            if let Some(p) = frame.as_order_upsert_v2() {
                apply_order_upsert_v2(conn, &p).await?;
            }
        }
        Some(PersistKind::OrderFillV2) => {
            if let Some(p) = frame.as_order_fill_v2() {
                apply_order_fill(conn, &p).await?;
            }
        }
        Some(PersistKind::OrderFillV3) => {
            if let Some(p) = frame.as_order_fill_v3() {
                // Redis keys orders by id alone: the user is not needed.
                apply_order_fill(
                    conn,
                    &OrderFillV2Payload {
                        id: p.id,
                        filled_atoms: p.filled_atoms,
                        status: p.status,
                        reason: p.reason,
                        _pad: [0; 6],
                    },
                )
                .await?;
            }
        }
        Some(PersistKind::AccountSet) => {
            // Nothing publishes wallet overwrites any more; one from an old
            // process or archive would replace a live balance. Returning Ok
            // still advances the redis-writer cursor past it.
            REFUSED_ACCOUNT_SET_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::error!(
                "AccountSet frame refused: wallet balances are no longer mirrored from the persist stream"
            );
        }
        Some(PersistKind::TradeInsertV2 | PersistKind::FillInsert) => {
            // trades aren't held in Redis (append-only history); skip.
            // pg-writer is responsible for trades and fills.
        }
        Some(PersistKind::MatchingEvent) => {
            // Append-only audit/replay scaffold; pg-writer owns durable storage.
        }
        Some(PersistKind::PositionUpsert)
        | Some(PersistKind::PositionDelete)
        | Some(PersistKind::RiskAccountSet)
        | Some(PersistKind::InsuranceFundSet)
        | Some(PersistKind::InsuranceFundDelta)
        | Some(PersistKind::FundingSettled)
        | Some(PersistKind::LiquidatorRefresh)
        | Some(PersistKind::AdlPrepare) => {
            // Swap margin state lives in PG only (S1): the desk hydrates it
            // straight from PG on startup, so an L1 copy would just be a
            // second thing to reconcile. pg-writer owns these frames.
        }
        Some(PersistKind::TransferApplied) => {
            // Transfers live in PG only; pg-writer owns this frame. Returning
            // Ok still advances the redis-writer cursor past it.
        }
        // Unknown kinds, among them the retired order kinds 1, 2 and 5 (the
        // V2 frames replace them) and the retired trade kinds 4 and 12
        // (17 and 18 replace them): skipped; returning Ok advances the cursor.
        None => {
            UNKNOWN_KIND_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::warn!("PersistFrame with unknown kind={}", frame.kind);
        }
    }
    Ok(())
}

async fn apply_order_upsert_v2(
    conn: &mut redis::aio::MultiplexedConnection,
    p: &OrderUpsertV2Payload,
) -> anyhow::Result<()> {
    let (id, user_id, created_at_ms) = (p.id, p.user_id, p.created_at_ms);
    let Some(status) = OrderStatus::from_code(p.status) else {
        tracing::warn!(
            "apply_order_upsert_v2: unknown status code {} for id {id} — dropping",
            p.status
        );
        return Ok(());
    };
    let coid = payload_client_order_id(p);
    let instrument_id = p.instrument_id;
    let Some(symbol) = lightning_transport::wire::instruments::symbol_string(instrument_id) else {
        tracing::warn!("apply_order_upsert_v2: unknown instrument id {instrument_id} for id {id} — dropping");
        return Ok(());
    };
    // Redis holds live orders only. A terminal insert (the first frame of
    // an order that filled, closed or was rejected on arrival) drops
    // whatever is there.
    if !status.is_live() {
        let mut pipe = redis::pipe();
        pipe.del(key_order(id)).ignore();
        pipe.srem(KEY_ACTIVE_ORDERS, id).ignore();
        pipe.srem(key_user_orders(user_id), id).ignore();
        if let Some(c) = coid {
            pipe.hdel(key_user_coid(user_id), c).ignore();
        }
        pipe.query_async::<()>(conn).await?;
        return Ok(());
    }
    // One round trip: the script skips an order whose close overtook
    // this frame (see `key_order_closed`), else writes the hash, both
    // open-order sets and the client order id. EVALSHA; reloaded by
    // `invoke_async` after NOSCRIPT.
    let mut invocation = live_upsert_script().key(key_order_closed(id));
    invocation
        .key(key_order(id))
        .key(KEY_ACTIVE_ORDERS)
        .key(key_user_orders(user_id))
        .key(key_user_coid(user_id))
        .arg(id)
        .arg(coid.unwrap_or(""));
    for (field, value) in order_hash_fields(p, &symbol, created_at_ms) {
        invocation.arg(field).arg(value);
    }
    invocation.invoke_async::<()>(conn).await?;
    Ok(())
}

/// Live order upsert as one script. KEYS: closed marker, order hash,
/// active-orders set, user's open-order set, user's client-order-id
/// hash. ARGV: id, client order id ("" = none), then hash field/value
/// pairs.
fn live_upsert_script() -> &'static redis::Script {
    static SCRIPT: std::sync::OnceLock<redis::Script> = std::sync::OnceLock::new();
    SCRIPT.get_or_init(|| {
        redis::Script::new(
            r#"
            if redis.call('EXISTS', KEYS[1]) == 1 then return 0 end
            redis.call('HSET', KEYS[2], unpack(ARGV, 3))
            redis.call('SADD', KEYS[3], ARGV[1])
            redis.call('SADD', KEYS[4], ARGV[1])
            if ARGV[2] ~= '' then redis.call('HSET', KEYS[5], ARGV[2], ARGV[1]) end
            return 1
            "#,
        )
    })
}

/// Remove a closed order from Redis: its HASH, the open-order sets and the
/// client-order-id index. Its PG row stays (order rows are permanent).
async fn drop_order(conn: &mut redis::aio::MultiplexedConnection, id: i64) -> anyhow::Result<()> {
    // Read user_id + client_order_id so we can clean per-user indices too.
    let pre: (Option<String>, Option<String>) = redis::pipe()
        .hget(key_order(id), "user_id")
        .hget(key_order(id), "client_order_id")
        .query_async(conn)
        .await
        .unwrap_or((None, None));
    let user_id: Option<i64> = pre.0.and_then(|s| s.parse().ok());
    let coid: Option<String> = pre.1.filter(|s| !s.is_empty());

    let mut pipe = redis::pipe();
    pipe.del(key_order(id)).ignore();
    pipe.srem(KEY_ACTIVE_ORDERS, id).ignore();
    if let Some(uid) = user_id {
        pipe.srem(key_user_orders(uid), id).ignore();
        if let Some(c) = coid {
            pipe.hdel(key_user_coid(uid), c).ignore();
        }
    }
    pipe.query_async::<()>(conn).await?;
    Ok(())
}

async fn apply_order_fill(
    conn: &mut redis::aio::MultiplexedConnection,
    p: &OrderFillV2Payload,
) -> anyhow::Result<()> {
    let (id, filled_atoms) = (p.id, p.filled_atoms);
    let Some(status) = OrderStatus::from_code(p.status) else {
        return Ok(());
    };
    // Only update the changing fields. Skip if the order isn't in
    // Redis (could happen during cold-start replay; OK to drop). A close
    // for an order not here yet overtook its insert: remember it, so the
    // late insert does not recreate it.
    let exists: bool = conn.exists(key_order(id)).await.unwrap_or(false);
    if !exists {
        if !status.is_live() {
            conn.set_ex::<_, _, ()>(key_order_closed(id), 1, CLOSED_ORDER_TTL_SECS)
                .await?;
        }
        return Ok(());
    }
    // Redis holds live orders only: a fill or cancel that closes the
    // order drops it.
    if !status.is_live() {
        return drop_order(conn, id).await;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .map_err(|e| anyhow::anyhow!("clock before UNIX_EPOCH: {e}"))?;
    redis::pipe()
        .hset_multiple(
            key_order(id),
            &[
                ("filled_atoms", filled_atoms.to_string()),
                ("status", p.status.to_string()),
                ("reason", p.reason.to_string()),
                ("updated_at_ms", now_ms.to_string()),
            ],
        )
        .query_async::<()>(conn)
        .await?;
    Ok(())
}

/// Counts of rows written by `hydrate_from_pg`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HydrateStats {
    pub orders: u64,
    pub accounts: u64,
    pub user_coids: u64,
}

/// Cold-load active orders + all accounts from PG into Redis.
///
/// Safe to call against a non-empty Redis — it overwrites the relevant
/// keys. Use `is_hydrated` first if you only want to hydrate on cold start.
pub async fn hydrate_from_pg(
    pg: &PgPool,
    conn: &mut redis::aio::MultiplexedConnection,
) -> anyhow::Result<HydrateStats> {
    let mut stats = HydrateStats::default();

    let t_pg_orders = std::time::Instant::now();
    // 1) Live orders.
    let rows: Vec<lightning_domain::user::models::DbOrder> = sqlx::query_as(&format!(
        "SELECT * FROM orders_active_readable WHERE status IN {LIVE_STATUS_SQL}"
    ))
    .fetch_all(pg)
    .await?;
    let dt_pg_orders = t_pg_orders.elapsed();

    let t_redis_orders = std::time::Instant::now();
    if !rows.is_empty() {
        let mut pipe = redis::pipe();
        let mut hydrated = 0;
        for row in &rows {
            let Some(payload) = order_payload_from_row(row) else {
                tracing::warn!(
                    order_id = row.id,
                    "hydrate: order row does not fit the order frame; skipped"
                );
                continue;
            };
            let coid = payload_client_order_id(&payload);
            pipe.hset_multiple(
                key_order(row.id),
                &order_hash_fields(&payload, &row.symbol, row.updated_at.timestamp_millis()),
            )
            .ignore();
            pipe.sadd(KEY_ACTIVE_ORDERS, row.id).ignore();
            pipe.sadd(key_user_orders(row.user_id), row.id).ignore();
            if let Some(c) = coid {
                pipe.hset(key_user_coid(row.user_id), c, row.id).ignore();
                stats.user_coids += 1;
            }
            hydrated += 1;
        }
        pipe.query_async::<()>(conn).await?;
        stats.orders = hydrated;
    }
    let dt_redis_orders = t_redis_orders.elapsed();

    let t_pg_acct = std::time::Instant::now();
    // 2) Accounts.
    let acct_rows: Vec<(i64, String, i64, i64)> =
        sqlx::query_as("SELECT user_id, asset, balance_atoms, frozen_atoms FROM accounts")
            .fetch_all(pg)
            .await?;
    let dt_pg_acct = t_pg_acct.elapsed();

    let t_redis_acct = std::time::Instant::now();
    if !acct_rows.is_empty() {
        let mut pipe = redis::pipe();
        for (user_id, asset, balance_atoms, frozen_atoms) in &acct_rows {
            // Display fields are projections of the atoms truth.
            let balance = AmountAtoms::from_atoms(*balance_atoms).to_f64();
            let frozen = AmountAtoms::from_atoms(*frozen_atoms).to_f64();
            pipe.hset_multiple(
                key_account(*user_id, asset),
                &[
                    ("balance", balance.to_string()),
                    ("frozen", frozen.to_string()),
                    ("balance_atoms", balance_atoms.to_string()),
                    ("frozen_atoms", frozen_atoms.to_string()),
                ],
            )
            .ignore();
            pipe.sadd(key_user_assets(*user_id), asset).ignore();
        }
        pipe.query_async::<()>(conn).await?;
        stats.accounts = acct_rows.len() as u64;
    }
    let dt_redis_acct = t_redis_acct.elapsed();

    tracing::info!(
        "hydrate timings: PG orders={:?} ({} rows), Redis orders write={:?}, PG accounts={:?} ({} rows), Redis accounts write={:?}",
        dt_pg_orders,
        rows.len(),
        dt_redis_orders,
        dt_pg_acct,
        acct_rows.len(),
        dt_redis_acct,
    );

    Ok(stats)
}

/// Stats for `reconcile_orphans` — non-destructive sweep that drops Redis
/// state for orders that are no longer open in PG. Used at startup
/// (and optionally periodically) to converge L1 back to PG after a
/// publish-path bug or process restart left stragglers behind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileStats {
    pub redis_orders_scanned: u64,
    pub orders_removed: u64,
    pub accounts_scanned: u64,
    pub accounts_removed: u64,
    pub user_sets_scanned: u64,
}

/// Which of the given order ids are live in PG.
const OPEN_ORDER_IDS_SQL: &str =
    "SELECT id FROM orders_active WHERE id = ANY($1::bigint[]) AND status IN (1, 2, 3)";

/// Reconcile Redis L1 with PG: drop any `order:{id}` HASH and SREM the id
/// from `active_orders` / `user_orders:{uid}` when PG has no open row for
/// it (missing, or closed: order rows are never deleted). Also drops `acct:{uid}:{asset}` HASHes whose `accounts`
/// row was removed in PG (extremely rare — accounts are append-only in
/// practice). Idempotent and safe to call against a live system.
///
/// Strategy:
/// 1. Pull every member of `active_orders` (the global index).
/// 2. Ask PG which of those ids still exist.
/// 3. SREM + DEL the ones that don't, plus SREM from the owner's
///    `user_orders:{uid}` (uid recovered from the HASH before DEL).
/// 4. Repeat for `user_orders:{uid}` SCAN — covers ids that were added
///    to per-user sets but missing from `active_orders` (defence in
///    depth).
pub async fn reconcile_orphans(
    pg: &PgPool,
    conn: &mut redis::aio::MultiplexedConnection,
) -> anyhow::Result<ReconcileStats> {
    let mut stats = ReconcileStats::default();

    // 1) Walk active_orders.
    let order_ids: Vec<i64> = conn.smembers(KEY_ACTIVE_ORDERS).await.unwrap_or_default();
    stats.redis_orders_scanned = order_ids.len() as u64;

    if !order_ids.is_empty() {
        // Ask PG which ids are still open. Closed rows stay in PG forever,
        // so "the row exists" no longer means "the order is live".
        let existing: Vec<(i64,)> = sqlx::query_as(OPEN_ORDER_IDS_SQL)
            .bind(&order_ids)
            .fetch_all(pg)
            .await?;
        let existing_set: std::collections::HashSet<i64> =
            existing.into_iter().map(|(id,)| id).collect();

        let orphan_ids: Vec<i64> = order_ids
            .into_iter()
            .filter(|id| !existing_set.contains(id))
            .collect();
        if !orphan_ids.is_empty() {
            // Resolve user_id per orphan so we can clean `user_orders:{uid}` too.
            let mut pipe = redis::pipe();
            for id in &orphan_ids {
                pipe.hget(key_order(*id), "user_id");
            }
            let uids: Vec<Option<String>> = pipe.query_async(conn).await.unwrap_or_default();

            let mut pipe = redis::pipe();
            for (id, uid_str) in orphan_ids.iter().zip(uids.iter()) {
                pipe.del(key_order(*id)).ignore();
                pipe.srem(KEY_ACTIVE_ORDERS, *id).ignore();
                if let Some(s) = uid_str {
                    if let Ok(uid) = s.parse::<i64>() {
                        pipe.srem(key_user_orders(uid), *id).ignore();
                    }
                }
            }
            pipe.query_async::<()>(conn).await?;
            stats.orders_removed = orphan_ids.len() as u64;
        }
    }

    // 2) Defence-in-depth: scan user_orders:* for ids missing from active_orders
    //    or PG. These are ids that for some reason landed in a per-user set
    //    without (or after losing) the global index entry.
    let mut iter: redis::AsyncIter<String> = conn.scan_match("user_orders:*").await?;
    let mut user_sets: Vec<String> = Vec::new();
    while let Some(k) = iter.next_item().await {
        user_sets.push(k);
    }
    drop(iter);
    stats.user_sets_scanned = user_sets.len() as u64;

    for set_key in &user_sets {
        let ids: Vec<i64> = conn.smembers(set_key).await.unwrap_or_default();
        if ids.is_empty() {
            continue;
        }
        let existing: Vec<(i64,)> = sqlx::query_as(OPEN_ORDER_IDS_SQL)
            .bind(&ids)
            .fetch_all(pg)
            .await?;
        let existing_set: std::collections::HashSet<i64> =
            existing.into_iter().map(|(id,)| id).collect();
        let orphans: Vec<i64> = ids
            .into_iter()
            .filter(|id| !existing_set.contains(id))
            .collect();
        if orphans.is_empty() {
            continue;
        }
        let mut pipe = redis::pipe();
        for id in &orphans {
            pipe.srem(set_key, *id).ignore();
            // Also enforce global cleanup — in case active_orders walk missed them.
            pipe.srem(KEY_ACTIVE_ORDERS, *id).ignore();
            pipe.del(key_order(*id)).ignore();
        }
        pipe.query_async::<()>(conn).await?;
        stats.orders_removed += orphans.len() as u64;
    }

    // 3) Accounts: very rare to need reaping (accounts persist forever in PG)
    //    so we only scan but skip removal unless asset is empty. Reserved as
    //    future work — for now just count what's there.
    let mut iter: redis::AsyncIter<String> = conn.scan_match("acct:*").await?;
    while let Some(_) = iter.next_item().await {
        stats.accounts_scanned += 1;
    }

    Ok(stats)
}

/// Wipe every key managed by this module — used by tests and by an explicit
/// re-hydrate (`FORCE_REHYDRATE`). Walks `active_orders` and `user_assets`
/// to find dependent keys, then issues all DELs in a single pipeline.
/// Does NOT call FLUSHALL.
pub async fn purge_all(conn: &mut redis::aio::MultiplexedConnection) -> anyhow::Result<()> {
    // Phase 1 — read all the index keys (one pipelined batch). After this
    // we know every key to delete; no more SCAN/SMEMBERS needed.
    let order_ids: Vec<i64> = conn.smembers(KEY_ACTIVE_ORDERS).await.unwrap_or_default();

    let mut scan_cursor: redis::AsyncIter<String> = conn.scan_match("user_assets:*").await?;
    let mut user_asset_keys: Vec<String> = Vec::new();
    while let Some(k) = scan_cursor.next_item().await {
        user_asset_keys.push(k);
    }
    drop(scan_cursor);

    let mut user_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for k in &user_asset_keys {
        if let Some(rest) = k.strip_prefix("user_assets:") {
            if let Ok(uid) = rest.parse::<i64>() {
                user_ids.insert(uid);
            }
        }
    }

    // Read user_id for every active order + the asset list per user — pipelined.
    let (order_user_ids, assets_per_user): (Vec<Option<i64>>, Vec<Vec<String>>) = {
        let mut pipe = redis::pipe();
        for id in &order_ids {
            pipe.hget(key_order(*id), "user_id");
        }
        let oids: Vec<Option<i64>> = if order_ids.is_empty() {
            Vec::new()
        } else {
            pipe.query_async(conn).await.unwrap_or_default()
        };

        let mut pipe = redis::pipe();
        let user_id_list: Vec<i64> = user_ids.iter().copied().collect();
        for uid in &user_id_list {
            pipe.smembers(key_user_assets(*uid));
        }
        let assets: Vec<Vec<String>> = if user_id_list.is_empty() {
            Vec::new()
        } else {
            pipe.query_async(conn).await.unwrap_or_default()
        };
        // Persist user_id order so the asset list maps back correctly.
        // We'll iterate via zip below.
        (oids, assets)
    };

    for uid in order_user_ids.into_iter().flatten() {
        user_ids.insert(uid);
    }
    let user_id_list: Vec<i64> = user_ids.iter().copied().collect();

    // Phase 2 — fire every DEL in one pipeline.
    let mut pipe = redis::pipe();
    for id in &order_ids {
        pipe.del(key_order(*id)).ignore();
    }
    pipe.del(KEY_ACTIVE_ORDERS).ignore();
    for (uid, assets) in user_id_list.iter().zip(assets_per_user.iter()) {
        for asset in assets {
            pipe.del(key_account(*uid, asset)).ignore();
        }
    }
    for uid in &user_id_list {
        pipe.del(key_user_orders(*uid)).ignore();
        pipe.del(key_user_coid(*uid)).ignore();
        pipe.del(key_user_assets(*uid)).ignore();
    }
    pipe.query_async::<()>(conn).await?;
    Ok(())
}

// ── Reader path (used by REST handlers to skip PG entirely) ─────────────────

use chrono::{DateTime, TimeZone, Utc};
use lightning_domain::user::models::DbOrder;
use std::collections::HashMap;

/// Decode a HGETALL result back into the DbOrder shape the REST layer returns.
/// Returns None when the HASH is missing or doesn't carry the required fields.
/// Does NOT invent missing fields — incomplete HASH ⇒ None ⇒ caller falls back
/// to PG (avoids silently serving truncated rows).
pub fn decode_hash(id: i64, fields: &HashMap<String, String>) -> Option<DbOrder> {
    let symbol = fields.get("symbol").filter(|s| !s.is_empty() && s.len() <= 16)?.clone();
    let p = order_payload_with_instrument(id, fields, 0)?;
    let created_at_ms = p.created_at_ms;
    let updated_at_ms: i64 = match fields.get("updated_at_ms").and_then(|s| s.parse().ok()) {
        Some(v) => v,
        None => created_at_ms,
    };
    let created_at = Utc.timestamp_millis_opt(created_at_ms).single()?;
    let updated_at = Utc.timestamp_millis_opt(updated_at_ms).single()?;
    let (price_atoms, parent_order_id) = (p.price_atoms, p.parent_order_id);
    Some(DbOrder {
        id,
        user_id: p.user_id,
        trading_account_no: i16::try_from(p.trading_account_no).ok()?,
        symbol,
        side: i16::from(p.side),
        order_type: i16::from(p.order_type),
        time_in_force: i16::from(p.time_in_force),
        flags: i16::from(p.flags),
        source: i16::from(p.source),
        price_atoms: (price_atoms != 0).then_some(price_atoms),
        quantity_atoms: p.quantity_atoms,
        filled_atoms: p.filled_atoms,
        trigger_price_atoms: None,
        trigger_direction: None,
        parent_order_id: (parent_order_id != 0).then_some(parent_order_id),
        status: i16::from(p.status),
        reason: (p.reason != 0).then_some(i16::from(p.reason)),
        client_order_id: payload_client_order_id(&p).map(str::to_owned),
        created_at,
        updated_at,
    })
}

/// The frame payload of a stored row (the hydrate path). None when a code
/// or amount does not fit the frame's field (a corrupt row).
fn order_payload_from_row(row: &DbOrder) -> Option<OrderUpsertV2Payload> {
    let code = |v: i16| u8::try_from(v).ok();
    let mut client_order_id = [0u8; 32];
    let coid = row.client_order_id.as_deref().unwrap_or("").as_bytes();
    client_order_id.get_mut(..coid.len())?.copy_from_slice(coid);
    Some(OrderUpsertV2Payload {
        id: row.id,
        user_id: row.user_id,
        // Not read: the hash takes the row's own symbol text.
        instrument_id: 0,
        trading_account_no: u16::try_from(row.trading_account_no).ok()?,
        side: code(row.side)?,
        order_type: code(row.order_type)?,
        time_in_force: code(row.time_in_force)?,
        flags: code(row.flags)?,
        source: code(row.source)?,
        status: code(row.status)?,
        reason: code(row.reason.unwrap_or(0))?,
        client_order_id_len: coid.len() as u8,
        price_atoms: row.price_atoms.unwrap_or(0),
        quantity_atoms: row.quantity_atoms,
        filled_atoms: row.filled_atoms,
        parent_order_id: row.parent_order_id.unwrap_or(0),
        client_order_id,
        created_at_ms: row.created_at.timestamp_millis(),
    })
}

/// Read a single order by id from Redis. Returns Ok(None) if missing or
/// belongs to a different user (caller passes user_id for ownership check).
pub async fn get_order(
    conn: &mut redis::aio::MultiplexedConnection,
    id: i64,
    user_id: i64,
) -> anyhow::Result<Option<DbOrder>> {
    let fields: HashMap<String, String> = conn.hgetall(key_order(id)).await?;
    if fields.is_empty() {
        return Ok(None);
    }
    let order = match decode_hash(id, &fields) {
        Some(o) => o,
        None => return Ok(None),
    };
    if order.user_id != user_id {
        return Ok(None);
    }
    Ok(Some(order))
}

/// List all live (pending / open / partially_filled) orders for a user, newest-first by
/// `created_at`. `symbol_filter` narrows to a single symbol when Some.
/// `limit` caps the result count after sorting.
///
/// Reads `user_orders:{uid}` (SET) then pipelines HGETALL per id. Skips ids
/// whose HASH is missing or fails to decode — those fall through to PG via
/// the caller's normal path.
pub async fn list_user_open_orders(
    conn: &mut redis::aio::MultiplexedConnection,
    user_id: i64,
    symbol_filter: Option<&str>,
    limit: usize,
) -> anyhow::Result<Vec<DbOrder>> {
    let ids: Vec<i64> = conn.smembers(key_user_orders(user_id)).await?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipe = redis::pipe();
    for id in &ids {
        pipe.hgetall(key_order(*id));
    }
    let hashes: Vec<HashMap<String, String>> = pipe.query_async(conn).await?;
    let mut out: Vec<DbOrder> = Vec::with_capacity(ids.len());
    for (id, h) in ids.into_iter().zip(hashes.into_iter()) {
        if h.is_empty() {
            continue;
        }
        let Some(o) = decode_hash(id, &h) else {
            continue;
        };
        let live = u8::try_from(o.status)
            .ok()
            .and_then(OrderStatus::from_code)
            .is_some_and(OrderStatus::is_live);
        if !live {
            continue;
        }
        if let Some(sym) = symbol_filter {
            if o.symbol != sym {
                continue;
            }
        }
        out.push(o);
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    if out.len() > limit {
        out.truncate(limit);
    }
    Ok(out)
}

/// Snapshot of accounts a user holds (for `/api/balances` cold-path fallback).
/// Returns Vec of (asset, balance, frozen, updated_at). `updated_at` is set
/// to "now" because Redis HASH stores no timestamp for accounts.
pub async fn list_user_accounts(
    conn: &mut redis::aio::MultiplexedConnection,
    user_id: i64,
) -> anyhow::Result<Vec<(String, f64, f64, DateTime<Utc>)>> {
    let assets: Vec<String> = conn.smembers(key_user_assets(user_id)).await?;
    if assets.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipe = redis::pipe();
    for a in &assets {
        pipe.hgetall(key_account(user_id, a));
    }
    let rows: Vec<HashMap<String, String>> = pipe.query_async(conn).await?;
    let now = Utc::now();
    let mut out: Vec<(String, f64, f64, DateTime<Utc>)> = Vec::with_capacity(assets.len());
    for (asset, h) in assets.into_iter().zip(rows.into_iter()) {
        let balance: f64 = match h.get("balance").and_then(|s| s.parse().ok()) {
            Some(v) => v,
            None => continue,
        };
        let frozen: f64 = match h.get("frozen").and_then(|s| s.parse().ok()) {
            Some(v) => v,
            None => continue,
        };
        out.push((asset, balance, frozen, now));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_helpers() {
        assert_eq!(key_order(42), "order:42");
        assert_eq!(key_user_orders(7), "user_orders:7");
        assert_eq!(key_account(7, "USDT"), "acct:7:USDT");
        assert_eq!(key_user_assets(7), "user_assets:7");
        assert_eq!(key_user_coid(7), "user_coid:7");
    }

    fn hash(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn full_hash() -> HashMap<String, String> {
        hash(&[
            ("user_id", "42"),
            ("trading_account_no", "1"),
            ("symbol", "BTC_USDT"),
            ("side", "2"),
            ("order_type", "1"),
            ("time_in_force", "4"),
            ("flags", "1"),
            ("source", "2"),
            ("price_atoms", "7300050000000"),
            ("quantity_atoms", "5000000"),
            ("filled_atoms", "1000000"),
            ("parent_order_id", "0"),
            ("status", "3"),
            ("reason", "0"),
            ("client_order_id", "abc"),
            ("created_at_ms", "1700000000000"),
            ("updated_at_ms", "1700000001000"),
        ])
    }

    #[test]
    fn decode_hash_roundtrip() {
        let o = decode_hash(7, &full_hash()).expect("decode");
        assert_eq!(
            (o.id, o.user_id, o.trading_account_no, o.symbol.as_str()),
            (7, 42, 1, "BTC_USDT")
        );
        assert_eq!(
            (o.side, o.order_type, o.time_in_force, o.flags, o.source),
            (2, 1, 4, 1, 2)
        );
        assert_eq!(
            (o.price_atoms, o.quantity_atoms, o.filled_atoms),
            (Some(7_300_050_000_000), 5_000_000, 1_000_000)
        );
        assert_eq!((o.status, o.reason, o.parent_order_id), (3, None, None));
        assert_eq!(o.client_order_id.as_deref(), Some("abc"));
        assert_eq!(o.created_at.timestamp_millis(), 1700000000000);
        assert_eq!(o.updated_at.timestamp_millis(), 1700000001000);
    }

    /// Writing a payload's fields and decoding them gives the payload back.
    #[test]
    fn order_hash_fields_roundtrip() {
        lightning_transport::wire::instruments::ensure(&lightning_transport::wire::persist_event::pack_str("BTC_USDT"));
        let p = order_payload_from_hash(7, &full_hash()).expect("payload");
        let written: HashMap<String, String> = order_hash_fields(&p, "BTC_USDT", 1_700_000_001_000)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        assert_eq!(written, full_hash());
    }

    #[test]
    fn decode_hash_missing_field_returns_none() {
        let mut h = full_hash();
        h.remove("status");
        assert!(decode_hash(7, &h).is_none(), "must NOT invent data");
        assert!(decode_hash(7, &hash(&[("user_id", "42")])).is_none());
    }

    #[test]
    fn decode_hash_empty_values_are_none() {
        let mut h = full_hash();
        h.insert("client_order_id".into(), "".into());
        h.insert("price_atoms".into(), "0".into());
        h.insert("reason".into(), "3".into());
        h.insert("parent_order_id".into(), "9".into());
        h.remove("updated_at_ms");
        let o = decode_hash(7, &h).expect("decode");
        assert!(o.client_order_id.is_none());
        assert!(o.price_atoms.is_none(), "price 0 decodes back to None");
        assert_eq!((o.reason, o.parent_order_id), (Some(3), Some(9)));
        // updated_at_ms missing → tracks created_at_ms.
        assert_eq!(o.updated_at, o.created_at);
    }

    /// A client order id the model refuses fails the decode instead of
    /// being served or backfilled.
    #[test]
    fn decode_hash_refuses_an_invalid_client_order_id() {
        let mut h = full_hash();
        h.insert("client_order_id".into(), "a b".into());
        assert!(decode_hash(7, &h).is_none());
        assert!(order_payload_from_hash(7, &h).is_none());
    }
}
