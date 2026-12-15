use super::*;

#[derive(Debug)]
pub(super) enum PublicClientMsg {
    Subscribe { channels: Vec<String> },
    Unsubscribe { channels: Vec<String> },
}

#[derive(Deserialize)]
pub(super) struct PublicClientMsgWire {
    #[serde(rename = "type")]
    pub(super) msg_type: String,
    pub(super) channels: Option<Vec<String>>,
}

impl PublicClientMsg {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let wire: PublicClientMsgWire = serde_json::from_str(text).ok()?;
        match wire.msg_type.as_str() {
            "subscribe" => Some(Self::Subscribe {
                channels: wire.channels.unwrap_or_default(),
            }),
            "unsubscribe" => Some(Self::Unsubscribe {
                channels: wire.channels.unwrap_or_default(),
            }),
            _ => None,
        }
    }
}

pub(super) fn handle_public_msg(
    msg: PublicClientMsg,
    state: &AppState,
    personal_tx: &mpsc::Sender<(Vec<u8>, u64)>,
    subscriptions: &Arc<RwLock<HashSet<String>>>,
    actor_sub_count: &AtomicUsize,
    market_registered: &mut bool,
) {
    let was_subscribed = subscriptions
        .read()
        .map(|subs| !subs.is_empty())
        .unwrap_or(false);

    match msg {
        PublicClientMsg::Subscribe { channels } => {
            let depth_symbols: Vec<String> = channels
                .iter()
                .filter_map(|c| c.strip_prefix("depth.").map(str::to_string))
                .collect();
            let ticker_symbols: Vec<String> = channels
                .iter()
                .filter_map(|c| c.strip_prefix("ticker.").map(str::to_string))
                .collect();
            if let Ok(mut subs) = subscriptions.write() {
                for ch in channels {
                    if is_public_channel(&ch) {
                        if let Some(symbol) = ch.strip_prefix("prices.") {
                            if let Some(pair) = state.prices.get(symbol) {
                                let _ = personal_tx
                                    .try_send((prices::encode(symbol, pair.0, pair.1), 0));
                            }
                        }
                        if let Some(symbol) = ch.strip_prefix("funding.") {
                            if let Some(pair) = state.prices.get(symbol) {
                                let _ = personal_tx
                                    .try_send((prices::encode_funding(symbol, &pair.2), 0));
                            }
                        }
                        subs.insert(ch);
                    }
                }
            }
            for sym in depth_symbols {
                if let Some(depth_bytes) = state.last_depth.get(&sym) {
                    let _ = personal_tx.try_send((depth_bytes.bytes.to_vec(), 0));
                }
            }
            for sym in ticker_symbols {
                if let Some(ticker_bytes) = state.last_ticker.get(&sym) {
                    let _ = personal_tx.try_send((ticker_bytes.to_vec(), 0));
                }
            }
        }
        PublicClientMsg::Unsubscribe { channels } => {
            if let Ok(mut subs) = subscriptions.write() {
                for ch in channels {
                    subs.remove(&ch);
                }
            }
        }
    }

    let now_subscribed = subscriptions
        .read()
        .map(|subs| !subs.is_empty())
        .unwrap_or(false);
    if !was_subscribed && now_subscribed {
        actor_sub_count.fetch_add(1, Ordering::Relaxed);
        state.market_fanout.increment_subscriber();
        *market_registered = true;
    } else if was_subscribed && !now_subscribed {
        actor_sub_count.fetch_sub(1, Ordering::Relaxed);
        state.market_fanout.decrement_subscriber();
        *market_registered = false;
    }
}

pub(super) fn is_public_channel(ch: &str) -> bool {
    ch.starts_with("depth.")
        || ch.starts_with("trades.")
        || ch.starts_with("ticker.")
        || ch.starts_with("prices.")
        || ch.starts_with("funding.")
        || ch.starts_with("kline.")
        || ch.starts_with("agg_trades.")
}

pub(super) fn market_channel(msg: &[u8]) -> Option<String> {
    let prefix = match msg.first().copied()? {
        prices::TAG | prices::FUNDING_TAG => return prices::channel(msg),
        ws_sbe::DEPTH_MSG => "depth",
        ws_sbe::TRADE_MSG => "trades",
        ws_sbe::TICKER_MSG => "ticker",
        ws_sbe::KLINE_MSG => "kline",
        ws_sbe::AGG_TRADE_MSG => "agg_trades",
        _ => return None,
    };
    let symbol = ws_sbe::decode_broadcast_symbol(msg)?;
    Some(format!("{prefix}.{symbol}"))
}
