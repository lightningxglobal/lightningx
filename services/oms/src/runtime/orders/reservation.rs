use super::*;

/// Undoes an order refused after its id was allocated (by the engine, or by
/// the OMS before the engine saw it): releases its reservation and closes
/// its row with `reason` (D7: every order that got an id has a row; one
/// already published as `pending` moves on to the terminal status).
pub(crate) fn release_rejected_reservation(
    order_id: u64,
    meta: &lightning_transport::OrderMeta,
    risk_engine: &lightning_domain::risk::RiskEngine,
    persist: &impl PersistSink,
    reason: OrderReason,
) {
    // A liquidation order reserved nothing, whatever its meta says.
    if meta.initial_margin_atoms > 0 && meta.liq_price_ticks == 0 {
        risk_engine.release_order_margin(meta.user_id, meta.initial_margin_atoms);
    }
    if meta.terms.flags.reduce_only() {
        risk_engine.release_close(meta.user_id, order_id, None);
    }
    if meta.liq_price_ticks != 0 {
        if let Some(delta) = risk_engine.finish_insured_ioc(meta.user_id, order_id) {
            publish_frame(persist, &PersistFrame::insurance_settlement(order_id, delta));
        }
        risk_engine.rearm_liquidation(meta.user_id);
    }
    publish_frame(
        persist,
        &order_upsert_frame(order_id, meta, reason.status(), Some(reason), 0.0),
    );
}

/// A liquidation-ring order (a liquidation or a fired trigger) that never
/// reached the engine: undone as if the engine had rejected it.
pub(crate) fn refuse_unpublished_order(
    order_id: u64,
    pending_meta: &crate::runtime::OrderIndex<lightning_transport::OrderMeta>,
    order_meta_cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    risk_engine: &lightning_domain::risk::RiskEngine,
    persist: &impl PersistSink,
    reason: OrderReason,
) {
    if let Some((_, meta)) = pending_meta.remove(&order_id) {
        release_rejected_reservation(order_id, &meta, risk_engine, persist, reason);
    }
    remove_runtime_order(order_meta_cache, order_id, order_id);
}
