use super::*;

/// In-memory account cache: user_id → { asset → fixed-point balance }.
/// Updated after every DB write so GET /api/balances never hits the DB.
pub type AccountCache = Arc<DashMap<i64, HashMap<String, AccountBalance>>>;

/// Shared Redis L1 connection. MultiplexedConnection is cheap-to-clone and
/// safe under concurrent use, so each request handler clones its own copy
/// before issuing commands. `None` means Redis is not available (e.g.
/// standalone in-process mode, or REDIS_URL unreachable at startup) →
/// readers fall back to PG.
pub type RedisConn = redis::aio::MultiplexedConnection;

/// Market data fanout via per-conn independent mpsc channels.
///
/// Why not tokio::sync::broadcast? Internally lock-based — at 40K
/// subscribers the lock contention on `recv()` dominates and pushes
/// p50 latency from ms into seconds. With per-conn mpsc::Sender<Arc<str>>,
/// each broadcast is N atomic Arc clones + N lock-free try_send (~50 ns
/// each), no shared lock. 40K × 30 broadcasts/s ≈ 60 ms/s CPU — fine.
///
/// Subscribers register LAZILY — only when the client sends a
/// `ClientMsg::Subscribe`. Connections that never subscribe (load tests,
/// trading-only bots) impose zero broadcast overhead.
/// Market data fanout: one channel per read actor (8) instead of one per
/// connection (100K). `send_bytes` costs 8 try_sends regardless of connection
/// count; each read actor distributes to its slice of connections internally.
pub struct MarketFanout {
    /// One sender per read actor. Capacity = 128 messages per actor.
    actor_txs: Vec<mpsc::Sender<Arc<[u8]>>>,
    /// Count of connections that have subscribed to market data. Used as an
    /// early-exit guard in the broadcaster to skip encoding when nobody listens.
    sub_count: AtomicUsize,
}

impl MarketFanout {
    pub fn new_with_actors(actor_txs: Vec<mpsc::Sender<Arc<[u8]>>>) -> Self {
        Self {
            actor_txs,
            sub_count: AtomicUsize::new(0),
        }
    }
    /// Called when a connection subscribes to market data.
    pub fn increment_subscriber(&self) {
        self.sub_count.fetch_add(1, Ordering::Relaxed);
    }
    /// Called when a subscribed connection unsubscribes or closes.
    pub fn decrement_subscriber(&self) {
        self.sub_count.fetch_sub(1, Ordering::Relaxed);
    }
    pub fn subscriber_count(&self) -> usize {
        self.sub_count.load(Ordering::Relaxed)
    }
    /// Fan a pre-encoded binary frame out to all read actors.
    /// Each actor distributes to its subscribed connections.
    pub fn send_bytes(&self, msg: Arc<[u8]>) {
        for tx in &self.actor_txs {
            let _ = tx.try_send(msg.clone());
        }
    }
    /// Convenience: take ownership of a Vec<u8> and dispatch.
    pub fn send_owned(&self, msg: Vec<u8>) {
        self.send_bytes(Arc::from(msg));
    }
}

/// Per-user personal-channel registry indexed by `user_id` directly.
///
/// Replaces `DashMap<i64, mpsc::Sender<String>>`. At 400K users the DashMap
/// shard lock dominated the recv-spin's OrderUpdate dispatch (DashMap.get
/// takes a shard read lock ≈ 100-500 ns under contention). This is a
/// fixed-size slab of lock-free `ArcSwapOption` cells; load is ~10-20 ns,
/// register/unregister is a single atomic swap.
///
/// Memory: 1 048 576 cells × 16 B ≈ 16 MB upfront. Cheap relative to the
/// gain.
pub struct UserTxRegistry {
    slots: Box<[arc_swap::ArcSwapOption<lightning_transport::gateway_link::ws_reply::WsReplySender>]>,
}

pub(super) const USER_TX_CAPACITY: usize = 1 << 20; // 1 048 576

