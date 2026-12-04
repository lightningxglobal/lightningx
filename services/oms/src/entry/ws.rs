use lightning_storage::pg::account_repository::AccountRepository;
use crate::entry::rest::AppState;
use lightning_domain::counter_shard::owner_shard_for_user_id;
use lightning_domain::money::{AccountBalance, AmountAtoms};
use crate::conn::read_actor::{ConnMarketInfo, ReadConn};
use lightning_matching_core::engine::{MatchingEngine, OrderStatus};
use lightning_matching_core::order::{Order, Side, TimeInForce};
use lightning_storage::order_state::{
    db_status_from_engine, maker_ws_status_from_db_status, ws_status_from_engine,
};
use lightning_transport::aeron::counter_forward::{
    CounterForwardCancel, CounterForwardMsg, CounterForwardNewOrder, CounterForwardOrderMeta,
};
use lightning_transport::gateway_link::ws_reply::WsReplySender;
use lightning_domain::user::user_service;
use lightning_transport::wire::ws_sbe;
use axum::extract::{Request, State};
use axum::response::Response;
use dashmap::DashMap as ActorConnMap;
use dashmap::DashMap;
use fastwebsockets::{upgrade, Frame, OpCode};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io as tio;
use tokio::sync::mpsc;

fn try_freeze_cache(
    cache: &crate::entry::rest::AccountCache,
    user_id: i64,
    asset: &str,
    amount: f64,
) -> bool {
    if amount <= 0.0 {
        return true;
    }
    let Some(mut entry) = cache.get_mut(&user_id) else {
        return false;
    };
    let Some(kv) = entry.get_mut(asset) else {
        return false;
    };
    let Ok(amount_atoms) = AmountAtoms::from_f64_round(amount) else {
        return false;
    };
    kv.try_freeze_atoms(amount_atoms.atoms())
}

fn release_cache_frozen(cache: &crate::entry::rest::AccountCache, user_id: i64, asset: &str, amount: f64) {
    if amount <= 0.0 {
        return;
    }
    if let Some(mut entry) = cache.get_mut(&user_id) {
        if let Some(kv) = entry.get_mut(asset) {
            if let Ok(amount_atoms) = AmountAtoms::from_f64_round(amount) {
                kv.release_atoms(amount_atoms.atoms());
            }
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

fn wrong_counter_shard_message(user_id: i64, desk_id: u16) -> String {
    let owner = lightning_domain::counter_shard::owner_shard_for_user_id(user_id);
    format!(
        "wrong counter shard: user_id={} owner_shard_id={} desk_id={}",
        user_id, owner, desk_id
    )
}

#[inline]
fn is_user_owned_by_this_desk(state: &AppState, user_id: i64) -> bool {
    lightning_domain::counter_shard::is_user_owned_by_desk(user_id, state.desk_id)
}

#[inline]
fn ws_status_to_byte(status: lightning_storage::order_state::WsOrderStatus) -> u8 {
    use lightning_storage::order_state::WsOrderStatus;
    match status {
        WsOrderStatus::Open => ws_sbe::WS_STATUS_OPEN,
        WsOrderStatus::Partial | WsOrderStatus::PartialFill => ws_sbe::WS_STATUS_PARTIAL_FILL,
        WsOrderStatus::Filled => ws_sbe::WS_STATUS_FILLED,
        WsOrderStatus::Canceled => ws_sbe::WS_STATUS_CANCELED,
        WsOrderStatus::Rejected => ws_sbe::WS_STATUS_REJECTED,
    }
}

fn ws_place_profile_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("WS_PLACE_PROFILE")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

fn ws_push_bal_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("WS_PUSH_BAL")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

fn ws_inline_order_submitted_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("WS_INLINE_ORDER_SUBMITTED")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

fn ws_personal_queue_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("WS_PERSONAL_QUEUE_CAP")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096)
    })
}

fn aeron_cmd_latency_cap() -> Option<usize> {
    static CAP: OnceLock<Option<usize>> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("AERON_CMD_LATENCY_CAP")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&v| v > 0)
    })
}

// ─── Client → Server message types ───────────────────────────────────────────
// Parse from raw Value to avoid serde internal-tag conflict with a field also named "type".

#[derive(Debug)]
enum ClientMsg {
    Auth {
        token: String,
    },
    ApiKeyAuth {
        api_key: String,
        /// Present together → signed auth (HMAC-SHA256(secret, timestamp)).
        timestamp: Option<String>,
        signature: Option<String>,
    },
    Subscribe {
        channels: Vec<String>,
    },
    Unsubscribe {
        channels: Vec<String>,
    },
    PlaceOrder {
        client_order_id: String,
        symbol: String,
        side: String,
        order_type: String,
        time_in_force: Option<String>,
        price: Option<f64>,
        qty: f64,
    },
    PlaceOrders {
        batch_id: String,
        orders: Vec<serde_json::Value>,
    },
    CancelOrder {
        order_id: i64,
    },
    BatchCancel {
        order_ids: Vec<i64>,
    },
    CancelSymbol {
        symbol: String,
    },
    CancelAll,
    Ping,
}

impl ClientMsg {
    fn parse(text: &str) -> Option<Self> {
        if matches!(json_str_field(text, "type"), Some("place_order")) {
            if let Some(msg) = parse_place_order_fast(text) {
                return Some(msg);
            }
        }
        if matches!(json_str_field(text, "type"), Some("cancel_order")) {
            if let Some(order_id) = json_i64_field(text, "order_id") {
                return Some(ClientMsg::CancelOrder { order_id });
            }
        }

        let v: Value = serde_json::from_str(text).ok()?;
        let t = v.get("type")?.as_str()?;
        match t {
            "auth" => Some(ClientMsg::Auth {
                token: v.get("token")?.as_str()?.to_owned(),
            }),
            "auth_key" => Some(ClientMsg::ApiKeyAuth {
                api_key: v.get("api_key")?.as_str()?.to_owned(),
                timestamp: v
                    .get("timestamp")
                    .and_then(|x| x.as_str())
                    .map(str::to_owned),
                signature: v
                    .get("signature")
                    .and_then(|x| x.as_str())
                    .map(str::to_owned),
            }),
            "subscribe" => {
                let channels = v
                    .get("channels")?
                    .as_array()?
                    .iter()
                    .filter_map(|c| c.as_str().map(|s| s.to_owned()))
                    .collect();
                Some(ClientMsg::Subscribe { channels })
            }
            "unsubscribe" => {
                let channels = v
                    .get("channels")?
                    .as_array()?
                    .iter()
                    .filter_map(|c| c.as_str().map(|s| s.to_owned()))
                    .collect();
                Some(ClientMsg::Unsubscribe { channels })
            }
            "place_order" => Some(ClientMsg::PlaceOrder {
                client_order_id: v.get("client_order_id")?.as_str()?.to_owned(),
                symbol: v.get("symbol")?.as_str()?.to_owned(),
                side: v.get("side")?.as_str()?.to_owned(),
                order_type: v
                    .get("order_type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("limit")
                    .to_owned(),
                // Optional separate time_in_force field (e.g. "GTC", "IOC", "FOK").
                // Takes effect only when order_type is "limit" or "gtc".
                time_in_force: v
                    .get("time_in_force")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_ascii_lowercase()),
                price: v.get("price").and_then(|p| p.as_f64()),
                qty: v.get("qty").or_else(|| v.get("quantity"))?.as_f64()?,
            }),
            "place_orders" => {
                let batch_id = v
                    .get("batch_id")
                    .and_then(|b| b.as_str())
                    .unwrap_or("")
                    .to_owned();
                let orders = v
                    .get("orders")
                    .and_then(|a| a.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(ClientMsg::PlaceOrders { batch_id, orders })
            }
            "cancel_order" => Some(ClientMsg::CancelOrder {
                order_id: v.get("order_id")?.as_i64()?,
            }),
            "batch_cancel" => {
                let ids = v
                    .get("order_ids")?
                    .as_array()?
                    .iter()
                    .filter_map(|x| x.as_i64())
                    .collect();
                Some(ClientMsg::BatchCancel { order_ids: ids })
            }
            "cancel_symbol" => Some(ClientMsg::CancelSymbol {
                symbol: v.get("symbol")?.as_str()?.to_owned(),
            }),
            "cancel_all" => Some(ClientMsg::CancelAll),
            "ping" => Some(ClientMsg::Ping),
            _ => None,
        }
    }

    fn parse_binary(bytes: &[u8]) -> Option<Self> {
        let msg_type = *bytes.first()?;
        match msg_type {
            ws_sbe::CLIENT_PLACE_ORDER => {
                let (coid, sym, side_byte, tif_byte, price_ticks, quantity_lots) =
                    ws_sbe::decode_client_place_order(bytes)?;
                let symbol = ws_sbe::sym8_to_str(&sym).to_owned();
                let side = match side_byte {
                    0 => "buy",
                    1 => "sell",
                    _ => return None,
                }
                .to_owned();
                let (order_type, time_in_force) = match tif_byte {
                    0 => ("limit".to_owned(), None),
                    1 => ("ioc".to_owned(), None),
                    2 => ("fok".to_owned(), None),
                    3 => ("post_only".to_owned(), None),
                    _ => return None,
                };
                // Convert ticks/lots back to f64 so the shared PlaceOrder handler
                // can validate + route. The round-trip is lossless for tick-aligned values.
                let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);
                let price = if price_ticks == 0 {
                    None
                } else {
                    Some(rules.ticks_to_price(price_ticks))
                };
                let qty = rules.lots_to_quantity(quantity_lots);
                Some(ClientMsg::PlaceOrder {
                    client_order_id: coid.to_string(),
                    symbol,
                    side,
                    order_type,
                    time_in_force,
                    price,
                    qty,
                })
            }
            ws_sbe::CLIENT_CANCEL_ORDER => {
                let order_id = ws_sbe::decode_client_cancel_order(bytes)?;
                Some(ClientMsg::CancelOrder { order_id })
            }
            ws_sbe::CLIENT_PING => Some(ClientMsg::Ping),
            _ => None,
        }
    }
}

fn parse_place_order_fast(text: &str) -> Option<ClientMsg> {
    Some(ClientMsg::PlaceOrder {
        client_order_id: json_str_field(text, "client_order_id")?.to_owned(),
        symbol: json_str_field(text, "symbol")?.to_owned(),
        side: json_str_field(text, "side")?.to_owned(),
        order_type: json_str_field(text, "order_type")
            .unwrap_or("limit")
            .to_owned(),
        time_in_force: json_str_field(text, "time_in_force").map(|s| s.to_ascii_lowercase()),
        price: json_f64_field(text, "price"),
        qty: json_f64_field(text, "qty").or_else(|| json_f64_field(text, "quantity"))?,
    })
}

fn json_str_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let key_pos = find_json_key(text, key)?;
    let mut rest = &text[key_pos + key.len() + 2..];
    rest = rest.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn json_f64_field(text: &str, key: &str) -> Option<f64> {
    let key_pos = find_json_key(text, key)?;
    let mut rest = &text[key_pos + key.len() + 2..];
    rest = rest.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    rest[..end].parse().ok()
}

fn json_i64_field(text: &str, key: &str) -> Option<i64> {
    let key_pos = find_json_key(text, key)?;
    let mut rest = &text[key_pos + key.len() + 2..];
    rest = rest.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '-'))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    rest[..end].parse().ok()
}

fn find_json_key(text: &str, key: &str) -> Option<usize> {
    let mut start = 0;
    loop {
        let pos = text[start..].find('"')? + start;
        let after_quote = pos + 1;
        let after_key = after_quote + key.len();
        if text[after_quote..].starts_with(key) && text[after_key..].starts_with('"') {
            return Some(pos);
        }
        start = after_quote;
    }
}

// ─── Per-connection session state ─────────────────────────────────────────────

struct WsSession {
    user_id: Option<i64>,
    subscribed: HashSet<String>,
}

impl WsSession {
    fn new() -> Self {
        Self {
            user_id: None,
            subscribed: HashSet::new(),
        }
    }
}

// ─── Upgrade handler ──────────────────────────────────────────────────────────

