//! Bridge from the in-memory margin engine to the persist stream — S1.3.
//!
//! After any state-changing risk event (fill, liquidation settlement) the
//! desk calls [`margin_state_frames`] and publishes the returned frames.
//! Frames carry ABSOLUTE state (not deltas), so consumers stay idempotent
//! under journal replay and at-least-once delivery; "position absent" maps
//! to PositionDelete because schema 022 defines flat as "no row". The
//! insurance fund is the exception: it is published as deltas (see
//! [`fund_frame_for_publish`]).
//!
//! Units: the engine, the frames and the schema all speak ATOMS
//! (1e-8 USDT) since S2 — this module copies values through verbatim,
//! no conversion exists anywhere on this path.

use lightning_domain::risk::{AccountSnapshot, RiskEngine};
use lightning_transport::wire::persist_event::{
    InsuranceFundSetPayload, PersistFrame, PositionDeletePayload, PositionUpsertPayload,
    RiskAccountSetPayload,
};
use std::sync::atomic::Ordering;

/// Snapshot the margin state touched by an event on (user, symbol) into
/// persist frames, in apply-safe order:
///   1. position upsert/delete for that symbol,
///   2. the user's account row,
///   3. the insurance fund marker: the persist thread replaces it with
///      the fund's change since its last one ([`fund_frame_for_publish`]),
///      or drops it when there is none.
///
/// Read-only and O(1): two DashMap point reads + one atomic load.
pub fn margin_state_frames(
    engine: &RiskEngine,
    user_id: i64,
    symbol: &[u8; 16],
) -> Vec<PersistFrame> {
    let key = engine.legacy_key(user_id, lightning_transport::wire::instruments::id_of(symbol));
    margin_state_frames_for(engine, key)
}

pub fn margin_state_frames_for(
    engine: &RiskEngine,
    key: lightning_domain::risk::PositionKey,
) -> Vec<PersistFrame> {
    let user_id = key.0;
    let mut frames = Vec::with_capacity(3);
    frames.push(position_frame(engine, key));
    frames.extend(risk_account_frame(engine, user_id));

    frames.push(PersistFrame::insurance_fund_set(InsuranceFundSetPayload {
        balance_atoms: engine.insurance_fund(),
    }));

    frames
}

fn position_frame(engine: &RiskEngine, key: lightning_domain::risk::PositionKey) -> PersistFrame {
    let (user_id, instrument_id, mode) = key;
    match engine.positions.get(&key) {
        Some(pos) => {
            PersistFrame::position_upsert(PositionUpsertPayload {
                margin_mode: mode as u8,
                user_id,
                instrument_id,
                side: pos.side.to_u8(),
                leverage: pos.leverage,
                trading_account_no: 0,
                qty_lots: pos.qty_lots,
                entry_price_ticks: pos.entry_price_ticks,
                used_margin_atoms: pos.initial_margin,
                cost_atoms: pos.cost_atoms,
                maintenance_atoms: pos.maintenance_margin,
                bankruptcy_price_ticks: pos.bankruptcy_price_ticks,
                remainder_order_id: pos.liquidation_remainder.map_or(0, |r| r.order_id),
                remainder_qty_lots: pos.liquidation_remainder.map_or(0, |r| r.qty_lots),
            })
        }
        None => {
            // Flat after a full close (or the event never opened anything):
            // an idempotent DELETE — removing an absent row is a no-op.
            PersistFrame::position_delete(PositionDeletePayload {
                margin_mode: mode as u8,
                user_id,
                instrument_id,
                trading_account_no: 0,
            })
        }
    }
}

/// The ledger already owns this settlement. Refresh the live reader without
/// minting a version, posting a fund delta or sending a second write to PG.
/// Retry only the missing part, reading current values under the user's lock.
pub(crate) async fn refresh_liquidator(
    engine: &RiskEngine,
    queue: &crossbeam_queue::ArrayQueue<PersistFrame>,
    lock: &std::sync::Mutex<()>,
    user_id: i64,
    mut symbol: Option<(&[u8; 16], lightning_model::MarginKind)>,
) {
    loop {
        {
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((sym, mode)) = symbol {
                if queue.push(position_frame(engine, (user_id, lightning_transport::wire::instruments::id_of(sym), mode)).for_liquidator()).is_ok() {
                    symbol = None;
                }
            }
            if symbol.is_none() {
                let Some(acct) = engine.accounts.get(&user_id) else { return };
                let payload = risk_account_payload(AccountSnapshot {
                    user_id,
                    equity: acct.equity,
                    used_margin: acct.used_margin,
                    order_margin: acct.order_margin.load(Ordering::SeqCst),
                    cash: acct.cash(),
                    version: acct.version.load(Ordering::SeqCst),
                    status: acct.status,
                });
                if queue.push(PersistFrame::risk_account_set(payload).for_liquidator()).is_ok() {
                    return;
                }
            }
        }
        tokio::task::yield_now().await;
    }
}

