use super::*;

pub(super) fn db_upsert_order(
    id: i64,
    symbol: [u8; 16],
    side: u8,
    order_type: [u8; 16],
    price: f64,
    qty: f64,
    filled: f64,
    status: u8,
    freeze_price: f64,
    client_order_id: [u8; 32],
    persist_pub: &impl PersistSink,
) {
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

pub(super) fn db_batch_upsert_order(
    entries: [OrderInsertEntry; 64],
    count: u8,
    account_cache: &crate::entry::rest::AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
) {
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

pub(super) fn db_update_status(
    id: i64,
    status: u8,
    filled: f64,
    persist_pub: &impl PersistSink,
) {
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

pub(super) fn db_batch_cancel_confirmed(
    entries: [CancelReleaseEntry; 64],
    count: u8,
    account_cache: &crate::entry::rest::AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
) {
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

pub(super) fn db_release_reservation(
    user_id: i64,
    symbol: [u8; 16],
    margin_atoms: i64,
    account_cache: &crate::entry::rest::AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
) {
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

pub(super) fn db_batch_delete_order(
    ids: [i64; 64],
    count: u8,
    persist_pub: &impl PersistSink,
) {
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