pub async fn ws_handler(State(state): State<AppState>, mut req: Request) -> Response {
    // A non-WS GET (e.g. curl, health probe) hits the same /ws route — never
    // panic on bad-shape requests. Return 400 instead so a stray client can't
    // take down the entire desk-server (we measured one curl request crashing
    // the whole process via this expect()).
    let (response, fut) = match upgrade::upgrade(&mut req) {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("WS upgrade rejected: {e}");
            return Response::builder()
                .status(400)
                .body(axum::body::Body::from(format!("WS upgrade rejected: {e}")))
                .unwrap();
        }
    };
    tokio::spawn(async move {
        match fut.await {
            Ok(mut socket) => {
                use std::sync::atomic::{AtomicU64, Ordering};
                static CONN_ID_GEN: AtomicU64 = AtomicU64::new(1);
                let conn_id = CONN_ID_GEN.fetch_add(1, Ordering::Relaxed);

                let batch_limit = crate::conn::write_actor::ws_write_batch_limit();
                let queue_cap = ws_personal_queue_cap();
                let (ws_read, registration) = if batch_limit == 1 {
                    socket.set_writev(true);
                    socket.set_auto_close(false);
                    socket.set_auto_pong(false);
                    let (read, write) = socket.split(tio::split);
                    let registration =
                        state.write_pool.register(write, queue_cap, state.tracer.clone());
                    (read, registration)
                } else {
                    let (read, write) = tio::split(socket.into_inner());
                    let (mut read, _) = fastwebsockets::after_handshake_split(
                        read,
                        tio::sink(),
                        fastwebsockets::Role::Server,
                    );
                    read.set_auto_close(false);
                    read.set_auto_pong(false);
                    let registration = state.write_pool.register_batched(
                        write,
                        batch_limit,
                        queue_cap,
                        state.tracer.clone(),
                    );
                    (read, registration)
                };
                let Some((personal_tx, ctrl_tx)) = registration else {
                    return;
                };
                let subscriptions = Arc::new(RwLock::new(HashSet::new()));
                state.read_pool.register(ReadConn {
                    conn_id,
                    ws_read,
                    state: state.clone(),
                    personal_tx,
                    ctrl_tx,
                    subscriptions,
                });
            }
            Err(e) => tracing::error!("WS upgrade error: {e}"),
        }
    });
    response.map(|_| axum::body::Body::empty())
}

// ─── Socket loop ──────────────────────────────────────────────────────────────

pub async fn read_conn_loop(
    conn: ReadConn,
    actor_conns: Arc<ActorConnMap<u64, ConnMarketInfo>>,
    actor_sub_count: Arc<std::sync::atomic::AtomicUsize>,
) {
    let ReadConn {
        conn_id,
        mut ws_read,
        state,
        personal_tx,
        ctrl_tx,
        subscriptions,
    } = conn;

    // send_fn: required by WebSocketRead::read_frame API but never called
    // because auto_close=false and auto_pong=false suppress all auto-sends.
    let mut noop_send =
        |_frame: Frame<'static>| std::future::ready(Ok::<(), fastwebsockets::WebSocketError>(()));

    let mut session = WsSession::new();
    let reply_sender = WsReplySender::Tokio(personal_tx.clone());

    let mut market_registered = false;

    // ── Heartbeat ────────────────────────────────────────────────────────────
    // Send a WS-level Ping every 30s; kick if no Pong received by the next
    // interval. Jitter based on conn_id spreads 20K timers evenly across
    // the full 30s window, preventing thundering-herd wakeups.
    const PING_INTERVAL: Duration = Duration::from_secs(30);
    let jitter = Duration::from_millis(conn_id % 30_000);
    let mut ping_interval = {
        let start = tokio::time::Instant::now() + jitter;
        tokio::time::interval_at(start, PING_INTERVAL)
    };
    let mut waiting_pong = false;

    'conn: loop {
        tokio::select! {
            biased;

            // Incoming message from client — reads drive all control flow.
            frame = ws_read.read_frame(&mut noop_send) => {
                match frame {
                    Ok(frame) => match frame.opcode {
                        OpCode::Text => {
                            let text = match std::str::from_utf8(&frame.payload) {
                                Ok(t) => t,
                                Err(_) => continue 'conn,
                            };
                            let msg = match ClientMsg::parse(text) {
                                Some(m) => m,
                                None => {
                                    let _ = personal_tx.try_send((ws_sbe::encode_error("Invalid message format"), 0));
                                    continue 'conn;
                                }
                            };
                            let was_subscribed = !session.subscribed.is_empty();
                            if let Some(reply) = handle_client_message(
                                msg, &mut session, &state, &reply_sender, None,
                            ).await {
                                if !enqueue_inline_reply(&personal_tx, reply).await {
                                    break 'conn;
                                }
                            }
                            if let Ok(mut subs) = subscriptions.write() {
                                *subs = session.subscribed.clone();
                            }
                            let now_subscribed = !session.subscribed.is_empty();
                            if !was_subscribed && now_subscribed {
                                actor_sub_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                state.market_fanout.increment_subscriber();
                                market_registered = true;
                            } else if was_subscribed && !now_subscribed {
                                actor_sub_count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                                state.market_fanout.decrement_subscriber();
                                market_registered = false;
                            }
                        }
                        OpCode::Binary => {
                            let msg = match ClientMsg::parse_binary(&frame.payload) {
                                Some(m) => m,
                                None => continue 'conn,
                            };
                            if let Some(reply) = handle_client_message(
                                msg, &mut session, &state, &reply_sender, None,
                            ).await {
                                if !enqueue_inline_reply(&personal_tx, reply).await {
                                    break 'conn;
                                }
                            }
                        }
                        OpCode::Ping => {
                            // Forward Pong via write actor channel.
                            let _ = ctrl_tx.try_send(crate::conn::write_actor::WsCtrl::Pong(
                                frame.payload.to_vec(),
                            ));
                        }
                        // Client's Pong in response to our heartbeat Ping.
                        OpCode::Pong => {
                            waiting_pong = false;
                        }
                        OpCode::Close => break 'conn,
                        _ => {}
                    }
                    Err(_) => break 'conn,
                }
            }

            // Heartbeat tick: send Ping; kick if previous Ping was not answered.
            _ = ping_interval.tick() => {
                if waiting_pong {
                    // Client missed the previous ping — consider it dead.
                    tracing::debug!(conn_id, "heartbeat timeout, closing connection");
                    break 'conn;
                }
                let _ = ctrl_tx.try_send(crate::conn::write_actor::WsCtrl::Ping);
                waiting_pong = true;
            }

        }
    }

    // Dropping personal_tx + ctrl_tx signals write_conn_loop to exit cleanly.

    // Remove from actor's market registry so the actor stops sending to this conn.
    actor_conns.remove(&conn_id);
    if market_registered {
        actor_sub_count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        state.market_fanout.decrement_subscriber();
    }
    if let Some(uid) = session.user_id {
        state.user_tx.unregister(uid);
    }
}

fn best_opposing_from_depth(state: &AppState, symbol: &str, side: &str) -> Option<f64> {
    let buf = state.last_depth.get(symbol)?;
    let want_ask = side == "buy";
    ws_sbe::decode_best_price(&buf, want_ask)
}

const MARKET_RISK_DEPTH_LEVELS: usize = 256;

fn market_price_band_from_levels(levels: &[(i64, i64)], requested_lots: i64) -> Option<(i64, i64)> {
    if requested_lots <= 0 {
        return None;
    }
    let best = levels.first()?.0;
    let mut remaining = requested_lots;
    for &(price, qty) in levels {
        if price <= 0 || qty <= 0 {
            return None;
        }
        remaining -= qty;
        if remaining <= 0 {
            return Some((best, price));
        }
    }
    None
}

pub(crate) fn market_price_band_ticks(
    state: &AppState,
    engine: Option<&Arc<Mutex<MatchingEngine>>>,
    symbol: &str,
    side: Side,
    requested_lots: i64,
    rules: lightning_domain::symbol_rules::SymbolRules,
) -> Option<(i64, i64)> {
    if let Some(engine) = engine {
        let mut levels = [(0, 0); MARKET_RISK_DEPTH_LEVELS];
        let count = engine
            .lock()
            .unwrap()
            .fill_top_levels(side == Side::Sell, &mut levels);
        return market_price_band_from_levels(&levels[..count], requested_lots);
    }
    let depth = state.last_depth.get(symbol)?;
    let requested_qty = rules.lots_to_quantity(requested_lots);
    let (best, protection) =
        ws_sbe::decode_market_price_band(&depth, side == Side::Buy, requested_qty)?;
    Some((
        rules.price_to_ticks(best).ok()?,
        rules.price_to_ticks(protection).ok()?,
    ))
}

// ─── Per-message handler ──────────────────────────────────────────────────────

// Wait only on this connection's writer when its reply queue is full.
async fn enqueue_inline_reply(tx: &mpsc::Sender<(Vec<u8>, u64)>, reply: Vec<u8>) -> bool {
    tx.send((reply, 0)).await.is_ok()
}

/// Run an authenticated command received on the OMS's internal route.
pub async fn handle_oms_order(
    user_id: i64,
    packet: &[u8],
    state: &AppState,
    personal_tx: &WsReplySender,
    owns_order: impl Fn(u64) -> bool,
    user_lock: &crate::gateway_link::UserLock,
) -> Option<Vec<u8>> {
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error("wrong OMS shard"));
    }
    let message = match packet.split_first() {
        Some((0, binary)) => ClientMsg::parse_binary(binary),
        Some((1, text)) => std::str::from_utf8(text).ok().and_then(ClientMsg::parse),
        _ => None,
    };
    let owned = |id: i64| u64::try_from(id).is_ok_and(&owns_order);
    let invalid_cancel = match &message {
        Some(ClientMsg::CancelOrder { order_id }) => !owned(*order_id),
        Some(ClientMsg::BatchCancel { order_ids }) => !order_ids.iter().copied().all(owned),
        _ => false,
    };
    if invalid_cancel {
        return Some(ws_sbe::encode_error("order not found"));
    }
    match message {
        Some(message @ (ClientMsg::PlaceOrder { .. } | ClientMsg::CancelOrder { .. }
            | ClientMsg::PlaceOrders { .. } | ClientMsg::BatchCancel { .. }
            | ClientMsg::CancelAll | ClientMsg::CancelSymbol { .. } | ClientMsg::Ping)) => {
            let mut session = WsSession::new();
            session.user_id = Some(user_id);
            handle_client_message(message, &mut session, state, personal_tx, Some(user_lock)).await
        }
        _ => Some(ws_sbe::encode_error("unsupported OMS command")),
    }
}