/// Persist thread, the one consumer of the persist queue, before it
/// sequences a frame. An insurance-fund frame becomes the delta the engine
/// accumulated since the last one, or None when nothing changed; every
/// other frame passes through.
///
/// In the OMS runtime `insurance_fund_atoms` holds only the changes not
/// yet published (hydrate starts it at 0; the balance lives in
/// PostgreSQL). Fee, liquidation-spread and deficit changes `fetch_add`
/// into it on any thread; this single `swap(0)` takes each of them exactly
/// once, and pg-writer adds the deltas, so their order no longer matters.
/// Publishing the absolute value instead let several threads' frames
/// reach the queue in the opposite order to their reads, and pg-writer
/// kept the older, smaller fund.
pub(crate) fn fund_frame_for_publish(
    engine: &RiskEngine,
    frame: PersistFrame,
) -> Option<PersistFrame> {
    if frame.as_insurance_fund_set().is_some() {
        let delta = engine.insurance_fund_atoms.swap(0, Ordering::AcqRel);
        if delta == 0 {
            return None;
        }
        Some(PersistFrame::insurance_fund_delta(delta))
    } else {
        Some(frame)
    }
}

/// Snapshot an account after a wallet event without touching its positions.
/// Each call stamps the next account version (see `account_snapshot`).
pub fn risk_account_frame(engine: &RiskEngine, user_id: i64) -> Option<PersistFrame> {
    engine
        .account_snapshot(user_id)
        .map(|s| PersistFrame::risk_account_set(risk_account_payload(s)))
}

pub(crate) fn risk_account_payload(s: AccountSnapshot) -> RiskAccountSetPayload {
    RiskAccountSetPayload {
        user_id: s.user_id,
        equity_atoms: s.equity,
        used_margin_atoms: s.used_margin,
        order_margin_atoms: s.order_margin,
        status: s.status.to_u8(),
        _pad: 0,
        trading_account_no: 0,
        _pad2: [0; 4],
        cash_atoms: s.cash,
        version: s.version,
    }
}

/// Boot, after hydrate and before the Pending transfers are re-delivered:
/// the order margin of every hydrated account `owner` (shard, shard count;
/// the rule the Pending-transfer re-delivery uses) owns becomes the margin
/// its restored open orders hold (`order_margins`, per user; none = 0).
/// The hydrated value comes from `risk_accounts` and can include orders the
/// engine closed in PostgreSQL without an event. A changed account is
/// snapshotted with the next version, so pg-writer applies the corrected
/// row. Accounts of other owners (several desks each hydrate every
/// account) keep what was hydrated: their owner persists them, and a
/// snapshot from here would carry this process's stale copy.
///
/// The restored margins use each symbol's current `default_leverage`, as
/// the open orders' fills will; a leverage changed since an order was
/// placed moves its reservation to the new value.
pub(crate) fn rebuild_order_margins(
    engine: &RiskEngine,
    order_margins: &std::collections::HashMap<i64, i64>,
    (shard, shard_count): (u16, u16),
    queue: &crossbeam_queue::ArrayQueue<PersistFrame>,
) {
    let users: Vec<i64> = engine
        .accounts
        .iter()
        .map(|acct| *acct.key())
        .filter(|user_id| user_id % i64::from(shard_count) == i64::from(shard))
        .collect();
    for user_id in users {
        let order_margin = order_margins.get(&user_id).copied().unwrap_or(0);
        if engine.rebuild_order_margin(user_id, order_margin) {
            if let Some(frame) = risk_account_frame(engine, user_id) {
                use crate::runtime::PersistSink;
                crate::runtime::SpinningQueue(queue).enqueue(frame);
            }
        }
    }
}

