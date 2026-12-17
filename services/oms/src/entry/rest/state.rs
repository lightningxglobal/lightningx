use super::*;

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
    pub(crate) wallet_locks:
        dashmap::DashMap<i64, Arc<tokio::sync::Mutex<Option<(String, i64, i64)>>>>,
    wallet_children: dashmap::DashMap<i64,Vec<i64>>,
    pub(crate) wallet_pending: dashmap::DashMap<i64, i64>,
    pub(crate) resync: crossbeam_queue::SegQueue<i64>,
    channels: Box<[std::sync::atomic::AtomicU8]>,
    sparse: dashmap::DashMap<
        i64,
        (
            Arc<lightning_transport::gateway_link::ws_reply::WsReplySender>,
            u8,
        ),
    >,
    slots:
        Box<[arc_swap::ArcSwapOption<lightning_transport::gateway_link::ws_reply::WsReplySender>]>,
}

#[cfg(not(test))]
pub(super) const USER_TX_CAPACITY: usize = 1 << 20; // 1 048 576
/// Unit tests build a registry per test; a million cells cost about a
/// second each to build and drop in a debug build, and many seconds when
/// tests run in parallel. Test user ids stay far below this.
#[cfg(test)]
pub(super) const USER_TX_CAPACITY: usize = 1 << 16;

