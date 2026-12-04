use super::*;

#[derive(serde::Deserialize)]
pub(super) struct SetConfigRequest {
    symbol: String,
    /// Any omitted field is left unchanged.
    trading_halted: Option<bool>,
    maker_fee_bps: Option<i64>,
    taker_fee_bps: Option<i64>,
    /// Pass null explicitly to CLEAR a fee override back to the default.
    #[serde(default)]
    clear_maker_fee: bool,
    #[serde(default)]
    clear_taker_fee: bool,
}

/// T2 — set runtime controls for a symbol (halt/resume, fee override).
/// Persists to exchange_config, refreshes the in-memory mirror, audits.
pub(super) async fn handle_admin_set_config(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SetConfigRequest>,
) -> impl IntoResponse {
    if !admin_authorized(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "admin only"}))).into_response();
    }
    use crate::exchange_config::SymbolControl;
    let cur = s.exchange_config.get(&req.symbol);
    let next = SymbolControl {
        trading_halted: req.trading_halted.unwrap_or(cur.trading_halted),
        maker_fee_bps: if req.clear_maker_fee {
            None
        } else {
            req.maker_fee_bps.or(cur.maker_fee_bps)
        },
        taker_fee_bps: if req.clear_taker_fee {
            None
        } else {
            req.taker_fee_bps.or(cur.taker_fee_bps)
        },
    };
    if let Err(e) = sqlx::query(
        "INSERT INTO exchange_config (symbol, trading_halted, maker_fee_bps, taker_fee_bps, updated_by)
         VALUES ($1, $2, $3, $4, 'admin')
         ON CONFLICT (symbol) DO UPDATE SET
            trading_halted = EXCLUDED.trading_halted,
            maker_fee_bps = EXCLUDED.maker_fee_bps,
            taker_fee_bps = EXCLUDED.taker_fee_bps,
            updated_at = NOW(), updated_by = 'admin'",
    )
    .bind(&req.symbol)
    .bind(next.trading_halted)
    .bind(next.maker_fee_bps)
    .bind(next.taker_fee_bps)
    .execute(s.db.as_ref())
    .await
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response();
    }
    s.exchange_config.set(&req.symbol, next);
    user_service::audit(
        &s.db,
        None,
        "admin_set_config",
        None,
        json!({
            "symbol": req.symbol, "halted": next.trading_halted,
            "maker_fee_bps": next.maker_fee_bps, "taker_fee_bps": next.taker_fee_bps,
        }),
    )
    .await;
    (
        StatusCode::OK,
        Json(json!({
            "symbol": req.symbol,
            "trading_halted": next.trading_halted,
            "maker_fee_bps": next.maker_fee_bps,
            "taker_fee_bps": next.taker_fee_bps,
        })),
    )
        .into_response()
}