/// Wait until pg-writer's checkpoint floors stop advancing (two identical
/// reads `interval` apart) before hydrating — S1.4 startup-race guard.
///
/// The scenario: desk dies, restarts quickly; pg-writer is still
/// journal-replaying the dead desk's last frames, so risk_accounts/
/// positions in PG lag the true pre-crash state by up to the replay tail.
/// Hydrating mid-catch-up would resurrect a stale book of positions.
/// "Floors quiet" is a heuristic, not a proof — but the tail is bounded
/// (flush every ~20ms + replay at memory speed), so two quiet reads make
/// staleness vanishingly unlikely; the reconcile sweep (S1.5) is the
/// backstop that would flag a miss.
pub async fn wait_for_writer_quiesce(
    pool: &sqlx::PgPool,
    interval: std::time::Duration,
    timeout: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    let mut prev = lightning_storage::pg::pg_store::load_checkpoints(pool)
        .await
        .ok();
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(interval).await;
        let cur = lightning_storage::pg::pg_store::load_checkpoints(pool)
            .await
            .ok();
        if cur.is_some() && cur == prev {
            return true;
        }
        prev = cur;
    }
    false
}

/// Counters returned by [`hydrate_from_pg`] for the startup log line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HydrateStats {
    pub accounts: usize,
    pub positions: usize,
    pub insurance_fund_atoms: i64,
}

/// Rebuild the margin engine's durable state from PG — S1.4, the inverse
/// of the frame path. Call AFTER the naive balance seed: rows here are
/// authoritative and overwrite it. Volatile values are RECOMPUTED, not
/// loaded: mark price starts at entry (the first mark-price tick corrects
/// it within ~10ms), uPnL starts 0, maintenance/liq/bankruptcy prices are
/// derived from the persisted essentials via the same calc functions
/// on_fill uses — so a hydrated engine is field-equivalent to one that
/// never died, modulo the one mark-price tick.
pub async fn hydrate_from_pg(
    engine: &RiskEngine,
    pool: &sqlx::PgPool,
) -> anyhow::Result<HydrateStats> {
    hydrate_from_pg_for_shard(engine, pool, None).await
}

pub async fn hydrate_from_pg_for_shard(
    engine: &RiskEngine,
    pool: &sqlx::PgPool,
    shard: Option<(u16, u16)>,
) -> anyhow::Result<HydrateStats> {
    hydrate_on(engine, &mut *pool.acquire().await?, shard).await
}

/// Boot hydrate plus the open orders (into `open_orders`, see
/// `preload_open_orders`) and the Pending transfers of the users `owner`
/// (shard, shard count) owns, all read in ONE `REPEATABLE READ` snapshot.
/// pg-writer commits a transfer's account snapshot and the row's Pending →
/// Done in one transaction, so in this snapshot a Pending row is not in
/// the hydrated account and a Done row is. The open orders come from the
/// same snapshot as the accounts whose order margin they rebuild: read
/// earlier, an order row pg-writer lands in between would be missing.
pub(crate) async fn hydrate_with_pending_transfers(
    engine: &RiskEngine,
    pool: &sqlx::PgPool,
    shard: Option<(u16, u16)>,
    owner: (u16, u16),
    open_orders: &dashmap::DashMap<u64, crate::runtime::OrderRuntimeMeta>,
    external_adl: bool,
) -> anyhow::Result<(
    HydrateStats,
    Vec<lightning_storage::pg::transfer_repository::TransferRow>,
)> {
    use lightning_storage::pg::transfer_repository::TransferRepository;
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let stats = hydrate_on(engine, &mut tx, shard).await?;
    crate::runtime::preload_open_orders(&mut tx, shard, open_orders).await?;
    for m in open_orders.iter().filter(|m| m.reduce_only) {
        let symbol = lightning_transport::unpack_str16(&m.symbol).unwrap();
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
        let ordered = rules.quantity_to_lots(m.quantity).map_err(anyhow::Error::msg)?;
        let filled = if m.filled == 0.0 { 0 } else { rules.quantity_to_lots(m.filled).map_err(anyhow::Error::msg)? };
        let lots = ordered - filled;
        anyhow::ensure!(lots > 0, "invalid outstanding close quantity for order {}", m.key());
        engine.restore_close_for((m.user_id, lightning_transport::wire::instruments::id_of(&m.symbol), m.margin_mode), *m.key(), m.side, lots);
    }
    super::adl_reservation::restore_committed(&mut tx, engine, shard, external_adl, open_orders).await?;
    let pending = TransferRepository::pending_for_shard_on(
        &mut *tx,
        u32::from(owner.0),
        u32::from(owner.1),
        0,
    )
    .await?;
    tx.commit().await?;
    Ok((stats, pending))
}

