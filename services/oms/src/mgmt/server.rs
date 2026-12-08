//! The `oms-mgmt` runtime: the HTTP routes, the task that drains worker
//! results every millisecond, and the transfer sweep. Everything here runs
//! on that one thread, so the waiter map never crosses threads.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use crossbeam_queue::ArrayQueue;
use lightning_domain::risk::RiskEngine;
use lightning_model::{TransferDirection, TransferRejectReason};
use lightning_storage::pg::transfer_repository::TransferRepository;
use lightning_transport::gateway_link::oms_link::OmsShardMap;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::oneshot;

use super::{MgmtCommand, MgmtQueues, MgmtResult};
use crate::entry::rest::{AppState, trading_account_json, transfer_json};
use crate::gateway_link::Config;
use crate::transfer::{Executor, TransferService};

pub(super) const LOG_TARGET: &str = "lightning_exchange::oms::mgmt";
const ANSWER_WITHIN: Duration = Duration::from_secs(2);
const MIN_TOKEN_LEN: usize = 32;

type Waiters = Arc<Mutex<HashMap<i64, oneshot::Sender<()>>>>;

/// What became of a command handed to a worker.
pub(crate) enum Delivery {
    /// The results task has handled the worker's answer (a refusal is
    /// already refunded), or a newer waiter for the same id replaced this
    /// one. Either way the row says what happened.
    Answered,
    TimedOut,
    QueueFull,
}

/// Hands commands to the owning worker and waits for the results task.
pub(crate) struct Dispatch {
    commands: Box<[Arc<ArrayQueue<MgmtCommand>>]>,
    config: Config,
    waiters: Waiters,
}

impl Dispatch {
    /// The one way a route hands a command to a worker. False when that
    /// worker's queue is full; the command was not taken.
    pub(crate) fn enqueue(&self, worker: usize, command: MgmtCommand) -> bool {
        self.commands[worker].push(command).is_ok()
    }

    /// Hands a transfer to the user's worker and waits for its result.
    pub(crate) async fn transfer(
        &self,
        transfer_id: i64,
        user_id: i64,
        amount: i64,
        direction: u8,
    ) -> Delivery {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().insert(transfer_id, tx);
        let command = MgmtCommand::Transfer {
            transfer_id,
            user_id,
            amount,
            direction,
        };
        if !self.enqueue(self.config.worker_index(user_id), command) {
            self.waiters.lock().remove(&transfer_id);
            return Delivery::QueueFull;
        }
        match tokio::time::timeout(ANSWER_WITHIN, rx).await {
            Ok(_) => Delivery::Answered,
            Err(_) => {
                self.waiters.lock().remove(&transfer_id);
                Delivery::TimedOut
            }
        }
    }
}

/// Every millisecond: refund each refused transfer, then wake its waiter.
/// Refunding here rather than in the request means a dropped connection or
/// a timed-out request never leaves a debited wallet without its refund.
async fn drain_results(db: PgPool, results: Arc<ArrayQueue<MgmtResult>>, waiters: Waiters) {
    let repo = TransferRepository::new(&db);
    let mut tick = tokio::time::interval(Duration::from_millis(1));
    loop {
        tick.tick().await;
        while let Some(result) = results.pop() {
            let MgmtResult::Transfer {
                transfer_id,
                outcome,
            } = result;
            // A refusal PostgreSQL settled as Done is logged there; the
            // request answers from the row either way.
            if let Some(reason) = TransferRejectReason::from_code(outcome)
                && let Err(error) =
                    crate::transfer::record_refusal(&repo, transfer_id, reason).await
            {
                // The row stays Pending; the sweep re-delivers it and Dedup
                // returns the same refusal.
                tracing::warn!(target: LOG_TARGET, transfer_id, %error, "transfer refund failed");
            }
            if let Some(waiter) = waiters.lock().remove(&transfer_id) {
                let _ = waiter.send(());
            }
        }
    }
}

pub(super) struct Ctx {
    transfers: Arc<TransferService>,
    pub(super) engine: Arc<RiskEngine>,
    db: PgPool,
    pub(super) dispatch: Arc<Dispatch>,
    shard: u16,
    shards: OmsShardMap,
    pub(super) marks: super::marks::Marks,
}

impl Ctx {
    /// 421 unless this shard owns `user`.
    fn owned(&self, user: i64) -> Result<(), Response> {
        if self.shards.owner(user) == Ok(self.shard) {
            return Ok(());
        }
        Err(error(
            StatusCode::MISDIRECTED_REQUEST,
            "user belongs to another OMS shard",
        ))
    }
}

pub(super) fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

