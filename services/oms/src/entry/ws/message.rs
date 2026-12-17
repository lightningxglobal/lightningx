use super::*;

// ─── Client → Server message types ───────────────────────────────────────────
// Parse from raw Value to avoid serde internal-tag conflict with a field also named "type".

#[derive(Debug)]
pub(crate) enum ClientMsg {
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
    PlaceOrder(PlaceOrderInput),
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
    pub(super) fn parse(text: &str) -> Option<Self> {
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
            // A separate time_in_force ("GTC", "IOC", "FOK", ...) takes
            // effect only when order_type is "limit" or "gtc". Missing or
            // malformed fields are rejected with their reason by the handler.
            "place_order" => Some(ClientMsg::PlaceOrder(PlaceOrderInput::from_json(&v))),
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
                    .map(Value::as_i64)
                    .collect::<Option<Vec<_>>>()?;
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

    pub(super) fn parse_binary(bytes: &[u8]) -> Option<Self> {
        let msg_type = *bytes.first()?;
        match msg_type {
            ws_sbe::CLIENT_PLACE_ORDER => {
                let (coid, sym, side_byte, tif_byte, price_ticks, quantity_lots, mode, reduce) =
                    ws_sbe::decode_client_place_order(bytes)?;
                let symbol = ws_sbe::sym8_to_str(&sym).to_owned();
                // Model codes; anything else (0 included) is left for the
                // handler to reject as invalid_side / invalid_order_type.
                let side = lightning_model::Side::from_code(side_byte)
                    .map_or("", |s| s.name())
                    .to_owned();
                let order_type = match lightning_model::TimeInForce::from_code(tif_byte) {
                    None => "",
                    Some(_) if price_ticks == 0 => "market",
                    Some(lightning_model::TimeInForce::GTC) => "limit",
                    Some(tif) => tif.name(),
                }
                .to_owned();
                // Ticks / lots to exact atoms on the symbol's grid. An
                // unlisted symbol has no grid; the handler rejects the
                // symbol before it reads price or qty.
                let (price, qty) =
                    match lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol) {
                        Some(rules) => (
                            match price_ticks {
                                0 => Amount::Absent,
                                ticks => rules
                                    .ticks_to_price_atoms(ticks)
                                    .map_or(Amount::Invalid, Amount::Value),
                            },
                            rules
                                .lots_to_quantity_atoms(quantity_lots)
                                .map_or(Amount::Invalid, Amount::Value),
                        ),
                        None => (Amount::Absent, Amount::Absent),
                    };
                Some(ClientMsg::PlaceOrder(PlaceOrderInput {
                    client_order_id: (coid != 0).then(|| coid.to_string()),
                    symbol,
                    side,
                    order_type,
                    time_in_force: None,
                    price,
                    qty,
                    reduce_only: reduce == 1,
                    mode: if reduce > 1 {
                        Err(lightning_model::OrderReason::InvalidOrderType)
                    } else {
                        lightning_model::MarginKind::from_code(mode)
                            .ok_or(lightning_model::OrderReason::InvalidMarginMode)
                    },
                }))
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

/// The common place_order shape without building a JSON tree. `None`
/// (fall back to the full parser) when a field is not in the plain shape.
pub(super) fn parse_place_order_fast(text: &str) -> Option<ClientMsg> {
    // The common opening order needs no JSON tree. Parse optional booleans strictly.
    let fields = text.trim_start().strip_prefix('{')?.as_bytes();
    if fields.contains(&b'\\') || fields.contains(&b'{') || fields.contains(&b'[')
        || find_json_key(text, "reduce_only").is_some() {
        return None;
    }
    let mode = match json_str_field(text, "margin_mode")? {
        "cross" => lightning_model::MarginKind::Cross,
        "isolated" => lightning_model::MarginKind::Isolated,
        _ => return None,
    };
    let client_order_id = match find_json_key(text, "client_order_id") {
        None => None,
        Some(_) => Some(json_str_field(text, "client_order_id")?.to_owned()),
    };
    let qty = match json_amount_field(text, "qty") {
        Amount::Absent => json_amount_field(text, "quantity"),
        qty => qty,
    };
    Some(ClientMsg::PlaceOrder(PlaceOrderInput {
        client_order_id,
        symbol: json_str_field(text, "symbol")?.to_owned(),
        side: json_str_field(text, "side")?.to_owned(),
        order_type: json_str_field(text, "order_type")
            .unwrap_or("limit")
            .to_owned(),
        time_in_force: json_str_field(text, "time_in_force").map(|s| s.to_ascii_lowercase()),
        price: json_amount_field(text, "price"),
        qty,
        mode: Ok(mode),
        reduce_only: false,
    }))
}

/// A price / quantity field: absent, a decimal string, or anything else
/// (a JSON number included) as invalid.
pub(super) fn json_amount_field(text: &str, key: &str) -> Amount {
    let Some(key_pos) = find_json_key(text, key) else {
        return Amount::Absent;
    };
    // `null` is absent, as in the full parser.
    let value = text[key_pos + key.len() + 2..]
        .trim_start()
        .strip_prefix(':')
        .map(str::trim_start);
    if value.is_some_and(|v| v.starts_with("null")) {
        return Amount::Absent;
    }
    match json_str_field(text, key) {
        Some(s) => Amount::from_str(s),
        None => Amount::Invalid,
    }
}

pub(super) fn json_str_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let key_pos = find_json_key(text, key)?;
    let mut rest = &text[key_pos + key.len() + 2..];
    rest = rest.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

pub(super) fn json_i64_field(text: &str, key: &str) -> Option<i64> {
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

pub(super) fn find_json_key(text: &str, key: &str) -> Option<usize> {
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
