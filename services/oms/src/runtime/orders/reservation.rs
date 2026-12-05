use super::*;

pub(crate) fn release_rejected_reservation(
    order_id: u64,
    meta: &lightning_transport::OrderMeta,
    risk_engine: &lightning_domain::risk::RiskEngine,
    persist: &impl PersistSink,
) {
    // A liquidation order reserved nothing, whatever its meta says.
    if meta.initial_margin_atoms > 0 && meta.liq_price_ticks == 0 {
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
    } else if unpack_str16(&meta.order_type).is_some_and(|t| t.starts_with("trigger-")) {
        // Invariant: an open orders row is an order the engine holds. A
        // fired trigger's row was written TRADING before the publish, so
        // its refusal closes the row; otherwise every boot reserves its
        // margin again.
        publish_frame(
            persist,
            &PersistFrame::order_fill_update(OrderFillUpdatePayload {
                id: order_id as i64,
                filled: 0.0,
                status: DbOrderStatus::Rejected.as_u8(),
                _pad: [0; 7],
            }),
        );
    }
}

/// A liquidation-ring order (a liquidation or a fired trigger) that never
/// reached the engine: undone as if the engine had rejected it.
pub(crate) fn refuse_unpublished_order(
    order_id: u64,
    pending_meta: &DashMap<u64, lightning_transport::OrderMeta>,
    order_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
    risk_engine: &lightning_domain::risk::RiskEngine,
    persist: &impl PersistSink,
) {
    if let Some((_, meta)) = pending_meta.remove(&order_id) {
        release_rejected_reservation(order_id, &meta, risk_engine, persist);
    }
    remove_runtime_order(order_meta_cache, order_id, order_id);
}
