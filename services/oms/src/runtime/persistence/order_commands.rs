use super::*;

pub(super) fn db_upsert_order(
    id: i64,
    user_id: i64,
    symbol: [u8; 16],
    side: Side,
    order_type: [u8; 16],
    price: f64,
    qty: f64,
    filled: f64,
    status: u8,
    freeze_price: f64,
    client_order_id: [u8; 32],
    persist_pub: &impl PersistSink,
) {
    // The first engine event of an order that did not rest first (a taker
    // filled on arrival, a GTC order partially filled on arrival, an IOC
    // cancelled): no ACCEPTED came before it, so this is the order's insert
    // frame. Publish the whole row in its current status; pg-writer inserts
    // it (already terminal if it closed) or only moves an existing row
    // forward, and redis-writer keeps it only while it is open.
    publish_frame(
        persist_pub,
        &PersistFrame::order_upsert(OrderUpsertPayload {
            id,
            user_id,
            symbol,
            side: lightning_transport::side_to_wire(side),
            status,
            _pad: [0; 6],
            order_type,
            price,
            qty,
            filled,
            freeze_price,
            client_order_id,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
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
                side: lightning_transport::side_to_wire(e.side),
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

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::persist_event::unpack_str;

    /// The first engine event of an order that filled (or partially filled)
    /// on arrival has no ACCEPTED before it, so no insert frame either: it
    /// must publish the whole row, already in its status, or the order never
    /// gets a row and its trades point at nothing.
    #[test]
    fn first_event_publishes_the_whole_row_in_its_status() {
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(4));
        db_upsert_order(
            42,
            77,
            pack_str("BTC_USDT"),
            Side::Sell,
            pack_str("limit"),
            50_000.0,
            0.2,
            0.2,
            DbOrderStatus::Completed.as_u8(),
            50_000.0,
            pack_str("c-1"),
            &persist,
        );
        let frame = persist.pop().expect("one frame");
        assert!(persist.pop().is_none());
        let row = frame.as_order_upsert().expect("an insert frame, not a fill update");
        let (id, user_id, side, status, qty, filled) =
            (row.id, row.user_id, row.side, row.status, row.qty, row.filled);
        // Persist-frame side wire code: sell = 1.
        assert_eq!((id, user_id, side, status), (42, 77, 1, DbOrderStatus::Completed.as_u8()));
        assert_eq!((qty, filled), (0.2, 0.2));
        assert_eq!(unpack_str(&row.symbol), "BTC_USDT");
        assert_eq!(unpack_str(&row.client_order_id), "c-1");

        // Buy = 0: the byte old writers (huginn / muninn) decode.
        db_upsert_order(
            43,
            77,
            pack_str("BTC_USDT"),
            Side::Buy,
            pack_str("limit"),
            50_000.0,
            0.2,
            0.0,
            DbOrderStatus::Completed.as_u8(),
            0.0,
            pack_str("c-2"),
            &persist,
        );
        let frame = persist.pop().expect("one frame");
        let side = frame.as_order_upsert().expect("an insert frame").side;
        assert_eq!(side, 0, "buy = 0");
    }
}