async fn handle_client_message(
    msg: ClientMsg,
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
    user_lock: Option<&crate::gateway_link::UserLock>,
) -> Option<Vec<u8>> {
    match msg {
        ClientMsg::Auth { token } => match user_service::verify_token(&token) {
            Ok(claims) => {
                if user_service::is_revoked(claims.sub) {
                    return Some(ws_sbe::encode_auth_error("token revoked"));
                }
                session.user_id = Some(claims.sub);
                state.user_tx.register_sender(claims.sub, personal_tx.clone());
                Some(ws_sbe::encode_auth_ok(claims.sub))
            }
            Err(e) => Some(ws_sbe::encode_auth_error(&e.to_string())),
        },

        ClientMsg::ApiKeyAuth {
            api_key,
            timestamp,
            signature,
        } => {
            // Signed flow when both fields are present; bare flow only
            // works for legacy keys without a signing secret.
            let verified = match (&timestamp, &signature) {
                (Some(ts), Some(sig)) => {
                    user_service::verify_api_key_signed(&state.db, &api_key, ts, sig).await
                }
                _ => user_service::verify_api_key(&state.db, &api_key).await,
            };
            match verified {
                Ok(user_id) => {
                    session.user_id = Some(user_id);
                    state.user_tx.register_sender(user_id, personal_tx.clone());
                    Some(ws_sbe::encode_auth_ok(user_id))
                }
                Err(e) => Some(ws_sbe::encode_auth_error(&e.to_string())),
            }
        }

        ClientMsg::Subscribe { channels } => {
            if !state.public_market_data_enabled {
                return Some(ws_sbe::encode_error(
                    "Public market data is served by market-data-gateway",
                ));
            }
            // Collect depth + ticker symbols before moving `channels` into the
            // subscribed set, so we can push an immediate snapshot for each.
            let depth_symbols: Vec<String> = channels
                .iter()
                .filter_map(|c| c.strip_prefix("depth.").map(str::to_string))
                .collect();
            let ticker_symbols: Vec<String> = channels
                .iter()
                .filter_map(|c| c.strip_prefix("ticker.").map(str::to_string))
                .collect();
            for ch in channels {
                session.subscribed.insert(ch);
            }
            for sym in depth_symbols {
                // In standalone mode: push from engine. In Aeron mode: push from last_depth cache.
                if let Some(engines) = &state.engines {
                    if let Some(engine) = engines.get(&sym) {
                        let _ = personal_tx.try_send((build_depth_sbe(engine.value(), &sym), 0));
                    }
                } else if let Some(depth_bytes) = state.last_depth.get(&sym) {
                    // last_depth now stores SBE bytes — clone and send directly.
                    let _ = personal_tx.try_send((depth_bytes.to_vec(), 0));
                }
            }
            for sym in ticker_symbols {
                if let Some(ticker_bytes) = state.last_ticker.get(&sym) {
                    // last_ticker now stores SBE bytes — clone and send directly.
                    let _ = personal_tx.try_send((ticker_bytes.to_vec(), 0));
                }
            }
            None
        }

        ClientMsg::Unsubscribe { channels } => {
            for ch in channels {
                session.subscribed.remove(&ch);
            }
            None
        }

        ClientMsg::Ping => Some(ws_sbe::encode_pong()),

        ClientMsg::PlaceOrder {
            client_order_id,
            symbol,
            side,
            order_type,
            time_in_force,
            price,
            qty,
        } => {
            let user_id = match session.user_id {
                Some(id) => id,
                None => return Some(ws_sbe::encode_order_rejected(0, "Not authenticated")),
            };
            if let Err(reason) = state
                .rate_limiter
                .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
            {
                return Some(ws_sbe::encode_order_rejected(0, reason));
            }
            let is_local_owner = is_user_owned_by_this_desk(state, user_id);

            // Client is responsible for ensuring client_order_id uniqueness
            // — no server-side idempotency check. The DB UNIQUE constraint
            // on (user_id, client_order_id) is the only safety net; if a
            // duplicate slips through, the pg-writer INSERT fails and the
            // duplicate is logged. Removing this check eliminates the
            // Redis HGET (~50µs) + PG SELECT fallback (~ms at saturation)
            // on the WS place_order hot path, which was the dominant
            // bottleneck at 400K conns (609 sqlx pool slow-acquire warnings,
            // place avg 6 s).

            let fixed_shape = match lightning_domain::symbol_rules::normalize_order_shape(
                &symbol,
                &order_type,
                price,
                qty,
            ) {
                Ok(shape) => shape,
                Err(reason) => return Some(ws_sbe::encode_order_rejected(0, &reason)),
            };

            let engine_side = match side.as_str() {
                "buy" => Side::Buy,
                "sell" => Side::Sell,
                _ => return Some(ws_sbe::encode_order_rejected(0, "Invalid side")),
            };

            let tif = match order_type.as_str() {
                "ioc" => TimeInForce::IOC,
                "fok" => TimeInForce::FOK,
                "post_only" => TimeInForce::PostOnly,
                "market" => TimeInForce::IOC,
                "limit" | "gtc" => {
                    // Honour separate time_in_force field when order_type is generic "limit".
                    match time_in_force.as_deref() {
                        Some("ioc") => TimeInForce::IOC,
                        Some("fok") => TimeInForce::FOK,
                        Some("post_only") => TimeInForce::PostOnly,
                        _ => TimeInForce::GTC,
                    }
                }
                _ => return Some(ws_sbe::encode_order_rejected(0, "Unknown order type")),
            };

            // Look up the matching engine for this symbol; only available in standalone mode.
            let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = state
                .engines
                .as_ref()
                .and_then(|m| m.get(&symbol).map(|e| e.value().clone()));
            // In standalone mode, reject unknown symbols up front.
            if state.engines.is_some() && engine_opt.is_none() {
                return Some(ws_sbe::encode_order_rejected(
                    0,
                    &format!("Unknown symbol: {}", symbol),
                ));
            }

            // Parse base/quote assets from symbol (e.g. "BTC_USDT" → "BTC", "USDT").
            // split_once skips the Vec heap allocation that splitn().collect() did.
            let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
            let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);

            // Market orders are converted to protected IOC limits. The risk
            // price covers every visible level needed by the requested size;
            // insufficient visible depth is rejected instead of under-reserving.
            let (order_price_ticks, margin_price_ticks) = match fixed_shape.price_ticks {
                Some(limit_ticks) => {
                    // A sell can execute immediately above its limit, so use at
                    // least the current best bid when calculating notional.
                    let best_bid_ticks = if engine_side == Side::Sell {
                        if let Some(ref engine) = engine_opt {
                            engine
                                .lock()
                                .unwrap()
                                .get_top_levels(1, true)
                                .first()
                                .map(|(p, _)| *p)
                        } else {
                            best_opposing_from_depth(state, &symbol, &side)
                                .and_then(|p| rules.price_to_ticks(p).ok())
                        }
                    } else {
                        None
                    };
                    (limit_ticks, limit_ticks.max(best_bid_ticks.unwrap_or(0)))
                }
                None => {
                    let Some((best_ticks, protection_ticks)) = market_price_band_ticks(
                        state,
                        engine_opt.as_ref(),
                        &symbol,
                        engine_side,
                        fixed_shape.quantity_lots,
                        rules,
                    ) else {
                        return Some(ws_sbe::encode_order_rejected(
                            0,
                            "Insufficient visible depth for market-order margin",
                        ));
                    };
                    let margin_ticks = if engine_side == Side::Buy {
                        protection_ticks
                    } else {
                        best_ticks
                    };
                    (protection_ticks, margin_ticks)
                }
            };
            let freeze_price_val = rules.ticks_to_price(margin_price_ticks);

            // ── Aeron fast path: skip DB + freeze in critical path ──────────────
            // Order ID assigned atomically; DB INSERT + fund freeze happen
            // in the Aeron event loop after the engine confirms ACCEPTED.
            if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
                use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
                use lightning_transport::tracer::MS_WS_ORDER_RECV;
                use lightning_transport::{pack_str16, AeronCmd, OrderMeta};

                // PERF DIAG (off by default): sample ~1/256 PlaceOrders per-section timing.
                // Enable via WS_PLACE_PROFILE=1 env on desk-server.
                let dbg = ws_place_profile_enabled();
                let t0 = if dbg {
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                // Skip the per-place balance_update push by default — it adds
                // a second WS frame per place to the client, which would
                // double the queued-frame drain cost on the client's NEXT
                // place read. Keep gated for backwards-compat clients that
                // expect the snapshot.
                let push_bal = ws_push_bal_enabled();

                // Reject unknown symbols immediately — before sending order_submitted —
                // so clients don't track phantom orders waiting for a response that
                // arrives as order_rejected after the pending entry is gone.
                if !state.valid_symbols.is_empty() && !state.valid_symbols.contains(&symbol) {
                    return Some(ws_sbe::encode_order_rejected(
                        0,
                        &format!("No engine for symbol: {}", symbol),
                    ));
                }
                if state.exchange_config.is_halted(&symbol) {
                    return Some(ws_sbe::encode_order_rejected(
                        0,
                        "trading halted for this symbol",
                    ));
                }

                // Futures margin model: freeze initial_margin (notional / leverage) in USDT.
                let effective_price_ticks = margin_price_ticks;

                let initial_margin_atoms = if effective_price_ticks > 0 {
                    let notional_atoms = lightning_domain::risk::calc::calc_notional_atoms(
                        effective_price_ticks,
                        fixed_shape.quantity_lots,
                        rules.notional_scale,
                    );
                    lightning_domain::risk::calc::calc_initial_margin_atoms(
                        notional_atoms,
                        rules.default_leverage,
                    )
                } else {
                    0
                };

                if initial_margin_atoms <= 0 {
                    return Some(ws_sbe::encode_order_rejected(
                        0,
                        "Unable to determine margin requirement",
                    ));
                }

                if !is_local_owner {
                    let Some(counter_forward_tx) = &state.counter_forward_tx else {
                        return Some(ws_sbe::encode_order_rejected(
                            0,
                            &wrong_counter_shard_message(user_id, state.desk_id),
                        ));
                    };
                    let owner_desk_id = owner_shard_for_user_id(user_id);
                    let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
                    let mut sym_bytes = [0u8; 16];
                    let sb = symbol.as_bytes();
                    sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
                    if let Some(ref t) = state.tracer {
                        t.record_sym(MS_WS_ORDER_RECV, order_id, &sym_bytes);
                    }
                    let side_byte: u8 = if engine_side == Side::Buy { 0 } else { 1 };
                    let tif_byte: u8 = match tif {
                        TimeInForce::GTC => 0,
                        TimeInForce::IOC => 1,
                        TimeInForce::FOK => 2,
                        TimeInForce::PostOnly => 3,
                    };
                    let sbe_req = SbeNewOrder {
                        client_order_id: order_id,
                        participant_id: user_id as u64,
                        price_ticks: order_price_ticks,
                        quantity_lots: fixed_shape.quantity_lots,
                        side: side_byte,
                        time_in_force: tif_byte,
                        response_stream_id: lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(
                            owner_desk_id,
                        ),
                        reduce_only: 0,
                        _pad: [0; 9],
                        symbol: sym_bytes,
                    };
                    let meta = CounterForwardOrderMeta::new(
                        user_id,
                        sym_bytes,
                        side_byte,
                        &order_type,
                        price,
                        qty,
                        freeze_price_val,
                        initial_margin_atoms,
                        &client_order_id,
                    );
                    let msg = CounterForwardMsg::NewOrder(CounterForwardNewOrder::new(
                        state.desk_id,
                        sbe_req,
                        meta,
                    ));
                    if counter_forward_tx.push(msg).is_err() {
                        return Some(ws_sbe::encode_order_rejected(0, "system busy"));
                    }
                    return if ws_inline_order_submitted_enabled() {
                        Some(ws_sbe::encode_order_submitted(
                            order_id,
                            order_id,
                            unix_now(),
                        ))
                    } else {
                        None
                    };
                }

                let t_pre_freeze = if t0.is_some() {
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                // Position / open-interest caps (both O(1); 0 in rules = disabled).
                let sym16 = lightning_transport::pack_str16(&symbol);
                if let Err(reason) = state.risk_engine.check_position_limit(
                    user_id,
                    &sym16,
                    fixed_shape.quantity_lots,
                    rules.max_position_lots,
                ) {
                    return Some(ws_sbe::encode_order_rejected(0, reason));
                }
                if let Err(reason) = state.risk_engine.check_symbol_oi_limit(
                    &sym16,
                    fixed_shape.quantity_lots,
                    rules.max_symbol_oi_lots,
                ) {
                    return Some(ws_sbe::encode_order_rejected(0, reason));
                }
                let order_notional = lightning_domain::risk::calc::calc_notional_atoms(
                    margin_price_ticks,
                    fixed_shape.quantity_lots,
                    rules.notional_scale,
                );
                if let Err(reason) = state.risk_engine.check_leverage_tier(
                    user_id,
                    &sym16,
                    order_notional,
                    rules.notional_scale,
                    state.risk_tiers.as_slice(),
                    rules.default_leverage,
                ) {
                    return Some(ws_sbe::encode_order_rejected(0, reason));
                }
                // Reserve output capacity before submitting the command. A slow
                // writer can pause this socket without blocking Aeron response handling.
                let Some(first_reply_slot) = personal_tx.clone().reserve_owned().await else {
                    return Some(ws_sbe::encode_order_rejected(0, "reply queue unavailable"));
                };
                let admit = || {
                    let _guard = user_lock.map(|lock| lock.state.lock().unwrap_or_else(|poison| poison.into_inner()));
                    if let Err(reason) = state
                        .risk_engine
                        .check_and_reserve_margin(user_id, initial_margin_atoms)
                    {
                        return Some(ws_sbe::encode_order_rejected(0, reason));
                    }

                    let margin_usdt =
                        lightning_domain::money::AmountAtoms::from_atoms(initial_margin_atoms).to_f64();
                    if !try_freeze_cache(&state.account_cache, user_id, quote_asset, margin_usdt) {
                        state
                            .risk_engine
                            .release_order_margin(user_id, initial_margin_atoms);
                        return Some(ws_sbe::encode_order_rejected(0, "Insufficient balance"));
                    }
                    let (freeze_asset, freeze_amount): (&str, f64) = (quote_asset, margin_usdt);

                    let t_post_freeze = if t0.is_some() {
                        Some(std::time::Instant::now())
                    } else {
                        None
                    };
                    if push_bal {
                        if let Some(user_assets) = state.account_cache.get(&user_id) {
                            if let Some(snapshot) = user_assets.get(freeze_asset).copied() {
                                let bal = snapshot.balance();
                                let frz = snapshot.frozen();
                                if let Some(tx) = state.user_tx.get(user_id) {
                                    let _ = tx.try_send((
                                        ws_sbe::encode_balance_update(
                                            freeze_asset,
                                            bal,
                                            bal - frz,
                                            frz,
                                        ),
                                        0,
                                    ));
                                }
                            }
                        }
                    }
                    let t_post_balupd = if t0.is_some() {
                        Some(std::time::Instant::now())
                    } else {
                        None
                    };

                    let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
                    // Build sym_bytes first so the tracer checkpoint carries the symbol.
                    let mut sym_bytes = [0u8; 16];
                    let sb = symbol.as_bytes();
                    sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
                    if let Some(ref t) = state.tracer {
                        t.record_sym(MS_WS_ORDER_RECV, order_id, &sym_bytes);
                    }
                    let side_byte: u8 = if engine_side == Side::Buy { 0 } else { 1 };
                    let tif_byte: u8 = match tif {
                        TimeInForce::GTC => 0,
                        TimeInForce::IOC => 1,
                        TimeInForce::FOK => 2,
                        TimeInForce::PostOnly => 3,
                    };

                    let sbe_req = SbeNewOrder {
                        client_order_id: order_id,
                        participant_id: user_id as u64,
                        price_ticks: order_price_ticks,
                        quantity_lots: fixed_shape.quantity_lots,
                        side: side_byte,
                        time_in_force: tif_byte,
                        response_stream_id: state.response_stream_id,
                        reduce_only: 0,
                        _pad: [0; 9],
                        symbol: sym_bytes,
                    };

                    state.pending_meta.insert(
                        order_id,
                        OrderMeta {
                            user_id,
                            symbol: sym_bytes,
                            side: side_byte,
                            order_type: pack_str16(&order_type),
                            price,
                            qty,
                            client_order_id: client_order_id.clone(),
                            freeze_price: freeze_price_val,
                            initial_margin_atoms,
                            provisional_persisted: false,
                            first_reply_slot: Some(first_reply_slot),
                            liq_price_ticks: 0,
                        },
                    );

                    let queue_too_deep = aeron_cmd_latency_cap()
                        .map(|cap| aeron_cmd_tx.len() >= cap)
                        .unwrap_or(false);
                    if queue_too_deep || aeron_cmd_tx.push(AeronCmd::NewOrder(sbe_req)).is_err() {
                        // ArrayQueue full — apply backpressure to the client.
                        state.pending_meta.remove(&order_id);
                        state
                            .risk_engine
                            .release_order_margin(user_id, initial_margin_atoms);
                        release_cache_frozen(
                            &state.account_cache,
                            user_id,
                            freeze_asset,
                            freeze_amount,
                        );
                        return Some(ws_sbe::encode_order_rejected(0, "system busy"));
                    }
                    // if let Some(ref t) = state.tracer {
                    //     t.record_sym(MS_CMD_RING_PUSHED, order_id, &sym_bytes);
                    // }
                    let t_post_aeron = if t0.is_some() {
                        Some(std::time::Instant::now())
                    } else {
                        None
                    };

                    let reply = if ws_inline_order_submitted_enabled() {
                        Some(ws_sbe::encode_order_submitted(
                            order_id,
                            order_id,
                            unix_now(),
                        ))
                    } else {
                        None
                    };
                    if let (
                        Some(start),
                        Some(pre_freeze),
                        Some(post_freeze),
                        Some(post_bal),
                        Some(post_aeron),
                    ) = (t0, t_pre_freeze, t_post_freeze, t_post_balupd, t_post_aeron)
                    {
                        let t_done = std::time::Instant::now();
                        use std::sync::atomic::{AtomicU64, Ordering};
                        static SAMPLE_CTR: AtomicU64 = AtomicU64::new(0);
                        let n = SAMPLE_CTR.fetch_add(1, Ordering::Relaxed);
                        if n % 256 == 0 {
                            tracing::info!(
                                "place_profile #{}  pre_freeze={}µs  freeze={}µs  balance_push={}µs  aeron_send={}µs  reply_build={}µs  total={}µs",
                                n,
                                pre_freeze.duration_since(start).as_micros(),
                                post_freeze.duration_since(pre_freeze).as_micros(),
                                post_bal.duration_since(post_freeze).as_micros(),
                                post_aeron.duration_since(post_bal).as_micros(),
                                t_done.duration_since(post_aeron).as_micros(),
                                t_done.duration_since(start).as_micros(),
                            );
                        }
                    }
                    reply
                };
                return if let Some(lock) = user_lock {
                    let _output = lock.replies.lock().unwrap_or_else(|poison| poison.into_inner());
                    lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit)
                } else {
                    admit()
                };
            }

            // ── Standalone engine path: DB + freeze + local matching ─────────────
            let now_ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);

            let engine = match engine_opt {
                Some(e) => e,
                None => {
                    return Some(ws_sbe::encode_order_rejected(
                        0,
                        "No matching engine configured",
                    ));
                }
            };

            // Persist to DB as PENDING before running through engine.
            // Use the shared AtomicU64 counter (same as REST path) to avoid
            // depending on a PostgreSQL sequence that doesn't exist for BIGINT PKs.
            let db_order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed) as i64;
            let db_result = sqlx::query_as::<_, lightning_domain::user::models::DbOrder>(
                "INSERT INTO orders (id, user_id, symbol, side, order_type, price_atoms, quantity_atoms, filled_atoms, status, freeze_price_atoms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 0, 'PENDING', $8) RETURNING *",
            )
            .bind(db_order_id)
            .bind(user_id)
            .bind(&symbol)
            .bind(&side)
            .bind(&order_type)
            .bind(price.and_then(|x| lightning_domain::money::AmountAtoms::from_f64_round(x).ok()).map(|a| a.atoms()))
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(qty).map(|a| a.atoms()).unwrap_or(0))
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(freeze_price_val).map(|a| a.atoms()).unwrap_or(0))
            .fetch_one(state.db.as_ref())
            .await;

            if let Err(e) = db_result {
                return Some(ws_sbe::encode_order_rejected(
                    0,
                    &format!("DB error: {}", e),
                ));
            }
            let fixed_order = match lightning_domain::symbol_rules::FixedOrderInput::from_order_fields(
                db_order_id as u64,
                &symbol,
                engine_side,
                &order_type,
                price,
                qty,
                tif,
                now_ns,
            ) {
                Ok(order) => order,
                Err(reason) => return Some(ws_sbe::encode_order_rejected(0, &reason)),
            };
            let engine_order = Order::new(
                fixed_order.id,
                fixed_order.side,
                order_price_ticks,
                fixed_order.quantity_lots,
                fixed_order.time_in_force,
                fixed_order.timestamp,
            );

            // Freeze funds before sending to engine.
            let repo = AccountRepository::new(state.db.as_ref());
            let freeze_result = if side == "buy" {
                let freeze_amount = freeze_price_val * qty;
                if freeze_amount > 0.0 {
                    repo.freeze_for_buy(user_id, quote_asset, freeze_amount)
                        .await
                } else {
                    Ok(AccountBalance::default())
                }
            } else {
                repo.freeze_for_sell(user_id, base_asset, qty).await
            };
            {
                let frozen_asset = if side == "buy" {
                    quote_asset
                } else {
                    base_asset
                };
                match freeze_result {
                    Err(e) => {
                        let _ = sqlx::query("DELETE FROM orders WHERE id=$1")
                            .bind(db_order_id)
                            .execute(state.db.as_ref())
                            .await;
                        return Some(ws_sbe::encode_order_rejected(0, &e.to_string()));
                    }
                    Ok(snapshot) if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 => {
                        // Update cache and push WS balance_update from RETURNING values.
                        state
                            .account_cache
                            .entry(user_id)
                            .or_insert_with(std::collections::HashMap::new)
                            .insert(frozen_asset.to_string(), snapshot);
                        if let Some(tx) = state.user_tx.get(user_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_balance_update(
                                    frozen_asset,
                                    snapshot.balance(),
                                    snapshot.available(),
                                    snapshot.frozen(),
                                ),
                                0,
                            ));
                        }
                    }
                    Ok(_) => {} // no-op freeze (zero amount)
                }
            }

            let result = {
                let engine_result = {
                    let mut eng = engine.lock().unwrap();
                    eng.place_order(engine_order)
                };
                match engine_result {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = sqlx::query("DELETE FROM orders WHERE id = $1")
                            .bind(db_order_id)
                            .execute(state.db.as_ref())
                            .await;
                        if side == "buy" {
                            let p = price.unwrap_or(freeze_price_val);
                            if p > 0.0 {
                                let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                            }
                        } else {
                            let _ = repo.release_frozen(user_id, base_asset, qty).await;
                        }
                        return Some(ws_sbe::encode_order_rejected(0, &e.to_string()));
                    }
                }
            };

            // Map engine status to (DB, WS) status strings. IOC/FOK that
            // partially fill come back as Cancelled with filled>0 — the
            // meaningful event for the trader is the partial fill, not the
            // trailing cancel of the remainder, so surface PARTIAL_FILL.
            let db_status = db_status_from_engine(result.status).as_str();
            let filled_qty = rules.lots_to_quantity(result.filled_lots);

            // Update DB with fill info.
            let _ = sqlx::query(
                "UPDATE orders SET status = $1, filled_atoms = $2, updated_at = NOW() WHERE id = $3",
            )
            .bind(db_status)
            .bind(filled_qty)
            .bind(db_order_id)
            .execute(state.db.as_ref())
            .await;

            if result.status == OrderStatus::Rejected {
                // Release frozen funds — no fills occurred.
                if side == "buy" {
                    let p = price.unwrap_or(freeze_price_val);
                    if p > 0.0 {
                        let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                    }
                } else {
                    let _ = repo.release_frozen(user_id, base_asset, qty).await;
                }
                return Some(ws_sbe::encode_order_rejected(
                    0,
                    "Rejected by matching engine",
                ));
            }

            let ts = unix_now();

            // Settle fills and broadcast trade events.
            if filled_qty > 0.0 {
                let total_filled = filled_qty;
                // Weighted average price across all fills for market-event broadcasting.
                let avg_fill_price = if !result.fills.is_empty() {
                    let cost: f64 = result
                        .fills
                        .iter()
                        .map(|&(_, p, q)| rules.ticks_to_price(p) * rules.lots_to_quantity(q))
                        .sum();
                    cost / total_filled
                } else {
                    price.unwrap_or(freeze_price_val)
                };
                let fill_price = avg_fill_price;

                // Per-fill: settle both taker and maker atomically, record trade, update maker order.
                for &(maker_order_id, fp_ticks, fq_lots) in &result.fills {
                    if fp_ticks <= 0 || fq_lots <= 0 {
                        continue;
                    }
                    let fp = rules.ticks_to_price(fp_ticks);
                    let fq = rules.lots_to_quantity(fq_lots);

                    let maker_uid: Option<i64> =
                        sqlx::query_scalar("SELECT user_id FROM orders WHERE id = $1")
                            .bind(maker_order_id as i64)
                            .fetch_optional(state.db.as_ref())
                            .await
                            .unwrap_or(None);

                    let (buyer_id, seller_id) = if side == "buy" {
                        (user_id, maker_uid.unwrap_or(0))
                    } else {
                        (maker_uid.unwrap_or(0), user_id)
                    };

                    if buyer_id > 0 && seller_id > 0 {
                        // Release taker's over-frozen (limit buy filled at better price).
                        if side == "buy" {
                            let over = price.map(|lp| (lp - fp) * fq).unwrap_or(0.0).max(0.0);
                            if over > 0.0 {
                                let _ = repo.release_frozen(user_id, quote_asset, over).await;
                            }
                        }
                        // Trade row + four account legs + fund audit: ONE transaction.
                        let (buy_oid, sell_oid) = if side == "buy" {
                            (result.order_id as i64, maker_order_id as i64)
                        } else {
                            (maker_order_id as i64, result.order_id as i64)
                        };
                        let trade_rec = lightning_storage::pg::account_repository::SettleTradeRecord {
                            symbol: symbol.to_string(),
                            buy_order_id: buy_oid,
                            sell_order_id: sell_oid,
                        };
                        let _ = repo
                            .settle_trade_atoms(
                                buyer_id,
                                seller_id,
                                base_asset,
                                quote_asset,
                                lightning_domain::money::AmountAtoms::from_f64_round(fp)
                                    .unwrap_or(lightning_domain::money::AmountAtoms::ZERO),
                                lightning_domain::money::AmountAtoms::from_f64_round(fq)
                                    .unwrap_or(lightning_domain::money::AmountAtoms::ZERO),
                                lightning_domain::money::AmountAtoms::ZERO,
                                lightning_domain::money::AmountAtoms::ZERO,
                                Some(&trade_rec),
                            )
                            .await;

                        // Notify maker of balance change and position change.
                        if let Some(maker_id) = maker_uid {
                            let (m_debit, m_credit) = if side == "buy" {
                                (base_asset, quote_asset)
                            } else {
                                (quote_asset, base_asset)
                            };
                            for asset in [m_debit, m_credit] {
                                if let Ok(acc) = repo.get_account(maker_id, asset).await {
                                    if let Some(tx) = state.user_tx.get(maker_id) {
                                        let _ = tx.try_send((
                                            ws_sbe::encode_balance_update(
                                                asset,
                                                lightning_domain::money::AmountAtoms::from_atoms(
                                                    acc.balance_atoms,
                                                )
                                                .to_f64(),
                                                lightning_domain::money::AmountAtoms::from_atoms(
                                                    acc.balance_atoms - acc.frozen_atoms,
                                                )
                                                .to_f64(),
                                                lightning_domain::money::AmountAtoms::from_atoms(
                                                    acc.frozen_atoms,
                                                )
                                                .to_f64(),
                                            ),
                                            0,
                                        ));
                                    }
                                }
                            }
                            if let Some(pos) = crate::positions::position_for_user_asset(
                                state.db.as_ref(),
                                maker_id,
                                base_asset,
                            )
                            .await
                            {
                                if let Some(tx) = state.user_tx.get(maker_id) {
                                    let _ = tx.try_send((
                                        ws_sbe::encode_position_update(
                                            base_asset,
                                            pos.quantity,
                                            pos.entry_price,
                                        ),
                                        0,
                                    ));
                                }
                            }
                        }
                    }

                    // Update maker order status and filled quantity in DB; then push order_update.
                    // RETURNING `filled` gives the post-update cumulative qty so the WS payload
                    // matches taker semantics — frontend treats `filled_qty` as cumulative.
                    let maker_row: Option<(String, f64)> = sqlx::query_as(
                        "UPDATE orders SET filled_atoms = filled_atoms + $1,
                         status = CASE WHEN filled_atoms + $1 >= quantity_atoms THEN 'COMPLETED' ELSE 'TRADING' END,
                         updated_at = NOW() WHERE id = $2
                         RETURNING status, filled_atoms::float8 / 100000000.0",
                    )
                    .bind(lightning_domain::money::AmountAtoms::from_f64_round(fq).map(|a| a.atoms()).unwrap_or(0))
                    .bind(maker_order_id as i64)
                    .fetch_optional(state.db.as_ref())
                    .await
                    .unwrap_or(None);

                    // Notify maker of their order state change.
                    if let (Some(maker_id), Some((new_status, new_filled))) = (maker_uid, maker_row)
                    {
                        let ws_maker_status = maker_ws_status_from_db_status(new_status.as_str());
                        let status_byte = ws_status_to_byte(ws_maker_status);
                        if let Some(tx) = state.user_tx.get(maker_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_order_update(
                                    maker_order_id as u64,
                                    0,
                                    status_byte,
                                    new_filled,
                                    fp,
                                    ts,
                                ),
                                0,
                            ));
                        }
                    }

                    // Insert trade record with both sides.
                    let (buy_oid, sell_oid) = if side == "buy" {
                        (Some(db_order_id), Some(maker_order_id as i64))
                    } else {
                        (Some(maker_order_id as i64), Some(db_order_id))
                    };
                    let _ = sqlx::query(
                        "INSERT INTO trades (symbol, buy_order_id, sell_order_id, price_atoms, quantity_atoms, created_at)
                         VALUES ($1, $2, $3, $4, $5, NOW())",
                    )
                    .bind(&symbol).bind(buy_oid).bind(sell_oid)
                    .bind(lightning_domain::money::AmountAtoms::from_f64_round(fp).map(|a| a.atoms()).unwrap_or(0))
                    .bind(lightning_domain::money::AmountAtoms::from_f64_round(fq).map(|a| a.atoms()).unwrap_or(0))
                    .execute(state.db.as_ref())
                    .await;
                }

                // Release unfilled frozen amount for IOC/FOK that partially filled.
                if result.status == OrderStatus::Cancelled || result.status == OrderStatus::Rejected
                {
                    let unfilled = qty - total_filled;
                    if unfilled > 0.0 {
                        let (rel_asset, rel_amount) = if side == "buy" {
                            (quote_asset, price.unwrap_or(freeze_price_val) * unfilled)
                        } else {
                            (base_asset, unfilled)
                        };
                        if let Ok(snapshot) =
                            repo.release_frozen(user_id, rel_asset, rel_amount).await
                        {
                            if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 {
                                state
                                    .account_cache
                                    .entry(user_id)
                                    .or_insert_with(std::collections::HashMap::new)
                                    .insert(rel_asset.to_string(), snapshot);
                            }
                        }
                    }
                }

                let side_byte: u8 = if side == "buy" { 0 } else { 1 };
                let _ = state.market_fanout.send_owned(ws_sbe::encode_trade(
                    fill_price,
                    total_filled,
                    side_byte,
                    ts,
                    &symbol,
                ));

                // Live ticker/kline/agg updates are produced from trade events,
                // not PostgreSQL.

                broadcast_depth_pub(state, &symbol);

                // Push order_update + balance_update to this user's personal channel.
                let ws_status_byte =
                    ws_status_to_byte(ws_status_from_engine(result.status, filled_qty > 0.0));
                if let Some(tx) = state.user_tx.get(user_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_order_update(
                            db_order_id as u64,
                            0,
                            ws_status_byte,
                            total_filled,
                            fill_price,
                            ts,
                        ),
                        0,
                    ));
                }

                // Send balance_update so frontend can refresh balances.
                let (debit_asset, credit_asset) = if side == "buy" {
                    (quote_asset, base_asset)
                } else {
                    (base_asset, quote_asset)
                };
                for asset in [debit_asset, credit_asset] {
                    if let Ok(acc) = repo.get_account(user_id, asset).await {
                        if let Some(tx) = state.user_tx.get(user_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_balance_update(
                                    asset,
                                    lightning_domain::money::AmountAtoms::from_atoms(acc.balance_atoms)
                                        .to_f64(),
                                    lightning_domain::money::AmountAtoms::from_atoms(
                                        acc.balance_atoms - acc.frozen_atoms,
                                    )
                                    .to_f64(),
                                    lightning_domain::money::AmountAtoms::from_atoms(acc.frozen_atoms)
                                        .to_f64(),
                                ),
                                0,
                            ));
                        }
                    }
                }

                // Position update for the base asset whose holdings just changed.
                if let Some(pos) = crate::positions::position_for_user_asset(
                    state.db.as_ref(),
                    user_id,
                    base_asset,
                )
                .await
                {
                    if let Some(tx) = state.user_tx.get(user_id) {
                        let _ = tx.try_send((
                            ws_sbe::encode_position_update(
                                base_asset,
                                pos.quantity,
                                pos.entry_price,
                            ),
                            0,
                        ));
                    }
                }
            } else if result.status == OrderStatus::Accepted {
                // GTC limit order resting in the book. Frozen funds STAY frozen
                // until it fills or the user cancels — releasing here would
                // double-spend when the maker fills later.
                if let Some(tx) = state.user_tx.get(user_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_order_update(
                            db_order_id as u64,
                            0,
                            ws_sbe::WS_STATUS_OPEN,
                            0.0,
                            0.0,
                            ts,
                        ),
                        0,
                    ));
                }
                // New resting order changes the book — push depth so the
                // frontend reflects it without waiting for the 2s tick.
                broadcast_depth_pub(state, &symbol);
            } else {
                // No fill, not resting — IOC/FOK fully rejected, market with no
                // matchable book. Release all frozen funds and notify CANCELED.
                let (rel_asset, rel_amount) = if side == "buy" {
                    let p = price.unwrap_or(freeze_price_val);
                    (quote_asset, p * qty)
                } else {
                    (base_asset, qty)
                };
                if rel_amount > 0.0 {
                    let _ = repo.release_frozen(user_id, rel_asset, rel_amount).await;
                }

                // Notify user the order is CANCELED so frontend can drop it from openOrders.
                if let Some(tx) = state.user_tx.get(user_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_order_update(
                            db_order_id as u64,
                            0,
                            ws_sbe::WS_STATUS_CANCELED,
                            0.0,
                            0.0,
                            ts,
                        ),
                        0,
                    ));
                }

                // Refresh frontend balance for the released asset (frozen → available).
                if rel_amount > 0.0 {
                    if let Ok(acc) = repo.get_account(user_id, rel_asset).await {
                        if let Some(tx) = state.user_tx.get(user_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_balance_update(
                                    rel_asset,
                                    lightning_domain::money::AmountAtoms::from_atoms(acc.balance_atoms)
                                        .to_f64(),
                                    lightning_domain::money::AmountAtoms::from_atoms(
                                        acc.balance_atoms - acc.frozen_atoms,
                                    )
                                    .to_f64(),
                                    lightning_domain::money::AmountAtoms::from_atoms(acc.frozen_atoms)
                                        .to_f64(),
                                ),
                                0,
                            ));
                        }
                    }
                }
            }

            let side_byte: u8 = if side == "buy" { 0 } else { 1 };
            Some(ws_sbe::encode_order_accepted(
                db_order_id as u64,
                0,
                price.unwrap_or(0.0),
                qty,
                side_byte,
                &symbol,
                ts,
            ))
        }

        ClientMsg::CancelSymbol { symbol } => {
            let user_id = match session.user_id {
                Some(id) => id,
                None => return Some(ws_sbe::encode_error("Not authenticated")),
            };
            if !is_user_owned_by_this_desk(state, user_id) {
                return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                    user_id,
                    state.desk_id,
                )));
            }
            // Run in background so the WS handler is not blocked on DB operations.
            // This lets queued place_order messages be processed immediately.
            let state2 = state.clone();
            let sym2 = symbol.clone();
            let ptx2 = personal_tx.clone();
            tokio::spawn(async move {
                bulk_cancel(user_id, Some(&sym2), &state2, &ptx2).await;
            });
            Some(ws_sbe::encode_cancel_all_ok(0))
        }

        ClientMsg::CancelAll => {
            let user_id = match session.user_id {
                Some(id) => id,
                None => return Some(ws_sbe::encode_error("Not authenticated")),
            };
            if !is_user_owned_by_this_desk(state, user_id) {
                return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                    user_id,
                    state.desk_id,
                )));
            }
            let n = bulk_cancel(user_id, None, state, &personal_tx).await;
            Some(ws_sbe::encode_cancel_all_ok(n as u32))
        }

        ClientMsg::CancelOrder { order_id } => {
            let user_id = match session.user_id {
                Some(id) => id,
                None => return Some(ws_sbe::encode_error("Not authenticated")),
            };
            if let Err(reason) = state
                .rate_limiter
                .try_consume(user_id, crate::entry::rate_limit::OpClass::Cancel)
            {
                return Some(ws_sbe::encode_error(reason));
            }
            let is_local_owner = is_user_owned_by_this_desk(state, user_id);

            // ── Aeron fast path: forward cancel immediately, no DB on the hot
            // path. Fund release + PG DELETE happen when engine's CANCELED
            // event lands in the spin thread → BatchCancelConfirmed (already
            // covered there). The old "SELECT then send" sequence added a
            // ~1ms PG round-trip per single-order cancel for nothing — the
            // engine doesn't need the metadata to cancel.
            if state.engines.is_none() {
                if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
                    if !is_local_owner {
                        let Some(counter_forward_tx) = &state.counter_forward_tx else {
                            return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                                user_id,
                                state.desk_id,
                            )));
                        };
                        let owner_desk_id = owner_shard_for_user_id(user_id);
                        let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
                            order_id: order_id as u64,
                            participant_id: user_id as u64,
                            response_stream_id: lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(
                                owner_desk_id,
                            ),
                            _pad: [0; 4],
                        };
                        let msg = CounterForwardMsg::Cancel(CounterForwardCancel::new(
                            state.desk_id,
                            cancel_req,
                        ));
                        if counter_forward_tx.push(msg).is_err() {
                            return Some(ws_sbe::encode_error("system busy"));
                        }
                        return Some(ws_sbe::encode_cancel_submitted(order_id as u64, unix_now()));
                    }
                    let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
                        order_id: order_id as u64,
                        participant_id: user_id as u64,
                        response_stream_id: state.response_stream_id,
                        _pad: [0; 4],
                    };
                    if aeron_cmd_tx
                        .push(lightning_transport::AeronCmd::Cancel(cancel_req))
                        .is_err()
                    {
                        return Some(ws_sbe::encode_error("system busy"));
                    }
                    return Some(ws_sbe::encode_cancel_submitted(order_id as u64, unix_now()));
                }
            }

            // ── Standalone path: still needs the SELECT + freeze release
            // because there's no spin thread to do it. Kept inline below.
            if !is_local_owner {
                return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                    user_id,
                    state.desk_id,
                )));
            }
            let order_row = sqlx::query(
                "SELECT symbol, side, price, quantity, filled FROM orders
                 WHERE id = $1 AND user_id = $2 AND status IN ('PENDING','TRADING')",
            )
            .bind(order_id)
            .bind(user_id)
            .fetch_optional(state.db.as_ref())
            .await;

            let order_row = match order_row {
                Ok(Some(r)) => r,
                Ok(None) => return Some(ws_sbe::encode_error("Order not found or already closed")),
                Err(e) => return Some(ws_sbe::encode_error(&e.to_string())),
            };

            use sqlx::Row;
            let symbol: String = order_row.get("symbol");
            let side: String = order_row.get("side");
            let price: Option<f64> = order_row.get("price");
            let quantity: f64 = order_row.get("quantity");
            let filled: f64 = order_row.get("filled");
            let remaining = quantity - filled;

            // Update DB status.
            let db_result = sqlx::query("DELETE FROM orders WHERE id = $1")
                .bind(order_id)
                .execute(state.db.as_ref())
                .await;

            if let Err(e) = db_result {
                return Some(ws_sbe::encode_error(&e.to_string()));
            }

            // Best-effort cancel in engine (standalone) or via Aeron (desk mode).
            if let Some(engines) = &state.engines {
                if let Some(engine) = engines.get(&symbol) {
                    let _ = {
                        let mut eng = engine.lock().unwrap();
                        eng.cancel_order(order_id as u64)
                    };
                }
            } else if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
                let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
                    order_id: order_id as u64,
                    participant_id: user_id as u64,
                    response_stream_id: state.response_stream_id,
                    _pad: [0; 4],
                };
                let _ = aeron_cmd_tx.push(lightning_transport::AeronCmd::Cancel(cancel_req));
            }

            // Release frozen funds for the unfilled portion.
            let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
            let repo = AccountRepository::new(state.db.as_ref());
            let released_asset = if side == "buy" {
                let freeze_price = price.unwrap_or(0.0);
                if freeze_price > 0.0 && remaining > 0.0 {
                    let _ = repo
                        .release_frozen(user_id, quote_asset, freeze_price * remaining)
                        .await;
                }
                quote_asset
            } else {
                if remaining > 0.0 {
                    let _ = repo.release_frozen(user_id, base_asset, remaining).await;
                }
                base_asset
            };

            // Push balance_update so the frontend OrderForm reflects freed-up funds.
            for asset in [
                released_asset,
                if released_asset == base_asset {
                    quote_asset
                } else {
                    base_asset
                },
            ] {
                if let Ok(acc) = repo.get_account(user_id, asset).await {
                    if let Some(tx) = state.user_tx.get(user_id) {
                        let _ = tx.try_send((
                            ws_sbe::encode_balance_update(
                                &acc.asset,
                                lightning_domain::money::AmountAtoms::from_atoms(acc.balance_atoms)
                                    .to_f64(),
                                lightning_domain::money::AmountAtoms::from_atoms(
                                    acc.balance_atoms - acc.frozen_atoms,
                                )
                                .to_f64(),
                                lightning_domain::money::AmountAtoms::from_atoms(acc.frozen_atoms)
                                    .to_f64(),
                            ),
                            0,
                        ));
                    }
                }
            }

            Some(ws_sbe::encode_order_update(
                order_id as u64,
                0,
                ws_sbe::WS_STATUS_CANCELED,
                0.0,
                0.0,
                unix_now(),
            ))
        }

        ClientMsg::PlaceOrders { batch_id, orders } => {
            let user_id = match session.user_id {
                Some(id) => id,
                None => return Some(ws_sbe::encode_error("Not authenticated")),
            };
            // Batch costs one place-token per contained order.
            for _ in 0..orders.len() {
                if let Err(reason) = state
                    .rate_limiter
                    .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
                {
                    return Some(ws_sbe::encode_error(reason));
                }
            }
            if !is_user_owned_by_this_desk(state, user_id) {
                return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                    user_id,
                    state.desk_id,
                )));
            }

            // Cap batch at 40 orders.
            let orders = if orders.len() > 40 {
                &orders[..40]
            } else {
                &orders[..]
            };

            // ── Aeron fast path: parse all → parallel DB freeze → batch-publish ──────────
            // All DB freezes run concurrently (bids freeze USDT, asks freeze BTC — different
            // rows so they don't contend). Then all N SBE requests are published in one Aeron
            // write so the engine sees the full batch before the next 10ms depth snapshot.
            if state.aeron_cmd_tx.is_some() {
                use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
                use lightning_transport::{pack_str16, OrderMeta};

                struct V {
                    order_id: u64,
                    freeze_asset: String,
                    freeze_amount: f64,
                    initial_margin_atoms: i64,
                    notional_atoms: i64,
                    sbe_req: SbeNewOrder,
                    meta: OrderMeta, // used for pending_meta.insert on freeze success
                }

                // (client_order_id_num, order_id, status_byte): collected in order for encode_orders_placed
                let mut sbe_results: Vec<(u64, u64, u8)> = Vec::with_capacity(orders.len());
                let mut validated: Vec<V> = Vec::with_capacity(orders.len());

                for order_val in orders.iter() {
                    let coid = order_val
                        .get("client_order_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();

                    macro_rules! rej {
                        ($r:expr) => {{
                            let _ = $r;
                            sbe_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                            continue;
                        }};
                    }

                    let symbol = match order_val.get("symbol").and_then(|v| v.as_str()) {
                        Some(s) => s.to_owned(),
                        None => rej!("Missing symbol"),
                    };
                    let side = match order_val.get("side").and_then(|v| v.as_str()) {
                        Some(s) => s.to_owned(),
                        None => rej!("Missing side"),
                    };
                    let order_type = order_val
                        .get("order_type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("limit")
                        .to_owned();
                    let time_in_force: Option<String> = order_val
                        .get("time_in_force")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_ascii_lowercase());
                    let price: Option<f64> = order_val.get("price").and_then(|v| v.as_f64());
                    let qty = match order_val
                        .get("qty")
                        .or_else(|| order_val.get("quantity"))
                        .and_then(|v| v.as_f64())
                    {
                        Some(q) => q,
                        None => rej!("Missing qty"),
                    };
                    let engine_side = match side.as_str() {
                        "buy" => Side::Buy,
                        "sell" => Side::Sell,
                        _ => rej!("Invalid side"),
                    };
                    let tif = match order_type.as_str() {
                        "ioc" => TimeInForce::IOC,
                        "fok" => TimeInForce::FOK,
                        "post_only" => TimeInForce::PostOnly,
                        "market" => TimeInForce::IOC,
                        "limit" | "gtc" => match time_in_force.as_deref() {
                            Some("ioc") => TimeInForce::IOC,
                            Some("fok") => TimeInForce::FOK,
                            Some("post_only") => TimeInForce::PostOnly,
                            _ => TimeInForce::GTC,
                        },
                        _ => rej!("Unknown order type"),
                    };

                    if !state.valid_symbols.is_empty() && !state.valid_symbols.contains(&symbol) {
                        rej!(format!("No engine for symbol: {}", symbol));
                    }
                    if state.exchange_config.is_halted(&symbol) {
                        rej!("trading halted for this symbol");
                    }

                    let (_base_asset, quote_asset) =
                        symbol.split_once('_').unwrap_or(("BTC", "USDT"));
                    let batch_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);

                    let batch_fixed_shape = match lightning_domain::symbol_rules::normalize_order_shape(
                        &symbol,
                        &order_type,
                        price,
                        qty,
                    ) {
                        Ok(shape) => shape,
                        Err(reason) => rej!(reason),
                    };

                    let (batch_order_price_ticks, batch_price_ticks) =
                        match batch_fixed_shape.price_ticks {
                            Some(limit_ticks) => {
                                let best_bid = if engine_side == Side::Sell {
                                    best_opposing_from_depth(state, &symbol, &side)
                                        .and_then(|p| batch_rules.price_to_ticks(p).ok())
                                } else {
                                    None
                                };
                                (limit_ticks, limit_ticks.max(best_bid.unwrap_or(0)))
                            }
                            None => {
                                let Some((best_ticks, protection_ticks)) = market_price_band_ticks(
                                    state,
                                    None,
                                    &symbol,
                                    engine_side,
                                    batch_fixed_shape.quantity_lots,
                                    batch_rules,
                                ) else {
                                    rej!("Insufficient visible depth for market-order margin");
                                };
                                let margin_ticks = if engine_side == Side::Buy {
                                    protection_ticks
                                } else {
                                    best_ticks
                                };
                                (protection_ticks, margin_ticks)
                            }
                        };
                    let freeze_price_val = batch_rules.ticks_to_price(batch_price_ticks);

                    let batch_notional_atoms = if batch_price_ticks > 0 {
                        lightning_domain::risk::calc::calc_notional_atoms(
                            batch_price_ticks,
                            batch_fixed_shape.quantity_lots,
                            batch_rules.notional_scale,
                        )
                    } else {
                        0
                    };
                    let batch_initial_margin_atoms = if batch_notional_atoms > 0 {
                        lightning_domain::risk::calc::calc_initial_margin_atoms(
                            batch_notional_atoms,
                            batch_rules.default_leverage,
                        )
                    } else {
                        0
                    };

                    if batch_initial_margin_atoms <= 0 {
                        rej!("Unable to determine margin requirement");
                    }

                    let margin_usdt =
                        lightning_domain::money::AmountAtoms::from_atoms(batch_initial_margin_atoms)
                            .to_f64();

                    let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
                    let mut sym_bytes = [0u8; 16];
                    let sb = symbol.as_bytes();
                    sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
                    let side_byte: u8 = if engine_side == Side::Buy { 0 } else { 1 };
                    let tif_byte: u8 = match tif {
                        TimeInForce::GTC => 0,
                        TimeInForce::IOC => 1,
                        TimeInForce::FOK => 2,
                        TimeInForce::PostOnly => 3,
                    };

                    let meta = OrderMeta {
                        user_id,
                        symbol: sym_bytes,
                        side: side_byte,
                        order_type: pack_str16(&order_type),
                        price,
                        qty,
                        client_order_id: coid.clone(),
                        freeze_price: freeze_price_val,
                        initial_margin_atoms: batch_initial_margin_atoms,
                        provisional_persisted: false,
                        first_reply_slot: None,
                        liq_price_ticks: 0,
                    };
                    let sbe_req = SbeNewOrder {
                        client_order_id: order_id,
                        participant_id: user_id as u64,
                        price_ticks: batch_order_price_ticks,
                        quantity_lots: batch_fixed_shape.quantity_lots,
                        side: side_byte,
                        time_in_force: tif_byte,
                        response_stream_id: state.response_stream_id,
                        reduce_only: 0,
                        _pad: [0; 9],
                        symbol: sym_bytes,
                    };
                    validated.push(V {
                        order_id,
                        freeze_asset: quote_asset.to_owned(),
                        freeze_amount: margin_usdt,
                        initial_margin_atoms: batch_initial_margin_atoms,
                        notional_atoms: batch_notional_atoms,
                        sbe_req,
                        meta,
                    });
                }

                let admit_batch = || {
                    let _guard = user_lock.map(|lock| lock.state.lock().unwrap_or_else(|poison| poison.into_inner()));
                    // Phase 2 + 3: in-memory freeze check + build aeron_batch (no DB on hot path).
                    let mut aeron_batch: smallvec::SmallVec<[SbeNewOrder; 32]> =
                        smallvec::SmallVec::new();
                    for v in validated {
                        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(
                            lightning_transport::unpack_str16(&v.meta.symbol).unwrap_or("BTC_USDT"),
                        );
                        let position_ok = state
                            .risk_engine
                            .check_position_limit(
                                user_id,
                                &v.meta.symbol,
                                v.sbe_req.quantity_lots,
                                rules.max_position_lots,
                            )
                            .is_ok();
                        let oi_ok = state
                            .risk_engine
                            .check_symbol_oi_limit(
                                &v.meta.symbol,
                                v.sbe_req.quantity_lots,
                                rules.max_symbol_oi_lots,
                            )
                            .is_ok();
                        let tier_ok = state
                            .risk_engine
                            .check_leverage_tier(
                                user_id,
                                &v.meta.symbol,
                                v.notional_atoms,
                                rules.notional_scale,
                                state.risk_tiers.as_slice(),
                                rules.default_leverage,
                            )
                            .is_ok();
                        if !position_ok || !oi_ok || !tier_ok {
                            sbe_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                            continue;
                        }
                        let margin_reserved = state
                            .risk_engine
                            .check_and_reserve_margin(user_id, v.initial_margin_atoms)
                            .is_ok();
                        if margin_reserved
                            && try_freeze_cache(
                                &state.account_cache,
                                user_id,
                                &v.freeze_asset,
                                v.freeze_amount,
                            )
                        {
                            if let Some(user_assets) = state.account_cache.get(&user_id) {
                                if let Some(snapshot) =
                                    user_assets.get(v.freeze_asset.as_str()).copied()
                                {
                                    let bal = snapshot.balance();
                                    let frz = snapshot.frozen();
                                    if let Some(tx) = state.user_tx.get(user_id) {
                                        let _ = tx.try_send((
                                            ws_sbe::encode_balance_update(
                                                &v.freeze_asset,
                                                bal,
                                                bal - frz,
                                                frz,
                                            ),
                                            0,
                                        ));
                                    }
                                }
                            }
                            let order_id = v.order_id;
                            sbe_results.push((order_id, order_id, ws_sbe::WS_STATUS_OPEN));
                            state.pending_meta.insert(v.order_id, v.meta);
                            aeron_batch.push(v.sbe_req);
                        } else {
                            if margin_reserved {
                                state
                                    .risk_engine
                                    .release_order_margin(user_id, v.initial_margin_atoms);
                            }
                            sbe_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                        }
                    }

                    if !aeron_batch.is_empty() {
                        if let Some(ref tx) = state.aeron_cmd_tx {
                            if tx
                                .push(lightning_transport::AeronCmd::BatchNewOrder(aeron_batch))
                                .is_err()
                            {
                                // Nothing reached the engine: roll back every
                                // reservation made while assembling this batch.
                                for &(_, order_id, status) in &sbe_results {
                                    if order_id == 0 || status != ws_sbe::WS_STATUS_OPEN {
                                        continue;
                                    }
                                    if let Some((_, meta)) = state.pending_meta.remove(&order_id) {
                                        state.risk_engine.release_order_margin(
                                            meta.user_id,
                                            meta.initial_margin_atoms,
                                        );
                                        let symbol = lightning_transport::unpack_str16(&meta.symbol)
                                            .unwrap_or("BTC_USDT");
                                        let (_, quote) =
                                            symbol.split_once('_').unwrap_or(("BTC", "USDT"));
                                        release_cache_frozen(
                                            &state.account_cache,
                                            meta.user_id,
                                            quote,
                                            lightning_domain::money::AmountAtoms::from_atoms(
                                                meta.initial_margin_atoms,
                                            )
                                            .to_f64(),
                                        );
                                    }
                                }
                                return Some(ws_sbe::encode_error(
                                    "system busy — aeron command queue full",
                                ));
                            }
                        }
                    }

                    Some(ws_sbe::encode_orders_placed(&batch_id, &sbe_results))
                };
                return if let Some(lock) = user_lock {
                    let _output = lock.replies.lock().unwrap_or_else(|poison| poison.into_inner());
                    lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit_batch)
                } else {
                    admit_batch()
                };
            }

            // ── Standalone engine path ─────────────────────────────────────────────────────
            let mut sa_results: Vec<(u64, u64, u8)> = Vec::with_capacity(orders.len());

            for order_val in orders {
                let coid = order_val
                    .get("client_order_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                macro_rules! sa_rej {
                    ($r:expr) => {{
                        let _ = ($r, &coid);
                        sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                        continue;
                    }};
                }
                let symbol = match order_val.get("symbol").and_then(|v| v.as_str()) {
                    Some(s) => s.to_owned(),
                    None => sa_rej!("Missing symbol"),
                };
                let side = match order_val.get("side").and_then(|v| v.as_str()) {
                    Some(s) => s.to_owned(),
                    None => sa_rej!("Missing side"),
                };
                let order_type = order_val
                    .get("order_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("limit")
                    .to_owned();
                let time_in_force: Option<String> = order_val
                    .get("time_in_force")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_ascii_lowercase());
                let price: Option<f64> = order_val.get("price").and_then(|v| v.as_f64());
                let qty = match order_val
                    .get("qty")
                    .or_else(|| order_val.get("quantity"))
                    .and_then(|v| v.as_f64())
                {
                    Some(q) => q,
                    None => sa_rej!("Missing qty"),
                };

                let engine_side = match side.as_str() {
                    "buy" => Side::Buy,
                    "sell" => Side::Sell,
                    _ => sa_rej!("Invalid side"),
                };

                let tif = match order_type.as_str() {
                    "ioc" => TimeInForce::IOC,
                    "fok" => TimeInForce::FOK,
                    "post_only" => TimeInForce::PostOnly,
                    "market" => TimeInForce::IOC,
                    "limit" | "gtc" => match time_in_force.as_deref() {
                        Some("ioc") => TimeInForce::IOC,
                        Some("fok") => TimeInForce::FOK,
                        Some("post_only") => TimeInForce::PostOnly,
                        _ => TimeInForce::GTC,
                    },
                    _ => sa_rej!("Unknown order type"),
                };

                // ── Standalone engine path ───────────────────────────────────
                let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = state
                    .engines
                    .as_ref()
                    .and_then(|m| m.get(&symbol).map(|e| e.value().clone()));
                if state.engines.is_some() && engine_opt.is_none() {
                    sa_rej!(format!("Unknown symbol: {}", symbol));
                }
                let engine = match engine_opt {
                    Some(e) => e,
                    None => sa_rej!("No matching engine configured"),
                };

                let now_ns = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);

                let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
                let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);

                let best_opposing_price: Option<f64> = {
                    let eng = engine.lock().unwrap();
                    let levels = eng.get_top_levels(1, engine_side == Side::Sell);
                    levels.first().map(|(p, _)| rules.ticks_to_price(*p))
                };

                let freeze_price_val: f64 = if side == "buy" {
                    price.or(best_opposing_price).unwrap_or(0.0)
                } else {
                    0.0
                };

                let db_order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed) as i64;
                let db_result = sqlx::query_as::<_, lightning_domain::user::models::DbOrder>(
                    "INSERT INTO orders (id, user_id, symbol, side, order_type, price_atoms, quantity_atoms, filled_atoms, status, freeze_price_atoms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, 0, 'PENDING', $8) RETURNING *",
                )
                .bind(db_order_id)
                .bind(user_id)
                .bind(&symbol)
                .bind(&side)
                .bind(&order_type)
                .bind(price.and_then(|x| lightning_domain::money::AmountAtoms::from_f64_round(x).ok()).map(|a| a.atoms()))
                .bind(lightning_domain::money::AmountAtoms::from_f64_round(qty).map(|a| a.atoms()).unwrap_or(0))
                .bind(lightning_domain::money::AmountAtoms::from_f64_round(freeze_price_val).map(|a| a.atoms()).unwrap_or(0))
                .fetch_one(state.db.as_ref())
                .await;

                if let Err(e) = db_result {
                    let _ = e;
                    sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                    continue;
                }

                let fixed_order = match lightning_domain::symbol_rules::FixedOrderInput::from_order_fields(
                    db_order_id as u64,
                    &symbol,
                    engine_side,
                    &order_type,
                    price,
                    qty,
                    tif,
                    now_ns,
                ) {
                    Ok(o) => o,
                    Err(_reason) => {
                        sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                        continue;
                    }
                };

                let engine_order = if fixed_order.is_market {
                    Order::new_market(
                        fixed_order.id,
                        fixed_order.side,
                        fixed_order.quantity_lots,
                        fixed_order.timestamp,
                    )
                } else {
                    Order::new(
                        fixed_order.id,
                        fixed_order.side,
                        fixed_order.price_ticks,
                        fixed_order.quantity_lots,
                        fixed_order.time_in_force,
                        fixed_order.timestamp,
                    )
                };

                // Freeze funds.
                let repo = AccountRepository::new(state.db.as_ref());
                let freeze_result = if side == "buy" {
                    let freeze_amount = freeze_price_val * qty;
                if freeze_amount > 0.0 {
                    repo.freeze_for_buy(user_id, quote_asset, freeze_amount)
                        .await
                } else {
                    Ok(AccountBalance::default())
                }
                } else {
                    repo.freeze_for_sell(user_id, base_asset, qty).await
                };

                let frozen_asset = if side == "buy" {
                    quote_asset
                } else {
                    base_asset
                };
                match freeze_result {
                    Err(_e) => {
                        let _ = sqlx::query("DELETE FROM orders WHERE id=$1")
                            .bind(db_order_id)
                            .execute(state.db.as_ref())
                            .await;
                        sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                        continue;
                    }
                    Ok(snapshot) if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 => {
                        state
                            .account_cache
                            .entry(user_id)
                            .or_insert_with(std::collections::HashMap::new)
                            .insert(frozen_asset.to_string(), snapshot);
                        if let Some(tx) = state.user_tx.get(user_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_balance_update(
                                    frozen_asset,
                                    snapshot.balance(),
                                    snapshot.available(),
                                    snapshot.frozen(),
                                ),
                                0,
                            ));
                        }
                    }
                    Ok(_) => {}
                }

                let engine_result = {
                    let mut eng = engine.lock().unwrap();
                    eng.place_order(engine_order)
                };
                let result = match engine_result {
                    Ok(r) => r,
                    Err(_e) => {
                        let _ = sqlx::query("DELETE FROM orders WHERE id = $1")
                            .bind(db_order_id)
                            .execute(state.db.as_ref())
                            .await;
                        if side == "buy" {
                            let p = price.or(best_opposing_price).unwrap_or(0.0);
                            if p > 0.0 {
                                let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                            }
                        } else {
                            let _ = repo.release_frozen(user_id, base_asset, qty).await;
                        }
                        sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                        continue;
                    }
                };

                let db_status = db_status_from_engine(result.status).as_str();
                let filled_qty = rules.lots_to_quantity(result.filled_lots);
                let _ = sqlx::query(
                    "UPDATE orders SET status = $1, filled_atoms = $2, updated_at = NOW() WHERE id = $3",
                )
                .bind(db_status)
                .bind(filled_qty)
                .bind(db_order_id)
                .execute(state.db.as_ref())
                .await;

                if result.status == OrderStatus::Rejected {
                    if side == "buy" {
                        let p = price.or(best_opposing_price).unwrap_or(0.0);
                        if p > 0.0 {
                            let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                        }
                    } else {
                        let _ = repo.release_frozen(user_id, base_asset, qty).await;
                    }
                    sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                    continue;
                }

                sa_results.push((
                    db_order_id as u64,
                    db_order_id as u64,
                    ws_sbe::WS_STATUS_OPEN,
                ));
            }

            Some(ws_sbe::encode_orders_placed(&batch_id, &sa_results))
        }

        ClientMsg::BatchCancel { order_ids } => {
            let user_id = match session.user_id {
                Some(id) => id,
                None => return Some(ws_sbe::encode_error("Not authenticated")),
            };
            if !is_user_owned_by_this_desk(state, user_id) {
                return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                    user_id,
                    state.desk_id,
                )));
            }
            if order_ids.is_empty() {
                return Some(ws_sbe::encode_batch_cancel_ok(0));
            }
            let n = batch_cancel_by_ids(user_id, &order_ids, state, &personal_tx).await;
            Some(ws_sbe::encode_batch_cancel_ok(n as u32))
        }
    }
}