impl UserTxRegistry {
    pub fn new() -> Self {
        let mut v = Vec::with_capacity(USER_TX_CAPACITY);
        for _ in 0..USER_TX_CAPACITY {
            v.push(arc_swap::ArcSwapOption::const_empty());
        }
        Self {
            slots: v.into_boxed_slice(),
        }
    }

    #[inline]
    fn idx(&self, user_id: i64) -> Option<usize> {
        let u = user_id as usize;
        if user_id > 0 && u < self.slots.len() {
            Some(u)
        } else {
            None
        }
    }

    pub fn register(&self, user_id: i64, sender: mpsc::Sender<(Vec<u8>, u64)>) {
        self.register_sender(user_id, lightning_transport::gateway_link::ws_reply::WsReplySender::Tokio(sender));
    }

    pub fn register_sender(&self, user_id: i64, sender: lightning_transport::gateway_link::ws_reply::WsReplySender) {
        if let Some(idx) = self.idx(user_id) {
            self.slots[idx].store(Some(Arc::new(sender)));
        }
    }

    pub fn unregister(&self, user_id: i64) {
        if let Some(idx) = self.idx(user_id) {
            self.slots[idx].store(None);
        }
    }

    /// Returns a sender ready for `try_send`. The Arc clone
    /// makes the call safe against concurrent unregister mid-send.
    #[inline]
    pub fn get(&self, user_id: i64) -> Option<Arc<lightning_transport::gateway_link::ws_reply::WsReplySender>> {
        let idx = self.idx(user_id)?;
        self.slots[idx].load_full()
    }
}

