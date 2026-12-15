use super::*;

pub(super) fn db_batch_upsert_order(
    entries: [OrderInsertEntry; 64],
    count: u8,
    persist_pub: &impl PersistSink,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
) {
    // PR5c: no more PG. Publish the trading account each new order
    // reserved margin in, then each order's row so pg-writer +
    // redis-writer mirror the new rows.
    let count = count as usize;
    if count == 0 {
        return;
    }
    let entries = &entries[..count];

    // One trading-account snapshot per user.
    let mut accounts_to_emit: HashMap<i64, ()> = HashMap::new();
    for e in entries {
        if !e.do_freeze {
            continue;
        }
        accounts_to_emit.insert(e.user_id, ());
    }
    for (uid, _) in accounts_to_emit {
        if let Some(frame) = crate::risk::risk_persist::risk_account_frame(risk_engine, uid) {
            publish_frame(persist_pub, &frame);
        }
    }

    for e in entries {
        publish_frame(persist_pub, &e.frame);
    }
}

pub(super) fn db_batch_cancel_confirmed(
    entries: [CancelReleaseEntry; 64],
    count: u8,
    persist_pub: &impl PersistSink,
) {
    // The return thread already released each order's margin in the
    // trading account; here we only publish the terminal status for
    // pg-writer and redis-writer to apply.
    for entry in &entries[..count as usize] {
        publish_frame(
            persist_pub,
            &order_fill_frame(
                entry.id as u64,
                entry.user_id,
                entry.filled,
                OrderStatus::Canceled,
                Some(entry.reason),
            ),
        );
    }
}