/// Cancel a specific list of orders by ID for `user_id`.
/// Sends all cancel requests to Aeron in one BatchCancel command. In Aeron mode,
/// DB/funds/WS updates wait for engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
async fn batch_cancel_by_ids(
    user_id: i64,
    order_ids: &[i64],
    state: &AppState,
    personal_tx: &WsReplySender,
) -> usize {
    if order_ids.is_empty() {
        return 0;
    }

    // Aeron mode: send cancels directly to the engine without a DB round-trip.
    // The DB query was the dominant latency source (>500ms under load), causing
    // the market-maker's cancel confirmation timeout to fire before the cancel
    // even reached the engine.  Fund release / DB update happen via CancelConfirmed
    // when the engine's CANCELLED event arrives back through the Aeron spin thread.
    if state.engines.is_none() {
        if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
            let reqs: smallvec::SmallVec<[lightning_transport::wire::sbe::CancelOrderRequest; 64]> = order_ids
                .iter()
                .map(|&id| lightning_transport::wire::sbe::CancelOrderRequest {
                    order_id: id as u64,
                    participant_id: user_id as u64,
                    response_stream_id: state.response_stream_id,
                    _pad: [0; 4],
                })
                .collect();
            return if aeron_cmd_tx
                .push(lightning_transport::AeronCmd::BatchCancel(reqs))
                .is_ok()
            {
                order_ids.len()
            } else {
                0
            };
        }
    }

    // Standalone mode: query DB to get order details for synchronous fund release.
    #[derive(sqlx::FromRow)]
    struct OpenOrder {
        id: i64,
        symbol: String,
        side: String,
        freeze_price: f64,
        quantity: f64,
        filled: f64,
    }

    let rows: Vec<OpenOrder> = sqlx::query_as(
        "SELECT id, symbol, side,
                COALESCE(freeze_price, COALESCE(price, 0.0)) as freeze_price,
                quantity, filled FROM orders
         WHERE id = ANY($1) AND user_id = $2 AND status IN ('PENDING','TRADING')",
    )
    .bind(order_ids)
    .bind(user_id)
    .fetch_all(state.db.as_ref())
    .await
    .unwrap_or_default();

    if rows.is_empty() {
        return 0;
    }

    if let Some(engines) = &state.engines {
        for order in &rows {
            if let Some(engine) = engines.get(&order.symbol) {
                let _ = {
                    let mut eng = engine.lock().unwrap();
                    eng.cancel_order(order.id as u64)
                };
            }
        }
    }

    // Batch UPDATE all matching orders in one query.
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let _ =
        sqlx::query("DELETE FROM orders WHERE id = ANY($1) AND status IN ('PENDING','TRADING')")
            .bind(&ids[..])
            .execute(state.db.as_ref())
            .await;

    let repo = lightning_storage::pg::account_repository::AccountRepository::new(state.db.as_ref());
    let ts = unix_now();
    let count = rows.len();

    for order in rows {
        let remaining = (order.quantity - order.filled).max(0.0);
        let (base_asset, quote_asset) = order.symbol.split_once('_').unwrap_or(("BTC", "USDT"));

        if order.side == "buy" {
            if order.freeze_price > 0.0 && remaining > 0.0 {
                let _ = repo
                    .release_frozen(user_id, quote_asset, order.freeze_price * remaining)
                    .await;
            }
        } else if remaining > 0.0 {
            let _ = repo.release_frozen(user_id, base_asset, remaining).await;
        }

        let _ = personal_tx.try_send((
            ws_sbe::encode_order_update(
                order.id as u64,
                0,
                ws_sbe::WS_STATUS_CANCELED,
                order.filled,
                0.0,
                ts,
            ),
            0,
        ));
    }

    count
}

