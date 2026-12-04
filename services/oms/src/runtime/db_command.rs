use super::*;

// ── DB status byte constants ──────────────────────────────────────────────────
pub(super) mod db_cmd {
    use lightning_storage::order_state::DbOrderStatus;

    pub fn status_str(status: u8) -> &'static str {
        match status {
            0 => DbOrderStatus::Pending.as_str(),
            1 => DbOrderStatus::Trading.as_str(),
            2 => DbOrderStatus::Completed.as_str(),
            3 => DbOrderStatus::Canceled.as_str(),
            _ => DbOrderStatus::Rejected.as_str(),
        }
    }

    pub fn str_bytes<const N: usize>(s: &str) -> [u8; N] {
        let mut buf = [0u8; N];
        let b = s.as_bytes();
        let n = b.len().min(N);
        buf[..n].copy_from_slice(&b[..n]);
        buf
    }
}

// ── DbCmd: fixed-size Copy type for rtrb spin thread → DB worker ─────────────
/// No heap allocation; zero Arc clones on the hot path.

/// One fill carried in a batched settlement cmd. POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(super) struct SettleTradeEntry {
    pub(super) sequence: u64,
    pub(super) taker_id: i64,
    pub(super) maker_id: i64,
    pub(super) taker_uid: i64, // 0 → DB worker resolves via SELECT
    pub(super) maker_uid: i64,
    pub(super) price: f64,
    pub(super) qty: f64,
    pub(super) side: u8, // 0=buy taker, 1=sell taker
    pub(super) symbol: [u8; 16],
}

/// One cancel + release pair. Spin thread resolves the asset + amount
/// from the in-memory OrderRuntimeMeta at CANCELED-event time so the DB
/// worker doesn't need a PG SELECT to know what to release. Kept POD/Copy
/// for rtrb.
#[derive(Clone, Copy)]
pub(super) struct CancelReleaseEntry {
    pub(super) id: i64,
    pub(super) filled: f64,
    pub(super) user_id: i64,
    /// Resolved release asset ("BTC", "USDT", ...) as null-padded bytes.
    pub(super) asset: [u8; 16],
    /// Amount to release back from `frozen` into `balance` for that asset.
    pub(super) release_amount: f64,
}

/// One row in a batched `INSERT INTO orders` cmd. Kept POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(super) struct OrderInsertEntry {
    pub(super) id: i64,
    pub(super) user_id: i64,
    pub(super) symbol: [u8; 16],
    pub(super) side: u8, // 0=buy 1=sell
    pub(super) order_type: [u8; 16],
    pub(super) price: f64,
    pub(super) qty: f64,
    pub(super) filled: f64,
    pub(super) status: u8, // DbOrderStatus as u8
    pub(super) freeze_price: f64,
    pub(super) do_freeze: bool,
    pub(super) client_order_id: [u8; 32], // null-padded, max 31 chars
}

