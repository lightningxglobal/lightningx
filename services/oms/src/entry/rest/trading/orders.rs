use super::*;
use crate::entry::order_input::{Amount, CheckedOrder, PlaceOrderInput};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use lightning_model::OrderReason;

// ─── PersistEvent helpers (REST → Aeron → redis-writer) ──────────────────────

/// Publish the new order's row (`pending`) on the persist stream before the
/// engine round-trip, so Redis and PG know the order while it is in flight.
/// Never dropped and never spinning (D12). No-op without a persist stream
/// (standalone mode).
pub(crate) async fn publish_rest_order_row(state: &AppState, order_id: u64, meta: &OrderMeta) {
    use crate::runtime::PersistSink;
    let staged = crate::runtime::StagedPersistFrames::default();
    staged.enqueue(crate::runtime::order_upsert_frame(
        order_id,
        meta,
        OrderStatus::Pending,
        None,
        0.0,
    ));
    crate::runtime::publish_owed(state.persist_pub.as_deref(), staged).await;
}

// ─── Orders ───────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(crate) struct OrderQuery {
    order_id: Option<String>,
    symbol: Option<String>,
    status: Option<String>,
    limit: Option<i64>,
}

/// An `order_id` query value: a positive integer, else None (→ 400).
pub(crate) fn parse_order_id(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok().filter(|&id| id > 0)
}

fn bad_request(message: &str) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": message}))).into_response()
}

fn orders_body(rows: &[DbOrder]) -> axum::response::Response {
    let items: Vec<Value> = rows
        .iter()
        .map(lightning_storage::api_json::order_json)
        .collect();
    (StatusCode::OK, Json(Value::Array(items))).into_response()
}

