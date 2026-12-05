use super::*;

/// `user_locks`: a single desk passes its user lock table and each maker
/// fill settles under the maker's lock, which transfers also take. `None`
/// where the caller already holds the user's lock (OMS workers).
pub(crate) fn db_batch_settle_trade(
    entries: [SettleTradeEntry; 64],
    count: u8,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pdc: &std::sync::Arc<crate::exchange_config::ExchangeConfig>,
    runtime_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
    user_locks: Option<&[crate::gateway_link::UserLock]>,
) {
    // Frames are staged while the makers' locks are held and handed to
    // the caller's sink at the end (D12: never publish under a lock).
    let sink = persist_pub;
    let staged = StagedPersistFrames::default();
    let persist_pub = &staged;
    settle_staged(entries, count, user_tx, persist_pub, risk_engine, exchange_config_pdc, runtime_meta_cache, user_locks);
    staged.forward_to(sink);
}

#[allow(clippy::too_many_arguments)]
fn settle_staged(
    entries: [SettleTradeEntry; 64],
    count: u8,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &StagedPersistFrames,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pdc: &std::sync::Arc<crate::exchange_config::ExchangeConfig>,
    runtime_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
    user_locks: Option<&[crate::gateway_link::UserLock]>,
) {
    // PR5d: in-memory settlement, no PG.
    // S1.6: MAKER margin updates run over ALL maker-resolvable
    // entries, NOT the both-sides filter below. The engine emits
    // OrderUpdates only to the TAKER (makers learn of fills solely
    // through this trade path), and the taker's FILLED can race
    // ahead in the spin thread and GC the taker's runtime meta
    // before this thread polls the trade — taker_uid=0 must not
    // cost the maker its position update (caught by the
    // chaos_position_persist drill, close-leg flake). Contract:
    // taker margin → spin thread Phase 2; maker margin → here.
    for e in entries.iter().take(count as usize) {
        if e.maker_uid == 0 {
            continue;
        }
        let _user_guard = user_locks.map(|locks| {
            crate::gateway_link::user_state_lock(locks, e.maker_uid)
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
        });
        let sym_end = e.symbol.iter().position(|&b| b == 0).unwrap_or(16);
        let sym_str = std::str::from_utf8(&e.symbol[..sym_end]).unwrap_or("BTC_USDT");
        // Listed: sent by an engine, which runs only SYMBOLS entries (checked at its boot).
        let rules =
            lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);
        let fp_ticks = (e.price / rules.price_tick).round() as i64;
        let fq_lots = rules.quantity_to_lots(e.qty).unwrap_or(0);
        if fq_lots <= 0 {
            continue;
        }
        let notional = lightning_domain::risk::calc::calc_notional_atoms(
            fp_ticks,
            fq_lots,
            rules.notional_scale,
        );
        let fill_margin = lightning_domain::risk::calc::calc_initial_margin_atoms(
            notional,
            rules.default_leverage,
        );
        let Some(mut meta) = runtime_meta_cache.get_mut(&(e.maker_id as u64)) else {
            continue;
        };
        // Trades for one maker arrive in order from its symbol publisher.
        if meta.user_id != e.maker_uid || meta.symbol != e.symbol
            || meta.last_maker_trade_seq.is_some_and(|seq| e.sequence <= seq)
        {
            continue;
        }
        meta.last_maker_trade_seq = Some(e.sequence);
        // The maker settles on its own recorded side, not one inferred from the trade.
        let maker_side = meta.side;
        let filled_lots = rules.quantity_to_lots(meta.filled).unwrap_or(0)
            .saturating_add(fq_lots);
        let total_lots = rules.quantity_to_lots(meta.quantity).unwrap_or(filled_lots);
        let cumulative = rules.lots_to_quantity(filled_lots.min(total_lots));
        meta.filled = cumulative;
        // Only what this order still had reserved leaves order margin;
        // on_fill_reserved takes the rest of the fill's margin from available.
        let consumed = fill_margin.max(0).min(meta.remaining_margin_atoms);
        meta.remaining_margin_atoms -= consumed;
        let complete = filled_lots >= total_lots;
        let client_order_id = meta.client_order_id;
        drop(meta);

        let status = if complete { OrderStatus::Filled } else { OrderStatus::PartiallyFilled };
        publish_frame(persist_pub, &order_fill_frame(e.maker_id as u64, cumulative, status, None));
        if let Some(tx) = user_tx.get(e.maker_uid) {
            use lightning_transport::wire::ws_sbe;
            // Fixed buffer: this runs on the return thread. The personal
            // channel itself carries an owned frame.
            let mut frame = [0u8; ws_sbe::ORDER_UPDATE_MAX_LEN];
            let n = ws_sbe::encode_order_update_into(&ws_sbe::WsOrderUpdate {
                order_id: e.maker_id as u64,
                status,
                reason: None,
                client_order_id,
                filled_qty: cumulative,
                last_fill_price: e.price,
                ts_ms: now_ms() as u64,
                trade_id: 0,
            }, &mut frame);
            let _ = tx.try_send((frame[..n].to_vec(), 0));
        }

        let realized = risk_engine.on_fill_reserved(
            e.maker_uid,
            e.symbol,
            maker_side,
            fp_ticks,
            fq_lots,
            fill_margin,
            consumed,
            rules.notional_scale,
            rules.default_leverage,
            rules.maintenance_rate_bps,
            0, // makers are never the liquidation order
        );
        // S7: maker fee on this fill's notional → insurance fund.
        let (maker_rate_e6, _) = exchange_config_pdc.fee_rates_e6(sym_str);
        let fill_notional = lightning_domain::risk::calc::calc_notional_atoms(
            fp_ticks,
            fq_lots,
            rules.notional_scale,
        );
        let maker_fee = lightning_domain::risk::calc::fee_atoms_e6(fill_notional, maker_rate_e6);
        publish_trade_side_pnl(
            persist_pub, e.taker_id, e.maker_id, e.side, e.maker_id, realized, maker_fee,
        );
        if let Some(meta) = runtime_meta(runtime_meta_cache, e.maker_id as u64) {
            if meta.filled >= meta.quantity {
                if meta.remaining_margin_atoms > 0 {
                    risk_engine
                        .release_order_margin(meta.user_id, meta.remaining_margin_atoms);
                }
                runtime_meta_cache.remove(&(e.maker_id as u64));
            }
        }
        risk_engine.charge_fee(e.maker_uid, maker_fee);
        for frame in crate::risk::risk_persist::margin_state_frames(
            risk_engine,
            e.maker_uid,
            &e.symbol,
        ) {
            publish_frame(persist_pub, &frame);
        }
        crate::risk::account_push::push_stored(user_tx, risk_engine, e.maker_uid);
    }

    // Fills settle in the trading accounts only (above and in the
    // taker's return path); wallets are not touched. What is left is
    // the trade history row for pg-writer to mirror.
    let count = count as usize;
    if count == 0 {
        return;
    }
    let entries = &entries[..count];

    // T3 — one TradeInsert per fill, keyed on the two ORDER ids
    // (always present), never on the participant uids: the
    // recv-public trade consumer often can't resolve uids (the
    // taker's runtime meta lives in the recv-PRIVATE thread's
    // cache), and gating on them once dropped every trade row while
    // positions still landed via the maker loop above.
    {
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        for e in entries.iter() {
            if e.taker_id == 0 || e.maker_id == 0 {
                continue;
            }
            let sym_end = e.symbol.iter().position(|&b| b == 0).unwrap_or(16);
            let symbol = std::str::from_utf8(&e.symbol[..sym_end]).unwrap_or("BTC_USDT");
            publish_frame(
                persist_pub,
                &PersistFrame::trade_insert(TradeInsertPayload {
                    buy_order_id: if e.side == Side::Buy { e.taker_id } else { e.maker_id },
                    sell_order_id: if e.side == Side::Buy { e.maker_id } else { e.taker_id },
                    symbol: pack_str(symbol),
                    price: e.price,
                    qty: e.qty,
                    ts_ms,
                }),
            );
        }
    }
}
