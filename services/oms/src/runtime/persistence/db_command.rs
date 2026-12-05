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

/// One cancel + release pair. Spin thread resolves the asset + amount
/// from the in-memory OrderRuntimeMeta at CANCELED-event time so the DB
/// worker doesn't need a PG SELECT to know what to release. Kept POD/Copy
/// for rtrb.
#[derive(Clone, Copy)]
pub(crate) struct CancelReleaseEntry {
    pub(crate) id: i64,
    pub(crate) filled: f64,
    pub(crate) user_id: i64,
    /// Resolved release asset ("BTC", "USDT", ...) as null-padded bytes.
    pub(crate) asset: [u8; 16],
    /// Amount to release back from `frozen` into `balance` for that asset.
    pub(crate) release_amount: f64,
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
    /// Engine-confirmed cancels (batched). PR5b: spin thread now passes
    /// pre-computed (user_id, asset, release_amount) per cancel — DB
    /// worker mutates account_cache and publishes the terminal status +
    /// AccountSet. No more PG SELECT or UPDATE.
    BatchCancelConfirmed {
        entries: [CancelReleaseEntry; 64],
        count: u8,
    },
    /// Release a pre-engine reservation for an order that never became active.
    ReleaseReservation {
        user_id: i64,
        symbol: [u8; 16],
        margin_atoms: i64,
    },
    /// Batched settlement for N fills emitted in the same engine burst.
    /// One txn: multi-row INSERT trades + UPDATE orders FROM (VALUES) +
    /// grouped UPDATE accounts. ~5× faster locally at N=5; ~10× at N=20
    /// (examples/bench_settle_trade).
    BatchSettleTrade {
        entries: [SettleTradeEntry; 64],
        count: u8,
        wallet: TradeWallet,
    },
    /// Batched DeleteOrder — collapses N FILLED/REJECTED events from one
    /// engine burst into a single `DELETE … WHERE id = ANY($1)`. ~9×
    /// faster locally (examples/bench_delete_order). Works equally for
    /// count=1. Fixed-array + count to keep DbCmd `Copy`.
    BatchDeleteOrder { ids: [i64; 64], count: u8 },
}

#[derive(Clone, Copy)]
pub(crate) enum TradeWallet {
    Disabled,
    BothKnownSides,
    MakerOnly,
}

pub(crate) fn apply_oms_wallet_fill(
    account_cache: &AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist: &impl PersistSink,
    vwap_cache: &crate::entry::rest::VwapCache,
    user_id: i64,
    symbol: &str,
    side: u8,
    price: f64,
    qty: f64,
) {
    let Some((base, quote)) = symbol.split_once('_') else { return };
    let cost = price * qty;
    let (Ok(cost_atoms), Ok(qty_atoms)) = (
        AmountAtoms::from_f64_round(cost).map(|amount| amount.atoms()),
        AmountAtoms::from_f64_round(qty).map(|amount| amount.atoms()),
    ) else { return };
    let deltas = if side == 0 {
        let mut vwap = vwap_cache.entry((user_id, base.to_owned())).or_default();
        vwap.weighted_sum += cost;
        vwap.qty_sum += qty;
        [(quote, -cost_atoms, cost_atoms), (base, qty_atoms, 0)]
    } else {
        [(base, -qty_atoms, qty_atoms), (quote, cost_atoms, 0)]
    };
    let mut account = account_cache.entry(user_id).or_default();
    let balances = deltas.map(|(asset, balance_delta, release)| {
        let funds = account.entry(asset.to_owned()).or_default();
        funds.apply_atoms_delta(balance_delta, release);
        (asset, *funds)
    });
    drop(account);

    for (asset, funds) in balances {
        if let Ok(payload) = account_set_payload(user_id, asset, funds.balance(), funds.frozen()) {
            publish_frame(persist, &PersistFrame::account_set(payload));
        }
        if let Some(tx) = user_tx.get(user_id) {
            let _ = tx.try_send((lightning_transport::wire::ws_sbe::encode_balance_update(
                asset, funds.balance(), funds.balance() - funds.frozen(), funds.frozen(),
            ), 0));
        }
    }
}

pub(crate) fn process_db_cmd(
    cmd: DbCmd,
    account_cache: &crate::entry::rest::AccountCache,
    user_tx: &crate::entry::rest::UserTxRegistry,
    persist_pub: &impl PersistSink,
    vwap_cache: &crate::entry::rest::VwapCache,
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
            db_batch_upsert_order(entries, count, account_cache, user_tx, persist_pub, risk_engine)
        }

        DbCmd::UpdateStatus { id, status, filled } => {
            db_update_status(id, status, filled, persist_pub)
        }

        DbCmd::BatchCancelConfirmed { entries, count } => {
            db_batch_cancel_confirmed(entries, count, account_cache, user_tx, persist_pub)
        }

        DbCmd::ReleaseReservation {
            user_id,
            symbol,
            margin_atoms,
        } => {
            db_release_reservation(
                user_id,
                symbol,
                margin_atoms,
                account_cache,
                user_tx,
                persist_pub,
            )
        }

        DbCmd::BatchDeleteOrder { ids, count } => {
            db_batch_delete_order(ids, count, persist_pub)
        }

        DbCmd::BatchSettleTrade { entries, count, wallet } => {
            db_batch_settle_trade(
                entries,
                count,
                wallet,
                account_cache,
                user_tx,
                persist_pub,
                vwap_cache,
                risk_engine,
                exchange_config_pdc,
                runtime_meta_cache,
                None,
            )
        }
    }
}
