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
    JsonBody(req): JsonBody<SetConfigRequest>,
) -> impl IntoResponse {
    if !admin_authorized(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "admin only"}))).into_response();
    }
    if s.exchange_config.catalog_managed() {
        return (StatusCode::CONFLICT, Json(json!({"error": "managed by lightning-data"}))).into_response();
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
        "INSERT INTO exchange_config (instrument_id, trading_halted, maker_fee_bps, taker_fee_bps, updated_by)
         VALUES (instrument_id_of($1), $2, $3, $4, 'admin')
         ON CONFLICT (instrument_id) DO UPDATE SET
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
    JsonBody(req): JsonBody<ForceCloseRequest>,
) -> impl IntoResponse {
    if !admin_authorized(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "admin only"}))).into_response();
    }
    let received_ms = crate::runtime::now_ms();
    if let Err(error) = ensure_user_owned_by_this_desk(req.user_id, s.desk_id) {
        return error.into_response();
    }
    let sym16 = lightning_transport::wire::persist_event::pack_str(&req.symbol);
    let Some(pos) = s.risk_engine.positions.get(&(req.user_id, lightning_transport::wire::instruments::id_of(&sym16))) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "no open position"})),
        )
            .into_response();
    };
    // Closing side: opposite the position.
    let close_side = match pos.side {
        lightning_domain::risk::PositionSide::Long => Side::Sell,
        lightning_domain::risk::PositionSide::Short => Side::Buy,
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
    let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&req.symbol)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Unknown symbol"})),
        )
            .into_response();
    };
    let mark = s.risk_engine.mark_price_ticks(lightning_transport::wire::instruments::id_of(&sym16)).unwrap_or(0);
    if mark <= 0 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no mark price"})),
        )
            .into_response();
    }
    // Aggressive IOC 5% through the mark so it fills.
    let exec = match close_side {
        Side::Buy => mark + mark / 20,
        Side::Sell => mark - mark / 20,
    };
    // D12: refuse before the id while the persist queue is near full.
    if !crate::runtime::persist_admits(s.persist_pub.as_deref()) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "system busy"})),
        )
            .into_response();
    }
    let Some(order_id) = s.next_order_id.take() else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "system busy"}))).into_response();
    };
    let req_sbe = lightning_transport::wire::sbe::NewOrderRequest {
        client_order_id: order_id,
        participant_id: req.user_id as u64,
        price_ticks: exec,
        quantity_lots: qty,
        side: lightning_transport::side_to_wire(close_side),
        time_in_force: lightning_transport::tif_to_wire(TimeInForce::IOC),
        response_stream_id: s.response_stream_id,
        reduce_only: 1,
        _pad: [0; 9],
        symbol: sym16,
    };
    // The order's row: an admin reduce-only market order, capped at `exec`.
    // It reserves no order margin.
    s.pending_meta.insert(
        order_id,
        lightning_transport::OrderMeta {
            user_id: req.user_id,
            symbol: sym16,
            side: close_side,
            terms: lightning_model::OrderTerms {
                order_type: lightning_model::OrderType::Market,
                time_in_force: TimeInForce::IOC,
                flags: lightning_model::OrderFlags(lightning_model::OrderFlags::REDUCE_ONLY),
                source: lightning_model::OrderSource::Admin,
            },
            created_at_ms: received_ms,
            parent_order_id: None,
            price: Some(rules.ticks_to_price(exec)),
            qty: rules.lots_to_quantity(qty),
            client_order_id: None,
            freeze_price: 0.0,
            initial_margin_atoms: 0,
            first_reply_slot: None,
            liq_price_ticks: 0,
        },
    );
    if cmd_tx.push(req_sbe).is_err() {
        if let Some((_, meta)) = s.pending_meta.remove(&order_id) {
            let staged = crate::runtime::StagedPersistFrames::default();
            crate::runtime::release_rejected_reservation(
                order_id,
                &meta,
                &s.risk_engine,
                &staged,
                lightning_model::OrderReason::SystemBusy,
            );
            crate::runtime::publish_owed(s.persist_pub.as_deref(), staged).await;
        }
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
    JsonBody(req): JsonBody<RevokeRequest>,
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
    JsonBody(req): JsonBody<RevokeRequest>,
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
    JsonBody(req): JsonBody<DebugMarkPriceReq>,
) -> impl IntoResponse {
    if std::env::var("TEST_ENDPOINTS").as_deref() != Ok("1") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "TEST_ENDPOINTS not enabled"})),
        )
            .into_response();
    }

    let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&req.symbol)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Unknown symbol"})),
        )
            .into_response();
    };
    let price_ticks = (req.price / rules.price_tick).round() as i64;

    let mut sym_bytes = [0u8; 16];
    let b = req.symbol.as_bytes();
    sym_bytes[..b.len().min(16)].copy_from_slice(&b[..b.len().min(16)]);

    // Test-only path: force the base mark, then run one EWMA update so
    // unrealized PnL and equity are recomputed deterministically.
    s.risk_engine
        .force_mark_price_for_test(lightning_transport::wire::instruments::id_of(&sym_bytes), price_ticks);
    // Converge the EWMA to the target in ONE call so tests are
    // deterministic (otherwise each call moves the mark only ~10% toward
    // the target and the test must spin, which flakes under load).
    for _ in 0..40 {
        s.risk_engine
            .update_mark_price(lightning_transport::wire::instruments::id_of(&sym_bytes), price_ticks, rules.notional_scale);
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
        evt.qty_lots =
            lightning_domain::risk::calc::liquidation_tranche_lots(evt.qty_lots, tranche_bps);
        use lightning_domain::risk::PositionSide;
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;

        if evt.liq_price_ticks == 0 {
            continue;
        }
        // D12: no liquidation order (no id) while the persist queue is
        // near full; the account is not marked, so the risk tick retries.
        if !crate::runtime::persist_admits(s.persist_pub.as_deref()) {
            continue;
        }

        let Some(order_id) = s.next_order_id.take() else { continue };
        s.risk_engine
            .set_account_status(evt.user_id, lightning_domain::risk::RiskStatus::Liquidating);
        let Some(ref cmd_tx) = s.liq_cmd_tx else {
            continue;
        };

        let evt_symbol = lightning_transport::wire::instruments::symbol_bytes(evt.instrument_id);
        let sym_str_end = evt_symbol.iter().position(|&b| b == 0).unwrap_or(16);
        let sym_str = std::str::from_utf8(&evt_symbol[..sym_str_end]).unwrap_or("BTC_USDT");
        // Listed: a position's symbol (entry rejects unlisted symbols and
        // the boot hydrate refuses stored ones).
        let liq_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);

        let liq_side = if evt.side == PositionSide::Long {
            Side::Sell
        } else {
            Side::Buy
        };

        let sbe_req = SbeNewOrder {
            client_order_id: order_id,
            participant_id: evt.user_id as u64,
            price_ticks: evt.liq_price_ticks,
            quantity_lots: evt.qty_lots,
            side: lightning_transport::side_to_wire(liq_side),
            time_in_force: lightning_transport::tif_to_wire(TimeInForce::IOC),
            response_stream_id: s.response_stream_id,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: evt_symbol,
        };
        // A liquidation order reserves no order margin.
        s.pending_meta.insert(
            order_id,
            crate::runtime::liquidation_order_meta(
                evt.user_id,
                evt_symbol,
                liq_side,
                evt.liq_price_ticks,
                liq_rules.lots_to_quantity(evt.qty_lots),
            ),
        );
        if cmd_tx.push(sbe_req).is_err() {
            if let Some((_, meta)) = s.pending_meta.remove(&order_id) {
                let staged = crate::runtime::StagedPersistFrames::default();
                crate::runtime::release_rejected_reservation(
                    order_id,
                    &meta,
                    &s.risk_engine,
                    &staged,
                    lightning_model::OrderReason::SystemBusy,
                );
                crate::runtime::publish_owed(s.persist_pub.as_deref(), staged).await;
            }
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