#[derive(Clone, Copy)]
pub(super) enum DbCmd {
    /// INSERT INTO orders … ON CONFLICT DO UPDATE.
    /// do_freeze=true → also call freeze_for_buy/sell after INSERT (GTC ACCEPTED path).
    UpsertOrder {
        id: i64,
        user_id: i64,
        symbol: [u8; 16],
        side: u8, // 0=buy 1=sell
        order_type: [u8; 16],
        price: f64,
        qty: f64,
        filled: f64,
        status: u8, // DbOrderStatus as u8
        freeze_price: f64,
        do_freeze: bool,
        client_order_id: [u8; 32], // null-padded, max 31 chars
    },
    /// Engine-confirmed ACCEPTEDs (batched). Single multi-row INSERT +
    /// grouped UPDATE accounts per (user_id, asset). ~11× faster locally
    /// than per-id sequential INSERT + freeze (examples/bench_upsert_order).
    BatchUpsertOrder {
        entries: [OrderInsertEntry; 64],
        count: u8,
    },
    /// UPDATE orders SET status, filled WHERE id  (REST / subsequent update path).
    UpdateStatus { id: i64, status: u8, filled: f64 },
    /// Engine-confirmed cancels (batched). PR5b: spin thread now passes
    /// pre-computed (user_id, asset, release_amount) per cancel — DB
    /// worker mutates account_cache and publishes the terminal status +
    /// AccountSet. No more PG SELECT or UPDATE.
    BatchCancelConfirmed {
        entries: [CancelReleaseEntry; 64],
        count: u8,
    },
    /// Release a pre-engine reservation for an order that never became active.
    ReleaseReservation {
        user_id: i64,
        symbol: [u8; 16],
        margin_atoms: i64,
    },
    /// Batched settlement for N fills emitted in the same engine burst.
    /// One txn: multi-row INSERT trades + UPDATE orders FROM (VALUES) +
    /// grouped UPDATE accounts. ~5× faster locally at N=5; ~10× at N=20
    /// (examples/bench_settle_trade).
    BatchSettleTrade {
        entries: [SettleTradeEntry; 64],
        count: u8,
        wallet: TradeWallet,
    },
    /// Batched DeleteOrder — collapses N FILLED/REJECTED events from one
    /// engine burst into a single `DELETE … WHERE id = ANY($1)`. ~9×
    /// faster locally (examples/bench_delete_order). Works equally for
    /// count=1. Fixed-array + count to keep DbCmd `Copy`.
    BatchDeleteOrder { ids: [i64; 64], count: u8 },
}

#[derive(Clone, Copy)]
pub(super) enum TradeWallet {
    Disabled,
    BothKnownSides,
    MakerOnly,
}

pub(super) fn apply_oms_wallet_fill(
    account_cache: &AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist: &impl PersistSink,
    vwap_cache: &crate::entry::rest::VwapCache,
    user_id: i64,
    symbol: &str,
    side: u8,
    price: f64,
    qty: f64,
) {
    let Some((base, quote)) = symbol.split_once('_') else { return };
    let cost = price * qty;
    let (Ok(cost_atoms), Ok(qty_atoms)) = (
        AmountAtoms::from_f64_round(cost).map(|amount| amount.atoms()),
        AmountAtoms::from_f64_round(qty).map(|amount| amount.atoms()),
    ) else { return };
    let deltas = if side == 0 {
        let mut vwap = vwap_cache.entry((user_id, base.to_owned())).or_default();
        vwap.weighted_sum += cost;
        vwap.qty_sum += qty;
        [(quote, -cost_atoms, cost_atoms), (base, qty_atoms, 0)]
    } else {
        [(base, -qty_atoms, qty_atoms), (quote, cost_atoms, 0)]
    };
    let mut account = account_cache.entry(user_id).or_default();
    let balances = deltas.map(|(asset, balance_delta, release)| {
        let funds = account.entry(asset.to_owned()).or_default();
        funds.apply_atoms_delta(balance_delta, release);
        (asset, *funds)
    });
    drop(account);

    for (asset, funds) in balances {
        if let Ok(payload) = account_set_payload(user_id, asset, funds.balance(), funds.frozen()) {
            publish_frame(persist, &PersistFrame::account_set(payload));
        }
        if let Some(tx) = user_tx.get(user_id) {
            let _ = tx.try_send((lightning_transport::wire::ws_sbe::encode_balance_update(
                asset, funds.balance(), funds.balance() - funds.frozen(), funds.frozen(),
            ), 0));
        }
    }
}