impl Default for UserTxRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared queue for PersistEvent frames. A dedicated sync thread owns the
/// Aeron publisher so REST/WS hot paths never spin on Aeron backpressure.
/// `None` in standalone mode (no Aeron).
pub type PersistPubHandle =
    std::sync::Arc<crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>>;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<PgPool>,
    /// Per-symbol matching engines keyed by symbol (e.g. "BTC_USDT").
    /// None in Aeron-connected desk_server mode.
    pub engines: Option<Arc<DashMap<String, Arc<Mutex<MatchingEngine>>>>>,
    /// Market data fanout. Subscribers register on `ClientMsg::Subscribe`
    /// (lazy — connections that never subscribe pay zero broadcast cost).
    /// Replaces tokio::sync::broadcast which lock-contended at 40K+ subs.
    pub market_fanout: Arc<MarketFanout>,
    /// Whether this process accepts public market-data subscriptions.
    /// desk-server defaults this off; market-data-gateway owns live public data.
    pub public_market_data_enabled: bool,
    /// Private order-update stream for this desk/counter. New orders and
    /// cancels carry this id so matching publishes replies only to this desk.
    pub response_stream_id: i32,
    /// Logical desk/counter id for account ownership. A desk may only mutate
    /// private user state for users whose owner shard maps to this id.
    pub desk_id: u16,
    /// Per-user personal update channel (order fills, balance changes).
    /// Lock-free slab indexed by user_id. See UserTxRegistry for why we
    /// replaced `DashMap<i64, _>` (broke down at 400K subscribers).
    pub user_tx: Arc<UserTxRegistry>,
    /// Monotonically increasing order ID counter (desk_server Aeron mode uses this directly).
    pub next_order_id: Arc<AtomicU64>,
    /// Bounded lock-free MPMC ring for WS handler → aeron-send spin.
    /// `crossbeam::queue::ArrayQueue` because the workload is N async
    /// producers (tokio worker threads) into 1 sync consumer (send-spin);
    /// rtrb is SPSC-only so doesn't fit, and tokio mpsc adds ~25–40 ns
    /// per push vs crossbeam's 5–10 ns. Bounded so a runaway pressure
    /// stream cannot OOM the process — when push returns Err(value),
    /// the WS handler must reject the client with "system busy".
    pub aeron_cmd_tx: Option<std::sync::Arc<crossbeam_queue::ArrayQueue<AeronCmd>>>,
    /// Wrong-owner WS order/cancel forwarding queue. Drained by the Aeron
    /// send-spin thread and published to the owning counter desk.
    pub counter_forward_tx: Option<
        std::sync::Arc<
            crossbeam_queue::ArrayQueue<lightning_transport::aeron::counter_forward::CounterForwardMsg>,
        >,
    >,
    /// Priority ring for system-generated liquidation orders.
    /// The spin thread drains this BEFORE aeron_cmd_tx so forced-liquidation
    /// orders are always submitted to the matching engine ahead of normal flow.
    pub liq_cmd_tx: Option<std::sync::Arc<crossbeam_queue::ArrayQueue<AeronCmd>>>,
    /// Pending order metadata stored by WS fast path until Aeron event loop handles DB+freeze.
    pub pending_meta: Arc<DashMap<u64, OrderMeta>>,
    /// Pending REST order responses: order_id → oneshot sender (desk_server mode only).
    pub pending_orders: Arc<DashMap<u64, oneshot::Sender<OrderUpdateMsg>>>,
    /// Last known depth per symbol stored as SBE DEPTH_MSG bytes. REST endpoints
    /// decode on demand; WS subscribers get the Arc<[u8]> directly.
    pub last_depth: Arc<DashMap<String, Arc<[u8]>>>,
    /// Last ticker per symbol as SBE TICKER_MSG bytes. REST decodes on demand.
    pub last_ticker: Arc<DashMap<String, Arc<[u8]>>>,
    /// Last trade price per symbol — updated on every `SettleTrade`. Drives the
    /// `last` field of broadcast tickers (which used to use best bid, causing
    /// the order-book center price to lag the recent-trades feed).
    pub last_trade_price: Arc<DashMap<String, f64>>,
    /// Latency tracer checkpoints (desk-server side). None in standalone mode.
    pub tracer: Option<Arc<ExchangeTracer>>,
    /// In-memory account balances: read path never touches DB after initial load.
    pub account_cache: AccountCache,
    /// Symbols with live matching engines. Used to reject orders for unknown symbols
    /// before sending order_submitted, preventing phantom orders in clients.
    /// Empty set = all symbols allowed (standalone mode with local engines).
    pub valid_symbols: Arc<HashSet<String>>,
    /// Redis L1 read connection. None ⇒ no Redis at startup, REST falls back to PG.
    pub redis: Option<RedisConn>,
    /// Per-user order-entry rate limiter, shared across WS connections and
    /// REST handlers (see SharedRateLimiter). Disabled unless WS_RL_* env
    /// vars are set.
    pub rate_limiter: std::sync::Arc<crate::entry::rate_limit::SharedRateLimiter>,
    /// PersistEvent publisher (Aeron IPC stream consumed by redis-writer).
    /// None ⇒ standalone mode without Aeron — REST POST will not publish.
    pub persist_pub: Option<PersistPubHandle>,
    /// Funding view for /api/funding (S3.6): symbol → (next_settlement_ms,
    /// last_rate_e9, running premium-TWAP estimate e9). Written by the
    /// desk's funding task, read-only here.
    pub funding_view: Arc<DashMap<String, (i64, i64, i64)>>,
    /// Runtime exchange controls (T2 ops console): halt/fees per symbol,
    /// mutated by admin endpoints without a restart.
    pub exchange_config: Arc<crate::exchange_config::ExchangeConfig>,
    /// Per-symbol trigger books (S5). REST inserts/cancels; the desk's
    /// trigger task pops due entries on mark moves. parking_lot::Mutex —
    /// held for O(log n) operations only.
    pub trigger_books:
        Arc<DashMap<String, parking_lot::Mutex<crate::risk::trigger::TriggerBook>>>,
    /// Write actor pool: N tokio tasks each driving M connections via
    /// FuturesUnordered. Handler tasks call write_pool.register() to hand
    /// off their WebSocket write half; all outgoing frames then go through
    /// the pool, keeping handler select! loops read-only.
    pub write_pool: Arc<crate::conn::write_actor::WriteActorPool>,
    /// Read actor pool: N tokio tasks each driving M connection read loops via
    /// FuturesUnordered. On accept, the ws_handler routes the read half here
    /// instead of spawning a dedicated per-connection handler task. Reduces
    /// sleeping task count from 10K to N, shrinking the tokio scheduler
    /// ready-queue on every market-data or order-update wakeup.
    pub read_pool: Arc<crate::conn::read_actor::ReadActorPool>,
    /// Margin risk engine: per-account margin state, order reservation.
    pub risk_engine: Arc<lightning_domain::risk::RiskEngine>,
    /// Parsed leverage tiers shared by every order-entry path.
    pub risk_tiers: Arc<Vec<(i64, u8)>>,
    /// Wallet <-> trading-account transfers.
    pub transfers: Arc<crate::transfer::TransferService>,
}

