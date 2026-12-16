use axum::{
    Json, Router,
    extract::{Query, Request, State},
    response::{IntoResponse, Response},
    routing::get,
};
use dashmap::DashMap;
use fastwebsockets::{Frame, OpCode, upgrade};
use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use lightning_oms::conn::write_actor::{WriteActorPool, WsCtrl};
use lightning_oms::entry::rest::MarketFanout;
use lightning_transport::aeron::aeron_channels::{
    DEPTH_STREAM, DEPTH50_STREAM, LEVEL2_STREAM, TRADE_STREAM, aeron_dir, depth_channel,
    trade_channel,
};
use lightning_transport::aeron::aeron_transport::{
    DeskDepthMsg, DeskDepthSubscriber, DeskTradeSubscriber,
};
use lightning_transport::wire::ws_sbe;
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use tokio::io as tio;
use tokio::sync::mpsc;
use tower_http::cors::{Any, CorsLayer};

mod aeron_feed;
mod bbo;
mod catalog;
mod conn;
mod market;
mod prices;
mod rest;
mod subscribe;

use aeron_feed::*;
use conn::*;
use market::*;
use rest::*;
use subscribe::*;

#[derive(Clone)]
struct AppState {
    prices: prices::Cache,
    market_fanout: Arc<MarketFanout>,
    last_depth: Arc<DashMap<String, bbo::CachedDepth>>,
    last_ticker: Arc<DashMap<String, Arc<[u8]>>>,
    write_pool: Arc<WriteActorPool>,
    read_pool: Arc<PublicReadActorPool>,
    klines: Arc<KlineCache>,
    fallback: Option<Arc<Fallback>>,
}

async fn ws_handler(State(state): State<AppState>, mut req: Request) -> Response {
    let access = req.extensions_mut().remove::<lightning_limits::Access>();
    let (response, fut) = match upgrade::upgrade(&mut req) {
        Ok(v) => v,
        Err(e) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                format!("WS upgrade rejected: {e}"),
            )
                .into_response();
        }
    };
    tokio::spawn(async move {
        let Ok(mut socket) = fut.await else {
            return;
        };
        socket.set_writev(true);
        socket.set_auto_close(false);
        socket.set_auto_pong(false);

        static CONN_ID_GEN: AtomicU64 = AtomicU64::new(1);
        let conn_id = CONN_ID_GEN.fetch_add(1, Ordering::Relaxed);
        let (ws_read, ws_write) = socket.split(tio::split);
        let Some((personal_tx, ctrl_tx)) =
            state
                .write_pool
                .register(ws_write, market_ws_queue_cap(), None)
        else {
            return;
        };
        let subscriptions = Arc::new(RwLock::new(HashSet::new()));
        let read_pool = state.read_pool.clone();
        read_pool.register(PublicReadConn {
            access,
            conn_id,
            ws_read,
            state,
            personal_tx,
            ctrl_tx,
            subscriptions,
        });
    });
    response.map(|_| axum::body::Body::empty())
}

fn market_ws_queue_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("MARKET_WS_QUEUE_CAP")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096)
    })
}

fn unix_now_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

fn unix_now_secs() -> i64 {
    (unix_now_micros() / 1_000_000) as i64
}

/// Trades can only arrive once the Aeron subscription is connected, which
/// happens shortly after startup. Bars that open inside this margin are
/// treated as not fully observed and are left to the data service.
const LIVE_START_MARGIN_SECS: i64 = 2;