/// Cancel all open orders for `user_id`, optionally filtered to a single symbol.
/// Cancels each order. In Aeron mode, DB/funds/WS updates wait for
/// engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
async fn bulk_cancel(
    user_id: i64,
    symbol: Option<&str>,
    state: &AppState,
    personal_tx: &WsReplySender,
) -> usize {
    #[derive(sqlx::FromRow)]
    struct OpenOrder {
        id: i64,
        symbol: String,
        side: String,
        freeze_price: f64,
        quantity: f64,
        filled: f64,
    }

    let rows: Vec<OpenOrder> = match symbol {
        Some(sym) => sqlx::query_as(
            "SELECT id, symbol, side,
                    COALESCE(freeze_price, COALESCE(price, 0.0)) as freeze_price,
                    quantity, filled FROM orders
             WHERE user_id=$1 AND symbol=$2 AND status IN ('PENDING','TRADING')",
        )
        .bind(user_id)
        .bind(sym),
        None => sqlx::query_as(
            "SELECT id, symbol, side,
                    COALESCE(freeze_price, COALESCE(price, 0.0)) as freeze_price,
                    quantity, filled FROM orders
             WHERE user_id=$1 AND status IN ('PENDING','TRADING')",
        )
        .bind(user_id),
    }
    .fetch_all(state.db.as_ref())
    .await
    .unwrap_or_default();

    if rows.is_empty() {
        return 0;
    }

    if state.engines.is_none() {
        if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
            let mut reqs = smallvec::SmallVec::<[lightning_transport::wire::sbe::CancelOrderRequest; 64]>::new();
            for order in &rows {
                reqs.push(lightning_transport::wire::sbe::CancelOrderRequest {
                    order_id: order.id as u64,
                    participant_id: user_id as u64,
                    response_stream_id: state.response_stream_id,
                    _pad: [0; 4],
                });
            }
            return if aeron_cmd_tx
                .push(lightning_transport::AeronCmd::BatchCancel(reqs))
                .is_ok()
            {
                rows.len()
            } else {
                0
            };
        }
    }

    if let Some(engines) = &state.engines {
        for order in &rows {
            if let Some(engine) = engines.get(&order.symbol) {
                let _ = {
                    let mut eng = engine.lock().unwrap();
                    eng.cancel_order(order.id as u64)
                };
            }
        }
    }

    // Batch UPDATE all matching orders in one query.
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let _ =
        sqlx::query("DELETE FROM orders WHERE id = ANY($1) AND status IN ('PENDING','TRADING')")
            .bind(&ids[..])
            .execute(state.db.as_ref())
            .await;

    let repo = lightning_storage::pg::account_repository::AccountRepository::new(state.db.as_ref());
    let ts = unix_now();
    let count = rows.len();

    for order in rows {
        let remaining = (order.quantity - order.filled).max(0.0);

        // Release frozen funds for the unfilled portion.
        let (base_asset, quote_asset) = order.symbol.split_once('_').unwrap_or(("BTC", "USDT"));

        if order.side == "buy" {
            if order.freeze_price > 0.0 && remaining > 0.0 {
                let _ = repo
                    .release_frozen(user_id, quote_asset, order.freeze_price * remaining)
                    .await;
            }
        } else if remaining > 0.0 {
            let _ = repo.release_frozen(user_id, base_asset, remaining).await;
        }

        // Push order_update to the caller's personal channel.
        let _ = personal_tx.try_send((
            ws_sbe::encode_order_update(
                order.id as u64,
                0,
                ws_sbe::WS_STATUS_CANCELED,
                order.filled,
                0.0,
                ts,
            ),
            0,
        ));
    }

    count
}