// ─── Auth ─────────────────────────────────────────────────────────────────────

/// Warm account_cache for `user_id` from PG. Called on register/login so
/// subsequent order placement on the hot path never hits a cache miss
/// (which would otherwise produce "Insufficient balance" errors even when
/// the user has plenty in PG — the hot path doesn't fall back to PG).
pub(crate) async fn warm_account_cache_for(s: &AppState, user_id: i64) {
    let rows: Vec<(String, i64, i64)> =
        sqlx::query_as("SELECT asset, balance_atoms, frozen_atoms FROM accounts WHERE user_id=$1")
            .bind(user_id)
            .fetch_all(s.db.as_ref())
            .await
            .unwrap_or_default();
    // S5 fix: users who registered AFTER desk startup had no risk
    // account, so every margin-gated path — trigger firing first among
    // them — rejected with "Account not found". Create it here, where both
    // register and login already warm the cache. It starts at zero: money
    // reaches it only by transfer from the wallet.
    s.risk_engine.ensure_account(user_id);
    if rows.is_empty() {
        return;
    }
    let mut entry = s.account_cache.entry(user_id).or_insert_with(HashMap::new);
    for (asset, bal, frz) in rows {
        entry.insert(asset, AccountBalance::from_atoms(bal, frz));
    }
}

/// Load a user's balances from PG and create their trading account (at
/// zero) unless they are already in memory. Unlike `warm_account_cache_for`
/// it never replaces a balance that is already cached, so it is safe on
/// paths that can run while the user has orders freezing funds (a second
/// connection logging in).
pub(crate) async fn load_account_if_absent(s: &AppState, user_id: i64) {
    if s.account_cache.contains_key(&user_id) && s.risk_engine.accounts.contains_key(&user_id) {
        return;
    }
    let rows: Vec<(String, i64, i64)> =
        sqlx::query_as("SELECT asset, balance_atoms, frozen_atoms FROM accounts WHERE user_id=$1")
            .bind(user_id)
            .fetch_all(s.db.as_ref())
            .await
            .unwrap_or_default();
    s.risk_engine.ensure_account(user_id);
    if rows.is_empty() {
        return;
    }
    fill_absent_balances(&s.account_cache, user_id, rows);
}

/// Insert the given (asset, balance, frozen) rows for a user, keeping any
/// asset that is already cached.
pub(crate) fn fill_absent_balances(
    cache: &AccountCache,
    user_id: i64,
    rows: Vec<(String, i64, i64)>,
) {
    let mut entry = cache.entry(user_id).or_default();
    for (asset, bal, frz) in rows {
        entry
            .entry(asset)
            .or_insert_with(|| AccountBalance::from_atoms(bal, frz));
    }
}

// ─── Accounts ─────────────────────────────────────────────────────────────────

pub(super) fn cache_set_snapshot(cache: &AccountCache, user_id: i64, asset: &str, snapshot: AccountBalance) {
    cache
        .entry(user_id)
        .or_insert_with(HashMap::new)
        .insert(asset.to_string(), snapshot);
}

