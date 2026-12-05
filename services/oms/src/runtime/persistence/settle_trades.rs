use super::*;

/// `user_locks`: a single desk passes its user lock table and each maker
/// fill settles under the maker's lock, which transfers also take. `None`
/// where the caller already holds the user's lock (OMS workers).
pub(crate) fn db_batch_settle_trade(
    entries: [SettleTradeEntry; 64],
    count: u8,
    wallet: TradeWallet,
    account_cache: &crate::entry::rest::AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    vwap_cache: &crate::entry::rest::VwapCache,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pdc: &std::sync::Arc<crate::exchange_config::ExchangeConfig>,
    runtime_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
    user_locks: Option<&[crate::gateway_link::UserLock]>,
) {
    // PR5d: in-memory settlement, no PG. Spin thread already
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
        let rules =
            lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);
        let fp_ticks = (e.price / rules.price_tick).round() as i64;
        let fq_lots = rules.quantity_to_lots(e.qty).unwrap_or(0);
        if fq_lots <= 0 {
            continue;
        }
        let maker_side = 1 - e.side; // opposite of the taker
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
        let filled_lots = rules.quantity_to_lots(meta.filled).unwrap_or(0)
            .saturating_add(fq_lots);
        let total_lots = rules.quantity_to_lots(meta.quantity).unwrap_or(filled_lots);
        let cumulative = rules.lots_to_quantity(filled_lots.min(total_lots));
        meta.filled = cumulative;
        meta.remaining_margin_atoms =
            (meta.remaining_margin_atoms - fill_margin.max(0)).max(0);
        let complete = filled_lots >= total_lots;
        drop(meta);

        let (db_status, ws_status) = if complete {
            (DbOrderStatus::Completed, lightning_transport::wire::ws_sbe::WS_STATUS_FILLED)
        } else {
            (DbOrderStatus::Trading, lightning_transport::wire::ws_sbe::WS_STATUS_PARTIAL_FILL)
        };
        publish_frame(persist_pub, &PersistFrame::order_fill_update(OrderFillUpdatePayload {
            id: e.maker_id,
            filled: cumulative,
            status: db_status.as_u8(),
            _pad: [0; 7],
        }));
        if let Some(tx) = user_tx.get(e.maker_uid) {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_micros() as u64)
                .unwrap_or(0);
            let _ = tx.try_send((lightning_transport::wire::ws_sbe::encode_order_update(
                e.maker_id as u64, 0, ws_status, cumulative, e.price, ts,
            ), 0));
        }

        let realized = risk_engine.on_fill(
            e.maker_uid,
            e.symbol,
            maker_side,
            fp_ticks,
            fq_lots,
            fill_margin,
            rules.notional_scale,
            rules.default_leverage,
            rules.maintenance_rate_bps,
            0, // makers are never the liquidation order
        );
        publish_trade_side_pnl(persist_pub, e.taker_id, e.maker_id, e.side, e.maker_id, realized);
        let (_, quote) = sym_str.split_once('_').unwrap_or(("BTC", "USDT"));
        release_and_publish_frozen(
            account_cache,
            persist_pub,
            e.maker_uid,
            quote,
            fill_margin,
        );
        if let Some(meta) = runtime_meta(runtime_meta_cache, e.maker_id as u64) {
            if meta.filled >= meta.quantity {
                if meta.remaining_margin_atoms > 0 {
                    risk_engine
                        .release_order_margin(meta.user_id, meta.remaining_margin_atoms);
                    release_and_publish_frozen(
                        account_cache,
                        persist_pub,
                        meta.user_id,
                        quote,
                        meta.remaining_margin_atoms,
                    );
                }
                runtime_meta_cache.remove(&(e.maker_id as u64));
            }
        }
        // S7: maker fee on this fill's notional → insurance fund.
        let (maker_bps, _) = exchange_config_pdc.fee_bps(sym_str);
        let fill_notional = lightning_domain::risk::calc::calc_notional_atoms(
            fp_ticks,
            fq_lots,
            rules.notional_scale,
        );
        risk_engine.charge_fee(
            e.maker_uid,
            lightning_domain::risk::calc::fee_atoms(fill_notional, maker_bps),
        );
        for frame in crate::risk::risk_persist::margin_state_frames(
            risk_engine,
            e.maker_uid,
            &e.symbol,
        ) {
            publish_frame(persist_pub, &frame);
        }
        if matches!(wallet, TradeWallet::MakerOnly) {
            apply_oms_wallet_fill(
                account_cache, user_tx, persist_pub, vwap_cache, e.maker_uid,
                sym_str, maker_side, e.price, e.qty,
            );
        }
    }

    // resolved taker/maker uids; we just apply per-(user,asset)
    // net deltas to the account_cache atomically, then publish
    // TradeInsert + OrderDelete/OrderFillUpdate + AccountSet for
    // pg-writer to mirror.
    let count = count as usize;
    if count == 0 {
        return;
    }
    let entries = &entries[..count];

    // Skip fills with missing uids — same defensive behaviour as
    // the old PG path which fell back to a SELECT. PR5a's preload
    // means this should never trigger in steady state.
    let resolved: Vec<&SettleTradeEntry> = entries
        .iter()
        .filter(|e| e.taker_uid != 0 && e.maker_uid != 0)
        .collect();
    // T3 — TradeInsert per fill BEFORE the uid-resolution gate: a
    // trade history row needs only the two ORDER ids (always
    // present), not the participant uids. The recv-public trade
    // consumer often can't resolve uids (the taker's runtime meta
    // lives in the recv-PRIVATE thread's cache), which left
    // `resolved` empty and returned here — silently dropping every
    // trade row while positions still landed via the maker loop
    // above. Emit here, unconditionally on order ids.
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
                    buy_order_id: if e.side == 0 { e.taker_id } else { e.maker_id },
                    sell_order_id: if e.side == 0 { e.maker_id } else { e.taker_id },
                    symbol: pack_str(symbol),
                    price: e.price,
                    qty: e.qty,
                    ts_ms,
                }),
            );
        }
    }
    if !matches!(wallet, TradeWallet::BothKnownSides) || resolved.is_empty() {
        return;
    }

    // Net (balance_delta, frozen_release) per (user_id, asset).
    //   buyer  quote: -cost, release cost
    //   buyer  base : +qty
    //   seller base : -qty,  release qty
    //   seller quote: +cost
    #[derive(Default, Clone, Copy)]
    struct Delta {
        balance_atoms: i64,
        frozen_release_atoms: i64,
    }
    let mut deltas: HashMap<(i64, String), Delta> = HashMap::new();
    for r in &resolved {
        let sym_end = r.symbol.iter().position(|&b| b == 0).unwrap_or(16);
        let symbol = std::str::from_utf8(&r.symbol[..sym_end]).unwrap_or("BTC_USDT");
        let (base, quote) = match symbol.split_once('_') {
            Some(parts) => parts,
            None => continue,
        };
        let cost = r.price * r.qty;
        let Ok(cost_atoms) = AmountAtoms::from_f64_round(cost).map(|v| v.atoms()) else {
            continue;
        };
        let Ok(qty_atoms) = AmountAtoms::from_f64_round(r.qty).map(|v| v.atoms()) else {
            continue;
        };
        let (buyer_uid, seller_uid) = if r.side == 0 {
            (r.taker_uid, r.maker_uid)
        } else {
            (r.maker_uid, r.taker_uid)
        };

        let e = deltas.entry((buyer_uid, quote.to_string())).or_default();
        e.balance_atoms -= cost_atoms;
        e.frozen_release_atoms += cost_atoms;

        let e = deltas.entry((buyer_uid, base.to_string())).or_default();
        e.balance_atoms += qty_atoms;

        let e = deltas.entry((seller_uid, base.to_string())).or_default();
        e.balance_atoms -= qty_atoms;
        e.frozen_release_atoms += qty_atoms;

        let e = deltas.entry((seller_uid, quote.to_string())).or_default();
        e.balance_atoms += cost_atoms;

        // VWAP cache for /api/positions: running weighted sum of
        // BUY fills per (user_id, base_asset). Replaces the 90ms
        // PG aggregate previously done per call. Sell fills do
        // not contribute to entry_price (no avg-cost change on
        // exit — already accounted for as realized PnL).
        let mut vw = vwap_cache.entry((buyer_uid, base.to_string())).or_default();
        vw.weighted_sum += cost;
        vw.qty_sum += r.qty;
    }

    // Apply each delta to the in-memory cache atomically. For assets
    // the user has never held, insert a fresh entry. balance >= 0
    // invariant is enforced via clamp (settlement should never push
    // it negative if freezes were correct upstream, but we clamp
    // anyway for defence).
    let mut updated_accounts: Vec<(i64, String, f64, f64)> =
        Vec::with_capacity(deltas.len());
    for ((uid, asset), d) in deltas {
        let mut entry = account_cache.entry(uid).or_insert_with(HashMap::new);
        let kv = entry
            .entry(asset.clone())
            .or_insert_with(AccountBalance::default);
        kv.apply_atoms_delta(d.balance_atoms, d.frozen_release_atoms);
        let bal = kv.balance();
        let frz = kv.frozen();
        drop(entry);
        updated_accounts.push((uid, asset, bal, frz));
    }

    // Publish AccountSet + WS balance_update per updated account.
    for (uid, asset, bal, frz) in updated_accounts {
        match account_set_payload(uid, &asset, bal, frz) {
            Ok(payload) => {
                publish_frame(persist_pub, &PersistFrame::account_set(payload));
            }
            Err(e) => tracing::warn!("skip AccountSet persist frame: {e}"),
        }
        if let Some(tx) = user_tx.get(uid) {
            let _ = tx.try_send((
                lightning_transport::wire::ws_sbe::encode_balance_update(
                    &asset,
                    bal,
                    bal - frz,
                    frz,
                ),
                0,
            ));
        }
    }
}
