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

pub(crate) async fn handle_accounts(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }

    // The funding account (wallet) lives in PostgreSQL only: transfers,
    // deposits and withdrawals change it there, so read it on every call.
    let repo = AccountRepository::new(&s.db);
    match repo.get_all_accounts(lightning_domain::counter_shard::account_owner(user_id)).await {
        Ok(accounts) => {
            let out: Vec<Value> = accounts
                .iter()
                .map(|a| {
                    balance_json(
                        &a.asset,
                        AccountBalance::from_atoms(a.balance_atoms, a.frozen_atoms),
                    )
                })
                .collect();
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

pub(crate) async fn handle_positions(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    let views = position_views(&s.risk_engine, user_id, |symbol| s.valid_symbols.contains(symbol));
    (StatusCode::OK, Json(json!(views))).into_response()
}

pub(crate) fn position_views(
    engine: &lightning_domain::risk::RiskEngine,
    user_id: i64,
    allowed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    // Perp positions of the trading account, from the risk engine. Wallet
    // balances are not positions (there is no spot trading).
    let mut views: Vec<Value> = Vec::new();
    let mut held: Vec<_> = engine.held_positions(user_id).into_iter().filter_map(|(instrument, mode)| {
        let symbol = lightning_transport::wire::instruments::symbol_string(instrument)?;
        allowed(&symbol).then_some((symbol, mode, instrument))
    }).collect();
    held.sort_unstable();
    for (symbol, mode, instrument) in held {
        let Some(position) = engine.positions.get(&(user_id, instrument, mode)) else {
            continue;
        };
        let (mark_ticks, upnl) = engine.position_at_mark(&position);
        // Listed: valid_symbols comes from SYMBOLS, checked at boot.
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);
        // Decimal strings (D2), as the query service answers; null only on
        // an atoms overflow.
        let price = |ticks| {
            rules
                .ticks_to_price_atoms(ticks)
                .ok()
                .map(AmountAtoms::to_decimal_string)
        };
        views.push(json!({
            "symbol": symbol,
            "margin_mode": mode.as_str(),
            "side": position.side.as_db_str(),
            "quantity": rules.lots_to_quantity_atoms(position.qty_lots).ok().map(AmountAtoms::to_decimal_string),
            "cost": AmountAtoms::from_atoms(position.cost_atoms).to_decimal_string(),
            "maintenance_margin": AmountAtoms::from_atoms(position.maintenance_margin).to_decimal_string(),
            "entry_price": price(position.entry_price_ticks),
            "mark_price": price(mark_ticks),
            "liquidation_price": price(position.liquidation_price_ticks),
            "unrealized_pnl": AmountAtoms::from_atoms(upnl).to_decimal_string(),
            "used_margin": AmountAtoms::from_atoms(position.initial_margin).to_decimal_string(),
            "leverage": position.leverage,
        }));
    }
    views
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    /// Only the trading account's perp positions are listed.
    #[tokio::test]
    async fn positions_list_only_trading_account_positions() {
        let uid = 7;
        let state = AppState {
            valid_symbols: Arc::new(HashSet::from(["BTC_USDT".to_string()])),
            ..crate::entry::rest::test_state(uid)
        };
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT");
        state.risk_engine.initialize_account(uid, 100_000_000_000);
        state.risk_engine.on_fill(
            uid,
            lightning_transport::wire::instruments::ensure(&pack_str16("BTC_USDT")),
            Side::Buy,
            (50_000.0 / rules.price_tick) as i64,
            rules.quantity_to_lots(0.01).unwrap(),
            5_000_000_000,
            rules.notional_scale,
            rules.default_leverage,
            rules.maintenance_rate_bps,
            0,
        );

        state.risk_engine.on_fill_for(
            (uid, lightning_transport::wire::instruments::ensure(&pack_str16("BTC_USDT")), lightning_model::MarginKind::Isolated),
            Side::Buy, (50_000.0 / rules.price_tick) as i64, rules.quantity_to_lots(0.02).unwrap(),
            10_000_000_000, 0, rules.notional_scale, rules.default_leverage, rules.maintenance_rate_bps, 0,
        );
        let management_rows = position_views(&state.risk_engine, uid, |_| true);
        assert!(position_views(&state.risk_engine, uid + 1, |_| true).is_empty());
        let claims = user_service::Claims {
            sub: uid,
            email: String::new(),
            exp: usize::MAX,
        };
        let response = with_principal(Principal::User(claims), async {
            handle_positions(State(state), HeaderMap::new())
                .await
                .into_response()
        })
        .await;
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&body).unwrap();

        assert_eq!(rows, management_rows);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0]["margin_mode"], "cross");
        assert_eq!(rows[1]["margin_mode"], "isolated");
        assert_eq!(rows[1]["quantity"], "0.02");
        assert_eq!(rows[0]["symbol"], "BTC_USDT");
        assert_eq!(rows[0]["side"], "long");
        // Amounts are decimal strings (D2), as in the query service.
        assert_eq!(rows[0]["quantity"], "0.01");
        assert_eq!(rows[0]["entry_price"], "50000");
        for key in [
            "mark_price",
            "liquidation_price",
            "unrealized_pnl",
            "used_margin",
        ] {
            assert!(rows[0][key].is_string(), "{key}: {:?}", rows[0][key]);
        }
    }
}