/// Constant-time comparison of the bearer token.
fn same_token(given: &[u8], expected: &[u8]) -> bool {
    given.len() == expected.len()
        && given
            .iter()
            .zip(expected)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

async fn require_token(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    match given {
        Some(given) if same_token(given.as_bytes(), token.as_bytes()) => next.run(request).await,
        _ => error(StatusCode::UNAUTHORIZED, "unauthorized"),
    }
}

async fn health(State(ctx): State<Arc<Ctx>>) -> Json<Value> {
    Json(
        json!({"status": "ok", "service": "oms", "shard": ctx.shard, "marks_fresh": ctx.marks.all_fresh()}),
    )
}

#[derive(Deserialize)]
struct TransferBody {
    user_id: i64,
    direction: String,
    amount_atoms: i64,
    client_transfer_id: String,
}

async fn create_transfer(State(ctx): State<Arc<Ctx>>, Json(body): Json<TransferBody>) -> Response {
    if let Err(response) = ctx.owned(body.user_id) {
        return response;
    }
    let direction = match body.direction.as_str() {
        "to_trading" => TransferDirection::ToTrading,
        "to_funding" => TransferDirection::ToFunding,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "direction must be to_trading or to_funding",
            );
        }
    };
    if body.amount_atoms <= 0 {
        return error(StatusCode::BAD_REQUEST, "amount_atoms must be positive");
    }
    if body.client_transfer_id.is_empty() || body.client_transfer_id.len() > 64 {
        return error(
            StatusCode::BAD_REQUEST,
            "client_transfer_id must be 1 to 64 bytes",
        );
    }
    let exec = Executor::Queue(&ctx.dispatch);
    match ctx
        .transfers
        .submit_with(
            &ctx.db,
            &exec,
            body.user_id,
            direction,
            body.amount_atoms,
            &body.client_transfer_id,
        )
        .await
    {
        Ok(reply) => Json(json!({
            "transfer_id": reply.transfer_id,
            "status": reply.status,
            "reject_reason": reply.reject_reason,
        }))
        .into_response(),
        Err((status, message)) => error(status, &message),
    }
}

#[derive(Deserialize)]
struct UserQuery {
    user_id: i64,
    limit: Option<i64>,
}

