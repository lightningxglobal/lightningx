use super::*;

// ── DB status byte constants ──────────────────────────────────────────────────
pub(crate) mod db_cmd {
    use lightning_storage::order_state::DbOrderStatus;

    pub fn status_str(status: u8) -> &'static str {
        match status {
            0 => DbOrderStatus::Pending.as_str(),
            1 => DbOrderStatus::Trading.as_str(),
            2 => DbOrderStatus::Completed.as_str(),
            3 => DbOrderStatus::Canceled.as_str(),
            _ => DbOrderStatus::Rejected.as_str(),
        }
    }

    pub fn str_bytes<const N: usize>(s: &str) -> [u8; N] {
        let mut buf = [0u8; N];
        let b = s.as_bytes();
        let n = b.len().min(N);
        buf[..n].copy_from_slice(&b[..n]);
        buf
    }
}

// ── DbCmd: fixed-size Copy type for rtrb spin thread → DB worker ─────────────
/// No heap allocation; zero Arc clones on the hot path.

/// One fill carried in a batched settlement cmd. POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct SettleTradeEntry {
    pub(crate) sequence: u64,
    pub(crate) taker_id: i64,
    pub(crate) maker_id: i64,
    pub(crate) taker_uid: i64, // 0 → DB worker resolves via SELECT
    pub(crate) maker_uid: i64,
    pub(crate) price: f64,
    pub(crate) qty: f64,
    pub(crate) side: u8, // 0=buy taker, 1=sell taker
    pub(crate) symbol: [u8; 16],
}

/// One engine-confirmed cancel: the order and its cumulative fill at
/// CANCELED-event time, resolved from the in-memory OrderRuntimeMeta.
/// Kept POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct CancelReleaseEntry {
    pub(crate) id: i64,
    pub(crate) filled: f64,
}

/// One row in a batched `INSERT INTO orders` cmd. Kept POD/Copy for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct OrderInsertEntry {
    pub(crate) id: i64,
    pub(crate) user_id: i64,
    pub(crate) symbol: [u8; 16],
    pub(crate) side: u8, // 0=buy 1=sell
    pub(crate) order_type: [u8; 16],
    pub(crate) price: f64,
    pub(crate) qty: f64,
    pub(crate) filled: f64,
    pub(crate) status: u8, // DbOrderStatus as u8
    pub(crate) freeze_price: f64,
    pub(crate) do_freeze: bool,
    pub(crate) client_order_id: [u8; 32], // null-padded, max 31 chars
}

#[derive(Clone, Copy)]
pub(crate) enum DbCmd {
    /// INSERT INTO orders … ON CONFLICT DO UPDATE.
    /// do_freeze=true → also call freeze_for_buy/sell after INSERT (GTC ACCEPTED path).
    UpsertOrder {
        id: i64,
        user_id: i64,
        symbol: [u8; 16],
        side: u8, // 0=buy 1=sell
        order_type: [u8; 16],
        price: f64,
        qty: f64,
        filled: f64,
        status: u8, // DbOrderStatus as u8
        freeze_price: f64,
        do_freeze: bool,
        client_order_id: [u8; 32], // null-padded, max 31 chars
    },
    /// Engine-confirmed ACCEPTEDs (batched). Single multi-row INSERT +
    /// grouped UPDATE accounts per (user_id, asset). ~11× faster locally
    /// than per-id sequential INSERT + freeze (examples/bench_upsert_order).
    BatchUpsertOrder {
        entries: [OrderInsertEntry; 64],
        count: u8,
    },
    /// UPDATE orders SET status, filled WHERE id  (REST / subsequent update path).
    UpdateStatus { id: i64, status: u8, filled: f64 },
    /// Engine-confirmed cancels (batched): publishes the terminal status.
    /// No PG SELECT or UPDATE.
    BatchCancelConfirmed {
        entries: [CancelReleaseEntry; 64],
        count: u8,
    },
    /// Batched settlement for N fills emitted in the same engine burst.
    /// One txn: multi-row INSERT trades + UPDATE orders FROM (VALUES) +
    /// grouped UPDATE accounts. ~5× faster locally at N=5; ~10× at N=20
    /// (examples/bench_settle_trade).
    BatchSettleTrade {
        entries: [SettleTradeEntry; 64],
        count: u8,
    },
    /// Batched DeleteOrder — collapses N FILLED/REJECTED events from one
    /// engine burst into a single `DELETE … WHERE id = ANY($1)`. ~9×
    /// faster locally (examples/bench_delete_order). Works equally for
    /// count=1. Fixed-array + count to keep DbCmd `Copy`.
    BatchDeleteOrder { ids: [i64; 64], count: u8 },
}

pub(crate) fn process_db_cmd(
    cmd: DbCmd,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    risk_engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_pdc: &std::sync::Arc<crate::exchange_config::ExchangeConfig>,
    runtime_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
) {
    match cmd {
        DbCmd::UpsertOrder {
            id,
            user_id: _user_id,
            symbol,
            side,
            order_type,
            price,
            qty,
            filled,
            status,
            freeze_price,
            do_freeze: _do_freeze,
            client_order_id,
        } => {
            db_upsert_order(
                id,
                symbol,
                side,
                order_type,
                price,
                qty,
                filled,
                status,
                freeze_price,
                client_order_id,
                persist_pub,
            )
        }

        DbCmd::BatchUpsertOrder { entries, count } => {
            db_batch_upsert_order(entries, count, persist_pub, risk_engine)
        }

        DbCmd::UpdateStatus { id, status, filled } => {
            db_update_status(id, status, filled, persist_pub)
        }

        DbCmd::BatchCancelConfirmed { entries, count } => {
            db_batch_cancel_confirmed(entries, count, persist_pub)
        }

        DbCmd::BatchDeleteOrder { ids, count } => {
            db_batch_delete_order(ids, count, persist_pub)
        }

        DbCmd::BatchSettleTrade { entries, count } => {
            db_batch_settle_trade(
                entries,
                count,
                user_tx,
                persist_pub,
                risk_engine,
                exchange_config_pdc,
                runtime_meta_cache,
                None,
            )
        }
    }
}