/// Build a depth snapshot SBE frame for the given symbol from the matching engine.
fn build_depth_sbe(engine: &Mutex<MatchingEngine>, symbol: &str) -> Vec<u8> {
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let (raw_bids, raw_asks) = {
        let eng = engine.lock().unwrap();
        (eng.get_top_levels(10, true), eng.get_top_levels(10, false))
    };
    let bids: Vec<(f64, f64)> = raw_bids
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    let asks: Vec<(f64, f64)> = raw_asks
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    ws_sbe::encode_depth(unix_now(), symbol, &bids, &asks)
}

/// Build a depth snapshot JSON for the given symbol from the matching engine.
/// Kept for unit tests only.
#[cfg(test)]
fn build_depth_json(engine: &Mutex<MatchingEngine>, symbol: &str) -> String {
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let (bids, asks) = {
        let eng = engine.lock().unwrap();
        (eng.get_top_levels(10, true), eng.get_top_levels(10, false))
    };
    let bids: Vec<_> = bids
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    let asks: Vec<_> = asks
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    serde_json::json!({
        "type": "depth",
        "symbol": symbol,
        "bids": bids,
        "asks": asks,
        "ts": unix_now()
    })
    .to_string()
}

/// Build and broadcast a depth snapshot for the given symbol.
pub fn broadcast_depth_pub(state: &AppState, symbol: &str) {
    if let Some(engines) = &state.engines {
        if let Some(engine) = engines.get(symbol) {
            state
                .market_fanout
                .send_owned(build_depth_sbe(engine.value(), symbol));
        }
    } else if let Some(depth_bytes) = state.last_depth.get(symbol) {
        // last_depth stores SBE bytes — send directly.
        state.market_fanout.send_bytes(depth_bytes.clone());
    }
}

