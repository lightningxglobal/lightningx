//! Public trading gateway runtime.

mod account_client;
mod signed;
mod aeron_io;
mod batch_metrics;
mod catalog;
mod mgmt_client;
mod rest;
mod revocation;
mod state;
mod session_policy;
use session_policy::Credential;
mod subscriptions;
mod websocket;

use aeron_io::*;
use revocation::*;
use state::*;
use websocket::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aeron_wrapper::{AeronClient, Error as AeronError};
use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use crossbeam_queue::ArrayQueue;
use dashmap::DashMap;
use fastwebsockets::{Frame as WsFrame, OpCode, upgrade};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot, watch};

use lightning_domain::user::user_service;
use lightning_infra::idle::Idle;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use lightning_transport::gateway_link::oms_aeron::{OmsPublication, subscribe};
use lightning_transport::gateway_link::oms_link::{
    Frame, FrameKind, MAX_PAYLOAD, OmsShardMap, RequestRoute, gateway_reply_stream,
    oms_command_stream,
};
use lightning_transport::trace;
use lightning_transport::wire::ws_sbe;

const LOG_TARGET: &str = "lightning_exchange::gateway";

const COMMAND_CAPACITY: usize = 65_536;
// A burst can queue an ACK and an OPEN for each in-flight order.
const REPLY_CAPACITY: usize = 65_536;
const REPLY_BATCH_BYTES: usize = 64 * 1024;

