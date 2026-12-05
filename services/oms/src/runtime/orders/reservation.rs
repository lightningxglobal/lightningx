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
    }
}
