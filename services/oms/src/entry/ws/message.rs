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

    pub(super) fn parse_binary(bytes: &[u8]) -> Option<Self> {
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
                // An unlisted symbol has no grid to convert on; the order
                // handler rejects the symbol before it reads price or qty.
                let (price, qty) = match lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol) {
                    Some(rules) => (
                        (price_ticks != 0).then(|| rules.ticks_to_price(price_ticks)),
                        rules.lots_to_quantity(quantity_lots),
                    ),
                    None => (None, 0.0),
                };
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

pub(super) fn parse_place_order_fast(text: &str) -> Option<ClientMsg> {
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

pub(super) fn json_str_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let key_pos = find_json_key(text, key)?;
    let mut rest = &text[key_pos + key.len() + 2..];
    rest = rest.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

pub(super) fn json_f64_field(text: &str, key: &str) -> Option<f64> {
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