pub(super) fn process_db_cmd(
    cmd: DbCmd,
    account_cache: &crate::entry::rest::AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    vwap_cache: &crate::entry::rest::VwapCache,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pdc: &std::sync::Arc<crate::exchange_config::ExchangeConfig>,
    runtime_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
) {
    match cmd {
        DbCmd::UpsertOrder {
            id,
            user_id: _user_id,
            symbol,
            side,
            order_type,
            price,
            qty,
            filled,
            status,
            freeze_price,
            do_freeze: _do_freeze,
            client_order_id,
        } => {
            // PR5c: this variant is now only pushed by the PARTIAL_FILL
            // path in the spin thread (do_freeze=false). Publish an
            // OrderFillUpdate frame so Redis HASH sees the new
            // filled/status, and let pg-writer apply the same update
            // asynchronously to PG. No DB worker SQL here.
            let _ = price;
            let _ = qty;
            let _ = freeze_price;
            let _ = symbol;
            let _ = order_type;
            let _ = client_order_id;
            let _ = side;
            publish_frame(
                persist_pub,
                &PersistFrame::order_fill_update(OrderFillUpdatePayload {
                    id,
                    filled,
                    status,
                    _pad: [0; 7],
                }),
            );
        }

        DbCmd::BatchUpsertOrder { entries, count } => {
            // PR5c: no more PG. Cache was already updated at freeze time
            // by ws_handler::try_freeze_cache / REST handler's same path;
            // the WS-handler also already pushed balance_update. Here we
            // just publish OrderUpsert (so pg-writer + redis-writer mirror
            // the new rows) and AccountSet (with current cache values)
            // for completeness.
            let count = count as usize;
            if count == 0 {
                return;
            }
            let entries = &entries[..count];

            // For AccountSet: dedupe by (user_id, asset). We read from cache,
            // so we don't accumulate amounts here — just one set per pair.
            let mut accounts_to_emit: HashMap<(i64, String), ()> = HashMap::new();
            for e in entries {
                if !e.do_freeze {
                    continue;
                }
                let sym_end = e.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                let sym = std::str::from_utf8(&e.symbol[..sym_end]).unwrap_or("BTC_USDT");
                let parts: Vec<&str> = sym.splitn(2, '_').collect();
                let base = parts.first().copied().unwrap_or("BTC");
                let quote = parts.last().copied().unwrap_or("USDT");
                let asset = if e.side == 0 {
                    quote.to_string()
                } else {
                    base.to_string()
                };
                accounts_to_emit.insert((e.user_id, asset), ());
            }
            for ((uid, asset), _) in accounts_to_emit {
                if let Some(frame) = crate::risk::risk_persist::risk_account_frame(risk_engine, uid) {
                    publish_frame(persist_pub, &frame);
                }
                let snapshot: Option<AccountBalance> = account_cache
                    .get(&uid)
                    .and_then(|entry| entry.get(asset.as_str()).copied());
                if let Some(snapshot) = snapshot {
                    let bal = snapshot.balance();
                    let frz = snapshot.frozen();
                    match account_set_payload(uid, &asset, bal, frz) {
                        Ok(payload) => {
                            publish_frame(persist_pub, &PersistFrame::account_set(payload));
                        }
                        Err(e) => tracing::warn!("skip AccountSet persist frame: {e}"),
                    }
                    // No WS push here — try_freeze_cache already sent it.
                    let _ = user_tx.get(uid);
                }
            }

            // Publish OrderUpsert per row so redis-writer + pg-writer mirror
            // the new rows.
            for e in entries {
                publish_frame(
                    persist_pub,
                    &PersistFrame::order_upsert(OrderUpsertPayload {
                        id: e.id,
                        user_id: e.user_id,
                        symbol: e.symbol,
                        side: e.side,
                        status: e.status,
                        _pad: [0; 6],
                        order_type: e.order_type,
                        price: e.price,
                        qty: e.qty,
                        filled: e.filled,
                        freeze_price: e.freeze_price,
                        client_order_id: e.client_order_id,
                        created_at_ms: chrono::Utc::now().timestamp_millis(),
                    }),
                );
            }
        }

        DbCmd::UpdateStatus { id, status, filled } => {
            // PR5e: publish only. pg-writer applies the same status/filled
            // change to PG asynchronously via OrderFillUpdate.
            publish_frame(
                persist_pub,
                &PersistFrame::order_fill_update(OrderFillUpdatePayload {
                    id,
                    filled,
                    status,
                    _pad: [0; 7],
                }),
            );
        }

        DbCmd::BatchCancelConfirmed { entries, count } => {
            // PR5b: spin thread already computed (user_id, asset,
            // release_amount) per cancel using OrderRuntimeMeta. DB
            // worker is now pure cache mutate + publish — no PG round
            // trips. pg-writer (when running) picks up the same
            // AccountSet and terminal order frames from the persist stream
            // and applies them to PG asynchronously.
            let count = count as usize;
            if count == 0 {
                return;
            }
            let entries = &entries[..count];

            // Group releases by (user_id, asset) to coalesce the cache
            // mutate + balance_update WS push. Typical MM cancel cycle
            // touches two groups (USDT for bids, base for asks).
            let mut releases: HashMap<(i64, String), f64> = HashMap::new();
            for e in entries {
                if e.release_amount <= 0.0 || e.user_id == 0 {
                    continue;
                }
                let asset_end = e.asset.iter().position(|&b| b == 0).unwrap_or(16);
                let asset = match std::str::from_utf8(&e.asset[..asset_end]) {
                    Ok(s) if !s.is_empty() => s.to_owned(),
                    _ => continue,
                };
                *releases.entry((e.user_id, asset)).or_insert(0.0) += e.release_amount;
            }
            for ((uid, asset), amount) in releases {
                // Atomic in-memory release: frozen -= amount (clamped to 0).
                // Balance unchanged — for a cancel, the funds were never
                // actually debited, only frozen; releasing just decrements
                // the frozen counter back into available.
                let new_vals = account_cache.get_mut(&uid).and_then(|mut entry| {
                    let kv = entry.get_mut(&asset)?;
                    let amount_atoms = AmountAtoms::from_f64_round(amount).ok()?;
                    kv.release_atoms(amount_atoms.atoms());
                    Some(*kv)
                });
                if let Some(snapshot) = new_vals {
                    let bal = snapshot.balance();
                    let frz = snapshot.frozen();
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
            for entry in entries {
                publish_frame(
                    persist_pub,
                    &PersistFrame::order_fill_update(OrderFillUpdatePayload {
                        id: entry.id,
                        filled: entry.filled,
                        status: DbOrderStatus::Canceled.as_u8(),
                        _pad: [0; 7],
                    }),
                );
            }
        }

        DbCmd::ReleaseReservation {
            user_id,
            symbol,
            margin_atoms,
        } => {
            // PR5e: cache-only release. Was a PG UPDATE accounts via
            // repo.release_frozen. Same correctness — cache is source of
            // truth; pg-writer mirrors the AccountSet to PG asynchronously.
            let sym_end = symbol.iter().position(|&b| b == 0).unwrap_or(16);
            let sym_str = std::str::from_utf8(&symbol[..sym_end]).unwrap_or("BTC_USDT");
            let (_, quote) = sym_str.split_once('_').unwrap_or(("BTC", "USDT"));
            let asset = quote.to_string();
            let amount = AmountAtoms::from_atoms(margin_atoms).to_f64();
            if amount <= 0.0 {
                return;
            }
            let new_vals = account_cache.get_mut(&user_id).and_then(|mut entry| {
                let kv = entry.get_mut(&asset)?;
                let amount_atoms = AmountAtoms::from_f64_round(amount).ok()?;
                kv.release_atoms(amount_atoms.atoms());
                Some(*kv)
            });
            if let Some(snapshot) = new_vals {
                let bal = snapshot.balance();
                let frz = snapshot.frozen();
                match account_set_payload(user_id, &asset, bal, frz) {
                    Ok(payload) => {
                        publish_frame(persist_pub, &PersistFrame::account_set(payload));
                    }
                    Err(e) => tracing::warn!("skip AccountSet persist frame: {e}"),
                }
                if let Some(tx) = user_tx.get(user_id) {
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

        DbCmd::BatchDeleteOrder { ids, count } => {
            // PR5e: pure publish. PG DELETE is now pg-writer's job.
            let count = count as usize;
            if count == 0 {
                return;
            }
            let ids_vec = &ids[..count];
            for &id in ids_vec {
                publish_frame(
                    persist_pub,
                    &PersistFrame::order_delete(OrderDeletePayload { id }),
                );
            }
        }

        DbCmd::BatchSettleTrade { entries, count, wallet } => {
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
    }
}
