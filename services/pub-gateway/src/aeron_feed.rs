use super::*;

pub(super) fn spawn_aeron_public_loop(
    state: AppState,
    history_rx: std::sync::mpsc::Receiver<HistoryMsg>,
) -> anyhow::Result<()> {
    let client = Arc::new(
        aeron_wrapper::AeronClient::new(&aeron_dir())
            .map_err(|e| anyhow::anyhow!("AeronClient: {:?}", e))?,
    );
    let mut trade_sub = DeskTradeSubscriber::new(client.clone(), &trade_channel(), TRADE_STREAM)
        .map_err(|e| anyhow::anyhow!("DeskTradeSubscriber: {}", e))?;
    let mut depth_sub = DeskDepthSubscriber::new(
        client,
        &depth_channel(),
        DEPTH_STREAM,
        DEPTH50_STREAM,
        LEVEL2_STREAM,
    )
    .map_err(|e| anyhow::anyhow!("DeskDepthSubscriber: {}", e))?;

    std::thread::Builder::new()
        .name("mdg-recv".to_string())
        .spawn(move || {
            let mut live_market_data = LiveMarketData::default();
            let mut idle_us: u64 = 0;
            loop {
                let mut did_work = false;
                trade_sub.do_work();
                depth_sub.do_work();

                while let Some(trade) = trade_sub.poll() {
                    did_work = true;
                    let price = trade.price;
                    let qty = trade.quantity;
                    let side = customer_trade_side(trade.side);
                    let sym_end = trade.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                    let symbol =
                        std::str::from_utf8(&trade.symbol[..sym_end]).unwrap_or("BTC_USDT");
                    let ts = unix_now_micros();

                    if let Some(side) = side.filter(|_| state.market_fanout.subscriber_count() != 0)
                    {
                        state.market_fanout.send_owned(ws_sbe::encode_trade(
                            price,
                            qty,
                            side,
                            ts,
                            symbol,
                            trade.sequence,
                        ));
                    }
                    state
                        .klines
                        .ingest(symbol, (ts / 1_000_000) as i64, price, qty);
                    let sbe_msgs = live_market_data.ingest(symbol, ts, price, qty);
                    state
                        .last_ticker
                        .insert(symbol.to_string(), Arc::from(sbe_msgs[0].as_slice()));
                    if state.market_fanout.subscriber_count() != 0 {
                        for sbe in sbe_msgs {
                            state.market_fanout.send_owned(sbe);
                        }
                    }
                }

                // One symbol per pass, so a large history load does not stall trades.
                if let Ok((symbol, bars_1m)) = history_rx.try_recv() {
                    did_work = true;
                    if let Some(ticker) = live_market_data.apply_history(
                        &symbol,
                        unix_now_secs(),
                        state.klines.live_from(0),
                        &bars_1m,
                    ) {
                        state
                            .last_ticker
                            .insert(symbol, Arc::from(ticker.as_slice()));
                        if state.market_fanout.subscriber_count() != 0 {
                            state.market_fanout.send_owned(ticker);
                        }
                    }
                }

                while let Some(depth_msg) = depth_sub.poll() {
                    did_work = true;
                    let DeskDepthMsg::Depth(evt) = depth_msg else {
                        continue;
                    };
                    let nb = evt.num_bids as usize;
                    let na = evt.num_asks as usize;
                    if nb == 0 || na == 0 {
                        continue;
                    }
                    let mut bids_raw = [(0.0f64, 0.0f64); 20];
                    let mut asks_raw = [(0.0f64, 0.0f64); 20];
                    bids_raw[..nb].copy_from_slice(&evt.bids[..nb]);
                    asks_raw[..na].copy_from_slice(&evt.asks[..na]);
                    let end = evt.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                    let symbol = std::str::from_utf8(&evt.symbol[..end]).unwrap_or("BTC_USDT");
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
                    let sbe = ws_sbe::encode_depth(unix_now_micros(), symbol, &bids, &asks);
                    state.last_depth.insert(
                        symbol.to_string(),
                        bbo::CachedDepth {
                            bytes: Arc::from(sbe.as_slice()),
                            received: std::time::Instant::now(),
                        },
                    );
                    if state.market_fanout.subscriber_count() != 0 {
                        state.market_fanout.send_owned(sbe);
                    }
                }

                if !did_work {
                    idle_us = (idle_us * 2 + 10).min(500);
                    std::thread::sleep(std::time::Duration::from_micros(idle_us));
                } else {
                    idle_us = 0;
                }
            }
        })?;
    Ok(())
}

/// Customer TRADE_MSG side from the engine's trade side byte: the engine
/// wire uses 0 = buy, 1 = sell; customers get the model code (1 = buy,
/// 2 = sell). `None` for a byte no engine sends (no frame is published).
fn customer_trade_side(wire_side: u8) -> Option<u8> {
    lightning_transport::side_from_wire(wire_side).map(|side| side.code())
}

#[cfg(test)]
mod customer_side_tests {
    use super::customer_trade_side;

    #[test]
    fn engine_wire_side_becomes_the_customer_code() {
        assert_eq!(customer_trade_side(0), Some(1));
        assert_eq!(customer_trade_side(1), Some(2));
        assert_eq!(customer_trade_side(2), None);
    }
}