fn restored_remainder(order_id: i64, qty_lots: i64) -> Option<lightning_domain::risk::LiquidationRemainder> {
    (qty_lots > 0).then_some(lightning_domain::risk::LiquidationRemainder {
        order_id: order_id as u64, qty_lots,
    })
}

async fn hydrate_on(
    engine: &RiskEngine,
    conn: &mut sqlx::PgConnection,
    shard: Option<(u16, u16)>,
) -> anyhow::Result<HydrateStats> {
    let owns_user =
        |uid| shard.is_none_or(|(id, count)| uid > 0 && uid % i64::from(count) == i64::from(id));
    use lightning_domain::risk::calc;
    use lightning_domain::risk::engine::restore_account;
    use lightning_domain::risk::{PositionRiskState, PositionSide, RiskStatus};
    use sqlx::Row;
    let mut stats = HydrateStats::default();

    // ── Accounts ────────────────────────────────────────────────────────
    let rows = sqlx::query(
        "SELECT user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status,
                cash_atoms, version
           FROM risk_accounts",
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in rows {
        let user_id: i64 = row.get("user_id");
        if !owns_user(user_id) {
            continue;
        }
        let equity = row.get::<i64, _>("equity_atoms");
        let used = row.get::<i64, _>("used_margin_atoms");
        let order = row.get::<i64, _>("order_margin_atoms");
        let cash = row.get::<Option<i64>, _>("cash_atoms");
        // Restore the version too: a fresh counter would start below the
        // row's, and pg-writer would ignore every snapshot until it caught up.
        let version = row.get::<i64, _>("version") as u64;
        let status_s: String = row.get("status");
        let Some(status) = RiskStatus::from_db_str(&status_s) else {
            anyhow::bail!("risk_accounts user {user_id}: unknown status '{status_s}'");
        };
        // uPnL restarts at 0: equity restarts at cash and the first
        // mark-price update recomputes it from live positions. Legacy rows
        // without cash fall back to the old equity-based formula.
        let acct = restore_account(user_id, equity, used, order, cash, version, status);
        engine.accounts.insert(user_id, acct);
        stats.accounts += 1;
    }

    // ── Positions (+ the indexes on_fill normally maintains) ───────────
    let rows = sqlx::query(
        "SELECT user_id, symbol, margin_mode, side, qty_lots, entry_price_ticks, leverage,
                used_margin_atoms, cost_atoms, remainder_order_id, remainder_qty_lots
           FROM positions_readable",
    )
    .fetch_all(&mut *conn)
    .await?;
    // Account-level maintenance margin is the SUM over the user's
    // positions. on_fill maintains it incrementally; hydrate must
    // aggregate it here or the risk tick's "equity <= maintenance"
    // branch can never fire after a restart (caught by the round-trip
    // test: only the too-late Bankruptcy branch would remain).
    let mut maint_by_user: std::collections::HashMap<i64, i64> = Default::default();
    for row in rows {
        let user_id: i64 = row.get("user_id");
        if !owns_user(user_id) {
            continue;
        }
        let symbol_s: String = row.get("symbol");
        let symbol = lightning_transport::wire::persist_event::pack_str(&symbol_s);
        let side_s: String = row.get("side");
        let side = match side_s.as_str() {
            "long" => PositionSide::Long,
            "short" => PositionSide::Short,
            other => anyhow::bail!("positions user {user_id}: unknown side '{other}'"),
        };
        let qty_lots: i64 = row.get("qty_lots");
        let entry: i64 = row.get("entry_price_ticks");
        let leverage: u8 = row.get::<i16, _>("leverage") as u8;
        let margin_atoms: i64 = row.get("used_margin_atoms");
        let cost_atoms: i64 = row.get("cost_atoms");

        // An open position this build cannot price refuses the boot:
        // skipping it would drop its exposure from margin, liquidation and
        // funding while the account's used margin still counts it.
        let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol_s)
        else {
            anyhow::bail!(
                "positions user {user_id}: symbol {symbol_s:?} is not listed; \
                 list it or close the position before starting the OMS"
            );
        };
        // Recompute derived prices with the SAME calc path as on_fill.
        let notional = calc::calc_notional_atoms(entry, qty_lots, rules.notional_scale);
        let maint = calc::calc_maintenance_margin_atoms(notional, rules.maintenance_rate_bps);
        let liq =
            calc::calc_liquidation_price_ticks(entry, leverage, rules.maintenance_rate_bps, side);
        let bkrpt = calc::calc_bankruptcy_price_ticks(entry, leverage, side);

        let mode = lightning_model::MarginKind::from_code(u8::try_from(row.get::<i16, _>("margin_mode"))?)
            .ok_or_else(|| anyhow::anyhow!("invalid position margin mode"))?;
        let key = (user_id, lightning_transport::wire::instruments::id_of(&symbol), mode);
        engine.positions.insert(
            key,
            PositionRiskState {
                user_id,
                instrument_id: lightning_transport::wire::instruments::id_of(&symbol),
                side,
                qty_lots,
                cost_atoms,
                entry_price_ticks: entry,
                mark_price_ticks: entry, // corrected by the first mark tick
                unrealized_pnl: 0,
                initial_margin: margin_atoms,
                maintenance_margin: maint,
                liquidation_price_ticks: liq,
                bankruptcy_price_ticks: bkrpt,
                liquidation_remainder: restored_remainder(
                    row.get("remainder_order_id"), row.get("remainder_qty_lots"),
                ),
                leverage,
            },
        );
        engine
            .symbol_position_index
            .entry(lightning_transport::wire::instruments::id_of(&symbol))
            .or_default()
            .insert((user_id, key.2));
        engine
            .symbol_oi_lots
            .entry(lightning_transport::wire::instruments::id_of(&symbol))
            .or_insert_with(|| std::sync::atomic::AtomicI64::new(0))
            .fetch_add(qty_lots, Ordering::Relaxed);
        *maint_by_user.entry(user_id).or_insert(0) += maint;
        stats.positions += 1;
    }
    for (user_id, maint) in maint_by_user {
        if let Some(mut acct) = engine.accounts.get_mut(&user_id) {
            acct.maintenance_margin = maint;
        }
    }

    // ── Insurance fund ──────────────────────────────────────────────────
    // Reported only: the engine's fund counts the changes not yet
    // published, which start at 0 (see `fund_frame_for_publish`).
    let fund_atoms: i64 =
        sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id = 1")
            .fetch_one(&mut *conn)
            .await?;
    stats.insurance_fund_atoms = fund_atoms;
    engine.insurance_fund_atoms.store(0, Ordering::Relaxed);

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::risk::{PositionSide, RiskStatus};
    use lightning_transport::wire::persist_event::{PersistKind, pack_str};

    const SYM: [u8; 16] = *b"BTC_USDT\0\0\0\0\0\0\0\0";

    #[test]
    fn restore_only_outstanding_remainders() {
        assert!(restored_remainder(0, 0).is_none());
        let r = restored_remainder(99, 4).unwrap();
        assert_eq!((r.order_id, r.qty_lots), (99, 4));
    }

    fn engine_with_fill() -> std::sync::Arc<RiskEngine> {
        let engine = RiskEngine::new();
        engine.initialize_account(7, 1_000_000); // atoms (0.01 USDT — unit-agnostic test)
        // Real order sequence: reserve order margin, then fill moves it
        // into the position (otherwise equity double-counts the margin —
        // equity = available + used + order + uPnL).
        engine
            .check_and_reserve_margin(7, 10_000)
            .expect("reserve margin");
        // Open a long: 10 lots @ 50_000 ticks, margin 10_000 atoms.
        engine.on_fill(
            7,
            lightning_transport::wire::instruments::ensure(&SYM),
            lightning_model::Side::Buy,
            50_000,
            10,
            10_000,
            1_000_000,
            10,
            50,
            0,
        );
        engine
    }

    #[test]
    fn open_position_emits_upsert_account_and_fund() {
        lightning_transport::wire::instruments::ensure(&SYM);
        let engine = engine_with_fill();
        let frames = margin_state_frames(&engine, 7, &SYM);
        assert_eq!(frames.len(), 3);

        let pos = frames[0].as_position_upsert().expect("position frame");
        let (uid, side, qty, entry, margin) = (
            pos.user_id,
            pos.side,
            pos.qty_lots,
            pos.entry_price_ticks,
            pos.used_margin_atoms,
        );
        assert_eq!(uid, 7);
        assert_eq!(side, PositionSide::Long.to_u8());
        assert_eq!(qty, 10);
        assert_eq!(entry, 50_000);
        // verbatim copy (S2): the engine value IS the wire value.
        assert_eq!(margin, 10_000);
        assert_eq!(lightning_transport::wire::instruments::symbol_of(pos.instrument_id), Some(SYM));

        let acct = frames[1].as_risk_account_set().expect("account frame");
        let (uid, status) = (acct.user_id, acct.status);
        assert_eq!(uid, 7);
        assert_eq!(status, RiskStatus::Normal.to_u8());
        // equity is still the full deposit (no realized pnl on open).
        let eq = acct.equity_atoms;
        assert_eq!(eq, 1_000_000);
        // cash = equity - uPnL (no mark move yet); first snapshot is version 1.
        let (cash, version) = (acct.cash_atoms, acct.version);
        assert_eq!((cash, version), (1_000_000, 1));

        let fund = frames[2].as_insurance_fund_set().expect("fund frame");
        let bal = fund.balance_atoms;
        assert_eq!(bal, 0);
    }

    #[test]
    fn margin_state_frames_carries_maintenance_bankruptcy_and_remainder() {
        let engine = engine_with_fill();
        {
            let mut pos = engine.positions.get_mut(&engine.legacy_key(7, lightning_transport::wire::instruments::ensure(&SYM))).expect("position");
            pos.maintenance_margin = 321;
            pos.bankruptcy_price_ticks = 45_000;
            pos.liquidation_remainder =
                Some(lightning_domain::risk::LiquidationRemainder { order_id: 99, qty_lots: 4 });
        }
        let pos = margin_state_frames(&engine, 7, &SYM)[0].as_position_upsert().expect("position frame");
        let got = (pos.maintenance_atoms, pos.bankruptcy_price_ticks, pos.remainder_order_id, pos.remainder_qty_lots);
        assert_eq!(got, (321, 45_000, 99, 4));
    }

    #[test]
    fn flat_user_emits_delete() {
        let engine = RiskEngine::new();
        engine.initialize_account(8, 500_000);
        let frames = margin_state_frames(&engine, 8, &SYM);
        assert_eq!(frames[0].kind(), Some(PersistKind::PositionDelete));
        let del = frames[0].as_position_delete().expect("delete frame");
        let uid = del.user_id;
        assert_eq!(uid, 8);
    }

    /// S2 boundary guard: the frame must carry the engine's value
    /// VERBATIM — any scaling reintroduced here is a unit bug.
    #[test]
    fn frames_carry_engine_values_verbatim() {
        let engine = RiskEngine::new();
        engine.initialize_account(9, -123); // negative equity flows through
        engine
            .insurance_fund_atoms
            .store(-777, std::sync::atomic::Ordering::Relaxed);
        let frames = margin_state_frames(&engine, 9, &SYM);
        let acct = frames[1].as_risk_account_set().unwrap();
        let eq = acct.equity_atoms;
        assert_eq!(eq, -123);
        let fund = frames[2].as_insurance_fund_set().unwrap();
        let bal = fund.balance_atoms;
        assert_eq!(bal, -777);
    }

    fn unpack_sym(sym: &[u8; 16]) -> &str {
        let end = sym.iter().position(|&b| b == 0).unwrap_or(16);
        std::str::from_utf8(&sym[..end]).unwrap()
    }

    #[test]
    fn symbol_roundtrip_helper_matches_pack() {
        let packed = pack_str("ETH_USDT");
        assert_eq!(unpack_sym(&packed), "ETH_USDT");
    }

    async fn try_pg() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn hydrate_preserves_the_outstanding_liquidation_order() {
        let pg = try_pg().await.expect("migrated PG");
        let mut tx = pg.begin().await.unwrap();
        sqlx::query("INSERT INTO users (id, email, password_hash) VALUES (910021, 'remainder@test.invalid', 'x')")
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO risk_accounts (user_id, equity_atoms, cash_atoms, used_margin_atoms,
                     order_margin_atoms, status, version) VALUES (910021, 5000, 5000, 100, 0, 'normal', 7)")
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO positions (user_id, instrument_id, side, qty_lots, entry_price_ticks,
                     leverage, used_margin_atoms, cost_atoms, remainder_order_id, remainder_qty_lots)
                     VALUES (910021, instrument_id_of('BTC_USDT'), 'short', 5, 50000, 10, 100, 250000, 99, 4)")
            .execute(&mut *tx).await.unwrap();
        let engine = RiskEngine::new();
        let instrument = lightning_transport::wire::instruments::ensure(&SYM);
        hydrate_on(&engine, &mut tx, None).await.unwrap();
        let held = engine.positions.get(&engine.legacy_key(910021, instrument)).unwrap();
        let r = held.liquidation_remainder.unwrap();
        assert_eq!((r.order_id, r.qty_lots), (99, 4));
        tx.rollback().await.unwrap();
    }

    async fn stored_fund(pg: &sqlx::PgPool) -> i64 {
        sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id = 1")
            .fetch_one(pg)
            .await
            .unwrap()
    }

    /// Single desk: several threads charge fees and publish their frames
    /// into the one persist queue while the persist thread converts them,
    /// so swaps interleave with the charges. The published frames are then
    /// applied in the order worst for absolute values (largest first), and
    /// in the reverse: PostgreSQL must end with its fund plus every fee.
    #[tokio::test]
    async fn desk_fund_frames_in_any_order_keep_every_fee() {
        use lightning_storage::pg::pg_store::PgWriteBatch;
        use std::sync::atomic::AtomicUsize;
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        const THREADS: i64 = 4;
        const FEES_PER_THREAD: i64 = 50;
        for largest_first in [true, false] {
            // Boot as async_main does; a shard no user is in.
            let engine = RiskEngine::new();
            hydrate_from_pg_for_shard(&engine, &pg, Some((65_000, 65_001)))
                .await
                .unwrap();
            let before = stored_fund(&pg).await;
            for uid in 1..=THREADS {
                engine.initialize_account(uid, 1_000_000);
            }
            let queue = crossbeam_queue::ArrayQueue::new(1024);
            let producing = AtomicUsize::new(THREADS as usize);
            let mut frames: Vec<PersistFrame> = std::thread::scope(|scope| {
                for uid in 1..=THREADS {
                    let (engine, queue, producing) = (&engine, &queue, &producing);
                    scope.spawn(move || {
                        for fee in 1..=FEES_PER_THREAD {
                            engine.charge_fee(uid, fee);
                            // The fund's frame; the users are not in PG.
                            let marker = margin_state_frames(engine, uid, &SYM).pop().unwrap();
                            while queue.push(marker).is_err() {
                                std::thread::yield_now();
                            }
                        }
                        producing.fetch_sub(1, Ordering::Release);
                    });
                }
                // The persist thread.
                scope
                    .spawn(|| {
                        let mut published = Vec::new();
                        loop {
                            let done = producing.load(Ordering::Acquire) == 0;
                            match queue.pop() {
                                Some(frame) => {
                                    published.extend(fund_frame_for_publish(&engine, frame))
                                }
                                None if done => break published,
                                None => std::thread::yield_now(),
                            }
                        }
                    })
                    .join()
                    .unwrap()
            });
            let fees = THREADS * FEES_PER_THREAD * (FEES_PER_THREAD + 1) / 2;
            frames.sort_by_key(|f| {
                let value = f
                    .as_insurance_fund_set()
                    .map(|p| p.balance_atoms)
                    .or(f.as_insurance_fund_delta())
                    .unwrap_or(0);
                if largest_first { -value } else { value }
            });

            let mut batch = PgWriteBatch::new();
            let mut seq = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64;
            for mut frame in frames {
                seq += 1;
                frame.publisher_id = 60;
                frame.seq = seq;
                assert!(batch.push(&frame));
            }
            batch.flush(&pg).await.unwrap();

            let after = stored_fund(&pg).await;
            sqlx::query("UPDATE insurance_fund SET balance_atoms = $1 WHERE id = 1")
                .bind(before)
                .execute(&pg)
                .await
                .unwrap();
            assert_eq!(after - before, fees, "largest first: {largest_first}");
        }
    }
}