/// GET /api/orders — the caller's orders, newest first, as a JSON array
/// of `order_json` items. Filters combine: `order_id=` (one order, 0 or 1
/// items), `symbol=`, `status=` (`open`, `history` or a status name; else
/// 400), `limit=` (default 50, at most 500).
pub(crate) async fn handle_orders(
    State(s): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<OrderQuery>, QueryRejection>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let Query(q) = match q {
        Ok(q) => q,
        Err(rejection) => return bad_request(&rejection.body_text()),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    let order_id = match q.order_id.as_deref().map(parse_order_id) {
        None => None,
        Some(Some(id)) => Some(id),
        Some(None) => return bad_request("order_id must be a positive integer"),
    };
    let statuses = match q
        .status
        .as_deref()
        .map(lightning_storage::api_json::parse_status_filter)
    {
        None => None,
        Some(Some(codes)) => Some(codes),
        Some(None) => return bad_request("status must be open, history or an order status name"),
    };
    let limit = match q.limit {
        None => 50,
        Some(limit) if limit > 0 => limit.min(500),
        Some(_) => return bad_request("limit must be a positive integer"),
    };

    // Fast paths from Redis, which holds live orders only: a hit there is
    // fresher than PG (pg-writer may lag); a miss or an error falls
    // through to PG, which also has terminal history.
    if let Some(conn_template) = s.redis.as_ref() {
        let mut conn = conn_template.clone();
        if let Some(id) = order_id {
            match lightning_storage::redis_store::get_order(&mut conn, id, user_id).await {
                Ok(Some(order)) => {
                    let symbol_ok = q.symbol.as_deref().is_none_or(|sym| order.symbol == sym);
                    let status_ok = statuses
                        .as_ref()
                        .is_none_or(|codes| codes.contains(&order.status));
                    if symbol_ok && status_ok {
                        return orders_body(std::slice::from_ref(&order));
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    "Redis get_order failed for order_id={id} user_id={user_id}: {e} — falling back to PG"
                ),
            }
        } else if q.status.as_deref() == Some("open") {
            match lightning_storage::redis_store::list_user_open_orders(
                &mut conn,
                user_id,
                q.symbol.as_deref(),
                limit as usize,
            )
            .await
            {
                Ok(rows) => return orders_body(&rows),
                Err(e) => tracing::warn!(
                    "Redis list_user_open_orders failed for user={user_id}: {e} — falling back to PG"
                ),
            }
        }
    }

    let statuses: Option<Vec<i16>> = statuses.map(|codes| codes.to_vec());
    let orders = sqlx::query_as::<_, DbOrder>(
        "SELECT * FROM orders_readable WHERE user_id = $1 AND ($2::text IS NULL OR symbol = $2)
           AND ($3::bigint IS NULL OR id = $3) AND ($4::smallint[] IS NULL OR status = ANY($4))
         ORDER BY created_at DESC LIMIT $5",
    )
    .bind(user_id)
    .bind(&q.symbol)
    .bind(order_id)
    .bind(&statuses)
    .bind(limit)
    .fetch_all(s.db.as_ref())
    .await;
    match orders {
        Ok(rows) => orders_body(&rows),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ─── Fills ────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(crate) struct FillQuery {
    symbol: Option<String>,
    order_id: Option<String>,
    limit: Option<i64>,
}

/// GET /api/fills and GET /api/trades — the caller's fills, one per side of
/// a trade (a self-trade lists both), newest first, as a JSON array of
/// `fill_json` items. `symbol=`, `order_id=` (a positive integer), `limit=`
/// (default 50, at most 500); a malformed query is a 400.
pub(crate) async fn handle_fills(
    State(s): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<FillQuery>, QueryRejection>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let Query(q) = match q {
        Ok(q) => q,
        Err(rejection) => return bad_request(&rejection.body_text()),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    let order_id = match q.order_id.as_deref().map(parse_order_id) {
        None => None,
        Some(Some(id)) => Some(id),
        Some(None) => return bad_request("order_id must be a positive integer"),
    };
    let limit = match q.limit {
        None => 50,
        Some(limit) if limit > 0 => limit.min(500),
        Some(_) => return bad_request("limit must be a positive integer"),
    };
    let filter = lightning_storage::pg::fills::FillFilter {
        user_id,
        symbol: q.symbol,
        order_id,
        limit,
        offset: 0,
    };
    let rows = async {
        let mut conn = s.db.acquire().await?;
        lightning_storage::pg::fills::list_user_fills(&mut conn, &filter).await
    }
    .await;
    match rows {
        Ok(rows) => {
            let items: Vec<Value> = rows
                .iter()
                .map(|(fill, coid)| lightning_storage::api_json::fill_json(fill, coid.as_deref()))
                .collect();
            (StatusCode::OK, Json(Value::Array(items))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ─── Order placement ──────────────────────────────────────────────────────────

/// POST /api/orders body. Price and quantity are decimal strings only.
#[derive(Deserialize)]
pub(crate) struct PlaceOrderRequest {
    symbol: String,
    side: String,
    order_type: String,
    #[serde(default)]
    price: Option<Value>,
    #[serde(default)]
    quantity: Option<Value>,
    #[serde(default)]
    client_order_id: Option<Value>,
    #[serde(default)]
    reduce_only: bool,
}

impl PlaceOrderRequest {
    fn input(&self) -> PlaceOrderInput {
        PlaceOrderInput {
            // A client order id that is not a string is invalid, like "".
            client_order_id: self
                .client_order_id
                .as_ref()
                .map(|c| c.as_str().unwrap_or("").to_owned()),
            symbol: self.symbol.clone(),
            side: self.side.clone(),
            order_type: self.order_type.clone(),
            time_in_force: None,
            price: Amount::from_json(self.price.as_ref()),
            qty: Amount::from_json(self.quantity.as_ref()),
            reduce_only: self.reduce_only,
        }
    }
}

/// An order refused before it got an id (it has no row): 400 with the
/// reason's name; a retryable refusal keeps its retry status (429 rate
/// limited, 503 busy / engine unavailable).
fn order_refused(reason: OrderReason) -> axum::response::Response {
    let status = match reason {
        OrderReason::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        OrderReason::SystemBusy | OrderReason::EngineUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    (
        status,
        Json(json!({"error": reason.name(), "reason": reason.name()})),
    )
        .into_response()
}

/// The order with an id, as the customer sees it.
fn order_body(order: &DbOrder) -> axum::response::Response {
    (
        StatusCode::OK,
        Json(lightning_storage::api_json::order_json(order)),
    )
        .into_response()
}

/// Whether a stored order has the content of a repeated request: same
/// symbol, side, type, time in force, flags, quantity, and (limit orders)
/// price. A market order's stored price is its protective cap, so it is
/// not compared.
fn same_content(existing: &DbOrder, symbol: &str, order: &CheckedOrder) -> bool {
    existing.symbol == symbol
        && existing.side == i16::from(order.side.code())
        && existing.order_type == i16::from(order.terms.order_type.code())
        && existing.time_in_force == i16::from(order.terms.time_in_force.code())
        && existing.flags == i16::from(order.terms.flags.0)
        && existing.quantity_atoms == order.qty.atoms()
        && (order.terms.order_type == lightning_model::OrderType::Market
            || existing.price_atoms == order.price.map(|p| p.atoms()))
}

/// The open order Redis maps `client_order_id` to. `Ok(None)`: no live
/// entry (never used, or the order closed and Redis dropped it). `Err`:
/// Redis could not be read; the caller must not treat the id as new.
async fn live_client_order(
    conn: &mut crate::entry::rest::RedisConn,
    user_id: i64,
    client_order_id: &str,
) -> anyhow::Result<Option<DbOrder>> {
    use redis::AsyncCommands;
    let prior: Option<i64> = conn
        .hget(
            lightning_storage::redis_store::key_user_coid(user_id),
            client_order_id,
        )
        .await?;
    match prior {
        Some(id) => lightning_storage::redis_store::get_order(conn, id, user_id).await,
        None => Ok(None),
    }
}

/// POST /api/orders. A refusal before the order id is a 4xx/503 with the
/// reason (see `order_refused`); once the order has an id the answer is
/// 200 with the order (`order_json`), whatever its status.
pub(crate) async fn handle_place_order(
    State(s): State<AppState>,
    headers: HeaderMap,
    req: Result<Json<PlaceOrderRequest>, JsonRejection>,
) -> impl IntoResponse {
    // The order's created_at: when the OMS received it.
    let received_at = chrono::Utc::now();
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let Json(req) = match req {
        Ok(req) => req,
        Err(rejection) => return bad_request(&rejection.body_text()),
    };
    if s.rate_limiter
        .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
        .is_err()
    {
        return order_refused(OrderReason::RateLimited);
    }
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    s.risk_engine.ensure_account(user_id);

    let order = match crate::entry::order_input::check_order(
        &req.input(),
        lightning_model::OrderSource::ApiRest,
    ) {
        Ok(order) => order,
        Err((reason, _)) => return order_refused(reason),
    };
    // T2 halt gate: a halted symbol rejects order ENTRY at the REST edge
    // (cancels still work; reduce-only de-risking is allowed through).
    if !req.reduce_only && s.exchange_config.is_halted(&req.symbol) {
        return order_refused(OrderReason::InstrumentNotTrading);
    }
    let fixed_shape = order.shape;

    // Idempotent client order ids: Redis holds the ids of OPEN orders only
    // (its memory stays bounded); a miss is checked in PG, whose unique
    // (user_id, client_order_id) index makes it one indexed lookup and which
    // keeps closed orders. A known id with the same content answers with
    // the existing order; with other content it is refused as a duplicate.
    // A read error fails the request (503, the client retries) instead of
    // treating the id as new. A retry racing the first insert's persistence
    // (neither Redis nor PG has it yet) can still execute twice.
    if let Some(client_order_id) = order.client_order_id.as_ref().map(|c| c.as_str()) {
        let live = match s.redis.as_ref() {
            Some(redis) => live_client_order(&mut redis.clone(), user_id, client_order_id).await,
            None => Ok(None),
        };
        let known = match live {
            Ok(None) => sqlx::query_as::<_, DbOrder>(
                "SELECT * FROM orders_readable WHERE user_id=$1 AND client_order_id=$2",
            )
            .bind(user_id)
            .bind(client_order_id)
            .fetch_optional(s.db.as_ref())
            .await
            .map_err(anyhow::Error::from),
            other => other,
        };
        match known {
            Ok(Some(existing)) if same_content(&existing, &req.symbol, &order) => {
                return order_body(&existing);
            }
            Ok(Some(_)) => return order_refused(OrderReason::DuplicateClientOrderId),
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("client order id check failed for user={user_id}: {e}");
                return order_refused(OrderReason::SystemBusy);
            }
        }
    }

    let engine_side = order.side;
    let terms = order.terms;
    let tif = terms.time_in_force;

    // In Aeron mode we don't have a local engine; in standalone mode we do.
    let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = s
        .engines
        .as_ref()
        .and_then(|m| m.get(&req.symbol).map(|e| e.value().clone()));

    if s.engines.is_some() && engine_opt.is_none() {
        return order_refused(OrderReason::InvalidSymbol);
    }

    let sym_parts: Vec<&str> = req.symbol.splitn(2, '_').collect();
    let base_asset = sym_parts.first().copied().unwrap_or("BTC");
    let quote_asset = sym_parts.last().copied().unwrap_or("USDT");
    // Listed: check_order above rejected unlisted symbols.
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&req.symbol);

    // Use the same protected-market and margin-price rules as WebSocket.
    let (order_price_ticks, margin_price_ticks) = match fixed_shape.price_ticks {
        Some(limit_ticks) => {
            let best_bid = if engine_side == Side::Sell {
                if let Some(ref engine) = engine_opt {
                    engine
                        .lock()
                        .unwrap()
                        .get_top_levels(1, true)
                        .first()
                        .map(|(p, _)| *p)
                } else {
                    s.last_depth
                        .get(&req.symbol)
                        .and_then(|buf| {
                            lightning_transport::wire::ws_sbe::decode_best_price(&buf, false)
                        })
                        .and_then(|p| rules.price_to_ticks(p).ok())
                }
            } else {
                None
            };
            (limit_ticks, limit_ticks.max(best_bid.unwrap_or(0)))
        }
        None => {
            let Some((best_ticks, protection_ticks)) = crate::entry::ws::market_price_band_ticks(
                &s,
                engine_opt.as_ref(),
                &req.symbol,
                engine_side,
                fixed_shape.quantity_lots,
                rules,
            ) else {
                // Not enough visible depth to price a market order's margin.
                return order_refused(OrderReason::PriceOutOfBand);
            };
            let margin_ticks = if engine_side == Side::Buy {
                protection_ticks
            } else {
                best_ticks
            };
            (protection_ticks, margin_ticks)
        }
    };
    let freeze_price = rules.ticks_to_price(margin_price_ticks);
    let notional_atoms = lightning_domain::risk::calc::calc_notional_atoms(
        margin_price_ticks,
        fixed_shape.quantity_lots,
        rules.notional_scale,
    );
    let initial_margin_atoms = lightning_domain::risk::calc::calc_initial_margin_atoms(
        notional_atoms,
        rules.default_leverage,
    );
    if initial_margin_atoms <= 0 {
        // A margin that rounds to nothing: the order is too small.
        return order_refused(OrderReason::BelowMinNotional);
    }
    let sym16 = lightning_transport::pack_str16(&req.symbol);
    if let Err(reason) = s.risk_engine.check_position_limit(
        user_id,
        lightning_transport::wire::instruments::id_of(&sym16),
        fixed_shape.quantity_lots,
        rules.max_position_lots,
    ) {
        return order_refused(reason);
    }
    if let Err(reason) = s.risk_engine.check_symbol_oi_limit(
        lightning_transport::wire::instruments::id_of(&sym16),
        fixed_shape.quantity_lots,
        rules.max_symbol_oi_lots,
    ) {
        return order_refused(reason);
    }
    if req.reduce_only {
        if let Err(reason) =
            s.risk_engine
                .check_reduce_only(user_id, lightning_transport::wire::instruments::id_of(&sym16), engine_side, fixed_shape.quantity_lots)
        {
            return order_refused(reason);
        }
    }
    if let Err(reason) = s.risk_engine.check_leverage_tier(
        user_id,
        lightning_transport::wire::instruments::id_of(&sym16),
        notional_atoms,
        rules.notional_scale,
        s.risk_tiers.as_slice(),
        rules.default_leverage,
    ) {
        return order_refused(reason);
    }
    // D12: refuse before the id and the reservation while the persist
    // queue is near full (no id, no row).
    if !crate::runtime::persist_admits(s.persist_pub.as_deref()) {
        return order_refused(OrderReason::SystemBusy);
    }
    if let Err(reason) = s
        .risk_engine
        .check_and_reserve_margin(user_id, initial_margin_atoms)
    {
        return order_refused(reason);
    }

    let repo = AccountRepository::new(s.db.as_ref());

    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    // Same shared AtomicU64 counter as the WS path so REST and WS IDs never
    // collide regardless of the Postgres sequence value.
    let rest_order_id = s.next_order_id.fetch_add(1, Ordering::Relaxed) as i64;
    let db_order_id = rest_order_id;
    // Split mode: the owning worker's dedupe map learns this order as soon
    // as it has an id (before any await), so a WS repeat of the id is
    // answered with it. If the order is refused later, the note names a
    // rejected order, as a REST repeat answered from Redis / PG would.
    if let Some(coid) = order.client_order_id {
        s.admission_inboxes.note(
            user_id,
            coid,
            crate::entry::admissions::OrderContent::of(&req.symbol, &order),
            db_order_id as u64,
        );
    }

    // Build the DbOrder shape clients expect directly from the request —
    // PG INSERT is removed from the hot path. The row will be INSERT'd
    // asynchronously by the spin thread's BatchUpsertOrder when the engine
    // returns ACCEPTED (same path WS PlaceOrders uses). Redis L1 sees the
    // OrderUpsert frame before the engine round-trip completes (via
    // publish_rest_order_row below), so GET /api/orders?order_id= can find it
    // immediately.
    let now_utc = received_at;
    let to_atoms = |v: f64| {
        AmountAtoms::from_f64_round(v)
            .map(|a| a.atoms())
            .unwrap_or(0)
    };
    // The price sent to the engine: the limit, or a market order's
    // protective cap.
    let sent_price = rules.ticks_to_price(order_price_ticks);
    let meta = OrderMeta {
        user_id,
        symbol: sym16,
        side: engine_side,
        terms,
        created_at_ms: received_at.timestamp_millis(),
        parent_order_id: None,
        price: Some(sent_price),
        qty: order.qty.to_f64(),
        client_order_id: order.client_order_id,
        freeze_price,
        initial_margin_atoms,
        first_reply_slot: None,
        liq_price_ticks: 0,
    };
    let db_order = DbOrder {
        id: db_order_id,
        user_id,
        trading_account_no: 0,
        symbol: req.symbol.clone(),
        side: i16::from(engine_side.code()),
        order_type: i16::from(terms.order_type.code()),
        time_in_force: i16::from(tif.code()),
        flags: i16::from(terms.flags.0),
        source: i16::from(terms.source.code()),
        price_atoms: Some(to_atoms(sent_price)).filter(|&p| p > 0),
        quantity_atoms: order.qty.atoms(),
        filled_atoms: 0,
        trigger_price_atoms: None,
        trigger_direction: None,
        parent_order_id: None,
        status: i16::from(OrderStatus::Pending.code()),
        reason: None,
        client_order_id: order.client_order_id.map(|c| c.as_str().to_owned()),
        created_at: now_utc,
        updated_at: now_utc,
    };

    // Mirror the new row to Redis L1 immediately, before the engine round-trip.
    // Standalone mode (persist_pub=None) skips this; Aeron mode keeps Redis
    // in sync without waiting for the DB worker's batch path.
    publish_rest_order_row(&s, db_order_id as u64, &meta).await;

    // ── Route to engine: local (standalone) vs Aeron (desk) ──────────────────
    if let Some(engine) = engine_opt {
        // Standalone mode: run through local matching engine.
        let fixed_order = match lightning_domain::symbol_rules::FixedOrderInput::from_order_fields(
            db_order_id as u64,
            &req.symbol,
            engine_side,
            &req.order_type,
            order.price,
            order.qty,
            tif,
            now_ns,
        ) {
            Ok(order) => order,
            Err(reason) => {
                s.risk_engine
                    .release_order_margin(user_id, initial_margin_atoms);
                return order_refused(reason);
            }
        };
        let engine_order = Order::new(
            fixed_order.id,
            fixed_order.side,
            order_price_ticks,
            fixed_order.quantity_lots,
            fixed_order.time_in_force,
            fixed_order.timestamp,
        );

        let engine_result = {
            let mut eng = engine.lock().unwrap();
            eng.place_order(engine_order)
        };

        let result = match engine_result {
            Ok(r) => r,
            Err(e) => {
                // Order rows are never deleted. This path writes no row
                // (persist_pub is None in standalone mode); close one if a
                // caller ever did.
                let _ = sqlx::query(
                    "UPDATE orders SET status = 6, reason = $2, updated_at = NOW()
                     WHERE id = $1 AND status IN (1, 2, 3)",
                )
                .bind(db_order_id)
                .bind(i16::from(lightning_model::OrderReason::SystemBusy.code()))
                .execute(s.db.as_ref())
                .await;
                s.risk_engine
                    .release_order_margin(user_id, initial_margin_atoms);
                tracing::warn!("standalone engine refused order {db_order_id}: {e}");
                return order_refused(OrderReason::SystemBusy);
            }
        };

        let db_status = i16::from(result.status.code());
        let filled_qty = rules.lots_to_quantity(result.filled_lots);

        let _ = sqlx::query(
            "UPDATE orders SET status=$1, filled_atoms=$2, reason=$4, updated_at=NOW() WHERE id=$3",
        )
        .bind(db_status)
        .bind(
            lightning_domain::money::AmountAtoms::from_f64_round(filled_qty)
                .map(|a| a.atoms())
                .unwrap_or(0),
        )
        .bind(db_order_id)
        .bind(result.reason.map(|r| i16::from(r.code())))
        .execute(s.db.as_ref())
        .await;

        let engine_view = DbOrder {
            status: i16::from(result.status.code()),
            reason: result.reason.map(|r| i16::from(r.code())),
            filled_atoms: AmountAtoms::from_f64_round(filled_qty).map_or(0, |a| a.atoms()),
            ..db_order.clone()
        };
        // Zero-fill IOC / market / FOK / PostOnly: canceled with its reason.
        if result.status == OrderStatus::Canceled && result.filled_lots == 0 {
            s.risk_engine
                .release_order_margin(user_id, initial_margin_atoms);
            return order_body(&engine_view);
        }

        // ── Settle fills (standalone path) ────────────────────────────────────
        let mut notified_maker_uids: std::collections::HashSet<i64> =
            std::collections::HashSet::new();
        let mut consumed_margin_atoms = 0i64;
        for &(maker_order_id, fp_ticks, fq_lots) in &result.fills {
            if fp_ticks <= 0 || fq_lots <= 0 {
                continue;
            }
            let fp = rules.ticks_to_price(fp_ticks);
            let fq = rules.lots_to_quantity(fq_lots);
            let fill_notional = lightning_domain::risk::calc::calc_notional_atoms(
                fp_ticks,
                fq_lots,
                rules.notional_scale,
            );
            let fill_margin = lightning_domain::risk::calc::calc_initial_margin_atoms(
                fill_notional,
                rules.default_leverage,
            );
            // Only what this order still had reserved leaves order margin.
            let consumed = fill_margin
                .min(initial_margin_atoms - consumed_margin_atoms)
                .max(0);
            consumed_margin_atoms += consumed;
            s.risk_engine.on_fill_reserved(
                user_id,
                lightning_transport::wire::instruments::id_of(&sym16),
                engine_side,
                fp_ticks,
                fq_lots,
                fill_margin,
                consumed,
                rules.notional_scale,
                rules.default_leverage,
                rules.maintenance_rate_bps,
                0,
            );

            let maker_uid: Option<i64> =
                sqlx::query_scalar("SELECT user_id FROM orders WHERE id=$1")
                    .bind(maker_order_id as i64)
                    .fetch_optional(s.db.as_ref())
                    .await
                    .unwrap_or(None);

            let (buyer_id, seller_id) = if req.side == "buy" {
                (user_id, maker_uid.unwrap_or(0))
            } else {
                (maker_uid.unwrap_or(0), user_id)
            };

            if buyer_id > 0 && seller_id > 0 {
                // Four account legs + fund audit in one transaction. No trade
                // row: pg-writer is the single writer of trades, and the
                // standalone engine (legacy only) assigns no trade ids.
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
                    )
                    .await;
            }

            let _ = sqlx::query(
                "UPDATE orders SET filled_atoms = filled_atoms + $1,
                 status = CASE WHEN filled_atoms + $1 >= quantity_atoms THEN 4 ELSE 3 END,
                 updated_at = NOW() WHERE id = $2",
            )
            .bind(
                lightning_domain::money::AmountAtoms::from_f64_round(fq)
                    .map(|a| a.atoms())
                    .unwrap_or(0),
            )
            .bind(maker_order_id as i64)
            .execute(s.db.as_ref())
            .await;

            if let Some(uid) = maker_uid {
                notified_maker_uids.insert(uid);
            }
        }

        // An IOC partial now ends `Canceled` with a fill (zero-fill returned above).
        let terminal_ioc_partial =
            fixed_order.time_in_force == TimeInForce::IOC && result.status == OrderStatus::Canceled;
        if result.status == OrderStatus::Filled || terminal_ioc_partial {
            let remaining_margin = initial_margin_atoms.saturating_sub(consumed_margin_atoms);
            if remaining_margin > 0 {
                s.risk_engine
                    .release_order_margin(user_id, remaining_margin);
            }
        }

        let all_notify: Vec<i64> = std::iter::once(user_id)
            .chain(notified_maker_uids.into_iter())
            .collect();
        for uid in all_notify {
            if let Some(tx) = s.user_tx.get(uid) {
                let repo2 = AccountRepository::new(s.db.as_ref());
                if let Ok(accounts) = repo2.get_all_accounts(uid).await {
                    for acc in accounts {
                        let _ = tx
                            .send((
                                lightning_transport::wire::ws_sbe::encode_balance_update(
                                    &acc.asset,
                                    AmountAtoms::from_atoms(acc.balance_atoms).to_f64(),
                                    AmountAtoms::from_atoms(acc.balance_atoms - acc.frozen_atoms)
                                        .to_f64(),
                                    AmountAtoms::from_atoms(acc.frozen_atoms).to_f64(),
                                ),
                                0,
                            ))
                            .await;
                    }
                }
                if let Some(pos) =
                    crate::positions::position_for_user_asset(s.db.as_ref(), uid, base_asset).await
                {
                    let _ = tx
                        .send((
                            lightning_transport::wire::ws_sbe::encode_position_update(
                                base_asset,
                                pos.quantity,
                                pos.entry_price,
                            ),
                            0,
                        ))
                        .await;
                }
            }
        }

        if filled_qty > 0.0 {
            let avg_fill_price = if !result.fills.is_empty() {
                let cost: f64 = result
                    .fills
                    .iter()
                    .map(|&(_, p, q)| rules.ticks_to_price(p) * rules.lots_to_quantity(q))
                    .sum();
                cost / filled_qty
            } else {
                rules.ticks_to_price(order_price_ticks)
            };
            let now_us = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_micros() as u64)
                .unwrap_or(0);
            let _ = s
                .market_fanout
                .send_owned(lightning_transport::wire::ws_sbe::encode_trade(
                    avg_fill_price,
                    filled_qty,
                    engine_side.code(),
                    now_us,
                    &req.symbol,
                    // One frame sums the fills of this order: no single trade id.
                    0,
                ));
        }

        crate::entry::ws::broadcast_depth_pub(&s, &req.symbol);

        if let Some(tx) = s.user_tx.get(user_id) {
            // The engine's status and reason: an IOC partial is terminal.
            let update = lightning_transport::wire::ws_sbe::WsOrderUpdate {
                order_id: db_order_id as u64,
                status: result.status,
                reason: result.reason,
                client_order_id: order.client_order_id,
                filled_qty,
                last_fill_price: 0.0,
                ts_ms: crate::runtime::now_ms() as u64,
                trade_id: 0,
            };
            let _ = tx
                .send((
                    lightning_transport::wire::ws_sbe::encode_order_update(&update),
                    0,
                ))
                .await;
        }

        return match sqlx::query_as::<_, DbOrder>("SELECT * FROM orders_readable WHERE id=$1")
            .bind(db_order_id)
            .fetch_one(s.db.as_ref())
            .await
        {
            Ok(o) => order_body(&o),
            Err(_) => order_body(&engine_view),
        };
    }

    // ── Aeron mode: publish order to exchange_engine, await OrderUpdate ───────
    if let Some(aeron_cmd_tx) = &s.aeron_cmd_tx {
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;

        let sym_bytes = sym16;

        let sbe_req = SbeNewOrder {
            client_order_id: db_order_id as u64,
            participant_id: user_id as u64,
            price_ticks: order_price_ticks,
            quantity_lots: fixed_shape.quantity_lots,
            side: lightning_transport::side_to_wire(engine_side),
            time_in_force: lightning_transport::tif_to_wire(tif),
            response_stream_id: s.response_stream_id,
            reduce_only: u8::from(req.reduce_only),
            _pad: [0; 9],
            symbol: sym_bytes,
        };

        // Insert pending_meta so the spin thread's ACCEPTED handler triggers
        // BatchUpsertOrder (PG INSERT). Same pattern as WS PlaceOrders —
        // REST POST no longer does its own synchronous INSERT, the spin
        // thread is the sole writer to PG for these rows.
        s.pending_meta.insert(db_order_id as u64, meta);

        let (tx, rx) = oneshot::channel::<OrderUpdateMsg>();
        s.pending_orders.insert(db_order_id as u64, tx);

        if aeron_cmd_tx.push(AeronCmd::NewOrder(sbe_req)).is_err() {
            s.pending_orders.remove(&(db_order_id as u64));
            // The row went out on the persist stream above: close it as
            // rejected through the same stream (pg-writer writes PG, and
            // Redis drops it). Order rows are never deleted.
            if let Some((_, meta)) = s.pending_meta.remove(&(db_order_id as u64)) {
                let staged = crate::runtime::StagedPersistFrames::default();
                crate::runtime::release_rejected_reservation(
                    db_order_id as u64,
                    &meta,
                    &s.risk_engine,
                    &staged,
                    lightning_model::OrderReason::SystemBusy,
                );
                crate::runtime::publish_owed(s.persist_pub.as_deref(), staged).await;
            }
            // The order has an id and its row is closed: answer with it.
            return order_body(&DbOrder {
                status: i16::from(OrderStatus::Rejected.code()),
                reason: Some(i16::from(OrderReason::SystemBusy.code())),
                updated_at: chrono::Utc::now(),
                ..db_order
            });
        }

        let update = match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
            Ok(Ok(msg)) => msg,
            // No engine answer in time: the order is still pending; its
            // outcome arrives on the WS stream and in GET /api/orders.
            Ok(Err(_)) | Err(_) => {
                s.pending_orders.remove(&(db_order_id as u64));
                return order_body(&db_order);
            }
        };

        // An unknown kind reads as rejected by an unavailable engine.
        let (status, reason) = crate::runtime::update_outcome(&update, tif, None).unwrap_or((
            OrderStatus::Rejected,
            Some(lightning_model::OrderReason::EngineUnavailable),
        ));

        // Copy packed struct fields to locals before use (avoids misaligned ref).
        let fill_qty: f64 = update.fill_qty;

        // Persist frames go out from the spin thread (BatchUpsertOrder /
        // BatchRejectOrder) after the engine event; this REST handler no
        // longer waits for that. Build the response from in-memory state
        // (db_order assembled before Aeron send) + the engine ACK fields.
        // Redis already mirrors the row via publish_rest_order_row above
        // for subsequent GET /api/orders?order_id= reads.
        let mut response_order = db_order.clone();
        response_order.status = i16::from(status.code());
        response_order.reason = reason.map(|r| i16::from(r.code()));
        response_order.filled_atoms = AmountAtoms::from_f64_round(fill_qty)
            .map(|a| a.atoms())
            .unwrap_or(0);
        response_order.updated_at = chrono::Utc::now();

        return order_body(&response_order);
    }

    // Neither engine nor Aeron — should not happen.
    s.risk_engine
        .release_order_margin(user_id, initial_margin_atoms);
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": "No matching engine configured"})),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CancelQuery {
    order_id: Option<String>,
    symbol: Option<String>,
}

/// DELETE /api/orders — with `order_id=N` cancels that one order (an
/// untriggered trigger order through `cancel_trigger`, a live order in
/// the engine); without `order_id` cancels all of the caller's live
/// orders (optional `symbol=`). An `order_id` that is not a positive
/// integer, `order_id` together with `symbol`, an unknown or repeated
/// parameter, or any request body is a 400 and cancels nothing: targets
/// are query parameters only, and a target the handler cannot read must
/// never turn into "cancel all".
pub(crate) async fn handle_delete_orders(
    State(s): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<CancelQuery>, QueryRejection>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let Query(q) = match q {
        Ok(q) => q,
        Err(rejection) => return bad_request(&rejection.body_text()),
    };
    if !body.is_empty() {
        return bad_request("DELETE /api/orders takes no body; use the order_id query parameter");
    }
    let order_id = match (q.order_id.as_deref().map(parse_order_id), q.symbol) {
        (None, symbol) => return cancel_all_orders(&s, user_id, symbol).await,
        (Some(None), _) => return bad_request("order_id must be a positive integer"),
        (Some(Some(_)), Some(_)) => return bad_request("order_id and symbol cannot be combined"),
        (Some(Some(id)), None) => id,
    };
    if let Err(reason) = s
        .rate_limiter
        .try_consume(user_id, crate::entry::rate_limit::OpClass::Cancel)
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": reason})),
        )
            .into_response();
    }
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    let status: Result<Option<i16>, sqlx::Error> =
        sqlx::query_scalar("SELECT status FROM orders WHERE id = $1 AND user_id = $2")
            .bind(order_id)
            .bind(user_id)
            .fetch_optional(s.db.as_ref())
            .await;
    match status {
        Ok(Some(st)) if st == i16::from(OrderStatus::Untriggered.code()) => {
            cancel_trigger_order(&s, user_id, order_id).await
        }
        Ok(_) => cancel_live_order(&s, user_id, order_id).await,
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// Cancel one live (pending / open / partially filled) order; 404 when
/// the caller has no such live order.
async fn cancel_live_order(s: &AppState, user_id: i64, order_id: i64) -> axum::response::Response {
    // Fetch order details before cancelling so we know what to unfreeze.
    let order_row = sqlx::query(
        "SELECT symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                price_atoms::float8 / 1e8::float8 AS price, quantity_atoms::float8 / 1e8::float8 AS quantity,
                filled_atoms::float8 / 1e8::float8 AS filled FROM orders_readable
         WHERE id = $1 AND user_id = $2 AND status IN (1, 2, 3)",
    )
    .bind(order_id)
    .bind(user_id)
    .fetch_optional(s.db.as_ref())
    .await;

    let order_row = match order_row {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Order not found or already closed"})),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };

    use sqlx::Row;
    let symbol: String = order_row.get("symbol");
    let side: String = order_row.get("side");
    let price: Option<f64> = order_row.get("price");
    let quantity: f64 = order_row.get("quantity");
    let filled: f64 = order_row.get("filled");
    let remaining = quantity - filled;

    if s.engines.is_none() {
        if let Some(aeron_cmd_tx) = &s.aeron_cmd_tx {
            let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
                order_id: order_id as u64,
                participant_id: user_id as u64,
                response_stream_id: s.response_stream_id,
                _pad: [0; 4],
            };
            if aeron_cmd_tx.push(AeronCmd::Cancel(cancel_req)).is_err() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error": "Aeron channel closed"})),
                )
                    .into_response();
            }
            return (
                StatusCode::ACCEPTED,
                Json(json!({"order_id": order_id.to_string(), "status": "cancel_submitted"})),
            )
                .into_response();
        }
    }

    let upd = sqlx::query(
        "UPDATE orders SET status = 5, reason = 1, updated_at = NOW()
         WHERE id = $1 AND user_id = $2 AND status IN (1, 2, 3)",
    )
    .bind(order_id)
    .bind(user_id)
    .execute(s.db.as_ref())
    .await;

    match upd {
        Ok(r) if r.rows_affected() > 0 => {}
        Ok(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Order not found or already closed"})),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    }

    // Best-effort cancel in engine for this symbol (standalone mode only).
    if let Some(engines) = &s.engines {
        if let Some(engine) = engines.get(&symbol) {
            let res = {
                let mut eng = engine.lock().unwrap();
                eng.cancel_order(order_id as u64)
            };
            if let Err(e) = res {
                tracing::warn!("engine cancel_order({}) failed: {:?}", order_id, e);
            }
        }
    } else if let Some(aeron_cmd_tx) = &s.aeron_cmd_tx {
        // Aeron mode: send cancel to exchange_engine via lock-free channel.
        let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
            order_id: order_id as u64,
            participant_id: user_id as u64,
            response_stream_id: s.response_stream_id,
            _pad: [0; 4],
        };
        let _ = aeron_cmd_tx.push(AeronCmd::Cancel(cancel_req));
    }

    // Release frozen funds for the unfilled portion.
    let sym_parts: Vec<&str> = symbol.splitn(2, '_').collect();
    let base_asset = sym_parts.first().copied().unwrap_or("BTC");
    let quote_asset = sym_parts.last().copied().unwrap_or("USDT");
    let repo = AccountRepository::new(&s.db);
    if side == "buy" {
        let freeze_price = price.unwrap_or(0.0);
        if freeze_price > 0.0 && remaining > 0.0 {
            let _ = repo
                .release_frozen(user_id, quote_asset, freeze_price * remaining)
                .await;
        }
    } else if remaining > 0.0 {
        let _ = repo.release_frozen(user_id, base_asset, remaining).await;
    }

    // Notify the user's WS subscribers (other tabs, etc.) that the order is
    // gone — the WS path does this too, this brings the REST path in line.
    if let Some(tx) = s.user_tx.get(user_id) {
        let _ = tx.send((user_canceled_update(order_id as u64), 0)).await;
    }

    (
        StatusCode::OK,
        Json(json!({"order_id": order_id.to_string(), "status": "canceled"})),
    )
        .into_response()
}

/// ORDER_UPDATE for an order the user canceled (standalone mode, which
/// keeps no client order id).
fn user_canceled_update(order_id: u64) -> Vec<u8> {
    use lightning_transport::wire::ws_sbe;
    ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
        order_id,
        status: OrderStatus::Canceled,
        reason: Some(OrderReason::UserCanceled),
        client_order_id: None,
        filled_qty: 0.0,
        last_fill_price: 0.0,
        ts_ms: crate::runtime::now_ms() as u64,
        trade_id: 0,
    })
}

/// DELETE /api/orders without `order_id` — cancel ALL open orders for the
/// authenticated user, optionally only in `symbol_filter`.
///
/// Aeron mode: submits a batch-cancel to the engine asynchronously; fund release
/// arrives via the CancelConfirmed path when each CANCELLED event comes back.
/// Standalone mode: cancels each order synchronously and releases frozen funds.
async fn cancel_all_orders(
    s: &AppState,
    user_id: i64,
    symbol_filter: Option<String>,
) -> axum::response::Response {
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }

    #[derive(sqlx::FromRow)]
    struct OpenOrder {
        id: i64,
        symbol: String,
        side: String,
        price: Option<f64>,
        quantity: f64,
        filled: f64,
    }

    let rows: Vec<OpenOrder> = {
        let query_str = if symbol_filter.is_some() {
            "SELECT id, symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                price_atoms::float8 / 1e8::float8 AS price, quantity_atoms::float8 / 1e8::float8 AS quantity,
                filled_atoms::float8 / 1e8::float8 AS filled FROM orders_readable
             WHERE user_id = $1 AND symbol = $2 AND status IN (1, 2, 3)"
        } else {
            "SELECT id, symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                price_atoms::float8 / 1e8::float8 AS price, quantity_atoms::float8 / 1e8::float8 AS quantity,
                filled_atoms::float8 / 1e8::float8 AS filled FROM orders_readable
             WHERE user_id = $1 AND status IN (1, 2, 3)"
        };
        let mut q = sqlx::query_as::<_, OpenOrder>(query_str).bind(user_id);
        if let Some(ref sym) = symbol_filter {
            q = q.bind(sym);
        }
        match q.fetch_all(s.db.as_ref()).await {
            Ok(rows) => rows,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        }
    };

    if rows.is_empty() {
        return (StatusCode::OK, Json(json!({"canceled_count": 0}))).into_response();
    }

    let order_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();

    // ── Aeron mode: batch-cancel in the engine; fund release via CancelConfirmed ─
    if s.engines.is_none() {
        if let Some(aeron_cmd_tx) = &s.aeron_cmd_tx {
            let reqs: smallvec::SmallVec<[lightning_transport::wire::sbe::CancelOrderRequest; 64]> =
                order_ids
                    .iter()
                    .map(|&id| lightning_transport::wire::sbe::CancelOrderRequest {
                        order_id: id as u64,
                        participant_id: user_id as u64,
                        response_stream_id: s.response_stream_id,
                        _pad: [0; 4],
                    })
                    .collect();
            let count = reqs.len();
            if aeron_cmd_tx.push(AeronCmd::BatchCancel(reqs)).is_ok() {
                return (
                    StatusCode::ACCEPTED,
                    Json(json!({"submitted_count": count})),
                )
                    .into_response();
            }
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": "Aeron channel closed"})),
            )
                .into_response();
        }
    }

    // ── Standalone mode: cancel in engine + DB + release frozen funds ─────────
    let mut cancelled = 0usize;
    let repo = AccountRepository::new(&s.db);

    for row in &rows {
        // Cancel in matching engine.
        if let Some(engines) = &s.engines {
            if let Some(engine) = engines.get(&row.symbol) {
                let _ = engine.lock().unwrap().cancel_order(row.id as u64);
            }
        }

        // Mark as CANCELLED in DB.
        let upd = sqlx::query(
            "UPDATE orders SET status = 5, reason = 1, updated_at = NOW()
             WHERE id = $1 AND user_id = $2 AND status IN (1, 2, 3)",
        )
        .bind(row.id)
        .bind(user_id)
        .execute(s.db.as_ref())
        .await;

        if upd.map(|r| r.rows_affected() > 0).unwrap_or(false) {
            cancelled += 1;
        }

        // Release frozen funds for the unfilled remainder.
        let remaining = row.quantity - row.filled;
        if remaining > 0.0 {
            let sym_parts: Vec<&str> = row.symbol.splitn(2, '_').collect();
            let base_asset = sym_parts.first().copied().unwrap_or("BTC");
            let quote_asset = sym_parts.last().copied().unwrap_or("USDT");
            if row.side == "buy" {
                if let Some(fp) = row.price.filter(|&p| p > 0.0) {
                    let _ = repo
                        .release_frozen(user_id, quote_asset, fp * remaining)
                        .await;
                }
            } else {
                let _ = repo.release_frozen(user_id, base_asset, remaining).await;
            }
        }

        // Notify open WS connections for this user.
        if let Some(tx) = s.user_tx.get(user_id) {
            let _ = tx.send((user_canceled_update(row.id as u64), 0)).await;
        }
    }

    (StatusCode::OK, Json(json!({"canceled_count": cancelled}))).into_response()
}

