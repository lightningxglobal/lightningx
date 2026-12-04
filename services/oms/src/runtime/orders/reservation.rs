use super::*;

pub(crate) fn try_freeze_cache(cache: &AccountCache, user_id: i64, asset: &str, amount: f64) -> bool {
    if amount <= 0.0 {
        return true;
    }
    let Some(mut entry) = cache.get_mut(&user_id) else {
        return false;
    };
    let Some(kv) = entry.get_mut(asset) else {
        return false;
    };
    let Ok(amount_atoms) = AmountAtoms::from_f64_round(amount) else {
        return false;
    };
    kv.try_freeze_atoms(amount_atoms.atoms())
}

pub(crate) fn release_cache_frozen(cache: &AccountCache, user_id: i64, asset: &str, amount: f64) {
    if amount <= 0.0 {
        return;
    }
    if let Some(mut entry) = cache.get_mut(&user_id) {
        if let Some(kv) = entry.get_mut(asset) {
            if let Ok(amount_atoms) = AmountAtoms::from_f64_round(amount) {
                kv.release_atoms(amount_atoms.atoms());
            }
        }
    }
}

pub(crate) fn release_rejected_reservation(
    order_id: u64,
    meta: &lightning_transport::OrderMeta,
    account_cache: &AccountCache,
    risk_engine: &lightning_domain::risk::RiskEngine,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist: &impl PersistSink,
) {
    let symbol = unpack_str16(&meta.symbol).unwrap_or("BTC_USDT");
    let (base, quote) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
    let (asset, amount_atoms) = if meta.initial_margin_atoms > 0 {
        risk_engine.release_order_margin(meta.user_id, meta.initial_margin_atoms);
        (quote, meta.initial_margin_atoms)
    } else {
        let (asset, amount) = if meta.side == 0 {
            (quote, meta.freeze_price * meta.qty)
        } else {
            (base, meta.qty)
        };
        let Ok(amount) = AmountAtoms::from_f64_round(amount) else {
            return;
        };
        (asset, amount.atoms())
    };
    if meta.liq_price_ticks != 0 {
        risk_engine.set_account_status_if(
            meta.user_id,
            lightning_domain::risk::RiskStatus::Liquidating,
            lightning_domain::risk::RiskStatus::LiquidationPending,
        );
    }

    if meta.provisional_persisted {
        publish_frame(
            persist,
            &PersistFrame::order_delete(OrderDeletePayload { id: order_id as i64 }),
        );
    }
    let snapshot = account_cache.get_mut(&meta.user_id).and_then(|mut assets| {
        let balance = assets.get_mut(asset)?;
        balance.release_atoms(amount_atoms.min(balance.frozen_atoms));
        if meta.provisional_persisted {
            publish_frame(
                persist,
                &PersistFrame::account_set(AccountSetPayload {
                    user_id: meta.user_id,
                    asset: pack_str(asset),
                    balance: balance.balance(),
                    frozen: balance.frozen(),
                    balance_atoms: balance.balance_atoms,
                    frozen_atoms: balance.frozen_atoms,
                }),
            );
        }
        Some(*balance)
    });
    if let (Some(balance), Some(tx)) = (snapshot, user_tx.get(meta.user_id)) {
        let frame = lightning_transport::wire::ws_sbe::encode_balance_update(
            asset,
            balance.balance(),
            balance.available(),
            balance.frozen(),
        );
        let _ = tx.try_send((frame, 0));
    }
}

pub(crate) fn release_and_publish_frozen(
    cache: &AccountCache,
    persist: &impl PersistSink,
    user_id: i64,
    asset: &str,
    amount_atoms: i64,
) {
    if amount_atoms <= 0 {
        return;
    }
    if let Some(mut assets) = cache.get_mut(&user_id) {
        if let Some(balance) = assets.get_mut(asset) {
            balance.release_atoms(amount_atoms.min(balance.frozen_atoms));
            publish_frame(persist, &PersistFrame::account_set(AccountSetPayload {
                user_id,
                asset: pack_str(asset),
                balance: balance.balance(),
                frozen: balance.frozen(),
                balance_atoms: balance.balance_atoms,
                frozen_atoms: balance.frozen_atoms,
            }));
        }
    }
}