/// In-memory state for order-entry unit tests: owns `user_id`, has an
/// engine command queue and a persist queue, and never touches PostgreSQL
/// (the pool is lazy and points nowhere). Needs a tokio runtime.
#[cfg(test)]
pub(crate) fn test_state(user_id: i64) -> AppState {
    let read_pool = Arc::new(crate::conn::read_actor::ReadActorPool::new());
    AppState {
        db: Arc::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused@127.0.0.1:1/unused")
                .expect("lazy pool"),
        ),
        engines: None,
        market_fanout: Arc::new(MarketFanout::new_with_actors(Vec::new())),
        public_market_data_enabled: false,
        response_stream_id: 0,
        desk_id: lightning_domain::counter_shard::owner_shard_for_user_id(user_id),
        user_tx: Arc::new(UserTxRegistry::new()),
        next_order_id: Arc::new(AtomicU64::new(1)),
        aeron_cmd_tx: Some(Arc::new(crossbeam_queue::ArrayQueue::new(16))),
        counter_forward_tx: None,
        liq_cmd_tx: None,
        pending_meta: Arc::new(DashMap::new()),
        pending_orders: Arc::new(DashMap::new()),
        last_depth: Arc::new(DashMap::new()),
        last_ticker: Arc::new(DashMap::new()),
        last_trade_price: Arc::new(DashMap::new()),
        tracer: None,
        account_cache: AccountCache::default(),
        valid_symbols: Arc::new(HashSet::new()),
        redis: None,
        rate_limiter: Arc::new(crate::entry::rate_limit::SharedRateLimiter::new(None, None)),
        persist_pub: Some(Arc::new(crossbeam_queue::ArrayQueue::new(64))),
        funding_view: Arc::new(DashMap::new()),
        exchange_config: crate::exchange_config::ExchangeConfig::new(),
        trigger_books: Arc::new(DashMap::new()),
        write_pool: Arc::new(crate::conn::write_actor::WriteActorPool::new()),
        read_pool,
        risk_engine: lightning_domain::risk::RiskEngine::new(),
        risk_tiers: Arc::new(Vec::new()),
        transfers: Arc::new(crate::transfer::TransferService::new(
            crate::gateway_link::new_user_locks(),
        )),
    }
}

#[cfg(test)]
mod load_account_tests {
    use super::*;

    #[test]
    fn fill_absent_balances_keeps_what_is_cached() {
        let cache: AccountCache = Arc::new(DashMap::new());
        fill_absent_balances(&cache, 7, vec![("USDT".into(), 1_000, 0)]);
        assert!(cache.get_mut(&7).unwrap().get_mut("USDT").unwrap().try_freeze_atoms(400));

        // A slower loader that read PG before the freeze must not undo it.
        fill_absent_balances(&cache, 7, vec![("USDT".into(), 1_000, 0), ("BTC".into(), 5, 0)]);
        let user = cache.get(&7).unwrap();
        assert_eq!(user["USDT"].available_atoms(), 600);
        assert_eq!(user["BTC"].available_atoms(), 5);
    }

    const ONE_USDT: i64 = 100_000_000;