#[cfg(test)]
mod client_order_id_tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    const ONE_USDT: i64 = 100_000_000;

    fn request(client_order_id: &str) -> PlaceOrderRequest {
        PlaceOrderRequest {
            symbol: "BTC_USDT".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            price: Some(json!("50000")),
            quantity: Some(json!("0.01")),
            client_order_id: Some(json!(client_order_id)),
            reduce_only: false,
        }
    }

    fn place_with_client_id(
        state: &AppState,
        uid: i64,
        client_order_id: &str,
    ) -> tokio::task::JoinHandle<axum::response::Response> {
        place_request(state, uid, request(client_order_id))
    }

    fn place_request(
        state: &AppState,
        uid: i64,
        req: PlaceOrderRequest,
    ) -> tokio::task::JoinHandle<axum::response::Response> {
        let state = state.clone();
        let claims = user_service::Claims {
            sub: uid,
            email: String::new(),
            exp: usize::MAX,
        };
        tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_order(State(state), HeaderMap::new(), Ok(Json(req)))
                .await
                .into_response()
        }))
    }

    async fn body(response: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn try_redis() -> Option<RedisConn> {
        let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into());
        let client = redis::Client::open(url).ok()?;
        let mut conn = client.get_multiplexed_async_connection().await.ok()?;
        let _: String = redis::cmd("PING").query_async(&mut conn).await.ok()?;
        Some(conn)
    }

    async fn try_pg() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 2).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    /// The order closed and Redis dropped its client id entry: a retry is
    /// answered from PG with the existing order, never placed again.
    #[tokio::test]
    async fn retry_of_a_closed_order_is_answered_from_pg() {
        let (Some(pg), Some(redis)) = (try_pg().await, try_redis().await) else {
            println!("skip: no PostgreSQL or Redis");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let uid: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("rest_coid_{nanos}@lightning.test"))
        .fetch_one(&pg)
        .await
        .unwrap();
        let order_id = 960_000_000_000 + uid;
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                 price_atoms, quantity_atoms, filled_atoms, client_order_id)
             VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, 4, $3, 1000000, 1000000, 'K')",
        )
        .bind(order_id)
        .bind(uid)
        .bind(50_000 * ONE_USDT)
        .execute(&pg)
        .await
        .unwrap();
        let state = AppState {
            db: Arc::new(pg.clone()),
            redis: Some(redis),
            ..crate::entry::rest::test_state(uid)
        };
        state.risk_engine.initialize_account(uid, 1_000 * ONE_USDT);

        let response = place_with_client_id(&state, uid, "K").await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            body(response).await["order_id"],
            json!(order_id.to_string())
        );
        assert!(
            state.aeron_cmd_tx.as_ref().unwrap().is_empty(),
            "no second order"
        );

        // The same id with other content is a duplicate, not the order.
        let other = PlaceOrderRequest {
            quantity: Some(json!("0.02")),
            ..request("K")
        };
        let response = place_request(&state, uid, other).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body(response).await,
            json!({"error": "duplicate_client_order_id", "reason": "duplicate_client_order_id"}),
        );
        assert!(
            state.aeron_cmd_tx.as_ref().unwrap().is_empty(),
            "no second order"
        );

        for sql in [
            "DELETE FROM orders WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(uid).execute(&pg).await;
        }
    }

    /// Redis cannot be read: the id is not known to be new, so the request
    /// fails with 503 for the client to retry, and nothing is placed.
    #[tokio::test]
    async fn redis_error_is_503_and_places_nothing() {
        let Some(mut redis) = try_redis().await else {
            println!("skip: no Redis");
            return;
        };
        let uid = 961_001;
        // HGET on a string key fails with WRONGTYPE.
        let key = lightning_storage::redis_store::key_user_coid(uid);
        let _: () = redis::AsyncCommands::set(&mut redis, &key, "not a hash")
            .await
            .unwrap();
        let state = AppState {
            redis: Some(redis.clone()),
            ..crate::entry::rest::test_state(uid)
        };
        state.risk_engine.initialize_account(uid, 1_000 * ONE_USDT);

        let response = place_with_client_id(&state, uid, "K").await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
        let _: () = redis::AsyncCommands::del(&mut redis, &key).await.unwrap();
    }

    /// Split mode: an order REST admits with a client order id is posted
    /// to the owning worker's map, so a WS repeat in the same uptime is
    /// answered with it instead of placed again.
    #[tokio::test]
    async fn rest_admission_reaches_the_worker_map() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let uid: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("rest_to_ws_{nanos}@lightning.test"))
        .fetch_one(&pg)
        .await
        .unwrap();
        let state = AppState {
            db: Arc::new(pg),
            ..crate::entry::rest::test_state(uid)
        };
        state.risk_engine.initialize_account(uid, 1_000 * ONE_USDT);
        let inboxes = state.admission_inboxes.install(2, 8, |_| 1);

        let placed = body(place_with_client_id(&state, uid, "R").await.unwrap()).await;
        let order_id: u64 = placed["order_id"].as_str().unwrap().parse().unwrap();
        let mut worker = crate::entry::admissions::Admissions::new(8);
        worker.absorb(&inboxes[1]);
        let order = crate::entry::order_input::check_order(
            &request("R").input(),
            lightning_model::OrderSource::ApiWs,
        )
        .unwrap();
        let content = crate::entry::admissions::OrderContent::of("BTC_USDT", &order);
        let coid = lightning_model::ClientOrderId::parse("R").unwrap();
        assert_eq!(
            worker.seen(uid, coid, &content),
            crate::entry::admissions::Seen::Same(order_id)
        );
        assert!(inboxes[0].is_empty(), "only the owning worker is told");
    }

    /// PostgreSQL cannot be read: 503, nothing placed.
    #[tokio::test]
    async fn pg_error_is_503_and_places_nothing() {
        let uid = 961_002;
        let unreachable = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        let state = AppState {
            db: Arc::new(unreachable),
            ..crate::entry::rest::test_state(uid)
        };
        state.risk_engine.initialize_account(uid, 1_000 * ONE_USDT);

        let response = place_with_client_id(&state, uid, "K").await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
    }
}