async fn list_transfers(State(ctx): State<Arc<Ctx>>, Query(q): Query<UserQuery>) -> Response {
    if let Err(response) = ctx.owned(q.user_id) {
        return response;
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    match TransferRepository::new(&ctx.db)
        .list_for_user(q.user_id, limit)
        .await
    {
        Ok(rows) => {
            let out: Vec<Value> = rows.iter().map(transfer_json).collect();
            Json(json!({"transfers": out})).into_response()
        }
        Err(e) => {
            tracing::error!(target: LOG_TARGET, error = %e, "transfer list failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

async fn trading_account(State(ctx): State<Arc<Ctx>>, Query(q): Query<UserQuery>) -> Response {
    if let Err(response) = ctx.owned(q.user_id) {
        return response;
    }
    Json(trading_account_json(&ctx.engine, q.user_id)).into_response()
}

fn router(ctx: Arc<Ctx>, token: Arc<str>) -> Router {
    Router::new()
        .route("/mgmt/v1/health", get(health))
        .route(
            "/mgmt/v1/transfers",
            get(list_transfers).post(create_transfer),
        )
        .route("/mgmt/v1/trading-account", get(trading_account))
        .route(
            "/mgmt/v1/mark-prices",
            get(super::marks::get_marks).post(super::marks::post_marks),
        )
        .route(
            "/mgmt/v1/mark-prices/:symbol/reference",
            delete(super::marks::release_reference),
        )
        .layer(middleware::from_fn_with_state(token, require_token))
        .with_state(ctx)
}

/// Binds `addr` (`MGMT_ADDR`) when it is set. A set address with a token
/// shorter than [`MIN_TOKEN_LEN`] or a failed bind is an error: an OMS whose
/// management port was asked for but cannot run would trade with no
/// transfers possible.
async fn bind(
    addr: Option<String>,
    token: String,
) -> anyhow::Result<Option<(tokio::net::TcpListener, Arc<str>)>> {
    let Some(addr) = addr else {
        return Ok(None);
    };
    if token.len() < MIN_TOKEN_LEN {
        anyhow::bail!(
            "OMS_MGMT_TOKEN must be at least {MIN_TOKEN_LEN} characters when MGMT_ADDR is set"
        );
    }
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|error| anyhow::anyhow!("management port bind on {addr} failed: {error}"))?;
    tracing::info!(target: LOG_TARGET, %addr, "OMS management port listening");
    Ok(Some((listener, token.into())))
}

/// Serves the routes when `MGMT_ADDR` is set; exits the process when it is
/// set but the port cannot start.
async fn listen(ctx: Arc<Ctx>) {
    let addr = std::env::var("MGMT_ADDR").ok();
    let token = std::env::var("OMS_MGMT_TOKEN").unwrap_or_default();
    let (listener, token) = match bind(addr, token).await {
        Ok(Some(bound)) => bound,
        Ok(None) => return,
        Err(error) => {
            tracing::error!(target: LOG_TARGET, %error, "management port not started");
            std::process::exit(1);
        }
    };
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, router(ctx, token)).await {
            tracing::error!(target: LOG_TARGET, %error, "management port stopped");
        }
    });
}

/// Body of the `oms-mgmt` thread.
pub(super) async fn run(config: Config, state: AppState, queues: MgmtQueues, database_url: String) {
    let db = match lightning_infra::db::create_pool_sized(&database_url, 2).await {
        Ok(db) => db,
        Err(error) => {
            tracing::error!(target: LOG_TARGET, %error, "management PG pool failed");
            std::process::exit(1);
        }
    };
    let shard = config.shard;
    let shards = OmsShardMap::new(config.shard_count).expect("shard count validated by Config");
    let shard_count = config.shard_count;
    let waiters = Waiters::default();
    let dispatch = Arc::new(Dispatch {
        commands: queues.commands,
        config,
        waiters: waiters.clone(),
    });
    tokio::spawn(drain_results(db.clone(), queues.results, waiters));
    let (transfers, engine) = (state.transfers, state.risk_engine);
    let marks = super::marks::Marks::from_env();
    let ctx = Arc::new(Ctx {
        transfers,
        engine,
        db,
        dispatch,
        shard,
        shards,
        marks,
    });
    listen(ctx.clone()).await;
    let exec = Executor::Queue(&ctx.dispatch);
    crate::transfer::sweep::run(&ctx.transfers, &ctx.db, &exec, (shard, shard_count)).await;
}

#[cfg(test)]
mod tests {
    use super::super::marks::Marks;
    use super::*;
    use crate::mgmt::drain_one_mgmt;
    use crate::runtime::SpinningQueue;
    use lightning_transport::wire::persist_event::PersistFrame;
    use std::sync::atomic::{AtomicBool, Ordering};

    const TOKEN: &str = "mgmt-test-token-0123456789abcdef0123456789";

    /// `MGMT_ADDR` unset: no listener. Set with a short token or an address
    /// that cannot be bound: an error, which fails the boot.
    #[tokio::test]
    async fn a_requested_management_port_that_cannot_start_is_an_error() {
        assert!(bind(None, String::new()).await.unwrap().is_none());
        let short = bind(Some("127.0.0.1:0".into()), "short".into()).await;
        assert!(short.unwrap_err().to_string().contains("OMS_MGMT_TOKEN"));
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = taken.local_addr().unwrap().to_string();
        let bound = bind(Some(addr), TOKEN.into()).await;
        assert!(bound.unwrap_err().to_string().contains("bind"));
        assert!(
            bind(Some("127.0.0.1:0".into()), TOKEN.into())
                .await
                .unwrap()
                .is_some()
        );
    }

    async fn try_pg() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    async fn wallet(pg: &PgPool, user: i64) -> i64 {
        sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(pg)
        .await
        .unwrap()
    }

    /// The routes against PostgreSQL, with a thread standing in for the
    /// order worker. No pg-writer runs, so applied rows stay Pending.
    #[tokio::test]
    async fn routes_run_transfers_on_the_worker() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("oms_mgmt_{nanos}@lightning.test"))
        .fetch_one(&pg)
        .await
        .unwrap();
        sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 1000, 0)")
            .bind(user)
            .execute(&pg)
            .await
            .unwrap();
        let (shard, foreign) = ((user % 2) as u16, user + 1);

        let engine = RiskEngine::new();
        let transfers = Arc::new(TransferService::new(
            crate::gateway_link::new_user_locks(),
            Default::default(),
        ));
        let queues = MgmtQueues::new(1);
        let persist = Arc::new(ArrayQueue::<PersistFrame>::new(16));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = std::thread::spawn({
            let (commands, results) = (queues.commands[0].clone(), queues.results.clone());
            let (transfers, engine, persist, stop) = (
                transfers.clone(),
                engine.clone(),
                persist.clone(),
                stop.clone(),
            );
            move || {
                while !stop.load(Ordering::Relaxed) {
                    if !drain_one_mgmt(
                        &commands,
                        &results,
                        &transfers,
                        &engine,
                        &SpinningQueue(&persist),
                    ) {
                        std::thread::yield_now();
                    }
                }
            }
        });
        let waiters = Waiters::default();
        let config = Config::for_tests(shard, 2, 1);
        let dispatch = Arc::new(Dispatch {
            commands: queues.commands,
            config,
            waiters: waiters.clone(),
        });
        tokio::spawn(drain_results(pg.clone(), queues.results, waiters));
        let shards = OmsShardMap::new(2).unwrap();
        let marks = Marks::new(
            vec!["BTC_USDT".into()],
            Duration::from_secs(30),
            1000,
            1000,
            Duration::from_secs(10),
            5000,
        );
        let ctx = Arc::new(Ctx {
            transfers,
            engine: engine.clone(),
            db: pg.clone(),
            dispatch,
            shard,
            shards,
            marks,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, router(ctx, TOKEN.into())).into_future());

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let get = |path: String, token: &'static str| {
            http.get(format!("{base}{path}")).bearer_auth(token).send()
        };
        let post = |body: Value| {
            http.post(format!("{base}/mgmt/v1/transfers"))
                .bearer_auth(TOKEN)
                .json(&body)
                .send()
        };
        let transfer = |direction: &str, amount: i64, client: &str| json!({"user_id": user, "direction": direction, "amount_atoms": amount, "client_transfer_id": client});

        let health = get("/mgmt/v1/health".into(), "wrong").await.unwrap();
        assert_eq!(health.status(), StatusCode::UNAUTHORIZED);
        let health: Value = get("/mgmt/v1/health".into(), TOKEN)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            health,
            json!({"status": "ok", "service": "oms", "shard": shard, "marks_fresh": false})
        );

        // In: applied on the worker once, the wallet debited once.
        let first: Value = post(transfer("to_trading", 600, "in-1"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let again: Value = post(transfer("to_trading", 600, "in-1"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            (&first["status"], &first["transfer_id"]),
            (&json!("pending"), &again["transfer_id"])
        );
        assert_eq!(
            (
                wallet(&pg, user).await,
                engine.account_view(user).unwrap().equity
            ),
            (400, 600)
        );
        assert_eq!(persist.len(), 1);

        // Out beyond the transferable amount: refused on the worker, the
        // row rejected by the results task before the reply is read.
        let out: Value = post(transfer("to_funding", 900, "out-1"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            (&out["status"], &out["reject_reason"]),
            (&json!("rejected"), &json!("insufficient_transferable"))
        );

        let account: Value = get(format!("/mgmt/v1/trading-account?user_id={user}"), TOKEN)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(account["equity"], "0.000006");
        let list: Value = get(format!("/mgmt/v1/transfers?user_id={user}"), TOKEN)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["transfers"].as_array().unwrap().len(), 2);

        let misdirected = post(
            json!({"user_id": foreign, "direction": "to_trading", "amount_atoms": 1, "client_transfer_id": "x"}),
        );
        assert_eq!(
            misdirected.await.unwrap().status(),
            StatusCode::MISDIRECTED_REQUEST
        );
        let misdirected = get(format!("/mgmt/v1/trading-account?user_id={foreign}"), TOKEN)
            .await
            .unwrap();
        assert_eq!(misdirected.status(), StatusCode::MISDIRECTED_REQUEST);
        assert_eq!(
            post(transfer("sideways", 1, "bad")).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );

        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        for sql in [
            "DELETE FROM transfers WHERE user_id = $1",
            "DELETE FROM accounts WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(&pg).await;
        }
        println!("MGMT_ROUTES_PG_OK");
    }

    const BTC: [u8; 16] = *b"BTC_USDT\0\0\0\0\0\0\0\0";
    /// 45 000.00 USDT in atoms (1e8), on BTC's 0.01 tick grid.
    const PRICE: i64 = 4_500_000_000_000;

    /// The mark routes need no database: a lazy pool never connects.
    /// Returns the base URL, the engine and worker 0's queue, which the
    /// test drains itself in place of the worker.
    async fn mark_server(stale: Duration) -> (String, Arc<RiskEngine>, MgmtQueues, Arc<Ctx>) {
        let engine = RiskEngine::new();
        engine.set_mark_stale_after_ms(stale.as_millis() as u64);
        let transfers = Arc::new(TransferService::new(
            crate::gateway_link::new_user_locks(),
            Default::default(),
        ));
        let queues = MgmtQueues::new(1);
        let dispatch = Arc::new(Dispatch {
            commands: queues.commands.clone(),
            config: Config::for_tests(0, 1, 1),
            waiters: Waiters::default(),
        });
        let db = PgPool::connect_lazy("postgres://user:password@localhost:5432/mydb").unwrap();
        let marks = Marks::new(
            vec!["BTC_USDT".into()],
            stale,
            1000,
            1000,
            Duration::from_secs(10),
            5000,
        );
        let shards = OmsShardMap::new(1).unwrap();
        let ctx = Arc::new(Ctx {
            transfers,
            engine: engine.clone(),
            db,
            dispatch,
            shard: 0,
            shards,
            marks,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, router(ctx.clone(), TOKEN.into())).into_future());
        (base, engine, queues, ctx)
    }

    fn drain(engine: &RiskEngine, queues: &MgmtQueues) -> usize {
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let persist = ArrayQueue::<PersistFrame>::new(1);
        let mut n = 0;
        while drain_one_mgmt(
            &queues.commands[0],
            &queues.results,
            &transfers,
            engine,
            &SpinningQueue(&persist),
        ) {
            n += 1;
        }
        n
    }

    /// One client for every request (building one is slow).
    fn http() -> &'static reqwest::Client {
        static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        CLIENT.get_or_init(|| reqwest::Client::builder().no_proxy().build().unwrap())
    }

    fn marks(source: &str, seq: u64, entries: &[(&str, i64)]) -> Value {
        let entries: Vec<Value> = entries
            .iter()
            .map(|(s, p)| json!({"symbol": s, "price_atoms": p}))
            .collect();
        json!({"source": source, "seq": seq, "marks": entries})
    }

    async fn post_marks(base: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut request = http()
            .post(format!("{base}/mgmt/v1/mark-prices"))
            .json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn get_json(base: &str, path: &str) -> Value {
        http()
            .get(format!("{base}{path}"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Auth, body validation and every reason a mark is ignored. An
    /// accepted mark reaches worker 0 and revalues the holder there.
    #[tokio::test]
    async fn posted_marks_are_validated_and_applied_on_the_worker() {
        let (base, engine, queues, _) = mark_server(Duration::from_secs(3600)).await;
        engine.transfer_in(7, 10_000_000_000, |_| {}).unwrap();
        engine.check_and_reserve_margin(7, 1_000_000_000).unwrap();
        engine.on_fill(
            7,
            BTC,
            lightning_model::Side::Buy,
            4_500_000,
            100_000,
            1_000_000_000,
            1_000_000,
            10,
            50,
            0,
        );

        let body = marks("idx", 1, &[("BTC_USDT", PRICE)]);
        let short = "short";
        let wrong = &TOKEN.replace('0', "1");
        for token in [None, Some(short), Some(wrong.as_str())] {
            assert_eq!(
                post_marks(&base, token, body.clone()).await.0,
                StatusCode::UNAUTHORIZED,
                "{token:?}"
            );
        }
        assert_eq!(drain(&engine, &queues), 0);

        for bad in [
            json!("not an object"),
            json!({"source": "idx", "seq": 1}),
            marks("", 1, &[("BTC_USDT", PRICE)]),
            marks(&"s".repeat(65), 1, &[("BTC_USDT", PRICE)]),
            marks("idx", 1, &[]),
            marks("idx", 1, &[("BTC_USDT", PRICE); 65]),
        ] {
            let (status, answer) = post_marks(&base, Some(TOKEN), bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert!(answer["error"].is_string(), "{answer}");
        }

        // First mark: accepted, applied as given on the worker.
        let (status, answer) = post_marks(&base, Some(TOKEN), body.clone()).await;
        assert_eq!(
            (status, answer),
            (StatusCode::OK, json!({"accepted": 1, "ignored": []}))
        );
        assert!(
            !engine.mark_is_posted(&BTC),
            "not applied before the worker runs"
        );
        assert_eq!(drain(&engine, &queues), 1);
        assert_eq!(engine.mark_price_ticks(&BTC), Some(4_500_000));
        let rising = marks("idx", 2, &[("BTC_USDT", PRICE + 45_000_000_000)]); // +1%
        assert_eq!(
            post_marks(&base, Some(TOKEN), rising).await.1["accepted"],
            1
        );
        drain(&engine, &queues);
        // 0.1 BTC long, mark +450: +45 USDT.
        assert_eq!(
            engine.account_view(7).unwrap().unrealized_pnl,
            4_500_000_000
        );
        assert!(engine.account_view(7).unwrap().mark_available);

        let ignored = |symbol: &str, reason: &str| json!({"accepted": 0, "ignored": [{"symbol": symbol, "reason": reason}]});
        let replay = marks("idx", 2, &[("BTC_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), replay).await.1,
            ignored("BTC_USDT", "stale_seq")
        );
        let unknown = marks("idx", 3, &[("DOGE_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), unknown).await.1,
            ignored("DOGE_USDT", "unknown_symbol")
        );
        for price in [0, -PRICE, PRICE + 1] {
            let bad = marks("idx", 3, &[("BTC_USDT", price)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), bad).await.1,
                ignored("BTC_USDT", "bad_price"),
                "{price}"
            );
        }
        // +20% against the last posted value (45 450): beyond 10%.
        let jump = marks("idx", 3, &[("BTC_USDT", PRICE * 12 / 10)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), jump).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        // The band compares with the last value from any source; seq is per source.
        let other = marks("other", 1, &[("BTC_USDT", PRICE)]);
        assert_eq!(post_marks(&base, Some(TOKEN), other).await.1["accepted"], 1);
        assert_eq!(drain(&engine, &queues), 1);
        assert_eq!(engine.mark_price_ticks(&BTC), Some(4_500_000));

        let listed = get_json(&base, "/mgmt/v1/mark-prices").await;
        let btc = &listed["marks"][0];
        assert_eq!(
            (&btc["symbol"], &btc["source"], &btc["seq"]),
            (&json!("BTC_USDT"), &json!("other"), &json!(1))
        );
        assert_eq!(
            (&btc["price_atoms"], &btc["ticks"], &btc["fresh"]),
            (&json!(PRICE), &json!(4_500_000), &json!(true))
        );
        assert_eq!(listed["marks_fresh"], true);

        // Queue full: dropped with a warning, reported, nothing recorded.
        let filler = MgmtCommand::MarkPrice {
            symbol: BTC,
            price_ticks: 4_500_000,
            notional_scale: 1_000_000,
            dispute_epoch: 0,
        };
        while queues.commands[0].push(filler).is_ok() {}
        let full = marks("idx", 4, &[("BTC_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), full.clone()).await,
            (StatusCode::OK, ignored("BTC_USDT", "queue_full"))
        );
        drain(&engine, &queues);
        assert_eq!(
            post_marks(&base, Some(TOKEN), full).await.1["accepted"],
            1,
            "the dropped seq was not consumed"
        );
        println!("MARK_ROUTES_OK");
    }

    /// A posted mark older than MARK_STALE_MS: the GET route and health
    /// say so, the trading account reports nothing transferable and the
    /// transfer out is refused; a big move is accepted again; a new post
    /// restores everything. The mark is aged by shrinking the threshold
    /// on both sides, so slow HTTP round trips cannot flip the result.
    #[tokio::test]
    async fn a_stale_posted_mark_blocks_transfers_out() {
        let (long, short) = (Duration::from_secs(3600), Duration::from_millis(50));
        let (base, engine, queues, ctx) = mark_server(long).await;
        let stale_after = |threshold: Duration| {
            ctx.marks.set_stale_after(threshold);
            engine.set_mark_stale_after_ms(threshold.as_millis() as u64);
        };
        engine.transfer_in(7, 10_000_000_000, |_| {}).unwrap();
        engine.check_and_reserve_margin(7, 1_000_000_000).unwrap();
        engine.on_fill(
            7,
            BTC,
            lightning_model::Side::Buy,
            4_500_000,
            100_000,
            1_000_000_000,
            1_000_000,
            10,
            50,
            0,
        );
        let health = || get_json(&base, "/mgmt/v1/health");
        let account = || get_json(&base, "/mgmt/v1/trading-account?user_id=7");

        assert_eq!(health().await["marks_fresh"], false, "no mark after boot");
        assert_eq!(
            post_marks(&base, Some(TOKEN), marks("idx", 1, &[("BTC_USDT", PRICE)]))
                .await
                .1["accepted"],
            1
        );
        drain(&engine, &queues);
        assert_eq!(health().await["marks_fresh"], true);
        assert_eq!(account().await["mark_available"], true);
        assert_ne!(account().await["transferable"], "0");

        stale_after(short);
        tokio::time::sleep(short * 2).await;
        assert_eq!(health().await["marks_fresh"], false);
        assert_eq!(
            get_json(&base, "/mgmt/v1/mark-prices").await["marks"][0]["fresh"],
            false
        );
        let view = account().await;
        assert_eq!(
            (&view["transferable"], &view["mark_available"]),
            (&json!("0"), &json!(false))
        );
        assert_eq!(
            engine.transfer_out(7, 1, |_| {}),
            Err(lightning_model::TransferRejectReason::NoMarkPrice),
        );
        assert_eq!(
            engine.mark_price_ticks(&BTC),
            Some(4_500_000),
            "the last mark stays for liquidation"
        );

        // Checked against the engine's anchor now: +5% is within 10%.
        let moved = marks("idx", 2, &[("BTC_USDT", PRICE * 21 / 20)]);
        assert_eq!(post_marks(&base, Some(TOKEN), moved).await.1["accepted"], 1);
        stale_after(long);
        drain(&engine, &queues);
        assert_eq!(account().await["mark_available"], true);
        assert_eq!(engine.transfer_out(7, 1, |_| {}), Ok(()));
        println!("MARK_STALE_OK");
    }

    /// Opens 0.1 BTC long at 45 000.00 for user 7.
    fn hold_btc(engine: &RiskEngine) {
        engine.transfer_in(7, 10_000_000_000, |_| {}).unwrap();
        engine.check_and_reserve_margin(7, 1_000_000_000).unwrap();
        engine.on_fill(
            7,
            BTC,
            lightning_model::Side::Buy,
            4_500_000,
            100_000,
            1_000_000_000,
            1_000_000,
            10,
            50,
            0,
        );
    }

    fn ignored(symbol: &str, reason: &str) -> Value {
        json!({"accepted": 0, "ignored": [{"symbol": symbol, "reason": reason}]})
    }

    /// With no fresh posted value, a first mark is checked against the
    /// engine's anchor (mark, else a holder's entry) within
    /// MARK_FIRST_JUMP_BPS. A refused mark never becomes the reference,
    /// so the correction that follows it is accepted. No anchor: accepted.
    #[tokio::test]
    async fn a_bad_first_mark_is_refused_against_the_anchor() {
        let (base, engine, queues, _) = mark_server(Duration::from_secs(3600)).await;
        hold_btc(&engine);
        let bad = marks("idx", 1, &[("BTC_USDT", PRICE * 2)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), bad).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        assert_eq!(
            get_json(&base, "/mgmt/v1/mark-prices").await["marks"],
            json!([])
        );
        assert_eq!(drain(&engine, &queues), 0);
        // +5% from the anchor: within 10%, and not measured against the refused value.
        let fixed = marks("idx", 2, &[("BTC_USDT", PRICE * 21 / 20)]);
        assert_eq!(post_marks(&base, Some(TOKEN), fixed).await.1["accepted"], 1);
        drain(&engine, &queues);
        assert_eq!(engine.mark_price_ticks(&BTC), Some(4_500_000 * 21 / 20));
        assert!(engine.account_view(7).unwrap().mark_available);

        let (base, engine, queues, _) = mark_server(Duration::from_secs(3600)).await;
        let anywhere = marks("idx", 1, &[("BTC_USDT", PRICE * 2)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), anywhere).await.1["accepted"],
            1,
            "nothing to compare with"
        );
        assert_eq!(drain(&engine, &queues), 1);
        println!("MARK_ANCHOR_OK");
    }

    /// A move beyond MARK_MAX_JUMP_BPS is refused and disputes the symbol
    /// at once (no transfers out at the old price); the third consecutive
    /// post that agrees with the first refused one, at least
    /// MARK_CONFIRM_MIN_MS after it, is accepted, and its application ends
    /// the dispute.
    #[tokio::test]
    async fn a_large_move_blocks_transfers_then_is_followed_after_three_posts() {
        let (base, engine, queues, ctx) = mark_server(Duration::from_secs(3600)).await;
        let span = Duration::from_millis(300);
        ctx.marks.set_confirm_min(span);
        hold_btc(&engine);
        assert_eq!(
            post_marks(&base, Some(TOKEN), marks("idx", 1, &[("BTC_USDT", PRICE)]))
                .await
                .1["accepted"],
            1
        );
        drain(&engine, &queues);
        assert!(engine.account_view(7).unwrap().mark_available);

        let crash = PRICE * 8 / 10; // -20%
        let first = marks("idx", 2, &[("BTC_USDT", crash)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), first).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        assert!(
            !engine.account_view(7).unwrap().mark_available,
            "disputed at once"
        );
        assert_eq!(
            engine.transfer_out(7, 1, |_| {}),
            Err(lightning_model::TransferRejectReason::NoMarkPrice),
        );
        let second = marks("idx", 3, &[("BTC_USDT", crash - 100_000_000_000)]); // agrees within 10%
        assert_eq!(
            post_marks(&base, Some(TOKEN), second).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        tokio::time::sleep(span).await;
        let third = marks("idx", 4, &[("BTC_USDT", crash)]);
        assert_eq!(post_marks(&base, Some(TOKEN), third).await.1["accepted"], 1);
        assert!(
            !engine.account_view(7).unwrap().mark_available,
            "until the worker applies it"
        );
        drain(&engine, &queues);
        assert_eq!(engine.mark_price_ticks(&BTC), Some(4_500_000 * 8 / 10));
        assert!(engine.account_view(7).unwrap().mark_available);

        // A run that does not agree with itself starts over.
        for (seq, price) in [(5, PRICE), (6, PRICE * 6 / 10), (7, PRICE)] {
            let post = marks("idx", seq, &[("BTC_USDT", price)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), post).await.1,
                ignored("BTC_USDT", "out_of_band"),
                "{seq}"
            );
        }
        println!("MARK_FOLLOW_OK");
    }

    /// Posts against a reference of 45 000 (accepted and applied), with
    /// the confirm span shrunk to `span`.
    async fn crashed_server(span: Duration) -> (String, Arc<RiskEngine>, MgmtQueues, Arc<Ctx>) {
        let (base, engine, queues, ctx) = mark_server(Duration::from_secs(3600)).await;
        ctx.marks.set_confirm_min(span);
        hold_btc(&engine);
        assert_eq!(
            post_marks(&base, Some(TOKEN), marks("idx", 1, &[("BTC_USDT", PRICE)]))
                .await
                .1["accepted"],
            1
        );
        drain(&engine, &queues);
        (base, engine, queues, ctx)
    }

    const CRASH: i64 = PRICE * 8 / 10;

    /// Neither repeating the symbol in one body nor replaying a refused
    /// post counts towards confirmation.
    #[tokio::test]
    async fn repeats_and_replays_do_not_confirm_a_move() {
        let (base, _engine, _queues, _) = crashed_server(Duration::ZERO).await;
        let thrice = marks(
            "idx",
            2,
            &[
                ("BTC_USDT", CRASH),
                ("BTC_USDT", CRASH),
                ("BTC_USDT", CRASH),
            ],
        );
        let answer = post_marks(&base, Some(TOKEN), thrice).await.1;
        let reasons: Vec<&str> = answer["ignored"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["reason"].as_str().unwrap())
            .collect();
        assert_eq!(
            (answer["accepted"].as_i64(), reasons),
            (
                Some(0),
                vec!["out_of_band", "duplicate_symbol", "duplicate_symbol"]
            )
        );
        for _ in 0..3 {
            let replay = marks("idx", 2, &[("BTC_USDT", CRASH)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), replay).await.1,
                ignored("BTC_USDT", "stale_seq")
            );
        }
        // Counted posts need rising seqs: 2 was the first, 3 and 4 confirm.
        let third = marks("idx", 3, &[("BTC_USDT", CRASH)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), third).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        let fourth = marks("idx", 4, &[("BTC_USDT", CRASH)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), fourth).await.1["accepted"],
            1
        );
        println!("MARK_REPEAT_OK");
    }

    /// Three agreeing posts closer together than MARK_CONFIRM_MIN_MS are
    /// refused; a run whose first post is older than MARK_STALE_MS starts
    /// over instead of confirming.
    #[tokio::test]
    async fn confirmation_needs_time_and_expires() {
        let (base, _engine, _queues, _) = crashed_server(Duration::from_secs(60)).await;
        for seq in 2..=5 {
            let post = marks("idx", seq, &[("BTC_USDT", CRASH)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), post).await.1,
                ignored("BTC_USDT", "out_of_band"),
                "{seq}"
            );
        }

        let (base, _engine, _queues, ctx) = crashed_server(Duration::ZERO).await;
        for seq in 2..=3 {
            let post = marks("idx", seq, &[("BTC_USDT", CRASH)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), post).await.1,
                ignored("BTC_USDT", "out_of_band")
            );
        }
        // The run's first post (and the reference) age past the threshold:
        // the next post starts a new run against the engine's anchor.
        ctx.marks.set_stale_after(Duration::from_millis(50));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let late = marks("idx", 4, &[("BTC_USDT", CRASH)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), late).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        println!("MARK_CONFIRM_TIME_OK");
    }

    /// A move beyond MARK_CONFIRM_MAX_BPS is never confirmed; the operator
    /// releases the symbol's reference, and the next post is accepted.
    #[tokio::test]
    async fn a_huge_move_needs_the_operator() {
        let (base, engine, queues, _) = crashed_server(Duration::ZERO).await;
        let huge = PRICE * 4 / 10; // -60%
        for seq in 2..=5 {
            let post = marks("idx", seq, &[("BTC_USDT", huge)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), post).await.1,
                ignored("BTC_USDT", "out_of_band"),
                "{seq}"
            );
        }
        let release = |token: &'static str| {
            http()
                .delete(format!("{base}/mgmt/v1/mark-prices/BTC_USDT/reference"))
                .bearer_auth(token)
                .send()
        };
        assert_eq!(
            release("wrong").await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let unknown = http()
            .delete(format!("{base}/mgmt/v1/mark-prices/DOGE_USDT/reference"))
            .bearer_auth(TOKEN);
        assert_eq!(
            unknown.send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(release(TOKEN).await.unwrap().status(), StatusCode::OK);
        let post = marks("idx", 6, &[("BTC_USDT", huge)]);
        assert_eq!(post_marks(&base, Some(TOKEN), post).await.1["accepted"], 1);
        drain(&engine, &queues);
        assert_eq!(engine.mark_price_ticks(&BTC), Some(4_500_000 * 4 / 10));
        assert!(engine.account_view(7).unwrap().mark_available);
        // Only the next post: the one after is banded again.
        let back = marks("idx", 7, &[("BTC_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), back).await.1,
            ignored("BTC_USDT", "out_of_band")
        );
        println!("MARK_RELEASE_OK");
    }

    /// A confirmed post dropped as queue_full leaves the run in place: the
    /// next agreeing post is accepted at once.
    #[tokio::test]
    async fn a_dropped_confirmation_keeps_the_run() {
        let (base, engine, queues, _) = crashed_server(Duration::ZERO).await;
        for seq in 2..=3 {
            let post = marks("idx", seq, &[("BTC_USDT", CRASH)]);
            assert_eq!(
                post_marks(&base, Some(TOKEN), post).await.1,
                ignored("BTC_USDT", "out_of_band")
            );
        }
        let filler = MgmtCommand::MarkPrice {
            symbol: BTC,
            price_ticks: 4_500_000,
            notional_scale: 1_000_000,
            dispute_epoch: 0,
        };
        while queues.commands[0].push(filler).is_ok() {}
        let dropped = marks("idx", 4, &[("BTC_USDT", CRASH)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), dropped).await.1,
            ignored("BTC_USDT", "queue_full")
        );
        drain(&engine, &queues);
        let again = marks("idx", 5, &[("BTC_USDT", CRASH)]);
        assert_eq!(post_marks(&base, Some(TOKEN), again).await.1["accepted"], 1);
        println!("MARK_DROP_RUN_OK");
    }

    /// A seq beyond 2^53, or more than 10^12 above the source's last one,
    /// is refused so one bad post cannot lock a (source, symbol) pair.
    #[tokio::test]
    async fn a_runaway_seq_is_refused() {
        let (base, _engine, _queues, _) = mark_server(Duration::from_secs(3600)).await;
        let huge = marks("idx", u64::MAX, &[("BTC_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), huge).await.1,
            ignored("BTC_USDT", "bad_seq")
        );
        let over = marks("idx", (1 << 53) + 1, &[("BTC_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), over).await.1,
            ignored("BTC_USDT", "bad_seq")
        );
        assert_eq!(
            post_marks(&base, Some(TOKEN), marks("idx", 7, &[("BTC_USDT", PRICE)]))
                .await
                .1["accepted"],
            1
        );
        let leap = marks("idx", 7 + 1_000_000_000_001, &[("BTC_USDT", PRICE)]);
        assert_eq!(
            post_marks(&base, Some(TOKEN), leap).await.1,
            ignored("BTC_USDT", "bad_seq")
        );
        let step = marks("idx", 7 + 1_000_000_000_000, &[("BTC_USDT", PRICE)]);
        assert_eq!(post_marks(&base, Some(TOKEN), step).await.1["accepted"], 1);
        println!("MARK_SEQ_OK");
    }
}