pub(super) async fn handle_admin_get_config(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !admin_authorized(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "admin only"}))).into_response();
    }
    let rows: Vec<Value> = s
        .exchange_config
        .all()
        .into_iter()
        .map(|(sym, c)| {
            json!({
                "symbol": sym, "trading_halted": c.trading_halted,
                "maker_fee_bps": c.maker_fee_bps, "taker_fee_bps": c.taker_fee_bps,
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({"config": rows}))).into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct ForceCloseRequest {
    user_id: i64,
    symbol: String,
}

/// T2 — admin force-close: inject a reduce-only market order that flattens
/// the user's position (manual intervention). Reuses the normal fill
/// pipeline; the position must exist and be owned by this desk's shard.
pub(super) async fn handle_admin_force_close(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ForceCloseRequest>,
) -> impl IntoResponse {
    if !admin_authorized(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "admin only"}))).into_response();
    }
    if let Err(error) = ensure_user_owned_by_this_desk(req.user_id, s.desk_id) {
        return error.into_response();
    }
    let sym16 = lightning_transport::wire::persist_event::pack_str(&req.symbol);
    let Some(pos) = s.risk_engine.positions.get(&(req.user_id, sym16)) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "no open position"})),
        )
            .into_response();
    };
    // Closing side: opposite the position.
    let close_side: u8 = match pos.side {
        lightning_domain::risk::PositionSide::Long => 1,
        lightning_domain::risk::PositionSide::Short => 0,
    };
    let qty = pos.qty_lots;
    drop(pos);
    let Some(cmd_tx) = s.liq_cmd_tx.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no command queue"})),
        )
            .into_response();
    };
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&req.symbol);
    let mark = s.risk_engine.mark_price_ticks(&sym16).unwrap_or(0);
    if mark <= 0 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no mark price"})),
        )
            .into_response();
    }
    // Aggressive IOC 5% through the mark so it fills.
    let exec = if close_side == 0 {
        mark + mark / 20
    } else {
        mark - mark / 20
    };
    let order_id = s
        .next_order_id
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let req_sbe = lightning_transport::wire::sbe::NewOrderRequest {
        client_order_id: order_id,
        participant_id: req.user_id as u64,
        price_ticks: exec,
        quantity_lots: qty,
        side: close_side,
        time_in_force: 1, // IOC
        response_stream_id: s.response_stream_id,
        reduce_only: 1,
        _pad: [0; 9],
        symbol: sym16,
    };
    let _ = rules;
    if cmd_tx
        .push(lightning_transport::AeronCmd::NewOrder(req_sbe))
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "command queue full"})),
        )
            .into_response();
    }
    user_service::audit(
        &s.db,
        Some(req.user_id),
        "admin_force_close",
        None,
        json!({"symbol": req.symbol, "qty_lots": qty, "order_id": order_id}),
    )
    .await;
    (
        StatusCode::OK,
        Json(json!({"order_id": order_id, "qty_lots": qty})),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct RevokeRequest {
    user_id: i64,
}

/// Revoke every outstanding token of a user. Admin-only
/// (EXCHANGE_ADMIN_TOKEN bearer; endpoint disabled when unset/short).
pub(super) async fn handle_admin_revoke(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RevokeRequest>,
) -> impl IntoResponse {
    // TODO(dual-control): sensitive admin ops should require two-person
    // approval — single admin token for now. Policy + approver roles are
    // a business decision; see docs/plans/deferred-todos.md §2. audit_log
    // is already the append-only ledger such a flow would build on.
    if !admin_authorized(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        );
    }
    let mut redis = s.redis.clone();
    if let Err(e) = user_service::revoke_user(redis.as_mut(), req.user_id).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        );
    }
    user_service::audit(
        &s.db,
        None,
        "admin_revoke",
        None,
        json!({"user_id": req.user_id}),
    )
    .await;
    (StatusCode::OK, Json(json!({"revoked": req.user_id})))
}

pub(super) async fn handle_admin_unrevoke(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RevokeRequest>,
) -> impl IntoResponse {
    if !admin_authorized(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        );
    }
    let mut redis = s.redis.clone();
    if let Err(e) = user_service::unrevoke_user(redis.as_mut(), req.user_id).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        );
    }
    user_service::audit(
        &s.db,
        None,
        "admin_unrevoke",
        None,
        json!({"user_id": req.user_id}),
    )
    .await;
    (StatusCode::OK, Json(json!({"unrevoked": req.user_id})))
}

/// Prometheus exposition endpoint (scraped by VictoriaMetrics).
pub(super) async fn handle_metrics() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        lightning_infra::metrics::render(),
    )
}

// ─── Seed demo ────────────────────────────────────────────────────────────────