pub async fn run(addr: std::net::SocketAddr, id: u16, shard_count: u16) -> Result<()> {
    let shards = OmsShardMap::new(shard_count)?;
    let account = account_client::AccountClient::new(
        &std::env::var("GATEWAY_ACCOUNT_URL").unwrap_or_else(|_| "http://127.0.0.1:4030".into()), id
    )?;
    batch_metrics::start(id);
    let mgmt = mgmt_client::MgmtClient::from_env(shard_count)?.map(Arc::new);
    if mgmt.is_none() {
        tracing::warn!(target: LOG_TARGET, "GATEWAY_OMS_MGMT_TARGETS unset; transfer routes answer 503");
    }
    let api_keys = std::env::var("GATEWAY_AUTH_DATABASE_URL")
        .ok()
        .or_else(lightning_infra::db::database_url_from_env)
        .map(|url| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect_lazy(&url)
        })
        .transpose()?;
    let (_catalog, admission) = catalog::start().await?;
    if let Some(db)=&api_keys {lightning_domain::counter_shard::check_directory(db).await?;}
    session_policy::start(api_keys.as_ref(),id,account.clone()).await?;
    refresh_revocations().await;
    let epoch = uuid::Uuid::new_v4().as_u128() as u64;
    let gateway = Arc::new(Gateway {
        id,
        epoch: epoch.max(1),
        shards,
        next_connection: AtomicU64::new(1),
        commands: ArrayQueue::new(COMMAND_CAPACITY),
        connections: DashMap::new(),
        subscriptions: Default::default(),
        pending_rest: DashMap::new(),
        api_keys,
        admission,
    });
    tokio::spawn(gateway.clone().monitor(shard_count));
    trace::start(trace::Role::Gateway);
    let (sender_ready_tx, sender_ready_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("gateway-aeron-send".into())
        .spawn({
            let gateway = Arc::clone(&gateway);
            move || {
                if let Err(error) = run_sender(&gateway, shard_count, sender_ready_tx) {
                    tracing::error!(target: LOG_TARGET, %error, "gateway Aeron sender stopped");
                    std::process::exit(1);
                }
            }
        })?;
    let (receiver_ready_tx, receiver_ready_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("gateway-aeron-recv".into())
        .spawn({
            let gateway = Arc::clone(&gateway);
            move || {
                if let Err(error) = run_receiver(gateway, receiver_ready_tx) {
                    tracing::error!(target: LOG_TARGET, %error, "gateway Aeron receiver stopped");
                    std::process::exit(1);
                }
            }
        })?;
    sender_ready_rx.await.context("gateway sender startup")?;
    receiver_ready_rx
        .await
        .context("gateway receiver startup")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/api/pri/v1/ws", get(websocket))
        .with_state(gateway.clone())
        .merge(
            Router::new()
                .fallback(rest::forward)
                .with_state(rest::RestRouter::new(gateway, shard_count, mgmt, Some(account))),
        );
    tracing::info!(target: LOG_TARGET, %addr, gateway_id = id, "gateway listening");
    let router = router.layer(
        tower_http::cors::CorsLayer::new()
            .allow_origin(tower_http::cors::Any)
            .allow_methods(tower_http::cors::Any)
            .allow_headers(tower_http::cors::Any),
    );
    let router = lightning_limits::protect(router, lightning_limits::control::Reader::Private).await?;
    let nodelay = !matches!(
        std::env::var("GATEWAY_TCP_NODELAY")
            .or_else(|_| std::env::var("DESK_TCP_NODELAY"))
            .as_deref(),
        Ok("0" | "false")
    );
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "gateway accept failed");
                continue;
            }
        };
        stream.set_nodelay(nodelay)?;
        let router = router.clone();
        tokio::spawn(async move {
            use hyper_util::rt::{TokioExecutor, TokioIo};
            use hyper_util::server::conn::auto::Builder;
            use tower_service::Service;
            let service = hyper::service::service_fn(move |mut request: hyper::Request<hyper::body::Incoming>| {
                request.extensions_mut().insert(axum::extract::ConnectInfo(peer));
                let mut router = router.clone();
                async move { router.call(request).await }
            });
            let result = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(TokioIo::new(stream), service)
                .await;
            if let Err(error) = result {
                tracing::debug!(target: LOG_TARGET, %error, %peer, "gateway connection closed");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backpressured_command_precedes_the_rest_of_the_queue() {
        let gateway = Gateway {
            id: 1,
            epoch: 1,
            shards: OmsShardMap::new(1).unwrap(),
            next_connection: AtomicU64::new(1),
            commands: ArrayQueue::new(2),
            connections: DashMap::new(),
            subscriptions: Default::default(),
            pending_rest: DashMap::new(),
            api_keys: None,
            admission: Default::default(),
        };
        let route = RequestRoute::new(1, 1, 1, 1, 1).unwrap();
        assert!(gateway.submit(FrameKind::OrderCommand, route, vec![1]));
        assert!(gateway.submit(FrameKind::OrderCommand, route, vec![2]));

        let mut pending = None;
        let mut attempted = Vec::new();
        gateway
            .send_commands(&mut pending, |_, frame| {
                attempted.push(frame.payload()[0]);
                Err(AeronError::BackPressured)
            })
            .unwrap();
        assert_eq!(attempted, [1]);
        assert_eq!(gateway.commands.len(), 1);

        gateway
            .send_commands(&mut pending, |_, frame| {
                attempted.push(frame.payload()[0]);
                Ok(())
            })
            .unwrap();
        assert_eq!(attempted, [1, 1, 2]);
        assert!(pending.is_none());
        assert!(gateway.commands.is_empty());
    }

    pub(super) fn bare_gateway() -> Gateway {
        Gateway {
            id: 1,
            epoch: 1,
            shards: OmsShardMap::new(1).unwrap(),
            next_connection: AtomicU64::new(1),
            commands: ArrayQueue::new(4),
            connections: DashMap::new(),
            subscriptions: Default::default(),
            pending_rest: DashMap::new(),
            api_keys: None,
            admission: Default::default(),
        }
    }

    #[test]
    fn the_trace_id_leaves_in_the_frame_sent_to_the_oms() {
        let gateway = bare_gateway();
        let route = RequestRoute::new(1, 1, 1, 1, 1).unwrap();
        assert!(gateway.submit_traced(FrameKind::OrderCommand, route, vec![1], 77));
        assert!(gateway.submit(FrameKind::OrderCommand, route, vec![2]));
        let mut seen = Vec::new();
        gateway
            .send_commands(&mut None, |_, frame| {
                seen.push((frame.payload()[0], frame.trace_id()));
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, [(1, 77), (2, 0)]);
    }

    #[tokio::test]
    async fn two_local_sockets_share_one_subscription_and_only_origin_is_traced() {
        use lightning_transport::gateway_link::oms_link::ORDERS;
        let gateway = bare_gateway();
        let route = |id| RequestRoute::new(1, 1, id, 1, 7).unwrap();
        let mut receivers = vec![];
        for id in 1..=2 {
            let (tx, mut rx) = mpsc::channel(1);
            gateway.connections.insert(
                id,
                Connection {
                    expires: u64::MAX, credential:Credential::Legacy, _authorization:None,
                    user_id: 7,
                    outgoing: tx,
                    _lifetime: watch::channel(()).0,
                },
            );
            let apply = async {
                tokio::task::yield_now().await;
                let command = gateway.commands.pop().unwrap();
                assert_eq!(command.payload, [ORDERS]);
                gateway.applied(
                    &Frame::new(
                        FrameKind::SubscriptionApplied,
                        command.route,
                        &[ORDERS, 1, 0, 0, 0, 0, 0, 0, 0],
                    )
                    .unwrap(),
                );
            };
            assert!(
                tokio::join!(
                    gateway.configure(FrameKind::SessionOpen, route(id), ORDERS),
                    apply
                )
                .0
            );
            assert_eq!(rx.try_recv().unwrap().payload[0], ws_sbe::AUTH_OK);
            receivers.push(rx);
        }
        let event = Frame::new(FrameKind::UserEvent, route(1), &[ws_sbe::ORDER_UPDATE])
            .unwrap()
            .with_trace_id(42);
        gateway.fanout(&event);
        assert_eq!(receivers[0].try_recv().unwrap().trace_id, 42);
        assert_eq!(receivers[1].try_recv().unwrap().trace_id, 0);
        assert!(
            gateway
                .configure(FrameKind::SubscriptionSet, route(1), 0)
                .await
        );
        assert!(gateway.commands.is_empty());
        let refused = ws_sbe::encode_cancel_rejected(42, lightning_model::OrderReason::OrderNotLive);
        gateway.fanout(&Frame::new(FrameKind::UserEvent, route(1), &refused).unwrap());
        assert!(receivers[0].try_recv().is_err());
        assert_eq!(receivers[1].try_recv().unwrap().payload, refused);
        gateway.fanout(&event);
        assert!(receivers[0].try_recv().is_err());
        gateway.fanout(&event);
        assert!(!gateway.connections.contains_key(&2));
        assert!(gateway.connections.contains_key(&1));
    }

    #[test]
    fn a_reply_reaches_its_connection_with_the_trace_id() {
        let gateway = bare_gateway();
        let (tx, mut rx) = mpsc::channel::<Reply>(4);
        let (lifetime, _watch) = watch::channel(());
        gateway.connections.insert(
            9,
            Connection {
                expires: u64::MAX, credential:Credential::Legacy, _authorization:None,
                user_id: 5,
                outgoing: tx,
                _lifetime: lifetime,
            },
        );
        let route = RequestRoute::new(1, 1, 9, 3, 5).unwrap();
        gateway.reply_traced(route, vec![4, 5], 88);
        gateway.reply(route, vec![6]);
        let first = rx.try_recv().unwrap();
        assert_eq!((first.payload.to_vec(), first.trace_id), (vec![4, 5], 88));
        let second = rx.try_recv().unwrap();
        assert_eq!((second.payload.to_vec(), second.trace_id), (vec![6], 0));
    }
}