    async fn try_pg() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    /// A fresh user (optionally with a USDT wallet row) and an in-memory
    /// state whose pool points at PostgreSQL.
    async fn pg_user(pg: &PgPool, wallet_usdt: Option<i64>) -> (AppState, i64) {
        // The clock is only µs-precise here and tests run in parallel.
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("oms_load_{nanos}_{seq}@lightning.test"))
        .fetch_one(pg)
        .await
        .unwrap();
        if let Some(usdt) = wallet_usdt {
            sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', $2, 0)")
                .bind(user)
                .bind(usdt * ONE_USDT)
                .execute(pg)
                .await
                .unwrap();
        }
        let mut state = test_state(user);
        state.db = Arc::new(pg.clone());
        (state, user)
    }

    fn trading_equity(state: &AppState, user: i64) -> Option<i64> {
        state.risk_engine.account_snapshot(user).map(|s| s.equity)
    }

    #[tokio::test]
    async fn a_funded_wallet_loads_with_an_empty_trading_account() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(10_000)).await;
        load_account_if_absent(&state, user).await;
        assert_eq!(trading_equity(&state, user), Some(0));

        let (state, user) = pg_user(&pg, Some(10_000)).await;
        warm_account_cache_for(&state, user).await;
        assert_eq!(trading_equity(&state, user), Some(0));
    }

    #[tokio::test]
    async fn a_user_without_a_wallet_row_gets_a_trading_account() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, None).await;
        load_account_if_absent(&state, user).await;
        assert_eq!(trading_equity(&state, user), Some(0));

        let (state, user) = pg_user(&pg, None).await;
        warm_account_cache_for(&state, user).await;
        assert_eq!(trading_equity(&state, user), Some(0));
    }

    #[tokio::test]
    async fn loading_again_keeps_a_transferred_balance() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(10_000)).await;
        load_account_if_absent(&state, user).await;
        state.risk_engine.transfer_in(user, 500 * ONE_USDT, |_| {}).unwrap();

        load_account_if_absent(&state, user).await;
        warm_account_cache_for(&state, user).await;
        assert_eq!(trading_equity(&state, user), Some(500 * ONE_USDT));
    }

    #[tokio::test]
    async fn a_deposit_leaves_the_trading_account_unchanged() {
        use lightning_transport::gateway_link::oms_rpc::{with_principal, Principal};
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(0)).await;
        load_account_if_absent(&state, user).await;
        state.risk_engine.transfer_in(user, 100 * ONE_USDT, |_| {}).unwrap();
        let before = state.risk_engine.account_snapshot(user).unwrap();

        let req: DepositCreditRequest = serde_json::from_value(json!({
            "chain": "test", "tx_hash": format!("load-{user}"), "user_id": user,
            "asset": "USDT", "amount_atoms": 1_000 * ONE_USDT,
        }))
        .unwrap();
        let response = with_principal(
            Principal::DepositWatcher,
            handle_deposit_credit(State(state.clone()), HeaderMap::new(), Json(req)),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let wallet: i64 = sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert_eq!(wallet, 1_000 * ONE_USDT, "the deposit credits the wallet");
        let after = state.risk_engine.account_snapshot(user).unwrap();
        assert_eq!((after.equity, after.cash), (before.equity, before.cash));
        assert_eq!(after.equity, 100 * ONE_USDT);
    }

    /// Registration grants USDT to the wallet and nothing else.
    #[tokio::test]
    async fn registration_grants_only_usdt() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let req: RegisterRequest = serde_json::from_value(json!({
            "email": format!("oms_register_{nanos}@lightning.test"),
            "password": "registration-test",
        }))
        .unwrap();
        let state = AppState { db: Arc::new(pg.clone()), ..crate::entry::rest::test_state(0) };
        let response = handle_register(State(state), HeaderMap::new(), Json(req)).await.into_response();

        assert_eq!(response.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let user = serde_json::from_slice::<Value>(&body).unwrap()["user"]["id"].as_i64().unwrap();
        let wallet: Vec<(String, i64)> = sqlx::query_as(
            "SELECT asset, balance_atoms FROM accounts WHERE user_id = $1 ORDER BY asset",
        )
        .bind(user)
        .fetch_all(&pg)
        .await
        .unwrap();
        assert_eq!(wallet, vec![("USDT".to_string(), 10_000 * ONE_USDT)]);
    }

    async fn wallet_rows(pg: &PgPool, user: i64) -> Vec<(String, i64)> {
        sqlx::query_as("SELECT asset, balance_atoms FROM accounts WHERE user_id = $1 ORDER BY asset")
            .bind(user)
            .fetch_all(pg)
            .await
            .unwrap()
    }

    /// Test and robot funds are USDT in the wallet, nothing else.
    #[tokio::test]
    async fn test_and_robot_funds_grant_only_usdt() {
        use lightning_transport::gateway_link::oms_rpc::{with_principal, Principal};
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let claims = |sub, email: &str| user_service::Claims { sub, email: email.into(), exp: usize::MAX };

        let (state, user) = pg_user(&pg, None).await;
        let response = with_principal(
            Principal::User(claims(user, "")),
            handle_test_funds(State(state), HeaderMap::new()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(wallet_rows(&pg, user).await, vec![("USDT".to_string(), 10_000 * ONE_USDT)]);

        let (state, robot) = pg_user(&pg, None).await;
        let response = with_principal(
            Principal::User(claims(robot, "robot@lightningx.exchange")),
            handle_robot_funds(State(state), HeaderMap::new()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(wallet_rows(&pg, robot).await, vec![("USDT".to_string(), 10_000_000 * ONE_USDT)]);
    }

    // ── The wallet is PostgreSQL-only ────────────────────────────────────

    use lightning_storage::pg::pg_store::PgWriteBatch;
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
    use lightning_transport::gateway_link::oms_rpc::{with_principal, Principal};

    fn user_principal(user: i64) -> Principal {
        Principal::User(user_service::Claims { sub: user, email: String::new(), exp: usize::MAX })
    }

    async fn deposit(state: &AppState, user: i64, tx_hash: &str, usdt: i64) {
        let req: DepositCreditRequest = serde_json::from_value(json!({
            "chain": "test", "tx_hash": format!("{tx_hash}-{user}"), "user_id": user,
            "asset": "USDT", "amount_atoms": usdt * ONE_USDT,
        }))
        .unwrap();
        let response = with_principal(
            Principal::DepositWatcher,
            handle_deposit_credit(State(state.clone()), HeaderMap::new(), Json(req)),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
    }

    async fn request_withdrawal(state: &AppState, user: i64, usdt: i64) -> axum::response::Response {
        let req: WithdrawalRequest = serde_json::from_value(json!({
            "asset": "USDT", "chain": "test", "to_address": "addr", "amount_atoms": usdt * ONE_USDT,
        }))
        .unwrap();
        with_principal(
            user_principal(user),
            handle_request_withdrawal(State(state.clone()), HeaderMap::new(), Json(req)),
        )
        .await
        .into_response()
    }

    async fn set_withdrawal_status(state: &AppState, id: i64, status: &str) {
        let req: WithdrawalStatusRequest =
            serde_json::from_value(json!({"status": status, "tx_hash": "0xabc"})).unwrap();
        let response = with_principal(
            Principal::DepositWatcher,
            handle_withdrawal_status(
                State(state.clone()),
                HeaderMap::new(),
                axum::extract::Path(id),
                Json(req),
            ),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK, "withdrawal {id} -> {status}");
    }

    async fn body_json(response: axum::response::Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    /// What the persistence writer does with the frames the OMS queued:
    /// it applies them to PostgreSQL later, after other writes landed.
    async fn apply_queued_frames(state: &AppState, pg: &PgPool) {
        let queue = state.persist_pub.as_ref().unwrap();
        let mut batch = PgWriteBatch::new();
        while let Some(frame) = queue.pop() {
            assert!(batch.push(&frame));
        }
        batch.flush(pg).await.unwrap();
    }

    async fn wallet_atoms(pg: &PgPool, user: i64) -> (i64, i64) {
        sqlx::query_as("SELECT balance_atoms, frozen_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'")
            .bind(user)
            .fetch_one(pg)
            .await
            .unwrap()
    }

    /// A deposit must not resurrect money a transfer moved out of the
    /// wallet, however late the persistence writer catches up.
    #[tokio::test]
    async fn a_deposit_keeps_an_earlier_transfer_debit() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, None).await;
        load_account_if_absent(&state, user).await;

        deposit(&state, user, "first", 1_000).await;
        let begin = TransferRepository::new(&pg)
            .begin_to_trading(user, 400 * ONE_USDT, &format!("to-trading-{user}"))
            .await
            .unwrap();
        assert!(matches!(begin, Begin::Created(ref row) if row.reject_reason.is_none()));
        apply_queued_frames(&state, &pg).await;
        deposit(&state, user, "second", 1_000).await;
        apply_queued_frames(&state, &pg).await;

        assert_eq!(wallet_atoms(&pg, user).await, (1_600 * ONE_USDT, 0));
        println!("deposit-after-transfer: done");
    }

    /// A withdrawal request and a transfer to trading racing on the same
    /// wallet can never take more than its balance together.
    #[tokio::test]
    async fn a_withdrawal_and_a_transfer_never_overdraw_the_wallet() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        for round in 0..10 {
            let (state, user) = pg_user(&pg, Some(1_000)).await;
            let repo = TransferRepository::new(&pg);
            let client_id = format!("race-{user}-{round}");
            let (withdrawal, transfer) = tokio::join!(
                request_withdrawal(&state, user, 700),
                repo.begin_to_trading(user, 700 * ONE_USDT, &client_id),
            );
            apply_queued_frames(&state, &pg).await;

            let withdrew = withdrawal.status() == StatusCode::OK;
            let transferred = matches!(transfer.unwrap(), Begin::Created(row) if row.reject_reason.is_none());
            assert!(withdrew != transferred, "exactly one of the two fits (round {round})");
            let (balance, frozen) = wallet_atoms(&pg, user).await;
            let expected = if withdrew { (1_000 * ONE_USDT, 701 * ONE_USDT) } else { (300 * ONE_USDT, 0) };
            assert_eq!((balance, frozen), expected, "round {round}");
        }
        println!("withdrawal-transfer race: done");
    }

    /// Topping up the robot keeps its withdrawal holds.
    #[tokio::test]
    async fn robot_funds_keep_withdrawal_holds() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, robot) = pg_user(&pg, Some(1_000)).await;
        assert_eq!(request_withdrawal(&state, robot, 100).await.status(), StatusCode::OK);

        let claims = user_service::Claims { sub: robot, email: "robot@lightningx.exchange".into(), exp: usize::MAX };
        let response = with_principal(Principal::User(claims), handle_robot_funds(State(state), HeaderMap::new()))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(wallet_atoms(&pg, robot).await, (10_000_000 * ONE_USDT, 101 * ONE_USDT));
    }

    /// `/api/accounts` reads PostgreSQL, so a transfer shows at once.
    #[tokio::test]
    async fn accounts_show_a_transfer_at_once() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(1_000)).await;
        load_account_if_absent(&state, user).await;
        let get = || with_principal(user_principal(user), handle_accounts(State(state.clone()), HeaderMap::new()));
        let before = body_json(get().await.into_response()).await;
        assert_eq!(before, json!([balance_json("USDT", AccountBalance::from_atoms(1_000 * ONE_USDT, 0))]));

        TransferRepository::new(&pg)
            .begin_to_trading(user, 250 * ONE_USDT, &format!("show-{user}"))
            .await
            .unwrap();

        let after = body_json(get().await.into_response()).await;
        assert_eq!(after, json!([balance_json("USDT", AccountBalance::from_atoms(750 * ONE_USDT, 0))]));
        println!("accounts-after-transfer: done");
    }

    /// Deposits and every withdrawal step change the wallet in SQL only:
    /// nothing publishes an absolute wallet balance.
    #[tokio::test]
    async fn deposits_and_withdrawals_publish_no_wallet_balance() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, None).await;
        load_account_if_absent(&state, user).await;
        let queue = state.persist_pub.clone().unwrap();
        let assert_no_wallet_frame = |step: &str| {
            let frames: Vec<_> = std::iter::from_fn(|| queue.pop()).collect();
            assert!(frames.iter().all(|f| f.as_account_set().is_none()), "{step} published a wallet balance");
        };

        deposit(&state, user, "publish", 1_000).await;
        assert_no_wallet_frame("deposit");

        let confirmed = body_json(request_withdrawal(&state, user, 100).await).await["id"].as_i64().unwrap();
        assert_no_wallet_frame("withdrawal request");
        set_withdrawal_status(&state, confirmed, "approved").await;
        set_withdrawal_status(&state, confirmed, "confirmed").await;
        assert_no_wallet_frame("withdrawal confirm");

        let failed = body_json(request_withdrawal(&state, user, 100).await).await["id"].as_i64().unwrap();
        assert_no_wallet_frame("withdrawal request");
        set_withdrawal_status(&state, failed, "failed").await;
        assert_no_wallet_frame("withdrawal fail");

        // 1000 − (100 + 1 fee) confirmed; the failed one is released.
        assert_eq!(wallet_atoms(&pg, user).await, (899 * ONE_USDT, 0));
        println!("no-wallet-frames: done");
    }
}