#[cfg(test)]
mod margin_tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    const ONE_USDT: i64 = 100_000_000;
    /// 50,000 × 0.01 at 10× leverage.
    const BUY_MARGIN: i64 = 50 * ONE_USDT;

    fn margin_state(uid: i64, trading_usdt: i64) -> AppState {
        let state = crate::entry::rest::test_state(uid);
        state
            .risk_engine
            .initialize_account(uid, trading_usdt * ONE_USDT);
        state
    }

    fn place(state: &AppState, uid: i64) -> tokio::task::JoinHandle<axum::response::Response> {
        let state = state.clone();
        let claims = user_service::Claims {
            sub: uid,
            email: String::new(),
            exp: usize::MAX,
        };
        let req = PlaceOrderRequest {
            symbol: "BTC_USDT".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            price: Some(json!("50000")),
            quantity: Some(json!("0.01")),
            client_order_id: None,
            reduce_only: false,
        };
        tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_order(State(state), HeaderMap::new(), Ok(Json(req)))
                .await
                .into_response()
        }))
    }

    /// Waits for the order to reach the engine queue, checks the
    /// reservation, then answers the waiting request with ACCEPTED.
    async fn accept_submitted(state: &AppState, uid: i64) {
        let queue = state.aeron_cmd_tx.as_ref().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let req = loop {
            if let Some(AeronCmd::NewOrder(req)) = queue.pop() {
                break req;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "order never reached the engine queue"
            );
            tokio::task::yield_now().await;
        };
        let order_id = req.client_order_id;
        let (_, waiter) = state.pending_orders.remove(&order_id).unwrap();
        let accepted = OrderUpdateMsg::accepted(order_id, order_id, uid as u64, 0);
        let _ = waiter.send(accepted);
    }

    #[tokio::test]
    async fn rest_order_reserves_trading_margin_and_leaves_the_wallet_alone() {
        let state = margin_state(7, 1_000);
        let response = place(&state, 7);
        accept_submitted(&state, 7).await;

        let response = response.await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            (&body["status"], &body["reason"]),
            (&json!("open"), &Value::Null)
        );
        assert_eq!(
            (&body["price"], &body["quantity"]),
            (&json!("50000"), &json!("0.01"))
        );
        assert_eq!(
            state.risk_engine.account_snapshot(7).unwrap().order_margin,
            BUY_MARGIN
        );
        let persist = state.persist_pub.as_ref().unwrap();
        assert!(std::iter::from_fn(|| persist.pop()).all(|f| f.as_account_set().is_none()));
    }

    /// A well-formed symbol that is not listed is a 400, not a panic.
    #[tokio::test]
    async fn rest_order_for_an_unlisted_symbol_is_rejected() {
        let state = margin_state(7, 1_000);
        let claims = user_service::Claims {
            sub: 7,
            email: String::new(),
            exp: usize::MAX,
        };
        let req = PlaceOrderRequest {
            symbol: "ZZZ_USDT".into(),
            side: "buy".into(),
            order_type: "limit".into(),
            price: Some(json!("50000")),
            quantity: Some(json!("0.01")),
            client_order_id: None,
            reduce_only: false,
        };
        let s = state.clone();
        let response = tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_order(State(s), HeaderMap::new(), Ok(Json(req)))
                .await
                .into_response()
        }))
        .await
        .expect("handler must not panic");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "invalid_symbol", "reason": "invalid_symbol"}),
        );
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
        assert_eq!(
            state.risk_engine.account_snapshot(7).unwrap().order_margin,
            0
        );
    }

    #[tokio::test]
    async fn rest_order_over_trading_margin_is_rejected_with_the_risk_reason() {
        let state = margin_state(7, 10);
        let response = place(&state, 7).await.unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "insufficient_margin", "reason": "insufficient_margin"}),
        );
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
        assert_eq!(
            state.risk_engine.account_snapshot(7).unwrap().order_margin,
            0
        );
    }

    /// The order's row was already published (pg-writer and Redis get it)
    /// when the engine queue refuses it: the order is closed as rejected
    /// through the same stream, not deleted behind pg-writer's back.
    #[tokio::test]
    async fn rest_order_the_engine_queue_refuses_is_closed_through_the_persist_stream() {
        let state = AppState {
            aeron_cmd_tx: Some(Arc::new(crossbeam_queue::ArrayQueue::new(1))),
            ..margin_state(7, 1_000)
        };
        let full = lightning_transport::wire::sbe::CancelOrderRequest {
            order_id: 0,
            participant_id: 0,
            response_stream_id: 0,
            _pad: [0; 4],
        };
        assert!(
            state
                .aeron_cmd_tx
                .as_ref()
                .unwrap()
                .push(AeronCmd::Cancel(full))
                .is_ok()
        );

        let response = place(&state, 7).await.unwrap();
        // The order has an id: 200 with the order, closed rejected.
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            (&body["status"], &body["reason"]),
            (&json!("rejected"), &json!("system_busy"))
        );
        assert_eq!(
            state.risk_engine.account_snapshot(7).unwrap().order_margin,
            0
        );
        let persist = state.persist_pub.as_ref().unwrap();
        let rows: Vec<_> = std::iter::from_fn(|| persist.pop())
            .filter_map(|f| f.as_order_upsert_v2())
            .map(|p| (p.id, p.status, p.reason, p.source, p.created_at_ms))
            .collect();
        assert_eq!(rows.len(), 2, "the pending row, then its close");
        let (pending, closed) = (rows[0], rows[1]);
        assert_eq!(pending.0, closed.0);
        assert_eq!(
            (pending.1, pending.2, pending.3),
            (1, 0, 1),
            "pending, no reason, api_rest"
        );
        assert_eq!((closed.1, closed.2), (6, 39), "rejected, system_busy");
        assert_eq!(
            pending.4, closed.4,
            "created_at is the receive time, unchanged"
        );
        assert!(pending.4 > 0);
    }

    /// D12 admission gate: with the persist queue at capacity − headroom,
    /// a new order is refused as system busy before it gets an id or a
    /// reservation, and nothing is published for it.
    #[tokio::test]
    async fn rest_order_is_refused_before_its_id_when_the_persist_queue_is_near_full() {
        let state = margin_state(7, 1_000);
        let persist = state.persist_pub.as_ref().unwrap();
        let near_full = persist.capacity() - crate::runtime::admission_headroom(persist.capacity());
        let filler = lightning_transport::wire::persist_event::PersistFrame::zero();
        for _ in 0..near_full {
            assert!(persist.push(filler).is_ok());
        }
        let next_id = state.next_order_id.load(Ordering::Relaxed);

        let response = place(&state, 7).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "system_busy", "reason": "system_busy"}),
        );
        assert_eq!(
            state.next_order_id.load(Ordering::Relaxed),
            next_id,
            "no id allocated"
        );
        assert_eq!(
            state.risk_engine.account_snapshot(7).unwrap().order_margin,
            0,
            "nothing reserved"
        );
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
        assert_eq!(persist.len(), near_full, "no row published");

        // One frame drained: below the gate again, the order is admitted.
        persist.pop();
        let response = place(&state, 7);
        accept_submitted(&state, 7).await;
        assert_eq!(response.await.unwrap().status(), StatusCode::OK);
    }

    fn place_json(
        state: &AppState,
        uid: i64,
        body: Value,
    ) -> tokio::task::JoinHandle<axum::response::Response> {
        let state = state.clone();
        let claims = user_service::Claims {
            sub: uid,
            email: String::new(),
            exp: usize::MAX,
        };
        let req: PlaceOrderRequest = serde_json::from_value(body).unwrap();
        tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_order(State(state), HeaderMap::new(), Ok(Json(req)))
                .await
                .into_response()
        }))
    }

    async fn json_body(response: axum::response::Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn rest_place_accepts_decimal_strings() {
        let state = margin_state(7, 1_000);
        let response = place_json(
            &state,
            7,
            json!({"symbol": "BTC_USDT", "side": "buy", "order_type": "limit",
                                                     "price": "60000", "quantity": "0.01"}),
        );
        accept_submitted(&state, 7).await;
        let (status, body) = json_body(response.await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&body["price"], &body["quantity"], &body["status"]),
            (&json!("60000"), &json!("0.01"), &json!("open"))
        );
    }

    /// No visible depth to price a market order: price_out_of_band.
    #[tokio::test]
    async fn rest_market_order_without_depth_is_price_out_of_band() {
        let state = margin_state(7, 1_000);
        let body = json!({"symbol": "BTC_USDT", "side": "buy", "order_type": "market", "quantity": "0.01"});
        let (status, got) = json_body(place_json(&state, 7, body).await.unwrap()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            got,
            json!({"error": "price_out_of_band", "reason": "price_out_of_band"})
        );
    }

    #[tokio::test]
    async fn rest_place_rejects_json_numbers() {
        let state = margin_state(7, 1_000);
        let next_id = state.next_order_id.load(Ordering::Relaxed);
        for (body, reason) in [
            (
                json!({"symbol": "BTC_USDT", "side": "buy", "order_type": "limit", "price": 60000, "quantity": "0.01"}),
                "invalid_price",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "buy", "order_type": "limit", "price": "60000", "quantity": 0.01}),
                "invalid_quantity",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "buy", "order_type": "market", "quantity": 0.01}),
                "invalid_quantity",
            ),
        ] {
            let (status, got) = json_body(place_json(&state, 7, body).await.unwrap()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(got, json!({"error": reason, "reason": reason}));
        }
        assert_eq!(
            state.next_order_id.load(Ordering::Relaxed),
            next_id,
            "no id allocated"
        );
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
        assert_eq!(
            state.risk_engine.account_snapshot(7).unwrap().order_margin,
            0
        );
    }

    /// Client order ids are validated whole (never truncated): an invalid
    /// one is refused before an id is allocated.
    #[tokio::test]
    async fn rest_invalid_client_order_id_is_refused_before_an_id() {
        let state = margin_state(7, 1_000);
        let next_id = state.next_order_id.load(Ordering::Relaxed);
        for coid in [
            json!("a".repeat(33)),
            json!("é"),
            json!(""),
            json!("a b"),
            json!(7),
        ] {
            let body = json!({"symbol": "BTC_USDT", "side": "buy", "order_type": "limit",
                              "price": "50000", "quantity": "0.01", "client_order_id": coid});
            let (status, got) = json_body(place_json(&state, 7, body).await.unwrap()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(got["reason"], json!("invalid_client_order_id"));
        }
        assert_eq!(
            state.next_order_id.load(Ordering::Relaxed),
            next_id,
            "no id allocated"
        );
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
    }

    /// A malformed body (here: no symbol) is a 400 JSON error.
    #[tokio::test]
    async fn rest_malformed_body_is_a_json_400() {
        let state = margin_state(7, 1_000);
        let claims = user_service::Claims {
            sub: 7,
            email: String::new(),
            exp: usize::MAX,
        };
        let rejection = {
            let request = axum::http::Request::builder()
                .method("POST")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"side":"buy"}"#))
                .unwrap();
            <Json<PlaceOrderRequest> as axum::extract::FromRequest<()>>::from_request(request, &())
                .await
                .err()
                .expect("a rejection")
        };
        let s = state.clone();
        let response = tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_order(State(s), HeaderMap::new(), Err(rejection))
                .await
                .into_response()
        }))
        .await
        .unwrap();
        let (status, body) = json_body(response).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].is_string());
    }
}

