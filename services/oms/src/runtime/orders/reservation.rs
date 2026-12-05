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
    risk_engine: &lightning_domain::risk::RiskEngine,
    persist: &impl PersistSink,
) {
    if meta.initial_margin_atoms > 0 {
        risk_engine.release_order_margin(meta.user_id, meta.initial_margin_atoms);
    }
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
}
