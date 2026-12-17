use super::*;

// ── DbCmd: fixed-size Copy type for rtrb spin thread → DB worker ─────────────
/// No heap allocation; zero Arc clones on the hot path.

/// One fill carried in a batched settlement cmd. POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct SettleTradeEntry {
    pub(crate) sequence: u64,
    pub(crate) taker_id: i64,
    pub(crate) maker_id: i64,
    pub(crate) taker_uid: i64, // 0 → unknown on this thread (maker settles anyway)
    pub(crate) maker_uid: i64,
    pub(crate) price: f64,
    pub(crate) qty: f64,
    pub(crate) side: Side, // taker side
    pub(crate) symbol: [u8; 16],
}

/// One engine-confirmed cancel: the order, its cumulative fill at
/// CANCELED-event time and why it was canceled, resolved from the in-memory
/// OrderRuntimeMeta. Kept POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct CancelReleaseEntry {
    pub(crate) id: i64,
    /// 0 = not known.
    pub(crate) user_id: i64,
    pub(crate) filled: f64,
    pub(crate) reason: OrderReason,
}

/// The cancel entry of `order_id`: its fill so far and the reason the OMS
/// recorded when it sent the cancel itself (else the user's).
pub(crate) fn cancel_release_entry(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    order_id: u64,
) -> CancelReleaseEntry {
    let meta = runtime_meta(cache, order_id);
    CancelReleaseEntry {
        id: order_id as i64,
        user_id: meta.map_or(0, |m| m.user_id),
        filled: meta.map_or(0.0, |m| m.filled),
        reason: meta
            .and_then(|m| m.cancel_reason)
            .unwrap_or(OrderReason::UserCanceled),
    }
}

/// One engine-accepted order: its row frame, and whether its user's trading
/// account goes out with it. Kept POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct OrderInsertEntry {
    pub(crate) id: i64,
    pub(crate) user_id: i64,
    pub(crate) do_freeze: bool,
    pub(crate) frame: PersistFrame,
}

/// One engine rejection of an order without placement metadata here.
#[derive(Clone, Copy)]
pub(crate) struct RejectEntry {
    pub(crate) id: i64,
    /// 0 = not known.
    pub(crate) user_id: i64,
    pub(crate) reason: OrderReason,
}

#[derive(Clone, Copy)]
pub(crate) enum DbCmd {
    /// Engine-confirmed ACCEPTEDs (batched). Publishes each order's row
    /// and the users' trading accounts; no PG, no wallet.
    BatchUpsertOrder {
        entries: [OrderInsertEntry; 64],
        count: u8,
    },
    /// Fill / status change of an order whose row was published.
    UpdateStatus {
        id: i64,
        /// 0 = not known.
        user_id: i64,
        filled: f64,
        status: OrderStatus,
        reason: Option<OrderReason>,
    },
    /// Engine-confirmed cancels (batched): publishes the terminal status.
    /// No PG SELECT or UPDATE.
    BatchCancelConfirmed {
        entries: [CancelReleaseEntry; 64],
        count: u8,
    },
    /// Batched settlement for N fills emitted in the same engine burst:
    /// maker margin and positions in the trading accounts, plus the
    /// maker's FillInsert and one TradeInsertV2 per fill for pg-writer. No
    /// PG, no wallet.
    BatchSettleTrade {
        entries: [SettleTradeEntry; 64],
        count: u8,
    },
    /// Engine rejections (batched): publishes each order's terminal status
    /// and reason. Rows are never deleted.
    BatchRejectOrder {
        entries: [RejectEntry; 64],
        count: u8,
    },
}

pub(crate) fn process_db_cmd(
    cmd: DbCmd,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pdc: &std::sync::Arc<crate::exchange_config::ExchangeConfig>,
    runtime_meta_cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
) {
    match cmd {
        DbCmd::BatchUpsertOrder { entries, count } => {
            db_batch_upsert_order(entries, count, persist_pub, risk_engine)
        }

        DbCmd::UpdateStatus {
            id,
            user_id,
            filled,
            status,
            reason,
        } => publish_frame(
            persist_pub,
            &order_fill_frame(id as u64, user_id, filled, status, reason),
        ),

        DbCmd::BatchCancelConfirmed { entries, count } => {
            db_batch_cancel_confirmed(entries, count, persist_pub)
        }

        DbCmd::BatchRejectOrder { entries, count } => {
            for e in &entries[..usize::from(count)] {
                publish_frame(
                    persist_pub,
                    &order_fill_frame(
                        e.id as u64,
                        e.user_id,
                        0.0,
                        e.reason.status(),
                        Some(e.reason),
                    ),
                );
            }
        }

        DbCmd::BatchSettleTrade { entries, count } => db_batch_settle_trade(
            entries,
            count,
            user_tx,
            persist_pub,
            risk_engine,
            exchange_config_pdc,
            runtime_meta_cache,
            None,
        ),
    }
}
