use super::*;
use lightning_model::{OrderStatus, Side, TimeInForce};

// ── Per-connection driver ────────────────────────────────────────────────────

pub(super) async fn driver(
    cfg: Arc<Config>,
    users: Arc<Vec<UserToken>>,
    metrics: Arc<Metrics>,
    conn_idx: usize,
    deadline: Instant,
) {
    metrics.conn_attempted.fetch_add(1, Ordering::Relaxed);
    let user = &users[conn_idx % users.len()];
    let ws_url = format!("{}/ws", cfg.base_url.replacen("http://", "ws://", 1));
    let bind_ip = if cfg.source_ips.is_empty() {
        None
    } else {
        Some(cfg.source_ips[conn_idx % cfg.source_ips.len()])
    };

    let mut ws = match ws_connect_plain_from(&ws_url, bind_ip).await {
        Ok(w) => w,
        Err(e) => {
            record_conn_error(&metrics, &e);
            tracing::debug!("conn {conn_idx} failed: {e}");
            return;
        }
    };
    ws.set_writev(true);
    ws.set_auto_close(true);
    ws.set_auto_pong(true);
    metrics.conn_open.fetch_add(1, Ordering::Relaxed);

    // Authenticate via WS message — first frame after handshake.
    let auth_msg = format!(r#"{{"type":"auth","token":"{}"}}"#, user.token);
    if ws
        .write_frame(Frame::text(Payload::Owned(auth_msg.into_bytes())))
        .await
        .is_err()
    {
        metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
        metrics.conn_failed.fetch_add(1, Ordering::Relaxed);
        metrics.conn_fail_auth.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let cycle_period = Duration::from_secs_f64(1.0 / cfg.ops_per_sec.max(0.0001));
    let wait_after_place = cycle_period / 2;
    let mut counter: u64 = 0;
    let mut current_order_id: Option<i64> = None;

    // Pre-convert price/qty to integer ticks/lots once per connection.
    let sym_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&cfg.symbol);
    let price_ticks: i64 = sym_rules
        .price_to_ticks(cfg.price)
        .unwrap_or_else(|_| (cfg.price / sym_rules.price_tick).round() as i64);
    let quantity_lots: i64 = sym_rules
        .quantity_to_lots(cfg.qty)
        .unwrap_or_else(|_| (cfg.qty / sym_rules.quantity_step).round() as i64);

    loop {
        if Instant::now() >= deadline {
            break;
        }

        // Send place_order.
        counter += 1;
        let coid: u64 = (conn_idx as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(counter);
        let mut order_id_match: Option<u64> = None;
        let side = Side::Buy.code();
        let tif = TimeInForce::GTC.code();
        let place_buf = ws_sbe::encode_client_place_order(
            coid,
            &cfg.symbol,
            side,
            tif,
            price_ticks,
            quantity_lots, lightning_model::MarginKind::Cross, false);
        let t0 = Instant::now();
        metrics.place_sent.fetch_add(1, Ordering::Relaxed);
        if ws
            .write_frame(Frame::binary(Payload::Owned(place_buf.to_vec())))
            .await
            .is_err()
        {
            metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
            metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // Drain frames until we get the engine OrderUpdate (status OPEN) for
        // our coid. order_submitted is the desk inline ack — it carries
        // order_id, so capture it from there, but DON'T break yet: we want to
        // measure full e2e RTT (client → desk → engine → desk → client). The
        // engine ack arrives as `order_update` with status=OPEN. Anything else
        // (balance_update, market data, stale frames) we drain silently — never
        // leaving an unread order_update in the recv buffer.
        let place_deadline = t0 + wait_after_place;
        let mut placed_ok = false;
        let dbg = std::env::var("PRESSURE_DEBUG_READS")
            .map(|v| v == "1")
            .unwrap_or(false);
        let mut frames_read: u32 = 0;
        let mut place_us: u64 = 0;
        loop {
            let now = Instant::now();
            if now >= place_deadline {
                break;
            }
            let remaining = place_deadline - now;
            let frame = match tokio::time::timeout(remaining, ws.read_frame()).await {
                Ok(Ok(f)) => f,
                Ok(Err(_)) => {
                    metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
                    metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                Err(_) => break, // timeout
            };
            if frame.opcode != OpCode::Binary {
                continue;
            }
            frames_read += 1;
            let buf = &frame.payload;
            let Some(msg_type) = ws_sbe::decode_msg_type(buf) else {
                continue;
            };
            if dbg && counter <= 5 {
                eprintln!(
                    "[conn{conn_idx} place#{counter} read#{frames_read}] msg_type={msg_type} len={}",
                    buf.len()
                );
            }
            match msg_type {
                ws_sbe::ORDER_SUBMITTED => {
                    // Desk inline ack — capture order_id, but keep waiting for
                    // the engine `order_update` so place_us reflects e2e RTT.
                    if let Some((id, _, _)) = ws_sbe::decode_order_submitted(buf) {
                        current_order_id = Some(id as i64);
                        order_id_match = Some(id);
                    }
                    continue;
                }
                ws_sbe::ORDER_REJECTED => {
                    placed_ok = false;
                    place_us = t0.elapsed().as_micros() as u64;
                    break;
                }
                ws_sbe::ORDER_ACCEPTED => {
                    // Standalone mode: ORDER_ACCEPTED is the immediate ack.
                    if let Some((id, _)) = ws_sbe::decode_order_accepted(buf) {
                        if current_order_id.is_none() {
                            current_order_id = Some(id as i64);
                        }
                    }
                    placed_ok = true;
                    place_us = t0.elapsed().as_micros() as u64;
                    break;
                }
                ws_sbe::ORDER_UPDATE => {
                    if let Some(ws_sbe::WsOrderUpdate {
                        order_id, status, ..
                    }) = ws_sbe::decode_order_update(buf)
                    {
                        // Match by order_id if we already know it, else accept any.
                        let mine = order_id_match.map(|exp| order_id == exp).unwrap_or(true);
                        if !mine {
                            continue;
                        }
                        match status {
                            OrderStatus::Open => {
                                if current_order_id.is_none() {
                                    current_order_id = Some(order_id as i64);
                                }
                                placed_ok = true;
                                place_us = t0.elapsed().as_micros() as u64;
                                break;
                            }
                            OrderStatus::Rejected => {
                                placed_ok = false;
                                place_us = t0.elapsed().as_micros() as u64;
                                break;
                            }
                            OrderStatus::PartiallyFilled | OrderStatus::Filled => {
                                placed_ok = true;
                                place_us = t0.elapsed().as_micros() as u64;
                                break;
                            }
                            _ => continue,
                        }
                    }
                }
                // balance_update, trade, depth, ticker, etc. — silently drained.
                _ => {}
            }
        }
        if place_us == 0 {
            // Loop fell out via deadline without ever finding our OPEN.
            place_us = t0.elapsed().as_micros() as u64;
        }
        if placed_ok {
            metrics.place_ok.fetch_add(1, Ordering::Relaxed);
            metrics
                .place_ok_latency_us_sum
                .fetch_add(place_us, Ordering::Relaxed);
            record_max(&metrics.place_ok_latency_us_max, place_us);
            metrics.place_ok_latency_hist.record(place_us);
        } else {
            metrics.place_fail.fetch_add(1, Ordering::Relaxed);
        }
        metrics
            .place_latency_us_sum
            .fetch_add(place_us, Ordering::Relaxed);
        record_max(&metrics.place_latency_us_max, place_us);
        metrics.place_latency_hist.record(place_us);

        // Drain the place→cancel gap. Any late order_update / balance_update
        // / market frame queued in the TCP buffer is read & discarded here, so
        // the next cancel measurement starts with an empty pipe.
        let gap_deadline = t0 + wait_after_place;
        while Instant::now() < gap_deadline {
            let remaining = gap_deadline - Instant::now();
            match tokio::time::timeout(remaining, ws.read_frame()).await {
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => {
                    metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
                    metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                Err(_) => break, // gap deadline reached
            }
        }

        // Cancel.
        if let Some(id) = current_order_id.take() {
            let cancel_buf = ws_sbe::encode_client_cancel_order(id);
            let t1 = Instant::now();
            metrics.cancel_sent.fetch_add(1, Ordering::Relaxed);
            if ws
                .write_frame(Frame::binary(Payload::Owned(cancel_buf.to_vec())))
                .await
                .is_err()
            {
                metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
                metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
                return;
            }
            // Wait for the engine-emitted CANCELED order_update (not just
            // desk-server's inline cancel_submitted ack). If we broke on
            // cancel_submitted, the engine's CANCELED would arrive during the
            // next cycle's sleep gap and linger in the TCP buffer — making
            // the next place's first read return that stale CANCELED,
            // doubling place latency. Reading through to CANCELED keeps the
            // stream clean.
            let cancel_deadline = t1 + (cycle_period - wait_after_place);
            let mut cancel_ok = false;
            let mut saw_inline_ack = false;
            loop {
                let now = Instant::now();
                if now >= cancel_deadline {
                    break;
                }
                let frame = match tokio::time::timeout(cancel_deadline - now, ws.read_frame()).await
                {
                    Ok(Ok(f)) => f,
                    Ok(Err(_)) => {
                        metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
                        metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    Err(_) => break,
                };
                if frame.opcode != OpCode::Binary {
                    continue;
                }
                let buf = &frame.payload;
                let Some(msg_type) = ws_sbe::decode_msg_type(buf) else {
                    continue;
                };
                match msg_type {
                    ws_sbe::CANCEL_SUBMITTED | ws_sbe::CANCEL_ALL_OK | ws_sbe::BATCH_CANCEL_OK => {
                        saw_inline_ack = true;
                        // Don't break — keep reading until the engine CANCELED
                        // arrives so we don't leave it queued.
                        continue;
                    }
                    ws_sbe::ORDER_UPDATE => {
                        if let Some(ws_sbe::WsOrderUpdate {
                            order_id, status, ..
                        }) = ws_sbe::decode_order_update(buf)
                        {
                            if order_id == id as u64 && status == OrderStatus::Canceled {
                                cancel_ok = true;
                                break;
                            }
                        }
                    }
                    // Other order_update events, balance_update, market data — silently drained.
                    _ => {}
                }
            }
            // If we got the inline ack but timed out waiting for engine
            // CANCELED, still count as ok (rare — only if engine is slow).
            if !cancel_ok && saw_inline_ack {
                cancel_ok = true;
            }
            let cancel_us = t1.elapsed().as_micros() as u64;
            if cancel_ok {
                metrics.cancel_ok.fetch_add(1, Ordering::Relaxed);
            } else {
                metrics.cancel_fail.fetch_add(1, Ordering::Relaxed);
            }
            metrics
                .cancel_latency_us_sum
                .fetch_add(cancel_us, Ordering::Relaxed);
            record_max(&metrics.cancel_latency_us_max, cancel_us);
            metrics.cancel_latency_hist.record(cancel_us);
        }

        // Sleep until the next cycle, draining any trailing frames so the
        // next place starts with an empty buffer.
        let cycle_deadline = t0 + cycle_period;
        while Instant::now() < cycle_deadline {
            let remaining = cycle_deadline - Instant::now();
            match tokio::time::timeout(remaining, ws.read_frame()).await {
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => {
                    metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
                    metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                Err(_) => break,
            }
        }
    }

    // Clean close.
    let _ = ws.write_frame(Frame::close(1000, b"")).await;
    metrics.conn_open.fetch_sub(1, Ordering::Relaxed);
    metrics.conn_closed.fetch_add(1, Ordering::Relaxed);
}
