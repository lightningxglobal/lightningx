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
    persist_pub: &impl PersistSink,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
) {
    // PR5c: no more PG. Publish the trading account each new order
    // reserved margin in, then OrderUpsert so pg-writer +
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
    persist_pub: &impl PersistSink,
) {
    // The return thread already released each order's margin in the
    // trading account; here we only publish the terminal status for
    // pg-writer and redis-writer to apply.
    let count = count as usize;
    if count == 0 {
        return;
    }
    let entries = &entries[..count];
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