impl UserTxRegistry {
    pub fn new() -> Self {
        let mut v = Vec::with_capacity(USER_TX_CAPACITY);
        for _ in 0..USER_TX_CAPACITY {
            v.push(arc_swap::ArcSwapOption::const_empty());
        }
        Self {
            slots: v.into_boxed_slice(),
            wallet_locks: Default::default(),
            wallet_children: Default::default(),
            wallet_pending: Default::default(),
            resync: Default::default(),
            channels: (0..USER_TX_CAPACITY)
                .map(|_| std::sync::atomic::AtomicU8::new(0))
                .collect(),
            sparse: Default::default(),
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
        self.register_sender(
            user_id,
            lightning_transport::gateway_link::ws_reply::WsReplySender::Tokio(sender),
        );
    }

    pub fn register_sender(
        &self,
        user_id: i64,
        sender: lightning_transport::gateway_link::ws_reply::WsReplySender,
    ) {
        if let Some(idx) = self.idx(user_id) {
            self.slots[idx].store(Some(Arc::new(sender)));
        } else if user_id > 0 {
            self.sparse
                .entry(user_id)
                .or_insert_with(|| (Arc::new(sender), 0));
        }
    }

    pub(crate) fn set_channels(&self, user: i64, mask: u8) {
        if mask & lightning_transport::gateway_link::oms_link::BALANCES == 0 {
            self.wallet_locks.remove(&user);
        }
        if let Some(idx) = self.idx(user) {
            self.channels[idx].store(mask, Ordering::Release);
        } else if let Some(mut entry) = self.sparse.get_mut(&user) {
            entry.1 = mask;
        }
        let owner=lightning_domain::counter_shard::account_owner(user);
        if owner!=user {
            if mask & lightning_transport::gateway_link::oms_link::BALANCES !=0 {
                let mut ids=self.wallet_children.entry(owner).or_default();
                if !ids.contains(&user) { ids.push(user); }
            } else {
                self.wallet_children.remove_if_mut(&owner,|_,ids|{ids.retain(|id|*id!=user);ids.is_empty()});
            }
        }
    }

    pub(crate) fn wallet_listeners(&self, user:i64)->Vec<i64>{
        let owner=lightning_domain::counter_shard::account_owner(user);
        let mut ids=self.wallet_children.get(&owner).map(|ids|ids.clone()).unwrap_or_default();
        if self.channels(owner)&lightning_transport::gateway_link::oms_link::BALANCES!=0 {ids.push(owner)}
        ids
    }

    pub(crate) fn channels(&self, user: i64) -> u8 {
        if let Some(idx) = self.idx(user) {
            self.channels[idx].load(Ordering::Acquire)
        } else {
            self.sparse.get(&user).map_or(0, |entry| entry.1)
        }
    }

    pub fn unregister(&self, user_id: i64) {
        self.set_channels(user_id,0);
        if let Some(idx) = self.idx(user_id) {
            self.channels[idx].store(0, Ordering::Release);
            self.slots[idx].store(None);
        } else {
            self.sparse.remove(&user_id);
        }
    }

    /// Returns a sender ready for `try_send`. The Arc clone
    /// makes the call safe against concurrent unregister mid-send.
    #[inline]
    pub fn get(
        &self,
        user_id: i64,
    ) -> Option<Arc<lightning_transport::gateway_link::ws_reply::WsReplySender>> {
        let Some(idx) = self.idx(user_id) else {
            return self.sparse.get(&user_id).map(|e| e.0.clone());
        };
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
pub type PersistPubHandle = std::sync::Arc<
    crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>,
>;

impl AppState {
    pub(crate) fn cancel_routes(&self, user: i64, symbol: Option<&str>)
        -> smallvec::SmallVec<[lightning_transport::RoutedCancel; 64]> {
        if symbol.is_some_and(|s| s.is_empty() || s.len() > 16 || s.as_bytes().contains(&0)) {
            return smallvec::SmallVec::new();
        }
        // The sender registers live before the return thread removes pending.
        let mut ids = self.pending_meta.ids(user);
        ids.extend(self.live_orders.ids(user));
        ids.sort_unstable();
        ids.dedup();
        let instrument = symbol.map(|s| lightning_transport::wire::instruments::id_of(&lightning_transport::pack_str16(s)));
        ids.into_iter().filter_map(|id| self.cancel_route(user, id as i64))
            .filter(|req| instrument.is_none_or(|id| id == req.instrument_id)).collect()
    }

    pub(crate) fn cancel_route(&self, user: i64, order: i64) -> Option<lightning_transport::RoutedCancel> {
        let id = u64::try_from(order).ok().filter(|id| *id != 0)?;
        let pending = self.pending_meta.get(&id).map(|m| (m.user_id, m.symbol));
        let symbol = if let Some(meta) = self.live_orders.get(&id) {
            if meta.user_id != user || meta.filled >= meta.quantity { return None; }
            meta.symbol
        } else {
            let (owner, symbol) = pending?;
            if owner != user { return None; }
            symbol
        };
        let instrument_id = lightning_transport::wire::instruments::id_of(&symbol);
        (instrument_id != 0).then_some(lightning_transport::RoutedCancel {
            order_id: id,
            participant_id: user as u64,
            response_stream_id: self.response_stream_id,
            instrument_id,
        })
    }

    #[cfg(test)]
    pub(crate) fn seed_cancel_order(&self, user: i64, id: u64, symbol: &str) -> u16 {
        let symbol = lightning_transport::wire::persist_event::pack_str(symbol);
        crate::runtime::remember_runtime_order(false,
            lightning_model::MarginKind::Cross,
            &self.live_orders, id, user, 0.0, 1.0, lightning_model::Side::Buy,
            symbol, 0, lightning_model::TimeInForce::GTC, None,
        );
        lightning_transport::wire::instruments::ensure(&symbol)
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<PgPool>,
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
    /// Shared by all order sources in this OMS.
    pub next_order_id: Arc<crate::order_ids::OrderIds>,
    /// Bounded lock-free MPMC ring for WS handler → aeron-send spin.
    /// `crossbeam::queue::ArrayQueue` because the workload is N async
    /// producers (tokio worker threads) into 1 sync consumer (send-spin);
    /// rtrb is SPSC-only so doesn't fit, and tokio mpsc adds ~25–40 ns
    /// per push vs crossbeam's 5–10 ns. Bounded so a runaway pressure
    /// stream cannot OOM the process — when push returns Err(value),
    /// the WS handler must reject the client with "system busy".
    pub aeron_cmd_tx: std::sync::Arc<crossbeam_queue::ArrayQueue<AeronCmd>>,
    /// Wrong-owner WS order/cancel forwarding queue. Drained by the Aeron
    /// send-spin thread and published to the owning counter desk.
    pub counter_forward_tx: Option<
        std::sync::Arc<
            crossbeam_queue::ArrayQueue<
                lightning_transport::aeron::counter_forward::CounterForwardMsg,
            >,
        >,
    >,
    /// Priority ring for system-generated liquidation orders.
    /// The spin thread gives these orders a publication turn ahead of normal flow.
    pub liq_cmd_tx: Option<Arc<crate::runtime::PriorityOrders>>,
    /// Shared with the matching return path. Only live, owned orders can be canceled.
    pub(crate) live_orders: Arc<crate::runtime::OrderIndex<crate::runtime::OrderRuntimeMeta>>,
    /// Pending order metadata stored by WS fast path until Aeron event loop handles DB+freeze.
    pub(crate) pending_meta: Arc<crate::runtime::OrderIndex<OrderMeta>>,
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
    pub(crate) catalog: crate::catalog::View,
    pub exchange_config: Arc<crate::exchange_config::ExchangeConfig>,
    /// Per-symbol trigger books (S5). REST inserts/cancels; the desk's
    /// trigger task pops due entries on mark moves. parking_lot::Mutex —
    /// held for O(log n) operations only.
    pub trigger_books: Arc<DashMap<String, parking_lot::Mutex<crate::risk::trigger::TriggerBook>>>,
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
    pub external_margin: bool,
    pub risk_engine: Arc<lightning_domain::risk::RiskEngine>,
    /// Parsed leverage tiers shared by every order-entry path.
    pub(crate) risk_tiers: Arc<crate::catalog::LeverageLimits>,
    /// Wallet <-> trading-account transfers.
    pub transfers: Arc<crate::transfer::TransferService>,
}

// ─── Auth ─────────────────────────────────────────────────────────────────────

/// Create the user's trading account (at zero) unless it is already in
/// memory. Money reaches it only by transfer from the wallet, which lives
/// in PostgreSQL only, so nothing is read here.
pub(crate) fn load_account_if_absent(s: &AppState, user_id: i64) {
    s.risk_engine.ensure_account(user_id);
}

/// In-memory state for order-entry unit tests: owns `user_id`, has an
/// engine command queue and a persist queue, and never touches PostgreSQL
/// (the pool is lazy and points nowhere). Needs a tokio runtime.
#[cfg(test)]
pub(crate) fn test_state(user_id: i64) -> AppState {
    let read_pool = Arc::new(crate::conn::read_actor::ReadActorPool::new());
    let user_tx = Arc::new(UserTxRegistry::new());
    AppState {
        db: Arc::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused@127.0.0.1:1/unused")
                .expect("lazy pool"),
        ),
        market_fanout: Arc::new(MarketFanout::new_with_actors(Vec::new())),
        public_market_data_enabled: false,
        response_stream_id: 0,
        desk_id: lightning_domain::counter_shard::owner_shard_for_user_id(user_id),
        user_tx: user_tx.clone(),
        next_order_id: Arc::new(crate::order_ids::OrderIds::fixture()),
        aeron_cmd_tx: Arc::new(crossbeam_queue::ArrayQueue::new(16)),
        counter_forward_tx: None,
        liq_cmd_tx: None,
        live_orders: Arc::new(Default::default()),
        pending_meta: Arc::new(Default::default()),
        pending_orders: Arc::new(DashMap::new()),
        last_depth: Arc::new(DashMap::new()),
        last_ticker: Arc::new(DashMap::new()),
        last_trade_price: Arc::new(DashMap::new()),
        tracer: None,
        valid_symbols: Arc::new(HashSet::new()),
        redis: None,
        rate_limiter: Arc::new(crate::entry::rate_limit::SharedRateLimiter::new(None, None)),
        persist_pub: Some(Arc::new(crossbeam_queue::ArrayQueue::new(64))),
        funding_view: Arc::new(DashMap::new()),
        catalog: Default::default(),
        exchange_config: crate::exchange_config::ExchangeConfig::new(),
        trigger_books: Arc::new(DashMap::new()),
        write_pool: Arc::new(crate::conn::write_actor::WriteActorPool::new()),
        read_pool,
        external_margin: false,
        risk_engine: lightning_domain::risk::RiskEngine::new(),
        risk_tiers: Arc::new(crate::catalog::LeverageLimits::Desk(Vec::new())),
        transfers: Arc::new(crate::transfer::TransferService::new(
            crate::gateway_link::new_user_locks(),
            user_tx,
        )),
    }
}

#[cfg(test)]
mod load_account_tests {
    use super::*;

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
        load_account_if_absent(&state, user);
        assert_eq!(trading_equity(&state, user), Some(0));
    }

    #[tokio::test]
    async fn a_user_without_a_wallet_row_gets_a_trading_account() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, None).await;
        load_account_if_absent(&state, user);
        assert_eq!(trading_equity(&state, user), Some(0));
    }