#[cfg(test)]
mod fills_tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    async fn get(state: &AppState, uid: i64, query: &str) -> (StatusCode, Value) {
        let state = state.clone();
        let query = query.to_string();
        let claims = user_service::Claims {
            sub: uid,
            email: String::new(),
            exp: usize::MAX,
        };
        let response = with_principal(Principal::User(claims), async move {
            let q = Query::try_from_uri(&format!("/api/fills?{query}").parse().unwrap());
            handle_fills(State(state), HeaderMap::new(), q)
                .await
                .into_response()
        })
        .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// `/api/trades` is the caller's fills in the customer shape, newest
    /// first, one per side (a self-trade lists both), never another user's.
    #[tokio::test]
    async fn oms_trades_reads_fills() {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let Some(pg) = async {
            let pg = lightning_infra::db::create_pool_sized(&url, 2).await.ok()?;
            lightning_infra::db::run_migrations(&pg).await.ok()?;
            Some(pg)
        }
        .await
        else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut users = Vec::new();
        for tag in ["a", "b"] {
            let uid: i64 = sqlx::query_scalar(
                "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
            )
            .bind(format!("oms_fills_{tag}_{nanos}@lightning.test"))
            .fetch_one(&pg)
            .await
            .unwrap();
            users.push(uid);
        }
        let (uid, other) = (users[0], users[1]);
        let base = 962_000_000_000 + uid * 10;
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                 price_atoms, quantity_atoms, filled_atoms, client_order_id)
             VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, 4, 5000000000000, 1000000, 1000000, 'F1')",
        )
        .bind(base)
        .bind(uid)
        .execute(&pg)
        .await
        .unwrap();
        // Trade base+1 is a self-trade of `uid`; base+2 is `other`'s alone.
        for (trade, liquidity, order, user, side, at) in [
            (base + 1, 2_i16, base, uid, 1_i16, 1_700_000_000_i64),
            (base + 1, 1, base + 9, uid, 2, 1_700_000_000),
            (base + 2, 2, base + 8, other, 1, 1_700_000_005),
        ] {
            sqlx::query(
                "INSERT INTO fills (instrument_id, trade_id, liquidity, order_id, user_id, side, price_atoms,
                                    quantity_atoms, fee_atoms, realized_pnl_atoms, created_at)
                 VALUES (instrument_id_of('BTC_USDT'), $1, $2, $3, $4, $5, 5000000000000, 1000000, -2500, 150000000, to_timestamp($6))",
            )
            .bind(trade)
            .bind(liquidity)
            .bind(order)
            .bind(user)
            .bind(side)
            .bind(at as f64)
            .execute(&pg)
            .await
            .unwrap();
        }
        let state = AppState {
            db: Arc::new(pg.clone()),
            ..crate::entry::rest::test_state(uid)
        };

        let (status, body) = get(&state, uid, "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body.as_array().unwrap();
        assert_eq!(
            items.len(),
            2,
            "both sides of the self-trade, none of the other user's: {body}"
        );
        assert_eq!(
            items[0]["liquidity"], "maker",
            "same trade: liquidity breaks the tie"
        );
        assert_eq!(
            items[1],
            json!({
                "trade_id": (base + 1).to_string(),
                "symbol": "BTC_USDT",
                "order_id": base.to_string(),
                "client_order_id": "F1",
                "side": "buy",
                "liquidity": "taker",
                "price": "50000",
                "quantity": "0.01",
                "fee": "-0.000025",
                "fee_asset": "USDT",
                "realized_pnl": "1.5",
                "time": 1_700_000_000_000i64,
            })
        );
        let (_, by_order) = get(&state, uid, &format!("order_id={base}&limit=1")).await;
        assert_eq!(by_order.as_array().unwrap().len(), 1);
        assert_eq!(by_order[0]["order_id"], base.to_string());
        let (_, none) = get(&state, uid, "symbol=ETH_USDT").await;
        assert!(none.as_array().unwrap().is_empty());
        for bad in ["order_id=x", "order_id=0", "limit=0", "limit=abc"] {
            let (status, body) = get(&state, uid, bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
            assert!(body["error"].is_string());
        }

        for sql in [
            "DELETE FROM fills WHERE user_id = ANY($1)",
            "DELETE FROM orders WHERE user_id = ANY($1)",
            "DELETE FROM users WHERE id = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(&users).execute(&pg).await;
        }
    }
}
