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
    pub(super) marks: Arc<super::marks::Marks>,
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
        json!({"status": "ok", "service": "oms", "shard": ctx.shard, "marks_fresh": ctx.marks.all_fresh(&ctx.engine)}),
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
    client_transfer_id: Option<String>,
    user_id: i64,
    limit: Option<i64>,
}

async fn list_transfers(State(ctx): State<Arc<Ctx>>, Query(q): Query<UserQuery>) -> Response {
    if let Err(response) = ctx.owned(q.user_id) {
        return response;
    }
    if let Some(key) = q.client_transfer_id {
        let row = sqlx::query_as::<_, lightning_storage::pg::transfer_repository::TransferRow>(
            "SELECT id,user_id,trading_account_no,asset,direction,amount_atoms,status,reject_reason,
             client_transfer_id,created_at,finished_at FROM transfers WHERE user_id=$1 AND client_transfer_id=$2",
        ).bind(q.user_id).bind(key).fetch_optional(&ctx.db).await;
        return match row {
            Ok(Some(row)) => {
                let mut receipt = transfer_json(&row);
                receipt["transfer_id"] = json!(row.id.to_string());
                receipt["account"] = json!(row.user_id.to_string());
                receipt["asset"] = json!(row.asset);
                receipt["atoms"] = json!(row.amount_atoms.to_string());
                Json(receipt).into_response()
            }
            Ok(None) => error(StatusCode::NOT_FOUND, "transfer receipt unavailable"),
            Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "receipt lookup failed"),
        };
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

async fn overview(State(ctx): State<Arc<Ctx>>, Query(q): Query<UserQuery>) -> Response {
    if let Err(response) = ctx.owned(q.user_id) {
        return response;
    }
    if !ctx.engine.accounts.contains_key(&q.user_id) {
        return error(StatusCode::NOT_FOUND, "trading account is not loaded");
    }
    let account = trading_account_json(&ctx.engine, q.user_id);
    let positions = crate::entry::rest::position_views(&ctx.engine, q.user_id, |_| true);
    Json(json!({"account_id":q.user_id.to_string(),"shard":ctx.shard,"account":account,"positions":positions})).into_response()
}

async fn catalog_status(State(ctx): State<Arc<Ctx>>) -> Response {
    match &ctx.marks.catalog {
        Some(c) => Json(c.status()).into_response(),
        None => error(StatusCode::SERVICE_UNAVAILABLE, "catalog disabled"),
    }
}

fn router(ctx: Arc<Ctx>, token: Arc<str>) -> Router {
    Router::new()
        .route("/mgmt/v1/health", get(health))
        .route("/mgmt/v1/catalog/status", get(catalog_status))
        .route(
            "/mgmt/v1/transfers",
            get(list_transfers).post(create_transfer),
        )
        .route("/mgmt/v1/overview", get(overview))
        .route("/mgmt/v1/trading-account", get(trading_account))
        .route("/mgmt/v1/mark-prices", get(super::marks::get_marks))
        .route("/mgmt/v1/mark-prices/:symbol/reference", delete(super::marks::release_reference))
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
pub(super) async fn run(config: Config, state: AppState, queues: MgmtQueues, database_url: String,
    marks: Arc<super::marks::Marks>) {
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
        let marks = Arc::new(Marks::new("BTC_USDT"));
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
        let receipt: Value = get(format!("/mgmt/v1/transfers?user_id={user}&client_transfer_id=in-1"), TOKEN)
            .await.unwrap().json().await.unwrap();
        assert_eq!(receipt["atoms"], "600");
        assert_eq!(receipt["direction"], "to_trading");
        assert_eq!(receipt["account"], user.to_string());
        assert_eq!(receipt["status"], "pending");
        let absent = get(format!("/mgmt/v1/transfers?user_id={user}&client_transfer_id=missing"), TOKEN).await.unwrap();
        assert_eq!(absent.status(), StatusCode::NOT_FOUND);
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
        let overview: Value = get(format!("/mgmt/v1/overview?user_id={user}"), TOKEN)
            .await.unwrap().json().await.unwrap();
        assert_eq!(overview["account"], account);
        assert_eq!(overview["positions"], json!([]));
        assert_eq!(overview["shard"], shard);
        assert_eq!(get(format!("/mgmt/v1/overview?user_id={foreign}"), TOKEN)
            .await.unwrap().status(), StatusCode::MISDIRECTED_REQUEST);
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

    #[tokio::test]
    async fn mark_management_allows_read_and_reference_reset_only() {
        let queues = MgmtQueues::new(1);
        let ctx = Arc::new(Ctx {
            transfers: Arc::new(TransferService::new(crate::gateway_link::new_user_locks(), Default::default())),
            engine: RiskEngine::new(),
            db: PgPool::connect_lazy("postgres://user:password@localhost:5432/mydb").unwrap(),
            dispatch: Arc::new(Dispatch {
                commands: queues.commands,
                config: Config::for_tests(0, 1, 1),
                waiters: Waiters::default(),
            }),
            shard: 0,
            shards: OmsShardMap::new(1).unwrap(),
            marks: Arc::new(Marks::new("BTC_USDT")),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mgmt/v1/mark-prices", listener.local_addr().unwrap());
        let (stop, stopping) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, router(ctx, TOKEN.into())).with_graceful_shutdown(async {
                let _ = stopping.await;
            }).await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let reset = format!("{url}/UNKNOWN/reference");
        assert_eq!(
            client.delete(&reset).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
        );
        assert_eq!(
            client.delete(reset).bearer_auth(TOKEN).send().await.unwrap().status(),
            StatusCode::NOT_FOUND,
        );
        let reset = format!("{url}/BTC_USDT/reference");
        let response = client.delete(reset).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), json!({"released": "BTC_USDT"}));
        let response = client.post(&url).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let response = client.get(url).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let marks = response.json::<Value>().await.unwrap();
        assert_eq!(marks, json!({"marks": [], "marks_fresh": false}));
        drop(client);
        stop.send(()).unwrap();
        server.await.unwrap();
    }
}
