use super::*;

/// Balance response shape. The numeric fields are kept for existing
/// clients; the `*_str` twins are exact decimal renderings of the atom
/// values (industry convention — JSON numbers lose precision past 2^53).
/// New clients should parse the strings.
pub(crate) fn balance_json(asset: &str, amount: AccountBalance) -> Value {
    json!({
        "asset":         asset,
        "balance":       amount.balance(),
        "frozen":        amount.frozen(),
        "available":     amount.available(),
        "balance_str":   AmountAtoms::from_atoms(amount.balance_atoms).to_decimal_string(),
        "frozen_str":    AmountAtoms::from_atoms(amount.frozen_atoms).to_decimal_string(),
        "available_str": AmountAtoms::from_atoms(amount.available_atoms()).to_decimal_string(),
    })
}

pub(crate) async fn handle_accounts(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }

    // Serve from in-memory cache when available (zero DB round-trip).
    if let Some(assets) = s.account_cache.get(&user_id) {
        let accounts: Vec<Value> = assets
            .iter()
            .map(|(asset, amount)| balance_json(asset, *amount))
            .collect();
        return (StatusCode::OK, Json(json!(accounts))).into_response();
    }

    // Cold path: cache miss on first request after startup — load from DB and populate.
    let repo = AccountRepository::new(&s.db);
    match repo.get_all_accounts(user_id).await {
        Ok(accounts) => {
            let mut entry = s.account_cache.entry(user_id).or_insert_with(HashMap::new);
            let mut out = Vec::with_capacity(accounts.len());
            for a in &accounts {
                let snapshot = AccountBalance::from_atoms(a.balance_atoms, a.frozen_atoms);
                entry.insert(a.asset.clone(), snapshot);
                out.push(balance_json(&a.asset, snapshot));
            }
            (StatusCode::OK, Json(json!(out))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// S3.6 — current funding state per symbol (public; no auth needed).
/// `?symbol=BTC_USDT` filters; otherwise every tracked symbol.
pub(crate) async fn handle_funding(
    State(s): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let want = q.get("symbol");
    let rows: Vec<Value> = s
        .funding_view
        .iter()
        .filter(|e| want.is_none_or(|w| w == e.key()))
        .map(|e| {
            let (next_ms, last_rate_e9, premium_twap_e9) = *e.value();
            json!({
                "symbol": e.key(),
                "next_settlement_at_ms": next_ms,
                "last_rate_e9": last_rate_e9,
                "premium_twap_e9": premium_twap_e9,
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({ "funding": rows }))).into_response()
}

pub(crate) async fn handle_positions(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    // All-in-memory path — was a 3-query PG call (90ms p50). Each piece:
    //   • (balance, frozen) from account_cache (DashMap)
    //   • current_price from last_trade_price (DashMap, spin-thread maintained)
    //   • entry_price from vwap_cache (DashMap, spin-thread maintained from
    //     BUY fills in BatchSettleTrade) — preload happens at boot from
    //     `SELECT user_id, base_asset, SUM(price*qty), SUM(qty) FROM trades`.
    let positions = crate::positions::all_positions_in_memory(
        user_id,
        &s.account_cache,
        s.last_trade_price.as_ref(),
        &s.vwap_cache,
    );
    let mut views: Vec<Value> = positions.into_iter().map(|position| json!(position)).collect();
    for symbol in s.valid_symbols.iter() {
        let key = pack_str16(symbol);
        let Some(position) = s.risk_engine.positions.get(&(user_id, key)) else {
            continue;
        };
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
        views.push(json!({
            "symbol": symbol,
            "side": position.side.as_db_str(),
            "quantity": rules.lots_to_quantity(position.qty_lots),
            "entry_price": rules.ticks_to_price(position.entry_price_ticks),
            "mark_price": rules.ticks_to_price(position.mark_price_ticks),
            "liquidation_price": rules.ticks_to_price(position.liquidation_price_ticks),
            "unrealized_pnl": AmountAtoms::from_atoms(position.unrealized_pnl).to_f64(),
            "used_margin": AmountAtoms::from_atoms(position.initial_margin).to_f64(),
            "leverage": position.leverage,
        }));
    }
    (StatusCode::OK, Json(json!(views))).into_response()
}