/// Plant demo limit orders for ETH_USDT, SOL_USDT, and BTC_USDT so the exchange has
/// live order books for demos. Idempotent per symbol.
pub(super) async fn handle_seed_demo(State(s): State<AppState>) -> impl IntoResponse {
    // Find or create the demo user.
    let demo_user_id: i64 = match sqlx::query_scalar::<_, i64>(
        "INSERT INTO users (email, password_hash, full_name, kyc_status)
         VALUES ('demo@lightning.exchange', 'x', 'Demo User', 'verified')
         ON CONFLICT (email) DO UPDATE SET id = users.id RETURNING id",
    )
    .fetch_one(s.db.as_ref())
    .await
    {
        Ok(id) => id,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };

    // Upsert demo balances (including BTC).
    let _ = sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES
            ($1, 'USDT', 10000000000000, 0),
            ($1, 'BTC', 500000000, 0),
            ($1, 'ETH', 5000000000, 0),
            ($1, 'SOL', 100000000000, 0)
         ON CONFLICT (user_id, asset) DO UPDATE
         SET balance_atoms = GREATEST(accounts.balance_atoms, EXCLUDED.balance_atoms),
             updated_at = NOW()",
    )
    .bind(demo_user_id)
    .execute(s.db.as_ref())
    .await;

    // (symbol, side, prices, qty, base, quote)
    let plans: Vec<(&str, &str, Vec<f64>, f64, &str, &str)> = vec![
        (
            "ETH_USDT",
            "buy",
            vec![2990.0, 2980.0, 2970.0, 2960.0, 2950.0],
            0.5,
            "ETH",
            "USDT",
        ),
        (
            "ETH_USDT",
            "sell",
            vec![3010.0, 3020.0, 3030.0, 3040.0, 3050.0],
            0.5,
            "ETH",
            "USDT",
        ),
        (
            "SOL_USDT",
            "buy",
            vec![149.0, 148.0, 147.0, 146.0, 145.0],
            10.0,
            "SOL",
            "USDT",
        ),
        (
            "SOL_USDT",
            "sell",
            vec![151.0, 152.0, 153.0, 154.0, 155.0],
            10.0,
            "SOL",
            "USDT",
        ),
        (
            "BTC_USDT",
            "buy",
            vec![50800.0, 50700.0, 50600.0, 50500.0, 50400.0],
            0.1,
            "BTC",
            "USDT",
        ),
        (
            "BTC_USDT",
            "sell",
            vec![51200.0, 51300.0, 51400.0, 51500.0, 51600.0],
            0.1,
            "BTC",
            "USDT",
        ),
    ];

    let repo = AccountRepository::new(&s.db);
    let mut placed = 0usize;

    for (symbol, side, prices, qty, base, quote) in plans {
        // Per-symbol idempotency: skip this symbol if it already has active orders.
        let already: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM orders WHERE symbol = $1 AND user_id = $2 AND status IN ('PENDING','TRADING') LIMIT 1",
        )
        .bind(symbol).bind(demo_user_id)
        .fetch_optional(s.db.as_ref()).await.unwrap_or(None);
        if already.is_some() {
            continue;
        }

        let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = s
            .engines
            .as_ref()
            .and_then(|m| m.get(symbol).map(|e| e.value().clone()));
        // In Aeron mode there is no local engine; seed is DB-only (no orderbook).
        let engine_side = if side == "buy" { Side::Buy } else { Side::Sell };

        for price in prices {
            // Freeze the appropriate funds first (best-effort).
            let freeze = if side == "buy" {
                repo.freeze_for_buy(demo_user_id, quote, price * qty).await
            } else {
                repo.freeze_for_sell(demo_user_id, base, qty).await
            };
            if let Err(e) = freeze {
                tracing::warn!(
                    "seed-demo freeze failed for {} {} @ {}: {}",
                    symbol,
                    side,
                    price,
                    e
                );
                continue;
            }

            // Insert the order row, getting a fresh id from the sequence.
            // Limit buys persist `price` as freeze_price (USDT cost backing);
            // sells persist 0 since freezing is by base-asset quantity.
            let seed_freeze_price = if side == "buy" { price } else { 0.0 };
            let inserted = sqlx::query_as::<_, DbOrder>(
                "INSERT INTO orders (id, user_id, symbol, side, order_type, price_atoms, quantity_atoms, filled_atoms, status, freeze_price_atoms)
                 VALUES (nextval('orders_id_seq'), $1, $2, $3, 'limit', $4, $5, 0, 'PENDING', $6) RETURNING *",
            )
            .bind(demo_user_id)
            .bind(symbol)
            .bind(side)
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(price).map(|a| a.atoms()).unwrap_or(0))
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(qty).map(|a| a.atoms()).unwrap_or(0))
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(seed_freeze_price).map(|a| a.atoms()).unwrap_or(0))
            .fetch_one(s.db.as_ref())
            .await;

            let db_order = match inserted {
                Ok(o) => o,
                Err(e) => {
                    tracing::warn!(
                        "seed-demo insert failed for {} {} @ {}: {}",
                        symbol,
                        side,
                        price,
                        e
                    );
                    // Roll back the freeze we just did.
                    let asset = if side == "buy" { quote } else { base };
                    let amount = if side == "buy" { price * qty } else { qty };
                    let _ = repo.release_frozen(demo_user_id, asset, amount).await;
                    continue;
                }
            };

            // Place into the engine book directly (no matching, no fund effects).
            // In Aeron mode we skip local book insertion; the exchange_engine manages its own book.
            if let Some(ref engine) = engine_opt {
                let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
                let price_ticks = match rules.price_to_ticks(price) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let quantity_lots = match rules.quantity_to_lots(qty) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let order = Order::new(
                    db_order.id as u64,
                    engine_side,
                    price_ticks,
                    quantity_lots,
                    TimeInForce::GTC,
                    0,
                );
                let mut eng = engine.lock().unwrap();
                let _ = eng.add_to_book(order);
            }
            placed += 1;
        }
    }

    (
        StatusCode::OK,
        Json(json!({"status": "seeded", "orders_placed": placed, "demo_user_id": demo_user_id})),
    )
        .into_response()
}

// ─── Debug: Force mark price (TEST_ENDPOINTS=1 only) ─────────────────────────