// ─── Background market data broadcaster ─────────────────────────────────────

/// Snapshot every engine's top-of-book under brief per-engine locks.
/// Returned as owned data so the caller can build/send messages without
/// holding any DashMap shard or engine lock.
fn snapshot_all_engines(
    engines: &DashMap<String, Arc<Mutex<MatchingEngine>>>,
) -> Vec<(String, Vec<(f64, f64)>, Vec<(f64, f64)>)> {
    engines
        .iter()
        .map(|entry| {
            let symbol = entry.key().clone();
            let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);
            let eng = entry.value().lock().unwrap();
            let bids: Vec<_> = eng
                .get_top_levels(10, true)
                .into_iter()
                .filter(|(_, q)| *q > 0)
                .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
                .collect();
            let asks: Vec<_> = eng
                .get_top_levels(10, false)
                .into_iter()
                .filter(|(_, q)| *q > 0)
                .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
                .collect();
            (symbol, bids, asks)
        })
        .collect()
}

pub async fn market_data_broadcaster(state: AppState) {
    let mut depth_interval = tokio::time::interval(std::time::Duration::from_millis(200));
    depth_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = depth_interval.tick() => {
                if state.market_fanout.subscriber_count() == 0 {
                    continue;
                }
                // Only broadcast depth from local engines in standalone mode.
                // In Aeron mode, depth is pushed by exchange_engine via Aeron.
                if let Some(ref engines) = state.engines {
                    for (symbol, bids, asks) in snapshot_all_engines(engines) {
                        let msg = ws_sbe::encode_depth(unix_now(), &symbol, &bids, &asks);
                        let _ = state.market_fanout.send_owned(msg);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build_depth_json, market_price_band_from_levels, ClientMsg};
    use lightning_matching_core::engine::{MatchingEngine, PoolConfig};
    use lightning_matching_core::order::{Order, Side, TimeInForce};
    use serde_json::Value;
    use std::sync::Mutex;

    #[tokio::test]
    async fn inline_reply_waits_for_a_full_connection_queue() {
        use super::enqueue_inline_reply;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.try_send((vec![1], 0)).unwrap();

        let mut reply = std::pin::pin!(enqueue_inline_reply(&tx, vec![2]));
        assert!(futures::poll!(reply.as_mut()).is_pending());
        assert_eq!(rx.recv().await, Some((vec![1], 0)));
        assert!(reply.await);
        assert_eq!(rx.recv().await, Some((vec![2], 0)));

        drop(rx);
        assert!(!enqueue_inline_reply(&tx, vec![3]).await);
    }

    fn empty_engine() -> Mutex<MatchingEngine> {
        Mutex::new(MatchingEngine::new(PoolConfig::default()).unwrap())
    }

    #[test]
    fn parse_place_order_fast_handles_pressure_shape() {
        let msg = ClientMsg::parse(
            r#"{"type":"place_order","client_order_id":"p7-11","symbol":"BTC_USDT","side":"buy","order_type":"limit","price":5000.0,"qty":0.001}"#,
        )
        .unwrap();
        match msg {
            ClientMsg::PlaceOrder {
                client_order_id,
                symbol,
                side,
                order_type,
                price,
                qty,
                ..
            } => {
                assert_eq!(client_order_id, "p7-11");
                assert_eq!(symbol, "BTC_USDT");
                assert_eq!(side, "buy");
                assert_eq!(order_type, "limit");
                assert_eq!(price, Some(5000.0));
                assert_eq!(qty, 0.001);
            }
            _ => panic!("expected place_order"),
        }
    }

    #[test]
    fn parse_cancel_order_fast_handles_pressure_shape() {
        let msg = ClientMsg::parse(r#"{"type":"cancel_order","order_id":12345}"#).unwrap();
        match msg {
            ClientMsg::CancelOrder { order_id } => assert_eq!(order_id, 12345),
            _ => panic!("expected cancel_order"),
        }
    }

    #[test]
    fn build_depth_json_empty_book_has_empty_sides() {
        let engine = empty_engine();
        let v: Value = serde_json::from_str(&build_depth_json(&engine, "BTC_USDT")).unwrap();

        assert_eq!(v["type"], "depth");
        assert_eq!(v["symbol"], "BTC_USDT");
        assert!(v["bids"].as_array().unwrap().is_empty());
        assert!(v["asks"].as_array().unwrap().is_empty());
        assert!(v["ts"].as_u64().unwrap() > 0);
    }

    #[test]
    fn build_depth_json_includes_resting_orders() {
        let engine = empty_engine();
        {
            let mut eng = engine.lock().unwrap();
            // Resting bid at 100, resting ask at 101 — won't cross.
            eng.place_order(Order::new(1, Side::Buy, 100, 2, TimeInForce::GTC, 0))
                .unwrap();
            eng.place_order(Order::new(2, Side::Sell, 101, 3, TimeInForce::GTC, 0))
                .unwrap();
        }

        let v: Value = serde_json::from_str(&build_depth_json(&engine, "BTC_USDT")).unwrap();
        let bids = v["bids"].as_array().unwrap();
        let asks = v["asks"].as_array().unwrap();

        assert_eq!(bids.len(), 1);
        assert_eq!(asks.len(), 1);
        // Each level is serialized as a [price, qty] tuple.
        assert_eq!(bids[0][0].as_f64().unwrap(), 1.0);
        assert_eq!(bids[0][1].as_f64().unwrap(), 0.000002);
        assert_eq!(asks[0][0].as_f64().unwrap(), 1.01);
        assert_eq!(asks[0][1].as_f64().unwrap(), 0.000003);
    }

    #[test]
    fn build_depth_json_propagates_symbol_argument() {
        let engine = empty_engine();
        let v: Value = serde_json::from_str(&build_depth_json(&engine, "ETH_USDT")).unwrap();
        assert_eq!(v["symbol"], "ETH_USDT");
    }

    #[test]
    fn market_margin_band_covers_the_full_requested_quantity() {
        let asks = [(100, 2), (101, 3), (102, 5)];
        assert_eq!(market_price_band_from_levels(&asks, 1), Some((100, 100)));
        assert_eq!(market_price_band_from_levels(&asks, 5), Some((100, 101)));
        assert_eq!(market_price_band_from_levels(&asks, 11), None);
    }
}
