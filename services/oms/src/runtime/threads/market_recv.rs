use super::*;

pub(crate) fn run_market_recv(
    thread_name_recv_pub: String,
    mut trade_sub: Option<DeskTradeSubscriber>,
    mut depth_sub: Option<DeskDepthSubscriber>,
    public_trade_rx: Option<
        crossbeam_channel::Receiver<lightning_transport::wire::sbe::TradeNotification>,
    >,
    order_meta_cache_pub: Arc<crate::runtime::OrderIndex<OrderRuntimeMeta>>,
    desk_id: u64,
    oms_mode: bool,
    persist_pub_pub: Arc<
        crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>,
    >,
    public_market_data_enabled: bool,
    market_fanout: Arc<crate::entry::rest::MarketFanout>,
    last_trade_price: Arc<DashMap<String, f64>>,
    last_ticker: Arc<DashMap<String, Arc<[u8]>>>,
    user_tx_pub: Arc<crate::entry::rest::UserTxRegistry>,
    risk_engine_pub: Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pub: Arc<crate::exchange_config::ExchangeConfig>,
    index_agg_pub: Option<Arc<crate::risk::index_price::IndexAggregator>>,
    mark_clamp_bps: i64,
    last_mark_update_pub: Arc<DashMap<[u8; 16], std::time::Instant>>,
    mark_frozen_pub: Arc<std::sync::atomic::AtomicU64>,
    last_depth: Arc<DashMap<String, Arc<[u8]>>>,
    rt_pub: tokio::runtime::Handle,
    desk_user_locks: Option<Arc<[crate::gateway_link::UserLock]>>,
) {
    // The conductors this thread drives stay driven while it spins on a
    // full persist queue.
    for client in [
        trade_sub.as_ref().map(|sub| sub.client()),
        depth_sub.as_ref().map(|sub| sub.client()),
    ]
    .into_iter()
    .flatten()
    {
        drive_conductor_while_spinning(client);
    }
    pin_current_thread_to_core("DESK_RECV_PUBLIC_CORE", &thread_name_recv_pub);
    let mut live_market_data = LiveMarketData::default();
    let mut settle_batch: [SettleTradeEntry; 64] = [SettleTradeEntry {
        sequence: 0,
        taker_id: 0,
        maker_id: 0,
        taker_uid: 0,
        maker_uid: 0,
        price: 0.0,
        qty: 0.0,
        side: Side::Buy,
        symbol: [0; 16],
    }; 64];
    let mut settle_count: usize = 0;
    let mut idle_us: u64 = 0;
    loop {
        let mut did_work = false;
        if let Some(trade_sub) = trade_sub.as_mut() {
            trade_sub.do_work();
        }
        if let Some(depth) = depth_sub.as_mut() {
            depth.do_work();
        }

        while let Some(trade) = if let Some(rx) = &public_trade_rx {
            rx.try_recv().ok()
        } else {
            trade_sub.as_mut().and_then(|sub| sub.poll())
        } {
            did_work = true;
            let price: f64 = trade.price;
            let qty: f64 = trade.quantity;
            let Some(side) = lightning_transport::side_from_wire(trade.side) else {
                count_unknown_side_trade(trade.sequence, trade.side);
                continue;
            };
            let taker_id = trade.taker_order_id as i64;
            let maker_id = trade.maker_order_id as i64;
            let taker_uid = runtime_user_id(&order_meta_cache_pub, taker_id as u64);
            let maker_uid = runtime_user_id(&order_meta_cache_pub, maker_id as u64);
            // All desks see this stream; only the maker's desk applies its fill.
            let owns_maker = maker_uid > 0
                && lightning_domain::counter_shard::is_user_owned_by_desk(
                    maker_uid,
                    desk_id as u16,
                );
            tracing::info!(
                "trade consumed: taker_id={taker_id} maker_id={maker_id}                              taker_uid={taker_uid} maker_uid={maker_uid} qty={qty}"
            );
            let mut sym = [0u8; 16];
            sym.copy_from_slice(&trade.symbol[..16]);
            let sym_end = sym.iter().position(|&b| b == 0).unwrap_or(16);
            let symbol_str = std::str::from_utf8(&sym[..sym_end]).unwrap_or("BTC_USDT");
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_micros() as u64)
                .unwrap_or(0);
            if !oms_mode {
                publish_matching_trade_event(
                    &persist_pub_pub,
                    &SettleTradeEntry {
                        sequence: trade.sequence,
                        taker_id,
                        maker_id,
                        taker_uid,
                        maker_uid,
                        price,
                        qty,
                        side,
                        symbol: sym,
                    },
                );
            }
            if public_market_data_enabled {
                market_fanout.send_owned(lightning_transport::wire::ws_sbe::encode_trade(
                    // Customer TRADE_MSG uses the model side code (1 = buy, 2 = sell).
                    price,
                    qty,
                    side.code(),
                    ts,
                    symbol_str,
                    trade.sequence,
                ));
                last_trade_price.insert(symbol_str.to_string(), price);
                {
                    let sbe_msgs = live_market_data.ingest(symbol_str, ts, price, qty);
                    // Store ticker SBE for REST; REST decodes on demand.
                    last_ticker.insert(symbol_str.to_string(), Arc::from(sbe_msgs[0].as_slice()));
                    if market_fanout.subscriber_count() != 0 {
                        for sbe in sbe_msgs {
                            market_fanout.send_owned(sbe);
                        }
                    }
                }
            }
            if oms_mode || !owns_maker {
                continue;
            }
            if settle_count >= 64 {
                db_batch_settle_trade(
                    settle_batch,
                    settle_count as u8,
                    &user_tx_pub,
                    &persist_pub_pub,
                    &risk_engine_pub,
                    &exchange_config_pub,
                    &order_meta_cache_pub,
                    desk_user_locks.as_deref(),
                );
                settle_count = 0;
            }
            settle_batch[settle_count] = SettleTradeEntry {
                sequence: trade.sequence,
                taker_id,
                maker_id,
                taker_uid,
                maker_uid,
                price,
                qty,
                side,
                symbol: sym,
            };
            settle_count += 1;
        }
        if settle_count > 0 {
            db_batch_settle_trade(
                settle_batch,
                settle_count as u8,
                &user_tx_pub,
                &persist_pub_pub,
                &risk_engine_pub,
                &exchange_config_pub,
                &order_meta_cache_pub,
                desk_user_locks.as_deref(),
            );
            settle_count = 0;
        }

        while let Some(depth_msg) = depth_sub.as_mut().and_then(|depth| depth.poll()) {
            did_work = true;
            use lightning_transport::aeron::aeron_transport::DeskDepthMsg;
            match depth_msg {
                DeskDepthMsg::Depth(evt) => {
                    let nb = evt.num_bids as usize;
                    let na = evt.num_asks as usize;
                    let mut bids_raw = [(0.0f64, 0.0f64); 20];
                    let mut asks_raw = [(0.0f64, 0.0f64); 20];
                    bids_raw[..nb].copy_from_slice(&evt.bids[..nb]);
                    asks_raw[..na].copy_from_slice(&evt.asks[..na]);
                    let end = evt.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                    let symbol = std::str::from_utf8(&evt.symbol[..end])
                        .unwrap_or("BTC_USDT")
                        .to_string();
                    let symbol = if symbol.is_empty() {
                        "BTC_USDT".to_string()
                    } else {
                        symbol
                    };
                    if nb == 0 || na == 0 {
                        continue;
                    }

                    // Only the standalone desk derives marks from book depth.
                    if !oms_mode {
                        let sym_key = evt.symbol;
                        let best_bid = bids_raw[..nb]
                            .iter()
                            .map(|(p, _)| *p)
                            .fold(f64::NEG_INFINITY, f64::max);
                        let best_ask = asks_raw[..na]
                            .iter()
                            .map(|(p, _)| *p)
                            .fold(f64::INFINITY, f64::min);
                        if best_bid > 0.0 && best_ask < f64::INFINITY {
                            let sym_str_end = sym_key.iter().position(|&b| b == 0).unwrap_or(16);
                            let sym_str =
                                std::str::from_utf8(&sym_key[..sym_str_end]).unwrap_or("");
                            // Listed: sent by an engine, which runs only SYMBOLS entries (checked at its boot).
                            let rules =
                                lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);
                            let mid_ticks =
                                ((best_bid + best_ask) / 2.0 / rules.price_tick).round() as i64;
                            // S4.2: the mark is the mid CLAMPED into
                            // index × (1 ± MARK_CLAMP_BPS). With the
                            // index frozen (sources below quorum) the
                            // mark is NOT updated at all — the engine
                            // keeps its last value rather than trust
                            // a manipulable book (counted in metrics).
                            match index_agg_pub.as_ref().map(|a| {
                                use lightning_domain::risk::funding::IndexPriceSource;
                                a.index_price_ticks(lightning_transport::wire::instruments::id_of(&sym_key))
                            }) {
                                Some(Some(index_ticks)) => {
                                    let mark = crate::risk::index_price::clamped_mark(
                                        mid_ticks,
                                        index_ticks,
                                        mark_clamp_bps,
                                    );
                                    risk_engine_pub.update_mark_price(
                                        lightning_transport::wire::instruments::id_of(&sym_key),
                                        mark,
                                        rules.notional_scale,
                                    );
                                    // B5: record that the mark was updated now.
                                    last_mark_update_pub.insert(sym_key, std::time::Instant::now());
                                }
                                Some(None) => {
                                    mark_frozen_pub
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                                // No aggregator configured (INDEX_SOURCES
                                // empty): raw mid, pre-S4 behavior — for
                                // dev/test setups without external feeds.
                                None => {
                                    risk_engine_pub.update_mark_price(
                                        lightning_transport::wire::instruments::id_of(&sym_key),
                                        mid_ticks,
                                        rules.notional_scale,
                                    );
                                    // B5: record that the mark was updated now.
                                    last_mark_update_pub.insert(sym_key, std::time::Instant::now());
                                }
                            }
                        }
                    }

                    let mf2 = market_fanout.clone();
                    let last_depth2 = last_depth.clone();
                    rt_pub.spawn(async move {
                        let bids: Vec<(f64, f64)> = bids_raw[..nb]
                            .iter()
                            .filter(|(_, q)| *q > 0.0)
                            .map(|&(p, q)| (p, q))
                            .collect();
                        let asks: Vec<(f64, f64)> = asks_raw[..na]
                            .iter()
                            .filter(|(_, q)| *q > 0.0)
                            .map(|&(p, q)| (p, q))
                            .collect();
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_micros() as u64)
                            .unwrap_or(0);
                        // Store as SBE — REST decodes on demand, WS gets bytes directly.
                        let sbe = lightning_transport::wire::ws_sbe::encode_depth(
                            ts, &symbol, &bids, &asks,
                        );
                        last_depth2.insert(symbol.clone(), Arc::from(sbe.as_slice()));
                        mf2.send_owned(sbe);
                    });
                }
                DeskDepthMsg::Depth50(_) | DeskDepthMsg::Level2(_) => {}
            }
        }

        if !did_work {
            // Public data is ms-scale tolerant — sleep when idle
            // instead of spinning a core. Wakeup latency 50-200µs
            // is fine for trade/depth fan-out.
            idle_us = (idle_us * 2 + 10).min(500);
            std::thread::sleep(std::time::Duration::from_micros(idle_us));
        } else {
            idle_us = 0;
        }
    }
}