#[derive(Deserialize)]
pub(super) struct DebugMarkPriceReq {
    symbol: String,
    price: f64,
}

/// Force-set the mark price for a symbol and re-run the risk tick.
/// Only active when the `TEST_ENDPOINTS=1` environment variable is set.
/// Returns 403 otherwise.  Used by integration tests to trigger liquidations
/// without a live market data feed.
pub(super) async fn handle_debug_mark_price(
    State(s): State<AppState>,
    Json(req): Json<DebugMarkPriceReq>,
) -> impl IntoResponse {
    if std::env::var("TEST_ENDPOINTS").as_deref() != Ok("1") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "TEST_ENDPOINTS not enabled"})),
        )
            .into_response();
    }

    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&req.symbol);
    let price_ticks = (req.price / rules.price_tick).round() as i64;

    let mut sym_bytes = [0u8; 16];
    let b = req.symbol.as_bytes();
    sym_bytes[..b.len().min(16)].copy_from_slice(&b[..b.len().min(16)]);

    // Test-only path: force the base mark, then run one EWMA update so
    // unrealized PnL and equity are recomputed deterministically.
    s.risk_engine
        .force_mark_price_for_test(sym_bytes, price_ticks);
    // Converge the EWMA to the target in ONE call so tests are
    // deterministic (otherwise each call moves the mark only ~10% toward
    // the target and the test must spin, which flakes under load).
    for _ in 0..40 {
        s.risk_engine
            .update_mark_price(sym_bytes, price_ticks, rules.notional_scale);
    }

    let events = s.risk_engine.run_risk_tick();
    let liq_count = events.len();

    // Dispatch liquidation events to the priority ring (same as the 10ms
    // task, including the S6.1 tranche).
    let tranche_bps: i64 = std::env::var("LIQ_TRANCHE_BPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    for mut evt in events {
        evt.qty_lots = lightning_domain::risk::calc::liquidation_tranche_lots(evt.qty_lots, tranche_bps);
        use lightning_domain::risk::PositionSide;
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
        use lightning_transport::{pack_str16, AeronCmd, OrderMeta};
        use std::sync::atomic::Ordering;

        if evt.liq_price_ticks == 0 {
            continue;
        }

        s.risk_engine
            .set_account_status(evt.user_id, lightning_domain::risk::RiskStatus::Liquidating);
        let Some(ref cmd_tx) = s.liq_cmd_tx else {
            continue;
        };

        let sym_str_end = evt.symbol.iter().position(|&b| b == 0).unwrap_or(16);
        let sym_str = std::str::from_utf8(&evt.symbol[..sym_str_end]).unwrap_or("BTC_USDT");
        let liq_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);

        let liq_side: u8 = if evt.side == PositionSide::Long { 1 } else { 0 };
        let order_id = s.next_order_id.fetch_add(1, Ordering::Relaxed);

        let sbe_req = SbeNewOrder {
            client_order_id: order_id,
            participant_id: evt.user_id as u64,
            price_ticks: evt.liq_price_ticks,
            quantity_lots: evt.qty_lots,
            side: liq_side,
            time_in_force: 1,
            response_stream_id: s.response_stream_id,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: evt.symbol,
        };
        let mark_ticks = s.risk_engine.mark_price_ticks(&evt.symbol).unwrap_or(0);
        let notional = if mark_ticks > 0 {
            lightning_domain::risk::calc::calc_notional_atoms(
                mark_ticks,
                evt.qty_lots,
                liq_rules.notional_scale,
            )
        } else {
            0
        };
        let margin_atoms = lightning_domain::risk::calc::calc_initial_margin_atoms(
            notional,
            liq_rules.default_leverage,
        );
        let order_type = if liq_side == 0 { "liq-buy" } else { "liq-sell" };
        s.pending_meta.insert(
            order_id,
            OrderMeta {
                user_id: evt.user_id,
                symbol: evt.symbol,
                side: liq_side,
                order_type: pack_str16(order_type),
                price: None,
                qty: liq_rules.lots_to_quantity(evt.qty_lots),
                client_order_id: format!("liq-{}", order_id),
                freeze_price: 0.0,
                initial_margin_atoms: margin_atoms,
                provisional_persisted: false,
                first_reply_slot: None,
                liq_price_ticks: evt.liq_price_ticks,
            },
        );
        if cmd_tx.push(AeronCmd::NewOrder(sbe_req)).is_err() {
            s.pending_meta.remove(&order_id);
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "symbol": req.symbol,
            "price": req.price,
            "price_ticks": price_ticks,
            "liquidations_triggered": liq_count,
        })),
    )
        .into_response()
}