fn router(state: AppState) -> Router {
    let public = Router::new()
        .route("/ws", get(ws_handler))
        .route("/market-trades", get(handle_trade_history))
        .route("/agg-trades", get(handle_trade_history))
        .route("/funding-history", get(handle_trade_history))
        .route("/funding-samples", get(handle_trade_history))
        .route("/funding", get(prices::funding))
        .route("/prices", get(prices::snapshot))
        .route("/tickers", get(handle_tickers))
        .route("/klines", get(handle_klines));
    Router::new()
        .nest("/api/pub/v1", public)
        .route(
            "/health",
            get(|| async { Json(json!({"status": "ok", "service": "market-data-gateway"})) }),
        )
        .with_state(state)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    lightning_infra::util::install_panic_hook();

    let catalog = catalog::router().await?;
    let read_pool = Arc::new(PublicReadActorPool::new());
    let market_fanout = Arc::new(MarketFanout::new_with_actors(read_pool.market_senders()));
    let state = AppState {
        prices: Default::default(),
        market_fanout,
        last_depth: Arc::new(DashMap::new()),
        last_ticker: Arc::new(DashMap::new()),
        write_pool: Arc::new(WriteActorPool::new()),
        read_pool,
        klines: Arc::new(KlineCache::new(unix_now_secs() + LIVE_START_MARGIN_SECS)),
        fallback: Fallback::from_env().map(Arc::new),
    };

    // Receive first, then load history in the background: history covers
    // bars that opened before we started receiving, live trades the rest.
    let (history_tx, history_rx) = std::sync::mpsc::channel();
    spawn_aeron_public_loop(state.clone(), history_rx)?;
    if let (Some(url), Some(listed)) = (catalog.risk_feed_grpc_url, catalog.symbols.clone()) {
        prices::spawn(url, listed, state.clone())?;
    }
    match (&state.fallback, catalog.symbols) {
        (Some(fb), Some(symbols)) => spawn_seeder(
            fb.clone(),
            state.klines.clone(),
            history_tx,
            std::time::Duration::from_secs(5),
            symbols,
        ),
        (_, None) => (),
        (None, _) => tracing::warn!("MARKET_DATA_FALLBACK_URL is empty: no market history"),
    }

    let port = std::env::var("MARKET_DATA_PORT").unwrap_or_else(|_| "4010".to_string());
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    let internal_bbo = std::env::var("MARKET_BBO_ADDR")
        .ok()
        .filter(|addr| !addr.is_empty());
    let app = router(state.clone()).merge(catalog.public).layer(cors);
    let app = lightning_limits::protect(app, lightning_limits::control::Reader::Public).await?.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let addr = lightning_catalog::internal_addr(
        &std::env::var("MARKET_DATA_ADDR").unwrap_or_else(|_| format!("127.0.0.1:{port}")),
    )?;
    tracing::info!("Market Data Gateway listening on {addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    if let Some(address) = internal_bbo {
        let address = lightning_catalog::internal_addr(&address)?;
        let internal = tokio::net::TcpListener::bind(address).await?;
        tracing::info!(addr = %internal.local_addr()?, "Internal BBO listening");
        tokio::try_join!(async { axum::serve(listener, app).await }, async {
            axum::serve(internal, bbo::router(state).merge(catalog.internal)).await
        },)?;
    } else {
        axum::serve(listener, app).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{PublicClientMsg, is_public_channel, market_channel};
    use lightning_transport::wire::ws_sbe;

    #[test]
    fn parse_subscribe_message() {
        let msg = PublicClientMsg::parse(
            r#"{"type":"subscribe","channels":["depth.BTC_USDT","ticker.BTC_USDT"]}"#,
        )
        .unwrap();
        match msg {
            PublicClientMsg::Subscribe { channels } => {
                assert_eq!(channels, vec!["depth.BTC_USDT", "ticker.BTC_USDT"]);
            }
            _ => panic!("expected subscribe"),
        }
    }

    #[test]
    fn public_channel_filter_rejects_private_names() {
        assert!(is_public_channel("depth.BTC_USDT"));
        assert!(is_public_channel("trades.BTC_USDT"));
        assert!(is_public_channel("agg_trades.BTC_USDT"));
        assert!(!is_public_channel("orders"));
        assert!(!is_public_channel("balance"));
    }

    #[test]
    fn market_channel_maps_sbe_frames() {
        assert_eq!(
            market_channel(&ws_sbe::encode_trade(1.0, 2.0, 0, 123, "BTC_USDT", 7)),
            Some("trades.BTC_USDT".to_string())
        );
        assert_eq!(
            market_channel(&ws_sbe::encode_depth(
                123,
                "ETH_USDT",
                &[(1.0, 2.0)],
                &[(3.0, 4.0)]
            )),
            Some("depth.ETH_USDT".to_string())
        );
    }
}

#[test]
fn routes_combined_price_updates_without_symbol_truncation() {
    let bytes = prices::encode("LONGTOKEN_USDT", 100, 102);
    assert_eq!(
        market_channel(&bytes).as_deref(),
        Some("prices.LONGTOKEN_USDT")
    );
    assert!(is_public_channel("prices.BTC_USDT"));
}