    #[tokio::test]
    async fn loading_again_keeps_a_transferred_balance() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(10_000)).await;
        load_account_if_absent(&state, user);
        state
            .risk_engine
            .transfer_in(user, 500 * ONE_USDT, |_| {})
            .unwrap();

        load_account_if_absent(&state, user);
        assert_eq!(trading_equity(&state, user), Some(500 * ONE_USDT));
    }

    #[tokio::test]
    async fn a_deposit_leaves_the_trading_account_unchanged() {
        use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(0)).await;
        load_account_if_absent(&state, user);
        state
            .risk_engine
            .transfer_in(user, 100 * ONE_USDT, |_| {})
            .unwrap();
        let before = state.risk_engine.account_snapshot(user).unwrap();

        let req: DepositCreditRequest = serde_json::from_value(json!({
            "chain": "test", "tx_hash": format!("load-{user}"), "user_id": user,
            "asset": "USDT", "amount_atoms": 1_000 * ONE_USDT,
        }))
        .unwrap();
        let response = with_principal(
            Principal::DepositWatcher,
            handle_deposit_credit(State(state.clone()), HeaderMap::new(), JsonBody(req)),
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
        let state = AppState {
            db: Arc::new(pg.clone()),
            ..crate::entry::rest::test_state(0)
        };
        let response = handle_register(State(state), HeaderMap::new(), JsonBody(req))
            .await
            .into_response();

        assert_eq!(response.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let user = serde_json::from_slice::<Value>(&body).unwrap()["user"]["id"]
            .as_i64()
            .unwrap();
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
        sqlx::query_as(
            "SELECT asset, balance_atoms FROM accounts WHERE user_id = $1 ORDER BY asset",
        )
        .bind(user)
        .fetch_all(pg)
        .await
        .unwrap()
    }

    /// Test and robot funds are USDT in the wallet, nothing else.
    #[tokio::test]
    async fn test_and_robot_funds_grant_only_usdt() {
        use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let claims = |sub, email: &str| user_service::Claims {
            sub,
            email: email.into(),
            exp: usize::MAX,
        };

        let (state, user) = pg_user(&pg, None).await;
        let response = with_principal(
            Principal::User(claims(user, "")),
            handle_test_funds(State(state), HeaderMap::new()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            wallet_rows(&pg, user).await,
            vec![("USDT".to_string(), 10_000 * ONE_USDT)]
        );

        let (state, robot) = pg_user(&pg, None).await;
        let response = with_principal(
            Principal::User(claims(robot, "robot@lightningx.exchange")),
            handle_robot_funds(State(state), HeaderMap::new()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            wallet_rows(&pg, robot).await,
            vec![("USDT".to_string(), 10_000_000 * ONE_USDT)]
        );
    }

    // ── The wallet is PostgreSQL-only ────────────────────────────────────

    use lightning_storage::pg::pg_store::PgWriteBatch;
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    fn user_principal(user: i64) -> Principal {
        Principal::User(user_service::Claims {
            sub: user,
            email: String::new(),
            exp: usize::MAX,
        })
    }

    async fn deposit(state: &AppState, user: i64, tx_hash: &str, usdt: i64) {
        let req: DepositCreditRequest = serde_json::from_value(json!({
            "chain": "test", "tx_hash": format!("{tx_hash}-{user}"), "user_id": user,
            "asset": "USDT", "amount_atoms": usdt * ONE_USDT,
        }))
        .unwrap();
        let response = with_principal(
            Principal::DepositWatcher,
            handle_deposit_credit(State(state.clone()), HeaderMap::new(), JsonBody(req)),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
    }

    async fn request_withdrawal(
        state: &AppState,
        user: i64,
        usdt: i64,
    ) -> axum::response::Response {
        let req: WithdrawalRequest = serde_json::from_value(json!({
            "asset": "USDT", "chain": "test", "to_address": "addr", "amount": usdt.to_string(),
        }))
        .unwrap();
        with_principal(
            user_principal(user),
            handle_request_withdrawal(State(state.clone()), HeaderMap::new(), JsonBody(req)),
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
                JsonBody(req),
            ),
        )
        .await
        .into_response();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "withdrawal {id} -> {status}"
        );
    }

    async fn body_json(response: axum::response::Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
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
        load_account_if_absent(&state, user);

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
            let transferred =
                matches!(transfer.unwrap(), Begin::Created(row) if row.reject_reason.is_none());
            assert!(
                withdrew != transferred,
                "exactly one of the two fits (round {round})"
            );
            let (balance, frozen) = wallet_atoms(&pg, user).await;
            let expected = if withdrew {
                (1_000 * ONE_USDT, 701 * ONE_USDT)
            } else {
                (300 * ONE_USDT, 0)
            };
            assert_eq!((balance, frozen), expected, "round {round}");
        }
        println!("withdrawal-transfer race: done");
    }

    /// A withdrawal amount is a positive decimal string: a JSON number or
    /// `amount_atoms` is a 400 before PostgreSQL is touched.
    #[tokio::test]
    async fn withdrawal_amount_is_a_decimal_string() {
        let state = test_state(7);
        for body in [
            json!({"amount": 100}),
            json!({"amount_atoms": 100}),
            json!({"amount": "0"}),
            json!({"amount": "1x"}),
        ] {
            let mut req = json!({"asset": "USDT", "chain": "test", "to_address": "addr"});
            req.as_object_mut()
                .unwrap()
                .extend(body.as_object().unwrap().clone());
            let req: WithdrawalRequest = serde_json::from_value(req).unwrap();
            let response = with_principal(
                user_principal(7),
                handle_request_withdrawal(State(state.clone()), HeaderMap::new(), JsonBody(req)),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(
                body_json(response).await["error"],
                "invalid_amount",
                "{body}"
            );
        }
    }

    /// Topping up the robot keeps its withdrawal holds.
    #[tokio::test]
    async fn robot_funds_keep_withdrawal_holds() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, robot) = pg_user(&pg, Some(1_000)).await;
        assert_eq!(
            request_withdrawal(&state, robot, 100).await.status(),
            StatusCode::OK
        );

        let claims = user_service::Claims {
            sub: robot,
            email: "robot@lightningx.exchange".into(),
            exp: usize::MAX,
        };
        let response = with_principal(
            Principal::User(claims),
            handle_robot_funds(State(state), HeaderMap::new()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            wallet_atoms(&pg, robot).await,
            (10_000_000 * ONE_USDT, 101 * ONE_USDT)
        );
    }

    /// `/api/accounts` reads PostgreSQL, so a transfer shows at once.
    #[tokio::test]
    async fn accounts_show_a_transfer_at_once() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (state, user) = pg_user(&pg, Some(1_000)).await;
        load_account_if_absent(&state, user);
        let get = || {
            with_principal(
                user_principal(user),
                handle_accounts(State(state.clone()), HeaderMap::new()),
            )
        };
        let before = body_json(get().await.into_response()).await;
        assert_eq!(
            before,
            json!([balance_json(
                "USDT",
                AccountBalance::from_atoms(1_000 * ONE_USDT, 0)
            )])
        );

        TransferRepository::new(&pg)
            .begin_to_trading(user, 250 * ONE_USDT, &format!("show-{user}"))
            .await
            .unwrap();

        let after = body_json(get().await.into_response()).await;
        assert_eq!(
            after,
            json!([balance_json(
                "USDT",
                AccountBalance::from_atoms(750 * ONE_USDT, 0)
            )])
        );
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
        load_account_if_absent(&state, user);
        let queue = state.persist_pub.clone().unwrap();
        let assert_no_wallet_frame = |step: &str| {
            let frames: Vec<_> = std::iter::from_fn(|| queue.pop()).collect();
            assert!(
                frames.iter().all(|f| f.as_account_set().is_none()),
                "{step} published a wallet balance"
            );
        };

        deposit(&state, user, "publish", 1_000).await;
        assert_no_wallet_frame("deposit");

        let confirmed = body_json(request_withdrawal(&state, user, 100).await).await["id"]
            .as_i64()
            .unwrap();
        assert_no_wallet_frame("withdrawal request");
        set_withdrawal_status(&state, confirmed, "approved").await;
        set_withdrawal_status(&state, confirmed, "confirmed").await;
        assert_no_wallet_frame("withdrawal confirm");

        let failed = body_json(request_withdrawal(&state, user, 100).await).await["id"]
            .as_i64()
            .unwrap();
        assert_no_wallet_frame("withdrawal request");
        set_withdrawal_status(&state, failed, "failed").await;
        assert_no_wallet_frame("withdrawal fail");

        // 1000 − (100 + 1 fee) confirmed; the failed one is released.
        assert_eq!(wallet_atoms(&pg, user).await, (899 * ONE_USDT, 0));
        println!("no-wallet-frames: done");
    }
}
