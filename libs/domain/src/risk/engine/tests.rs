use super::*;
use lightning_model::Side;

fn make_engine_with_account(balance_cents: i64) -> (Arc<RiskEngine>, i64) {
    let engine = RiskEngine::new();
    let user_id = 42i64;
    engine.initialize_account(user_id, balance_cents);
    (engine, user_id)
}

fn btc_sym() -> u16 {
    1
}

fn eth_sym() -> u16 {
    2
}

// BTC_USDT notional_scale=1_000_000, default_leverage=10, maintenance_rate_bps=50
const NOTIONAL_SCALE: i64 = 1_000_000;
const LEVERAGE: u8 = 10;
const MAINT_BPS: i64 = 50;
/// Atoms per cent — S2 moved the engine to atoms; tests keep their
/// historical cent-denominated economics readable by scaling with A.
const A: i64 = 1_000_000;

#[test]
fn initialize_account_sets_available_margin() {
    let (engine, user_id) = make_engine_with_account(100_000 * A);
    let state = engine.accounts.get(&user_id).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(state.available_margin.load(Relaxed), 100_000 * A);
    assert_eq!(state.order_margin.load(Relaxed), 0);
    assert_eq!(state.used_margin, 0);
    assert_eq!(state.equity, 100_000 * A);
}

#[test]
fn reserve_margin_succeeds_when_sufficient() {
    let (engine, user_id) = make_engine_with_account(100_000 * A);
    let result = engine.check_and_reserve_margin(user_id, 10_000 * A);
    assert_eq!(result, Ok(10_000 * A));
    let state = engine.accounts.get(&user_id).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(state.available_margin.load(Relaxed), 90_000 * A);
    assert_eq!(state.order_margin.load(Relaxed), 10_000 * A);
}

#[test]
fn reserve_margin_fails_when_insufficient() {
    let (engine, user_id) = make_engine_with_account(5_000 * A);
    let result = engine.check_and_reserve_margin(user_id, 10_000 * A);
    assert_eq!(
        result,
        Err(lightning_model::OrderReason::InsufficientMargin)
    );
    let state = engine.accounts.get(&user_id).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(state.available_margin.load(Relaxed), 5_000 * A);
    assert_eq!(state.order_margin.load(Relaxed), 0);
}

#[test]
fn release_restores_available_margin() {
    let (engine, user_id) = make_engine_with_account(100_000 * A);
    engine
        .check_and_reserve_margin(user_id, 10_000 * A)
        .unwrap();
    engine.release_order_margin(user_id, 10_000 * A);
    let state = engine.accounts.get(&user_id).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(state.available_margin.load(Relaxed), 100_000 * A);
    assert_eq!(state.order_margin.load(Relaxed), 0);
}

#[test]
fn release_never_exceeds_remaining_order_margin() {
    let engine = RiskEngine::new();
    let user_id = 1;
    engine.initialize_account(user_id, 100_000 * A);
    engine
        .check_and_reserve_margin(user_id, 10_000 * A)
        .unwrap();

    assert_eq!(engine.release_order_margin(user_id, 20_000 * A), 10_000 * A);
    assert_eq!(engine.release_order_margin(user_id, 20_000 * A), 0);
    let state = engine.accounts.get(&user_id).unwrap();
    assert_eq!(
        state
            .available_margin
            .load(std::sync::atomic::Ordering::Relaxed),
        100_000 * A
    );
    assert_eq!(
        state
            .order_margin
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn concurrent_reserve_one_must_fail() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let engine = RiskEngine::new();
    let user_id = 7i64;
    engine.initialize_account(user_id, 15_000 * A);
    let engine = Arc::new(engine);
    let success = Arc::new(AtomicUsize::new(0));
    let failure = Arc::new(AtomicUsize::new(0));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let e = engine.clone();
            let s = success.clone();
            let f = failure.clone();
            std::thread::spawn(
                move || match e.check_and_reserve_margin(user_id, 10_000 * A) {
                    Ok(_) => s.fetch_add(1, Ordering::Relaxed),
                    Err(_) => f.fetch_add(1, Ordering::Relaxed),
                },
            )
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(success.load(Ordering::Relaxed), 1);
    assert_eq!(failure.load(Ordering::Relaxed), 1);
    let state = engine.accounts.get(&user_id).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(state.available_margin.load(Relaxed), 5_000 * A);
    assert_eq!(state.order_margin.load(Relaxed), 10_000 * A);
}

#[test]
fn liquidation_pending_account_rejected() {
    let engine = RiskEngine::new();
    let user_id = 99i64;
    engine.initialize_account(user_id, 100_000 * A);
    if let Some(mut entry) = engine.accounts.get_mut(&user_id) {
        entry.status = RiskStatus::LiquidationPending;
    }
    assert_eq!(
        engine.check_and_reserve_margin(user_id, 1_000 * A),
        Err(lightning_model::OrderReason::AccountRestricted)
    );
    assert_eq!(
        engine.check_and_reserve_margin(12_345, 1),
        Err(lightning_model::OrderReason::InsufficientMargin),
        "no account"
    );
}

// ── on_fill tests ──────────────────────────────────────────────────────────

// BTC at $50,000 → price_ticks = 5_000_000
// 0.1 BTC = 100_000 lots
// notional = 5_000_000 * 100_000 / 1_000_000 = 500_000 cents = $5,000
// initial_margin (10x) = 50_000 cents = $500
const PRICE_TICKS: i64 = 5_000_000;
const QTY_LOTS: i64 = 100_000;
const MARGIN_ATOMS: i64 = 50_000 * A;

fn setup_with_reserved(balance_atoms: i64) -> (Arc<RiskEngine>, i64) {
    let (engine, uid) = make_engine_with_account(balance_atoms);
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    (engine, uid)
}

#[test]
fn open_interest_tracks_position_lifecycle() {
    let (engine, uid) = setup_with_reserved(10_000_000 * A);
    let sym = btc_sym();
    assert_eq!(engine.symbol_open_interest_lots(sym), 0);

    // Open long 100k lots → OI 100k.
    engine.on_fill(
        uid,
        sym,
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert_eq!(engine.symbol_open_interest_lots(sym), QTY_LOTS);

    // Add 50k → OI 150k.
    engine
        .check_and_reserve_margin(uid, MARGIN_ATOMS / 2)
        .unwrap();
    engine.on_fill(
        uid,
        sym,
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS / 2,
        MARGIN_ATOMS / 2,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert_eq!(
        engine.symbol_open_interest_lots(sym),
        QTY_LOTS + QTY_LOTS / 2
    );

    // Close 50k (sell) → OI back to 100k.
    engine.on_fill(
        uid,
        sym,
        Side::Sell,
        PRICE_TICKS,
        QTY_LOTS / 2,
        0,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert_eq!(engine.symbol_open_interest_lots(sym), QTY_LOTS);

    // Close fully → OI 0.
    engine.on_fill(
        uid,
        sym,
        Side::Sell,
        PRICE_TICKS,
        QTY_LOTS,
        0,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert_eq!(engine.symbol_open_interest_lots(sym), 0);
}

#[test]
fn position_and_oi_limits_enforced_o1() {
    let (engine, uid) = setup_with_reserved(10_000_000 * A);
    let sym = btc_sym();

    // Disabled limits always pass.
    assert!(
        engine
            .check_position_limit(uid, sym, i64::MAX / 2, 0)
            .is_ok()
    );
    assert!(engine.check_symbol_oi_limit(sym, i64::MAX / 2, 0).is_ok());

    // No position yet: order up to the cap passes, beyond fails.
    assert!(engine.check_position_limit(uid, sym, 100, 100).is_ok());
    assert_eq!(
        engine.check_position_limit(uid, sym, 101, 100),
        Err(lightning_model::OrderReason::PositionLimit)
    );

    // Open 100k lots, cap 150k: 50k more ok, 50k+1 rejected.
    engine.on_fill(
        uid,
        sym,
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert!(
        engine
            .check_position_limit(uid, sym, QTY_LOTS / 2, QTY_LOTS + QTY_LOTS / 2)
            .is_ok()
    );
    assert!(
        engine
            .check_position_limit(uid, sym, QTY_LOTS / 2 + 1, QTY_LOTS + QTY_LOTS / 2)
            .is_err()
    );

    // Market-wide OI cap counts everyone's positions.
    assert!(
        engine
            .check_symbol_oi_limit(sym, QTY_LOTS, 2 * QTY_LOTS)
            .is_ok()
    );
    assert_eq!(
        engine.check_symbol_oi_limit(sym, QTY_LOTS + 1, 2 * QTY_LOTS),
        Err(lightning_model::OrderReason::OpenInterestLimit)
    );

    // Saturating add: no overflow panic at extreme values.
    assert!(engine.check_position_limit(uid, sym, i64::MAX, 1).is_err());
}

#[test]
fn on_fill_opens_long_position() {
    let (engine, uid) = setup_with_reserved(200_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!(pos.qty_lots, QTY_LOTS);
    assert_eq!(pos.entry_price_ticks, PRICE_TICKS);
    assert_eq!(pos.side, PositionSide::Long);
    assert_eq!(pos.initial_margin, MARGIN_ATOMS);

    let acct = engine.accounts.get(&uid).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(acct.order_margin.load(Relaxed), 0);
    assert_eq!(acct.used_margin, MARGIN_ATOMS);
}

#[test]
fn on_fill_opens_short_position() {
    let (engine, uid) = setup_with_reserved(200_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!(pos.side, PositionSide::Short);
    assert_eq!(pos.qty_lots, QTY_LOTS);
}

#[test]
fn on_fill_adds_to_existing_long_vwap() {
    let (engine, uid) = make_engine_with_account(500_000 * A);
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Second fill at $55,000 for same qty
    let price2 = 5_500_000i64;
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        price2,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!(pos.qty_lots, QTY_LOTS * 2);
    // VWAP = (5_000_000 * 100_000 + 5_500_000 * 100_000) / 200_000 = 5_250_000
    assert_eq!(pos.entry_price_ticks, 5_250_000);
    assert_eq!(pos.initial_margin, MARGIN_ATOMS * 2);
}

#[test]
fn on_fill_closes_long_fully_releases_margin_and_credits_pnl() {
    let (engine, uid) = make_engine_with_account(500_000 * A);
    // Open long at $50,000
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Close at $55,000: profit = ($55,000 - $50,000) * 0.1 BTC = $500 = 50_000 cents
    let close_price = 5_500_000i64;
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        close_price,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Position should be gone
    assert!(engine.positions.get(&engine.legacy_key(uid, btc_sym())).is_none());

    let acct = engine.accounts.get(&uid).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(acct.used_margin, 0);
    assert_eq!(acct.order_margin.load(Relaxed), 0);
    // open:  500_000 - 50_000 (reserve) = 450_000 available, 50_000 order_margin
    //        on_fill: order_margin → used_margin, available unchanged at 450_000
    // close: 450_000 - 50_000 (reserve) = 400_000 available, 50_000 order_margin
    //        on_fill: +50_000 (close reservation) + 50_000 (used_margin) + 50_000 (profit) = 550_000
    assert_eq!(acct.available_margin.load(Relaxed), 550_000 * A);
}

#[test]
fn on_fill_partial_close_reduces_position() {
    let (engine, uid) = make_engine_with_account(500_000 * A);
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Close half at $50,000 (no PnL)
    let half_qty = QTY_LOTS / 2;
    let half_margin = MARGIN_ATOMS / 2;
    engine.check_and_reserve_margin(uid, half_margin).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        PRICE_TICKS,
        half_qty,
        half_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!(pos.qty_lots, half_qty);
    assert_eq!(pos.side, PositionSide::Long);

    let acct = engine.accounts.get(&uid).unwrap();
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(acct.used_margin, half_margin); // only half still used
    assert_eq!(acct.order_margin.load(Relaxed), 0);
}

#[test]
fn on_fill_symbol_position_index_maintained() {
    let (engine, uid) = setup_with_reserved(200_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Should be in index
    let idx = engine.symbol_position_index.get(&btc_sym()).unwrap();
    assert!(idx.contains(&(uid, MarginKind::Cross)));
    drop(idx);

    // Close: index entry removed
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let idx = engine.symbol_position_index.get(&btc_sym());
    assert!(idx.map(|v| !v.contains(&(uid, MarginKind::Cross))).unwrap_or(true));
}

#[test]
fn on_fill_liquidation_price_set_on_open() {
    let (engine, uid) = setup_with_reserved(200_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    // liq_price_long = entry * (10*10000 - 10000 + 50) / (10*10000) = 5_000_000 * 90050 / 100000 = 4_502_500
    assert_eq!(pos.liquidation_price_ticks, 4_502_500);
    assert_eq!(pos.bankruptcy_price_ticks, 4_500_000);
}

// ── Phase 3: mark price + unrealized PnL + risk tick ─────────────────────

#[test]
fn update_mark_price_sets_ewma_and_upnl() {
    let (engine, uid) = setup_with_reserved(500_000 * A);
    // Open long: 0.1 BTC at $50,000, margin $500
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // The first mark update in a process takes the price as is; mark the
    // entry price first so the next update exercises the EWMA.
    engine.update_mark_price(btc_sym(), PRICE_TICKS, NOTIONAL_SCALE);
    // Mark price jumps to $51,000 (price_ticks = 5_100_000).
    // EWMA = (5_100_000 + 9 * 5_000_000) / 10 = 5_010_000
    engine.update_mark_price(btc_sym(), 5_100_000, NOTIONAL_SCALE);

    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!(pos.mark_price_ticks, 5_010_000);

    // unrealized_pnl = (5_010_000 - 5_000_000) * 100_000 / 1_000_000 = 1_000 cents = $10
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.unrealized_pnl, 1_000 * A);
    // equity = available(450k - nothing since open moved to used) + used(50k) + upnl(1k) + order(0)
    // At open: available = 500_000 - 50_000 = 450_000, used = 50_000
    assert_eq!(acct.equity, (450_000 + 50_000 + 1_000) * A);
}

#[test]
fn update_mark_price_accumulates_multi_symbol_upnl_incrementally() {
    let (engine, uid) = make_engine_with_account(1_000_000 * A);

    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let eth_price = 300_000i64;
    let eth_qty = 100_000i64;
    let eth_margin = 3_000i64 * A;
    engine.check_and_reserve_margin(uid, eth_margin).unwrap();
    engine.on_fill(
        uid,
        eth_sym(),
        Side::Buy,
        eth_price,
        eth_qty,
        eth_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // First updates take the price as is: mark the entry prices first.
    engine.update_mark_price(btc_sym(), PRICE_TICKS, NOTIONAL_SCALE);
    engine.update_mark_price(eth_sym(), eth_price, NOTIONAL_SCALE);
    engine.update_mark_price(btc_sym(), 5_100_000, NOTIONAL_SCALE);
    engine.update_mark_price(eth_sym(), 310_000, NOTIONAL_SCALE);

    let btc_pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    let btc_upnl = btc_pos.unrealized_pnl;
    drop(btc_pos);
    let eth_pos = engine.positions.get(&engine.legacy_key(uid, eth_sym())).unwrap();
    let eth_upnl = eth_pos.unrealized_pnl;
    drop(eth_pos);

    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.unrealized_pnl, btc_upnl + eth_upnl);
    assert_eq!(btc_upnl, 1_000 * A);
    assert_eq!(eth_upnl, 100 * A);
}

#[test]
fn update_mark_price_ignores_zero() {
    let (engine, uid) = setup_with_reserved(200_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    engine.update_mark_price(btc_sym(), 0, NOTIONAL_SCALE);
    let pos = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!(pos.mark_price_ticks, PRICE_TICKS); // unchanged
}

#[test]
fn risk_tick_normal_when_margin_healthy() {
    let (engine, uid) = setup_with_reserved(500_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    let events = engine.run_risk_tick();
    assert!(events.is_empty());
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.status, RiskStatus::Normal);
}

/// S6.2 — ADL pairs the bankrupt long against the best-scored short,
/// clears the hung position, socializes the deficit, and the books
/// stay exactly zero-sum.
#[test]
fn adl_clears_bankrupt_position_and_conserves() {
    use std::sync::atomic::Ordering::Relaxed;
    let engine = RiskEngine::new();
    // Bankrupt-to-be long, thin.
    engine.initialize_account(1, 60_000 * A);
    engine.check_and_reserve_margin(1, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        1,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    // Two shorts: A high-profit/high-score, B low.
    for (uid, qty, margin) in [(2, 80_000, 40_000 * A), (3, 40_000, 200_000 * A)] {
        engine.initialize_account(uid, 1_000_000 * A);
        engine.check_and_reserve_margin(uid, margin).unwrap();
        engine.on_fill(
            uid,
            btc_sym(),
            Side::Sell,
            PRICE_TICKS,
            qty,
            margin,
            NOTIONAL_SCALE,
            LEVERAGE,
            MAINT_BPS,
            0,
        );
    }
    // Inject an extra loss (think: funding payments) so settling at
    // the bankruptcy price still leaves a deficit — bankruptcy-price
    // settlement alone caps the loss at the margin, equity ≥ 0.
    // Only `available` is touched; equity is recomputed from its
    // components by the next mark update (the engine's own rule).
    if let Some(acct) = engine.accounts.get(&1) {
        use std::sync::atomic::Ordering::Relaxed;
        acct.available_margin.fetch_sub(20_000 * A, Relaxed);
    }
    engine.update_mark_price(btc_sym(), PRICE_TICKS, NOTIONAL_SCALE); // recompute equity
    let e0: i64 = engine
        .accounts
        .iter()
        .map(|a| a.equity - a.unrealized_pnl)
        .sum();

    // Crash the mark far below bankruptcy: the long is insolvent.
    for _ in 0..400 {
        engine.update_mark_price(btc_sym(), 4_000_000, NOTIONAL_SCALE);
    }
    let _ = engine.run_risk_tick(); // flips the long to Bankruptcy
    assert_eq!(
        engine.accounts.get(&1).unwrap().status,
        RiskStatus::Bankruptcy,
        "deep insolvency goes straight to Bankruptcy (no liq event) — the hole ADL fills"
    );
    assert!(
        engine.positions.get(&engine.legacy_key(1, btc_sym())).is_some(),
        "position hangs pre-ADL"
    );

    engine.restore_close(1, 92, btc_sym(), Side::Sell, 1);
    let drain = engine.run_risk_tick();
    assert!(drain.iter().any(|event| event.user_id == 1));
    engine.release_close(1, 92, None);
    engine.run_risk_tick();
    assert_eq!(engine.accounts.get(&1).unwrap().status, RiskStatus::Bankruptcy);
    for user in [2, 3] {
        engine.reserve_close(user, 10 + user as u64, btc_sym(), Side::Buy, 1).unwrap();
    }
    assert!(engine.run_adl(btc_sym(), NOTIONAL_SCALE, LEVERAGE, MAINT_BPS, |_| ()).is_empty());
    assert_eq!(engine.positions.get(&engine.legacy_key(1, btc_sym())).unwrap().qty_lots, QTY_LOTS);
    assert_eq!(engine.insurance_fund_atoms.load(Relaxed), 0);
    for user in [2, 3] {
        engine.release_close(user, 10 + user as u64, None);
    }
    let events = engine.run_adl(btc_sym(), NOTIONAL_SCALE, LEVERAGE, MAINT_BPS, |_| ());
    assert!(!events.is_empty(), "ADL must fire");
    // Highest score (user 2: bigger uPnL per margin) deleverages first.
    assert_eq!(events[0].counterparty_user_id, 2);
    // Bankrupt position fully cleared, account settled to zero equity.
    assert!(
        engine.positions.get(&engine.legacy_key(1, btc_sym())).is_none(),
        "hung position cleared"
    );
    let b = engine.accounts.get(&1).unwrap();
    assert_eq!(b.equity, 0, "deficit socialized, account zeroed");
    assert_eq!(b.status, RiskStatus::Normal, "flat & settled");
    drop(b);
    // Conservation in the REALIZED domain: the surviving shorts still
    // carry unrealized PnL (marked far from entry), which nets to
    // zero only когда everyone is flat — strip it before comparing.
    let e1_realized: i64 = engine
        .accounts
        .iter()
        .map(|a| a.equity - a.unrealized_pnl)
        .sum();
    if e1_realized + engine.insurance_fund_atoms.load(Relaxed) != e0 {
        for a in engine.accounts.iter() {
            eprintln!(
                "user {}: equity={} upnl={} avail={} order={} used={}",
                a.user_id,
                a.equity,
                a.unrealized_pnl,
                a.available_margin.load(Relaxed),
                a.order_margin.load(Relaxed),
                a.used_margin
            );
        }
        eprintln!(
            "fund={} e0={} e1_realized={}",
            engine.insurance_fund_atoms.load(Relaxed),
            e0,
            e1_realized
        );
        panic!("realized conservation broken");
    }
    assert!(
        engine.insurance_fund_atoms.load(Relaxed) < 0,
        "the fund absorbed the deficit (its job)"
    );
}

#[test]
fn reduce_only_gate() {
    let (engine, uid) = setup_with_reserved(10_000_000 * A);
    // No position: reduce-only is rejected.
    assert_eq!(
        engine.check_reduce_only(uid, btc_sym(), Side::Sell, 10),
        Err(lightning_model::OrderReason::ReduceOnlyWouldIncrease)
    );
    // Open a LONG 100k.
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    // A SELL reduces the long → allowed, capped to position size.
    assert_eq!(
        engine.check_reduce_only(uid, btc_sym(), Side::Sell, 30_000),
        Ok(30_000)
    );
    assert_eq!(
        engine.check_reduce_only(uid, btc_sym(), Side::Sell, 999_999),
        Ok(QTY_LOTS),
        "over-size reduce-only caps to the position"
    );
    // A BUY would INCREASE the long → rejected.
    assert_eq!(
        engine.check_reduce_only(uid, btc_sym(), Side::Buy, 10),
        Err(lightning_model::OrderReason::ReduceOnlyWouldIncrease)
    );
}

#[test]
fn leverage_tier_gate_counts_existing_exposure() {
    let tiers = crate::risk::calc::parse_risk_tiers("1000:20,5000:10,:5");
    let (engine, uid) = setup_with_reserved(10_000_000 * A);
    // No position yet: a small order at 10x passes.
    let small = 500 * 100_000_000; // $500 notional
    assert!(
        engine
            .check_leverage_tier(uid, btc_sym(), small, NOTIONAL_SCALE, &tiers, 10)
            .is_ok()
    );
    // A $6000 order at 10x exceeds the 5_000-USDT/10x tier → only 5x.
    let big = 6_000 * 100_000_000;
    assert_eq!(
        engine.check_leverage_tier(uid, btc_sym(), big, NOTIONAL_SCALE, &tiers, 10),
        Err(lightning_model::OrderReason::PositionLimit)
    );
    assert!(
        engine
            .check_leverage_tier(uid, btc_sym(), big, NOTIONAL_SCALE, &tiers, 5)
            .is_ok()
    );
    // Existing exposure counts: open $5,000, then even $1 more at 10x trips.
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert!(
        engine
            .check_leverage_tier(uid, btc_sym(), 100_000_000, NOTIONAL_SCALE, &tiers, 10)
            .is_err(),
        "tier must include current position notional"
    );
    // Disabled tiers always pass.
    assert!(
        engine
            .check_leverage_tier(uid, btc_sym(), i64::MAX / 2, NOTIONAL_SCALE, &[], 125)
            .is_ok()
    );
}

#[test]
fn risk_tick_ignores_accounts_without_positions() {
    let engine = RiskEngine::new();
    for user_id in 1..=1_000 {
        engine.initialize_account(user_id, 100_000);
        if let Some(mut acct) = engine.accounts.get_mut(&user_id) {
            acct.equity = 0;
            acct.maintenance_margin = 1;
        }
    }

    let events = engine.run_risk_tick();
    assert!(events.is_empty());
    assert!(
        engine
            .accounts
            .iter()
            .all(|acct| acct.status == RiskStatus::Normal)
    );
}

#[test]
fn account_maintenance_margin_aggregated_from_positions() {
    let (engine, uid) = setup_with_reserved(500_000 * A);
    // notional = 5_000_000 * 100_000 / 1_000_000 = 500_000 cents
    // maintenance_margin = 500_000 * 50 / 10_000 = 2_500 cents
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.maintenance_margin, 2_500 * A);
}

#[test]
fn account_maintenance_margin_updates_incrementally_across_symbols() {
    let (engine, uid) = make_engine_with_account(1_000_000 * A);

    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let eth_price = 300_000i64;
    let eth_qty = 100_000i64;
    let eth_margin = 3_000i64;
    engine.check_and_reserve_margin(uid, eth_margin).unwrap();
    engine.on_fill(
        uid,
        eth_sym(),
        Side::Buy,
        eth_price,
        eth_qty,
        eth_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    {
        let acct = engine.accounts.get(&uid).unwrap();
        assert_eq!(acct.maintenance_margin, (2_500 + 150) * A);
    }

    engine.check_and_reserve_margin(uid, eth_margin).unwrap();
    engine.on_fill(
        uid,
        eth_sym(),
        Side::Sell,
        eth_price,
        eth_qty,
        eth_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.maintenance_margin, 2_500 * A);
}

#[test]
fn risk_tick_triggers_liquidation_pending_when_equity_below_maintenance() {
    let (engine, uid) = make_engine_with_account(500_000 * A);
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Initialize the mark so the stale-equity guard allows the risk check.
    engine.update_mark_price(btc_sym(), PRICE_TICKS, NOTIONAL_SCALE);
    // Maintenance margin at open = 500_000 * 50 / 10_000 = 2_500 cents ($25).
    // Force equity below maintenance via unrealized PnL.
    // equity = available(450_000) + used(50_000) + upnl = 2_499 → upnl = -497_501
    if let Some(mut acct) = engine.accounts.get_mut(&uid) {
        acct.unrealized_pnl = -497_501 * A;
        use std::sync::atomic::Ordering::Relaxed;
        acct.equity = acct.available_margin.load(Relaxed)
            + acct.order_margin.load(Relaxed)
            + acct.used_margin
            + acct.unrealized_pnl;
    }

    let events = engine.run_risk_tick();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].user_id, uid);

    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.status, RiskStatus::LiquidationPending);
}

// ── Integration: full mark-price → liquidation pipeline ──────────────────

/// Full pipeline: update_mark_price drives equity below maintenance → run_risk_tick
/// emits LiquidationEvent → second tick emits nothing (no duplicate events).
///
/// Uses a tight account so a ~10% EWMA-smoothed price drop triggers liquidation:
///   balance=52_600 cents, margin=50_000, available=2_600, maintenance=2_500
///   After 20 calls to update_mark_price($44,000):
///     mark converges toward 44_000 ticks; equity drops below maintenance (2_500).
#[test]
fn integration_mark_price_triggers_liquidation() {
    let (engine, uid) = make_engine_with_account(52_600 * A);
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    // After open: available=2_600, used=50_000, maintenance=2_500
    // mark converges to $44,000: after ~18 calls equity drops below maintenance.
    // Each call: mark = (4_400_000 + 9 * old) / 10  (EWMA α=0.1)
    // The first mark update takes the price as is, so mark the entry price
    // first; the market then drifts down from there.
    engine.update_mark_price(btc_sym(), PRICE_TICKS, NOTIONAL_SCALE);

    let mut triggered = false;
    for _ in 0..30 {
        engine.update_mark_price(btc_sym(), 4_400_000, NOTIONAL_SCALE);
        let acct = engine.accounts.get(&uid).unwrap();
        if acct.equity <= acct.maintenance_margin {
            triggered = true;
            break;
        }
    }
    assert!(
        triggered,
        "equity should drop below maintenance after repeated mark price updates"
    );

    let events = engine.run_risk_tick();
    assert_eq!(events.len(), 1, "should emit one liquidation event");
    assert_eq!(events[0].user_id, uid);
    assert_eq!(events[0].qty_lots, QTY_LOTS);

    // Second tick: already LiquidationPending — no repeat events.
    let events2 = engine.run_risk_tick();
    assert!(events2.is_empty(), "no duplicate liquidation events");
}

/// With healthy equity, run_risk_tick emits nothing and account stays Normal.
#[test]
fn integration_healthy_account_no_liquidation_events() {
    let (engine, uid) = setup_with_reserved(1_000_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Mark price moves +1% — well within margin.
    engine.update_mark_price(btc_sym(), PRICE_TICKS + 50_000, NOTIONAL_SCALE);

    for _ in 0..5 {
        let events = engine.run_risk_tick();
        assert!(events.is_empty());
    }
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.status, RiskStatus::Normal);
}

// ── Phase 6: insurance fund ───────────────────────────────────────────────

/// When a Liquidating account closes a long position at a PROFIT vs entry
/// (liquidated at a price better than entry), the surplus goes to the insurance fund.
///
/// Note: the system-generated liquidation order does NOT call check_and_reserve_margin
/// (the account is Liquidating so that would be blocked). fill_margin_atoms = 0.
#[test]
fn insurance_fund_gains_on_profitable_liquidation_close() {
    let (engine, uid) = setup_with_reserved(500_000 * A);
    // Open long at $50,000; margin = 50_000 cents
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Simulate the account being set to Liquidating (done by the tick task).
    if let Some(mut acct) = engine.accounts.get_mut(&uid) {
        acct.status = RiskStatus::Liquidating;
    }

    // System close at $51,000 (profit $100 = 10_000 cents).
    // No margin was pre-reserved (system bypass), so fill_margin_atoms = 0.
    let close_price_ticks = 5_100_000i64;
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        close_price_ticks,
        QTY_LOTS,
        0,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // After the forced close, on_fill resets status to Normal so run_risk_tick
    // can re-evaluate on the next tick (H3 fix: Liquidated was a terminal sink).
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.status, RiskStatus::Normal);

    // Insurance fund should have gained the realized pnl:
    //   pnl = (5_100_000 − 5_000_000) × 100_000 / 1_000_000 = 10_000 cents
    //   (bkrpt_pnl = 0 per Phase 6 TODO, so fund gains full realized_pnl)
    assert_eq!(engine.insurance_fund(), 10_000 * A);
}

/// When liq_price_ticks is set, the spread between actual fill and liq_price
/// flows to the insurance fund.  The user is settled at liq_price (worse for them).
///
/// Example (long liq, sell close):
///   entry = $50,000  liq_price = $49,000  actual fill = $49,800
///   User pnl  = (49,000 − 50,000) × 0.1 / 1 = −$100  → loss of 10_000 cents
///   Exchange  = (49,800 − 49,000) × 0.1  = $80  → 8_000 cents to insurance fund
#[test]
fn liq_price_spread_flows_to_insurance_fund() {
    const SCALE: i64 = 1_000_000; // BTC: price_ticks/tick * lots / 1_000_000 = cents
    let (engine, uid) = setup_with_reserved(2_000_000 * A); // $20,000 initial balance

    // Open long BTC at $50,000 (entry_price_ticks = 5_000_000, qty = 0.1 BTC = 100_000 lots)
    let entry_ticks = 5_000_000i64; // $50,000 at $0.01/tick
    let qty_lots = 100_000i64; // 0.1 BTC at 1e-6 lot size
    let open_notional = entry_ticks * qty_lots / SCALE; // = 500_000 cents = $5,000
    let open_margin = open_notional / 10; // 10x → 50_000 cents = $500
    engine.check_and_reserve_margin(uid, open_margin).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        entry_ticks,
        qty_lots,
        open_margin,
        SCALE,
        10,
        50,
        0,
    );

    // Risk tick decides to liquidate; liq_price = $49,000 (below mark, more aggressive)
    let liq_ticks = 4_900_000i64; // $49,000
    // Actual market fill comes in at $49,800 (better for the buyer / worse for liq engine)
    let fill_ticks = 4_980_000i64; // $49,800
    if let Some(mut acct) = engine.accounts.get_mut(&uid) {
        acct.status = RiskStatus::Liquidating;
    }

    // System close: sell order at liq_price (IOC limit), fills at $49,800.
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        fill_ticks,
        qty_lots,
        0,
        SCALE,
        10,
        50,
        liq_ticks,
    );

    // Account settled at liq_price ($49,000), not fill price ($49,800).
    // After forced close, status → Normal so run_risk_tick can re-evaluate (H3 fix).
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.status, RiskStatus::Normal);

    // Exchange revenue = (fill − liq) × qty / scale (sell close, sign=+1)
    //   = (4_980_000 − 4_900_000) × 100_000 / 1_000_000
    //   = 80_000 × 100_000 / 1_000_000 = 8_000_000_000 / 1_000_000 = 8_000 cents = $80
    assert_eq!(engine.insurance_fund(), 8_000 * A);
}

/// For non-Liquidating closes, insurance fund is not touched.
#[test]
fn insurance_fund_unchanged_on_normal_close() {
    let (engine, uid) = setup_with_reserved(500_000 * A);
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Normal user close at same price (no PnL, account stays Normal).
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    assert_eq!(engine.insurance_fund(), 0);
}

// ── Full end-to-end integration: order book fill → hold → liquidation ────
//
// This test drives the complete lifecycle without mocking:
//   1. Market maker places resting sell orders in the MatchingEngine book.
//   2. Taker places a crossing buy → MatchingEngine produces fills.
//   3. RiskEngine.on_fill() opens a long position for the taker.
//   4. [CHECK] positions, balances, liq_price, unrealized PnL correct.
//   5. Mark price is driven down via repeated update_mark_price() calls.
//   6. [CHECK] equity drops below maintenance_margin.
//   7. run_risk_tick() emits LiquidationEvent with correct liq_price_ticks.
//   8. Liquidation fill arrives at a price better than liq_price
//      → insurance fund captures the spread.
//   9. [CHECK] position closed, realized PnL correct, fund credited, equity final.
//
// All monetary values in cents ($1 = 100); prices in ticks ($0.01/tick for BTC_USDT).
#[test]
fn end_to_end_open_hold_liquidate() {
    use lightning_matching_core::engine::{MatchingEngine, PoolConfig};
    use lightning_matching_core::order::{Order, Side, TimeInForce};
    use std::sync::atomic::Ordering::Relaxed;

    // ── BTC_USDT constants ────────────────────────────────────────────────
    // price_tick = $0.01  →  $50,000 = 5_000_000 ticks
    // lot_size   = 0.000001 BTC  →  0.1 BTC = 100_000 lots
    // notional_scale = 1_000_000
    const SCALE: i64 = 1_000_000;
    const LEV: u8 = 10;
    const MBPS: i64 = 50; // maintenance rate in basis points

    // Entry fill at $50,000 for 0.1 BTC
    const ENTRY_TICKS: i64 = 5_000_000;
    const QTY_LOTS: i64 = 100_000;

    // Derived:
    //   notional  = 5_000_000 * 100_000 / 1_000_000 = 500_000 cents ($5,000)
    //   im        = 500_000 / 10               = 50_000  cents ($500)
    //   mm        = 500_000 * 50 / 10_000      = 2_500   cents ($25)
    //   liq_price = 5_000_000 * (10*10000-10000+50)/(10*10000)
    //             = 5_000_000 * 90050 / 100000 = 4_502_500 ticks ($45,025)
    //   bkrpt     = 5_000_000 * 9 / 10         = 4_500_000 ticks ($45,000)
    const NOTIONAL: i64 = 500_000 * 1_000_000; // atoms
    const IM: i64 = 50_000 * 1_000_000;
    const MM: i64 = 2_500 * 1_000_000;
    const LIQ_TICKS: i64 = 4_502_500;
    const BKRPT_TICKS: i64 = 4_500_000;

    // Taker balance chosen tight so liquidation triggers after ~20 mark-price
    // EWMA updates toward $44,000.
    //   equity_at_open = 55_000 cents ($550)
    //   For trigger: equity < MM  →  55_000 + upnl < 2_500
    //                upnl < -52_500  →  mark < ~4_475_000
    //   EWMA α=0.1: after ~20 calls to 4_400_000, mark converges past threshold.
    const TAKER_BALANCE: i64 = 55_000 * 1_000_000; // atoms (A not in scope here)

    // ── Setup: matching engine + risk engine ─────────────────────────────
    let mut me = MatchingEngine::new(PoolConfig::default()).unwrap();
    let risk = RiskEngine::new();

    const MAKER_ID: i64 = 1;
    const TAKER_ID: i64 = 2;
    risk.initialize_account(MAKER_ID, 10_000_000 * 1_000_000); // maker has plenty
    risk.initialize_account(TAKER_ID, TAKER_BALANCE);

    // ── Phase 1: market maker places resting sell orders ─────────────────
    // Two asks: 100_000 lots at $50,000 and 50_000 lots at $51,000.
    let ask1 = Order::new(101, Side::Sell, ENTRY_TICKS, QTY_LOTS, TimeInForce::GTC, 0);
    let ask2 = Order::new(102, Side::Sell, 5_100_000, 50_000, TimeInForce::GTC, 0);
    me.place_order(ask1).unwrap();
    me.place_order(ask2).unwrap();

    // ── Phase 2: taker places crossing buy order ──────────────────────────
    // Buy 100_000 lots at $50,000 — fully fills against ask1.
    let taker_buy = Order::new(201, Side::Buy, ENTRY_TICKS, QTY_LOTS, TimeInForce::GTC, 0);
    let result = me.place_order(taker_buy).unwrap();
    assert_eq!(
        result.filled_lots, QTY_LOTS,
        "taker order should be fully filled"
    );
    assert_eq!(result.fills.len(), 1, "should have one fill leg");
    let (_maker_oid, fill_ticks, fill_lots) = result.fills[0];
    assert_eq!(fill_ticks, ENTRY_TICKS);
    assert_eq!(fill_lots, QTY_LOTS);

    // ── Phase 3: register fill in risk engine ────────────────────────────
    // In production, desk_server.rs does check_and_reserve_margin before
    // submitting the order, so margin is already reserved when the fill arrives.
    risk.check_and_reserve_margin(TAKER_ID, IM).unwrap();
    // Taker is the buyer (side=0=Long).
    risk.on_fill(
        TAKER_ID,
        btc_sym(),
        Side::Buy,
        fill_ticks as i64,
        fill_lots as i64,
        IM,
        SCALE,
        LEV,
        MBPS,
        0,
    );

    // ── CHECK A: positions and balances after open ────────────────────────
    // In production this state is also persisted to PostgreSQL via pg-writer
    // (PersistEvent::BatchSettleTrade). Here we verify the in-memory source of truth.
    {
        let pos = risk
            .positions
            .get(&risk.legacy_key(TAKER_ID, btc_sym()))
            .expect("Phase 3: position must exist");
        assert_eq!(pos.side, PositionSide::Long, "long position");
        assert_eq!(pos.qty_lots, QTY_LOTS, "qty");
        assert_eq!(pos.entry_price_ticks, ENTRY_TICKS, "entry price");
        assert_eq!(pos.initial_margin, IM, "initial margin");
        assert_eq!(pos.maintenance_margin, MM, "maintenance margin");
        assert_eq!(pos.liquidation_price_ticks, LIQ_TICKS, "liq price");
        assert_eq!(pos.bankruptcy_price_ticks, BKRPT_TICKS, "bankruptcy price");
        assert_eq!(pos.unrealized_pnl, 0, "upnl=0 at open (mark=entry)");
        drop(pos);

        let acct = risk.accounts.get(&TAKER_ID).unwrap();
        // After reserve + fill:
        //   available = TAKER_BALANCE - IM = 55_000 - 50_000 = 5_000
        //   order_margin = 0 (consumed by on_fill: moved to used)
        //   used_margin  = IM = 50_000
        assert_eq!(
            acct.available_margin.load(Relaxed),
            TAKER_BALANCE - IM,
            "available after open"
        );
        assert_eq!(
            acct.order_margin.load(Relaxed),
            0,
            "order_margin after fill"
        );
        assert_eq!(acct.used_margin, IM, "used_margin = IM");
        assert_eq!(acct.unrealized_pnl, 0, "upnl=0");
        assert_eq!(acct.maintenance_margin, MM, "account MM");
        assert_eq!(acct.equity, TAKER_BALANCE, "equity = full balance at open");
        assert_eq!(acct.status, RiskStatus::Normal, "status Normal");
    }

    // ── Phase 4: drive mark price toward $44,000 ─────────────────────────
    // EWMA α=0.1 → after ~22 calls mark drops below ~4_475_000 and
    // equity < MM triggers liquidation.
    // The first mark update takes the price as is: mark the entry price
    // first so the EWMA drifts down from there.
    risk.update_mark_price(btc_sym(), ENTRY_TICKS, SCALE);
    let mut mark_at_trigger = 0i64;
    let mut equity_at_trigger = 0i64;
    for _ in 0..40 {
        risk.update_mark_price(btc_sym(), 4_400_000, SCALE);
        let acct = risk.accounts.get(&TAKER_ID).unwrap();
        if acct.equity <= acct.maintenance_margin {
            mark_at_trigger = *risk.mark_prices.get(&btc_sym()).unwrap();
            equity_at_trigger = acct.equity;
            break;
        }
    }
    assert!(
        mark_at_trigger > 0,
        "mark price should have dropped enough to trigger liquidation"
    );

    // ── CHECK B: account state just before risk tick ──────────────────────
    {
        let acct = risk.accounts.get(&TAKER_ID).unwrap();
        let pos = risk.positions.get(&risk.legacy_key(TAKER_ID, btc_sym())).unwrap();

        // Mark price is below liq_price — position is underwater.
        assert!(
            mark_at_trigger < LIQ_TICKS,
            "mark {} should be below liq {} when liquidation triggers",
            mark_at_trigger,
            LIQ_TICKS
        );
        // unrealized_pnl is negative and dragged equity below MM.
        assert!(acct.unrealized_pnl < 0, "upnl must be negative");
        assert!(pos.unrealized_pnl < 0, "position upnl matches");
        assert!(
            equity_at_trigger <= MM,
            "equity {} <= MM {}",
            equity_at_trigger,
            MM
        );
        // used_margin still intact (position not yet closed).
        assert_eq!(acct.used_margin, IM, "used_margin unchanged while holding");
        // Status still Normal — risk tick is what changes it.
        assert_eq!(acct.status, RiskStatus::Normal);
    }

    // ── Phase 5: run_risk_tick emits LiquidationEvent ─────────────────────
    let events = risk.run_risk_tick();
    assert_eq!(events.len(), 1, "should emit exactly one liquidation event");
    let evt = &events[0];
    assert_eq!(evt.user_id, TAKER_ID, "event user_id");
    assert_eq!(evt.instrument_id, btc_sym(), "event instrument");
    assert_eq!(evt.side, PositionSide::Long, "event side");
    assert_eq!(evt.qty_lots, QTY_LOTS, "event qty");
    // The liq_price_ticks in the event is what the system computed at open
    // and stored on the position — it should match our formula.
    assert_eq!(
        evt.liq_price_ticks, LIQ_TICKS,
        "liq_price_ticks in event: expected {}  ($45,025), got {}",
        LIQ_TICKS, evt.liq_price_ticks
    );

    {
        let acct = risk.accounts.get(&TAKER_ID).unwrap();
        assert_eq!(acct.status, RiskStatus::LiquidationPending);
    }

    // ── Phase 6: desk_server sends liquidation market order ───────────────
    // (In production: tick task sets Liquidating, then places IOC market order.)
    if let Some(mut acct) = risk.accounts.get_mut(&TAKER_ID) {
        acct.status = RiskStatus::Liquidating;
    }

    // The liquidation order fills at $46,000 — above liq_price $45,025.
    // Exchange captures the spread; user is settled at liq_price (worse for user).
    let actual_fill_ticks: i64 = 4_600_000; // $46,000
    // liq_price from the event is passed to on_fill as liq_price_ticks.
    let liq_price_ticks: i64 = evt.liq_price_ticks;

    // Realized PnL at settlement price (liq_price):
    //   pnl = (liq_price - entry) × qty / scale
    //       = (4_502_500 - 5_000_000) × 100_000 / 1_000_000
    //       = -497_500 × 100 = -49_750 cents  (-$497.50)
    // ×1e6 → atoms (S2), mirroring the engine's settlement math.
    let realized_pnl: i64 = (liq_price_ticks - ENTRY_TICKS) * QTY_LOTS / SCALE * 1_000_000;
    assert_eq!(
        realized_pnl,
        -49_750 * 1_000_000,
        "pre-computed realized PnL"
    );

    // Insurance fund = (actual_fill - liq_price) × qty / scale (sell side, sign=+1)
    //   = (4_600_000 - 4_502_500) × 100_000 / 1_000_000
    //   = 97_500 × 100 = 9_750 cents  ($97.50)
    let expected_insurance: i64 =
        (actual_fill_ticks - liq_price_ticks) * QTY_LOTS / SCALE * 1_000_000;
    assert_eq!(
        expected_insurance,
        9_750 * 1_000_000,
        "pre-computed insurance fund credit"
    );

    // fill_margin = 0: no margin was reserved for the system-generated liquidation order.
    risk.on_fill(
        TAKER_ID,
        btc_sym(),
        Side::Sell,
        actual_fill_ticks,
        QTY_LOTS,
        0,
        SCALE,
        LEV,
        MBPS,
        liq_price_ticks,
    );

    // ── CHECK C: post-liquidation state ───────────────────────────────────
    // In production, pg-writer persists the closed position and updated balance.
    {
        // Position must be gone.
        assert!(
            risk.positions.get(&risk.legacy_key(TAKER_ID, btc_sym())).is_none(),
            "position should be removed after liquidation close"
        );

        let acct = risk.accounts.get(&TAKER_ID).unwrap();

        // Status resets to Normal so run_risk_tick can re-evaluate on next tick.
        assert_eq!(
            acct.status,
            RiskStatus::Normal,
            "status reset to Normal after liq close"
        );

        // No open position → no used margin, no unrealized PnL.
        assert_eq!(acct.used_margin, 0, "used_margin = 0 after close");
        assert_eq!(acct.unrealized_pnl, 0, "upnl = 0 after close");

        // available = prev_available + fill_margin(0) + released_used_margin(IM) + realized_pnl
        //           = (TAKER_BALANCE - IM) + 0 + IM + realized_pnl
        //           = TAKER_BALANCE + realized_pnl
        //           = 55_000 + (-49_750) = 5_250 cents  ($52.50)
        let expected_available = (TAKER_BALANCE - IM) + IM + realized_pnl; // 5_250
        assert_eq!(
            acct.available_margin.load(Relaxed),
            expected_available.max(0),
            "available_margin after liq: expected {} (${})",
            expected_available,
            expected_available / 100_000_000 // atoms → USDT for the message
        );

        // Equity = available + 0 + 0 + 0 = 5_250.
        assert_eq!(acct.equity, expected_available.max(0), "equity after close");

        // order_margin still 0 throughout.
        assert_eq!(acct.order_margin.load(Relaxed), 0, "order_margin = 0");

        // Insurance fund captures the fill-vs-liq-price spread.
        assert_eq!(
            risk.insurance_fund(),
            expected_insurance,
            "insurance fund: expected {} ({} fill - {} liq) × qty / scale",
            expected_insurance,
            actual_fill_ticks,
            liq_price_ticks
        );
    }
}

// ── B2: stale-equity guard ────────────────────────────────────────────────

/// B2 fix: run_risk_tick skips accounts whose mark_price_ever_updated is false.
/// Without the fix, a freshly hydrated account with a large unrealized loss
/// (stale equity) would be immediately liquidated before the mark price arrives.
#[test]
fn hydrate_guard_prevents_false_liquidation() {
    let engine = RiskEngine::new();
    let uid = 77i64;
    // Fund tightly so the account WOULD trigger liquidation if checked at stale equity.
    engine.initialize_account(uid, 52_600 * A);
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    // Open a short position (entry == mark → unrealized_pnl == 0 at open).
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Manually corrupt equity to simulate a stale (negative) value as would
    // happen right after hydration from a DB snapshot, before update_mark_price.
    if let Some(mut acct) = engine.accounts.get_mut(&uid) {
        acct.unrealized_pnl = -500_000 * A; // huge loss on paper
        use std::sync::atomic::Ordering::Relaxed;
        acct.equity = acct.available_margin.load(Relaxed)
            + acct.order_margin.load(Relaxed)
            + acct.used_margin
            + acct.unrealized_pnl;
    }
    // mark_price_ever_updated is still false (no update_mark_price called).

    // run_risk_tick MUST return empty — the guard protects unhydrated accounts.
    let events = engine.run_risk_tick();
    assert!(
        events.is_empty(),
        "B2: stale account must not trigger liquidation before first mark update"
    );
}

// ── B3: liq fill order_margin conservation ───────────────────────────────

/// The user's settlement and the insurance spread together equal a close
/// at the matching price, before accounting for the counterparty.
#[test]
fn test_liq_fill_conservation() {
    use std::sync::atomic::Ordering::Relaxed;
    let (engine, uid) = setup_with_reserved(500_000 * A);
    // Open long at $50,000.
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    if let Some(mut acct) = engine.accounts.get_mut(&uid) {
        acct.status = RiskStatus::Liquidating;
    }

    // Capture equity before liq fill.
    let eq_before = {
        let acct = engine.accounts.get(&uid).unwrap();
        acct.available_margin.load(Relaxed)
            + acct.order_margin.load(Relaxed)
            + acct.used_margin
            + acct.unrealized_pnl
    };

    // Liquidation fill: fill_margin_atoms = 0 (no reservation), liq_price_ticks set.
    let liq_ticks = 4_900_000i64;
    let fill_ticks = 4_980_000i64;
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        fill_ticks,
        QTY_LOTS,
        0,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        liq_ticks,
    );

    let acct = engine.accounts.get(&uid).unwrap();
    let eq_after = acct.available_margin.load(Relaxed)
        + acct.order_margin.load(Relaxed)
        + acct.used_margin
        + acct.unrealized_pnl;

    let actual_close_pnl = calc::calc_notional_atoms(fill_ticks, QTY_LOTS, NOTIONAL_SCALE)
        - calc::calc_notional_atoms(PRICE_TICKS, QTY_LOTS, NOTIONAL_SCALE);
    assert_eq!(
        eq_after + engine.insurance_fund(),
        eq_before + actual_close_pnl,
    );
}

// ── A4: close+flip margin conservation ───────────────────────────────────

/// A4 fix: available + order_margin + used_margin is unchanged across a
/// close+flip fill (the dust from integer division must not be lost).
#[test]
fn flip_margin_conservation() {
    use std::sync::atomic::Ordering::Relaxed;
    let (engine, uid) = make_engine_with_account(10_000_000 * A);

    // Reserve and open a long 100k lots at $50,000.
    engine.check_and_reserve_margin(uid, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    // Reserve margin for a sell 150k lots (closes 100k long and opens 50k short).
    // Use an odd qty (150_001) to provoke integer dust in flip_margin computation.
    let flip_qty = 150_001i64;
    let flip_margin = MARGIN_ATOMS * flip_qty / QTY_LOTS;
    engine.check_and_reserve_margin(uid, flip_margin).unwrap();

    let acct_before = engine.accounts.get(&uid).unwrap();
    let eq_before = acct_before.available_margin.load(Relaxed)
        + acct_before.order_margin.load(Relaxed)
        + acct_before.used_margin;
    drop(acct_before);

    // Flip: sell 150_001 lots → close 100k long, open 50_001 short.
    engine.on_fill(
        uid,
        btc_sym(),
        Side::Sell,
        PRICE_TICKS,
        flip_qty,
        flip_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let acct_after = engine.accounts.get(&uid).unwrap();
    let eq_after = acct_after.available_margin.load(Relaxed)
        + acct_after.order_margin.load(Relaxed)
        + acct_after.used_margin;
    drop(acct_after);

    assert_eq!(
        eq_before, eq_after,
        "A4: available+order+used must be unchanged across a flip (before={} after={})",
        eq_before, eq_after
    );
}

/// Open a 1000-lot long at 1_000_000 ticks (notional 1000·A, margin 100·A
/// at 10x) on a 1000·A account, move the mark to `mark_ticks`, snapshot,
/// and restore into a fresh engine the way the OMS hydrate does: account
/// from the snapshot, position from its persisted essentials (mark back at
/// entry, uPnL 0). Returns the restored engine.
fn restart_with_mark(mark_ticks: i64) -> Arc<RiskEngine> {
    let sym = btc_sym();
    let (a, uid) = make_engine_with_account(1000 * A);
    a.check_and_reserve_margin(uid, 100 * A).unwrap();
    a.on_fill(
        uid,
        sym,
        Side::Buy,
        1_000_000,
        1_000,
        100 * A,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    a.force_mark_price_for_test(sym, mark_ticks);
    a.update_mark_price(sym, mark_ticks, NOTIONAL_SCALE);
    let snap = a.account_snapshot(uid).unwrap();

    let b = RiskEngine::new();
    b.accounts.insert(
        uid,
        restore_account(
            snap.user_id,
            snap.equity,
            snap.used_margin,
            snap.order_margin,
            Some(snap.cash),
            snap.version,
            snap.status,
        ),
    );
    let mut pos = a.positions.get(&a.legacy_key(uid, sym)).unwrap().clone();
    pos.mark_price_ticks = pos.entry_price_ticks;
    pos.unrealized_pnl = 0;
    b.positions.insert(b.legacy_key(uid, sym), pos);
    b.index_position((uid, sym, MarginKind::Cross));
    // The EWMA mark is not persisted; pin it to the pre-restart value.
    b.force_mark_price_for_test(sym, mark_ticks);
    b
}

#[test]
fn hydrated_available_excludes_unrealized_profit() {
    let b = restart_with_mark(1_050_000); // uPnL +50·A
    let acct = b.accounts.get(&42).unwrap();
    assert_eq!(acct.available_margin.load(Ordering::Relaxed), 900 * A);
    drop(acct);
    b.update_mark_price(btc_sym(), 1_050_000, NOTIONAL_SCALE);
    let acct = b.accounts.get(&42).unwrap();
    assert_eq!(acct.equity, 1050 * A);
    assert_eq!(acct.available_margin.load(Ordering::Relaxed), 900 * A);
}

#[test]
fn hydrated_available_counts_unrealized_loss_once() {
    let b = restart_with_mark(950_000); // uPnL -50·A
    b.update_mark_price(btc_sym(), 950_000, NOTIONAL_SCALE);
    let acct = b.accounts.get(&42).unwrap();
    assert_eq!(acct.equity, 950 * A);
    assert_eq!(acct.available_margin.load(Ordering::Relaxed), 900 * A);
}

#[test]
fn hydrate_values_uses_cash_and_falls_back_for_legacy_rows() {
    // cash 1000, equity 1050 (uPnL +50), used 100, order 10
    assert_eq!(hydrate_values(Some(1000), 1050, 100, 10), (1000, 890));
    // Legacy row without cash: the old formula, uPnL folded into available.
    assert_eq!(hydrate_values(None, 1050, 100, 10), (1050, 940));
}

#[test]
fn account_snapshot_bumps_version_and_restore_keeps_it() {
    let (engine, uid) = make_engine_with_account(500);
    assert_eq!(engine.account_snapshot(uid).unwrap().version, 1);
    let snap = engine.account_snapshot(uid).unwrap();
    assert_eq!(snap.version, 2);
    assert_eq!(snap.cash, 500);
    let restored = restore_account(uid, 500, 0, 0, Some(500), snap.version, snap.status);
    assert_eq!(restored.version.load(Ordering::Relaxed), 2);
}

#[test]
fn rebuild_order_margin_moves_available_by_the_difference() {
    let engine = RiskEngine::new();
    engine.accounts.insert(
        7,
        restore_account(7, 1000, 100, 300, Some(1000), 4, RiskStatus::Normal),
    );
    assert!(engine.rebuild_order_margin(7, 120));
    let view = engine.stored_account_view(7).unwrap();
    assert_eq!((view.order_margin, view.available), (120, 780));
    assert!(!engine.rebuild_order_margin(7, 120), "unchanged");
    assert!(!engine.rebuild_order_margin(8, 0), "unknown user");
    assert_eq!(engine.account_snapshot(7).unwrap().version, 5);
}

/// Snapshots race the hot path on `order_margin`. With order_margin only
/// growing (reserve-only), a snapshot with a higher version must never
/// show a smaller order_margin — otherwise a stale frame wins in PG.
#[test]
fn snapshot_version_orders_concurrent_order_margin() {
    use std::sync::atomic::AtomicBool;
    const RESERVES: i64 = 200_000;
    let (engine, uid) = make_engine_with_account(RESERVES);
    let done = Arc::new(AtomicBool::new(false));
    let snappers: Vec<_> = (0..2)
        .map(|_| {
            let (engine, done) = (engine.clone(), done.clone());
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while !done.load(Ordering::Relaxed) {
                    let s = engine.account_snapshot(uid).unwrap();
                    seen.push((s.version, s.order_margin));
                }
                seen
            })
        })
        .collect();
    let reserver = {
        let engine = engine.clone();
        std::thread::spawn(move || {
            for _ in 0..RESERVES {
                engine.check_and_reserve_margin(uid, 1).unwrap();
            }
        })
    };
    reserver.join().unwrap();
    done.store(true, Ordering::Relaxed);
    let mut all: Vec<(u64, i64)> = snappers
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    all.sort_unstable();
    for w in all.windows(2) {
        assert!(
            w[1].1 >= w[0].1,
            "version {} shows order_margin {} older than version {}'s {}",
            w[1].0,
            w[1].1,
            w[0].0,
            w[0].1
        );
    }
}

// ── Fills conserve equity whatever the order had reserved ────────────────

fn margin_parts(engine: &RiskEngine, user_id: i64) -> (i64, i64, i64, i64) {
    use std::sync::atomic::Ordering::Relaxed;
    let a = engine.accounts.get(&user_id).unwrap();
    (
        a.available_margin.load(Relaxed),
        a.order_margin.load(Relaxed),
        a.used_margin,
        a.equity,
    )
}

/// An opening fill that needs more margin than was reserved takes the
/// shortfall from available; nothing is created.
#[test]
fn opening_fill_above_the_reservation_conserves_equity() {
    let (engine, user) = make_engine_with_account(100_000 * A);
    let (reserved, fill_margin) = (4_750 * A, 5_000 * A);
    engine.check_and_reserve_margin(user, reserved).unwrap();
    engine.on_fill(
        user,
        btc_sym(),
        Side::Sell,
        50_000,
        1_000_000,
        fill_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let (available, order_margin, used, equity) = margin_parts(&engine, user);
    assert_eq!(equity, 100_000 * A);
    assert_eq!(engine.accounts.get(&user).unwrap().cash(), 100_000 * A);
    assert_eq!((order_margin, used), (0, fill_margin));
    assert_eq!(available, 100_000 * A - fill_margin);
}

/// A closing fill above its reservation returns only what was reserved.
#[test]
fn closing_fill_above_the_reservation_conserves_equity() {
    let (engine, user) = make_engine_with_account(100_000 * A);
    engine.check_and_reserve_margin(user, 5_000 * A).unwrap();
    engine.on_fill(
        user,
        btc_sym(),
        Side::Buy,
        50_000,
        1_000_000,
        5_000 * A,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    let (reserved, fill_margin) = (4_750 * A, 5_000 * A);
    engine.check_and_reserve_margin(user, reserved).unwrap();
    // Closed at the entry price: no realised PnL.
    engine.on_fill(
        user,
        btc_sym(),
        Side::Sell,
        50_000,
        1_000_000,
        fill_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    assert_eq!(
        margin_parts(&engine, user),
        (100_000 * A, 0, 0, 100_000 * A)
    );
}

/// A fill takes order margin from its own order only: another order's
/// reservation on the account stays whole.
#[test]
fn fill_above_its_reservation_leaves_other_orders_reserved() {
    let (engine, user) = make_engine_with_account(100_000 * A);
    let (other, reserved, fill_margin) = (3_000 * A, 4_750 * A, 5_000 * A);
    engine.check_and_reserve_margin(user, other).unwrap();
    engine.check_and_reserve_margin(user, reserved).unwrap();
    engine.on_fill_reserved(
        user,
        btc_sym(),
        Side::Sell,
        50_000,
        1_000_000,
        fill_margin,
        reserved,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let (available, order_margin, used, equity) = margin_parts(&engine, user);
    assert_eq!(
        (order_margin, used, equity),
        (other, fill_margin, 100_000 * A)
    );
    assert_eq!(available, 100_000 * A - other - fill_margin);
}

/// A fill below the reservation leaves the rest reserved; the terminal
/// release returns it once and a repeated release returns nothing.
#[test]
fn terminal_fill_below_the_reservation_releases_the_rest_once() {
    let (engine, user) = make_engine_with_account(100_000 * A);
    let (reserved, fill_margin) = (5_000 * A, 4_750 * A);
    engine.check_and_reserve_margin(user, reserved).unwrap();
    engine.on_fill_reserved(
        user,
        btc_sym(),
        Side::Buy,
        47_500,
        1_000_000,
        fill_margin,
        fill_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    assert_eq!(margin_parts(&engine, user).1, reserved - fill_margin);

    assert_eq!(
        engine.release_order_margin(user, reserved - fill_margin),
        reserved - fill_margin
    );
    assert_eq!(engine.release_order_margin(user, reserved - fill_margin), 0);
    let (available, order_margin, used, equity) = margin_parts(&engine, user);
    assert_eq!((order_margin, used, equity), (0, fill_margin, 100_000 * A));
    assert_eq!(available, 100_000 * A - fill_margin);
}

/// A liquidation fill reserved nothing and consumes no order margin.
#[test]
fn liquidation_fill_leaves_order_margin_alone() {
    let (engine, user) = make_engine_with_account(100_000 * A);
    engine.check_and_reserve_margin(user, 5_000 * A).unwrap();
    engine.on_fill(
        user,
        btc_sym(),
        Side::Buy,
        50_000,
        1_000_000,
        5_000 * A,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    engine.check_and_reserve_margin(user, 3_000 * A).unwrap();
    engine.on_fill(
        user,
        btc_sym(),
        Side::Sell,
        50_000,
        1_000_000,
        0,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        50_000,
    );

    assert_eq!(
        margin_parts(&engine, user),
        (97_000 * A, 3_000 * A, 0, 100_000 * A)
    );
}

/// A close+flip at the entry price books no PnL, so equity stays put even
/// when the flip's share of the fill margin does not divide evenly.
#[test]
fn flip_with_uneven_margin_split_creates_no_equity() {
    let (engine, user) = make_engine_with_account(100_000 * A);
    engine.check_and_reserve_margin(user, 2_000 * A).unwrap();
    engine.on_fill(
        user,
        btc_sym(),
        Side::Buy,
        50_000,
        2,
        2_000 * A,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    // Sell 3 against a long of 2: the new short of 1 keeps 7·A/3 of the
    // fill's margin (rounded down); the rest goes back to available.
    let fill_margin = 7 * A + 1;
    engine.check_and_reserve_margin(user, fill_margin).unwrap();
    engine.on_fill(
        user,
        btc_sym(),
        Side::Sell,
        50_000,
        3,
        fill_margin,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );

    let (available, order_margin, used, equity) = margin_parts(&engine, user);
    assert_eq!(equity, 100_000 * A);
    assert_eq!((order_margin, used), (0, fill_margin / 3));
    assert_eq!(available, 100_000 * A - fill_margin / 3);
}

// ── A liquidation that never ran is retried ─────────────────────────────

/// A thin long, marked down until the tick emits its liquidation.
fn liquidated_once() -> (Arc<RiskEngine>, i64) {
    let engine = RiskEngine::new();
    engine.initialize_account(1, 60_000 * A);
    engine.check_and_reserve_margin(1, MARGIN_ATOMS).unwrap();
    engine.on_fill(
        1,
        btc_sym(),
        Side::Buy,
        PRICE_TICKS,
        QTY_LOTS,
        MARGIN_ATOMS,
        NOTIONAL_SCALE,
        LEVERAGE,
        MAINT_BPS,
        0,
    );
    for _ in 0..200 {
        // −$590 on 0.1 BTC: equity $10, under the $25 maintenance, above 0.
        engine.update_mark_price(btc_sym(), 4_410_000, NOTIONAL_SCALE);
        if !engine.run_risk_tick().is_empty() {
            return (engine, 1);
        }
    }
    panic!("never liquidated");
}

/// The liquidation order was cancelled, refused or never sent: re-arming
/// the account makes the next tick emit it again. (LiquidationPending
/// would not: the tick emits only on entering it.)
#[test]
fn rearmed_liquidation_is_emitted_again() {
    let (engine, uid) = liquidated_once();
    assert!(
        engine.run_risk_tick().is_empty(),
        "emitted only on entering LiquidationPending"
    );
    engine.set_account_status(uid, RiskStatus::Liquidating);
    assert!(engine.run_risk_tick().is_empty(), "an order is in flight");

    assert!(engine.rearm_liquidation(uid));
    assert_ne!(
        engine.accounts.get(&uid).unwrap().status,
        RiskStatus::Normal,
        "transfers stay refused"
    );
    assert_eq!(engine.run_risk_tick().len(), 1);
    assert!(
        !engine.rearm_liquidation(uid),
        "only a Liquidating account is re-armed"
    );
}

/// No liquidation order survives a restart (they are IOC): a restored
/// Liquidating or LiquidationPending account is re-armed, so the tick
/// re-evaluates it once marks arrive instead of skipping it for ever.
#[test]
fn restored_liquidation_states_are_rearmed() {
    for status in [RiskStatus::Liquidating, RiskStatus::LiquidationPending] {
        let acct = restore_account(1, 100, 0, 0, Some(100), 1, status);
        assert_eq!(acct.status, RiskStatus::MarginCall);
    }
    let acct = restore_account(1, 100, 0, 0, Some(100), 1, RiskStatus::Bankruptcy);
    assert_eq!(acct.status, RiskStatus::Bankruptcy);
}

#[test]
fn final_forced_close_pays_flat_account_deficit_from_fund() {
    use std::sync::atomic::Ordering::Relaxed;
    let (engine, uid) = make_engine_with_account(10);
    let sym = btc_sym();
    engine.check_and_reserve_margin(uid, 10).unwrap();
    engine.on_fill(uid, sym, Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    // Actual loss 30, user can pay 10. The fund pays 5 of execution
    // spread and the remaining 15 deficit at the settlement price.
    engine.on_fill(uid, sym, Side::Sell, 70, 1, 0, NOTIONAL_SCALE, 10, 50, 75);
    let account = engine.accounts.get(&uid).unwrap();
    assert_eq!(account.equity, 0);
    assert_eq!(account.available_margin.load(Relaxed), 0);
    assert_eq!(engine.insurance_fund(), -20);
}

#[test]
fn external_liquidation_keeps_margin_call_admission_and_releases_recovered_account() {
    let (engine, uid) = make_engine_with_account(100);
    engine.on_fill(uid, btc_sym(), Side::Buy, 1_000, 1, 100, NOTIONAL_SCALE, 10, 100, 0);
    engine.set_mark_price(btc_sym(), 913, NOTIONAL_SCALE);
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&uid).unwrap().status, RiskStatus::MarginCall);
    engine.set_mark_price(btc_sym(), 920, NOTIONAL_SCALE);
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&uid).unwrap().status, RiskStatus::Normal);

    engine.set_account_status(uid, RiskStatus::Liquidating);
    assert!(engine.rearm_liquidation(uid));
    engine.transfer_in(uid, 100, |_| {}).unwrap();
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&uid).unwrap().status, RiskStatus::Normal);
}

#[test]
fn external_admission_refuses_new_exposure_before_liquidation_command_arrives() {
    let (engine, uid) = make_engine_with_account(100);
    engine.on_fill(uid, btc_sym(), Side::Buy, 1_000, 1, 100, NOTIONAL_SCALE, 10, 100, 0);
    for mark in [910, 895] {
        engine.set_mark_price(btc_sym(), mark, NOTIONAL_SCALE);
        engine.update_external_admission();
        assert_eq!(engine.check_and_reserve_margin(uid, 1), Err(lightning_model::OrderReason::AccountRestricted));
    }
    engine.transfer_in(uid, 150, |_| {}).unwrap();
    engine.update_external_admission();
    assert_eq!(engine.check_and_reserve_margin(uid, 1), Ok(1));
}

#[test]
fn isolated_forced_close_protects_free_cash_and_charges_only_the_shortfall() {
    use std::sync::atomic::Ordering::Relaxed;
    let (engine, uid) = make_engine_with_account(1_000);
    engine.set_isolated_markets([(uid, btc_sym())]).unwrap();
    engine.check_and_reserve_margin(uid, 10).unwrap();
    engine.on_fill(uid, btc_sym(), Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    // Loss 30; the BTC collateral bears 10, and 990 cross cash stays intact.
    engine.on_fill(uid, btc_sym(), Side::Sell, 70, 1, 0, NOTIONAL_SCALE, 10, 50, 75);
    let acct = engine.accounts.get(&uid).unwrap();
    assert_eq!(acct.equity, 990);
    assert_eq!(acct.available_margin.load(Relaxed), 990);
    assert_eq!(engine.insurance_fund(), -20);
}

#[test]
fn final_cross_deficit_cannot_spend_a_remaining_isolated_positions_collateral() {
    let (engine, uid) = make_engine_with_account(110);
    engine.set_isolated_markets([(uid, eth_sym())]).unwrap();
    engine.on_fill(uid, btc_sym(), Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    engine.on_fill(uid, eth_sym(), Side::Buy, 1_000, 1, 100, NOTIONAL_SCALE, 10, 50, 0);
    engine.on_fill(uid, btc_sym(), Side::Sell, 70, 1, 0, NOTIONAL_SCALE, 10, 50, 75);
    assert_eq!(engine.accounts.get(&uid).unwrap().cash(), 100);
    assert_eq!(engine.insurance_fund(), -20);
}

#[test]
fn isolated_maintenance_breach_restricts_admission_with_healthy_total_equity() {
    let (engine, uid) = make_engine_with_account(1_000);
    engine.set_isolated_markets([(uid, btc_sym())]).unwrap();
    engine.on_fill(uid, btc_sym(), Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 100, 0);
    engine.set_mark_price(btc_sym(), 91, NOTIONAL_SCALE);
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&uid).unwrap().status, RiskStatus::LiquidationPending);
    engine.set_mark_price(btc_sym(), 95, NOTIONAL_SCALE);
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&uid).unwrap().status, RiskStatus::Normal);
}

#[test]
fn isolated_profit_cannot_increase_transferable_cross_cash() {
    let (engine, uid) = make_engine_with_account(1_000);
    engine.set_isolated_markets([(uid, eth_sym())]).unwrap();
    for symbol in [btc_sym(), eth_sym()] {
        engine.on_fill(uid, symbol, Side::Buy, 500, 1, 50, NOTIONAL_SCALE, 10, 50, 0);
    }
    engine.set_mark_price(btc_sym(), 480, NOTIONAL_SCALE);
    engine.set_mark_price(eth_sym(), 550, NOTIONAL_SCALE);
    assert_eq!(engine.account_view(uid).unwrap().transferable, 880);
    assert_eq!(engine.stored_account_view(uid).unwrap().transferable, 880);
    assert!(engine.transfer_out(uid, 881, |_| {}).is_err());
}

#[test]
fn isolated_partial_close_uses_remaining_collateral_before_the_fund() {
    let (engine, uid) = make_engine_with_account(100);
    engine.set_isolated_markets([(uid, btc_sym())]).unwrap();
    engine.on_fill(uid, btc_sym(), Side::Buy, 100, 2, 10, NOTIONAL_SCALE, 20, 50, 0);
    engine.on_fill(uid, btc_sym(), Side::Sell, 92, 1, 0, NOTIONAL_SCALE, 20, 50, 0);
    assert_eq!(engine.insurance_fund(), 0);
    assert_eq!(engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap().initial_margin, 2);
    assert_eq!(engine.accounts.get(&uid).unwrap().cash(), 92);
    engine.on_fill(uid, btc_sym(), Side::Sell, 95, 1, 0, NOTIONAL_SCALE, 20, 50, 0);
    assert_eq!(engine.insurance_fund(), -3);
    assert_eq!(engine.accounts.get(&uid).unwrap().cash(), 90);
}

#[test]
fn isolated_flip_preserves_the_new_legs_margin() {
    let (engine, uid) = make_engine_with_account(1_000);
    engine.set_isolated_markets([(uid, btc_sym())]).unwrap();
    engine.on_fill(uid, btc_sym(), Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    engine.on_fill(uid, btc_sym(), Side::Sell, 70, 2, 14, NOTIONAL_SCALE, 10, 50, 0);
    assert_eq!(engine.insurance_fund(), -20);
    assert_eq!(engine.accounts.get(&uid).unwrap().cash(), 990);
    let new_leg = engine.positions.get(&engine.legacy_key(uid, btc_sym())).unwrap();
    assert_eq!((new_leg.side, new_leg.qty_lots, new_leg.initial_margin), (PositionSide::Short, 1, 7));
}

#[test]
fn terminal_ioc_remainder_tracks_only_the_surviving_leg() {
    let (engine, uid) = make_engine_with_account(100);
    let sym = btc_sym();
    engine.on_fill(uid, sym, Side::Buy, 100, 3, 30, NOTIONAL_SCALE, 10, 50, 0);
    engine.on_fill(uid, sym, Side::Sell, 91, 1, 0, NOTIONAL_SCALE, 10, 50, 91);
    engine.record_liquidation_remainder(uid, sym, PositionSide::Long, crate::risk::LiquidationRemainder { order_id: 42, qty_lots: 1 });
    let remainder = || engine.positions.get(&engine.legacy_key(uid, sym)).unwrap().liquidation_remainder;
    assert_eq!(remainder(), Some(crate::risk::LiquidationRemainder { order_id: 42, qty_lots: 1 }));
    engine.record_liquidation_remainder(uid, sym, PositionSide::Short, crate::risk::LiquidationRemainder { order_id: 43, qty_lots: 1 });
    assert_eq!(remainder(), Some(crate::risk::LiquidationRemainder { order_id: 42, qty_lots: 1 }));
    engine.on_fill(uid, sym, Side::Buy, 95, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    assert_eq!(remainder(), None);
}

#[test]
fn external_admission_uses_exact_cost_after_averaging_fills() {
    let (engine, uid) = make_engine_with_account(1);
    let symbol = btc_sym();
    for price in [100, 101] {
        engine.on_fill(uid, symbol, Side::Buy, price, 1, 1, NOTIONAL_SCALE, 10, 0, 0);
    }
    engine.set_mark_price(symbol, 100, NOTIONAL_SCALE);
    engine.update_external_admission();
    let account = engine.accounts.get(&uid).unwrap();
    assert_eq!(account.equity, 0);
    assert_eq!(account.status, RiskStatus::LiquidationPending);
}

#[test]
fn adl_preview_matches_the_booked_isolated_and_cross_closes() {
    for isolated in [false, true] {
        let (engine, uid) = make_engine_with_account(if isolated { 1_000 } else { 10 });
        let sym = btc_sym();
        if isolated {
            engine.set_isolated_markets([(uid, sym)]).unwrap();
        }
        engine.on_fill(uid, sym, Side::Buy, 100, 2, 10, NOTIONAL_SCALE, 10, 50, 0);
        for (price, qty) in [(93, 1), (80, 1)] {
            let before_fund = engine.insurance_fund();
            let preview = engine.preview_adl_close(uid, sym, PositionSide::Long, qty, price, true,
                NOTIONAL_SCALE, 50).unwrap();
            assert!(engine.preview_adl_close(uid, sym, PositionSide::Short, qty, price, true,
                NOTIONAL_SCALE, 50).is_none());
            let realized = engine.on_fill(uid, sym, Side::Sell, price, qty, 0, NOTIONAL_SCALE, 10, 50, price);
            let account = engine.accounts.get(&uid).unwrap();
            assert_eq!(preview.realized_pnl_atoms, realized);
            assert_eq!(preview.cash_atoms, account.cash());
            assert_eq!(preview.used_margin_atoms, account.used_margin);
            assert_eq!(preview.insurance_delta_atoms, engine.insurance_fund() - before_fund);
            assert_eq!(preview.remaining_position.map(|p| (p.qty_lots, p.initial_margin, p.cost_atoms)),
                engine.positions.get(&engine.legacy_key(uid, sym)).map(|p| (p.qty_lots, p.initial_margin, p.cost_atoms)));
        }
    }
}

#[test]
fn adl_pair_preview_conserves_cash_with_the_fund() {
    let (engine, bankrupt) = make_engine_with_account(10);
    let winner = bankrupt + 1;
    let symbol = btc_sym();
    engine.initialize_account(winner, 1_000);
    engine.on_fill(bankrupt, symbol, Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    engine.on_fill(winner, symbol, Side::Sell, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    let long = engine.preview_adl_close(bankrupt, symbol, PositionSide::Long, 1, 75, true,
        NOTIONAL_SCALE, 50).unwrap();
    let short = engine.preview_adl_close(winner, symbol, PositionSide::Short, 1, 75, false,
        NOTIONAL_SCALE, 50).unwrap();
    assert_eq!((long.cash_atoms, short.cash_atoms), (0, 1_025));
    assert_eq!((long.insurance_delta_atoms, short.insurance_delta_atoms), (-15, 0));
    assert_eq!(long.cash_atoms + short.cash_atoms + long.insurance_delta_atoms + short.insurance_delta_atoms, 1_010);
    assert!(long.remaining_position.is_none() && short.remaining_position.is_none());
    assert_eq!(engine.accounts.get(&bankrupt).unwrap().cash(), 10);
    assert_eq!(engine.accounts.get(&winner).unwrap().cash(), 1_000);
    assert_eq!(engine.insurance_fund(), 0);
}

#[test]
fn adl_reservation_blocks_mutations_and_only_its_own_resolution_releases_it() {
    use crate::risk::AdlReservation;
    let (engine, uid) = make_engine_with_account(1_000);
    engine.on_fill(uid, btc_sym(), Side::Buy, 100, 1, 10, NOTIONAL_SCALE, 10, 50, 0);
    engine.set_mark_price(btc_sym(), 100, NOTIONAL_SCALE);
    let first = AdlReservation { mode: lightning_model::MarginKind::Cross, instrument_id: btc_sym(), ioc_order_id: 3, bankrupt_epoch: 2,
        bankrupt_user_id: uid, bankrupt: true };
    let next = AdlReservation { ioc_order_id: 4, ..first };
    assert!(engine.try_reserve_adl_account(uid, first));
    assert!(!engine.try_reserve_adl_account(uid, next));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(engine.check_and_reserve_margin(uid, 1), Err(lightning_model::OrderReason::AccountRestricted));
    assert!(engine.transfer_in(uid, 1, |_| panic!("a held deposit emitted a snapshot")).is_err());
    assert!(engine.transfer_out(uid, 1, |_| {}).is_err());
    assert!(engine.release_adl_account(uid, first));
    assert!(engine.try_reserve_adl_account(uid, next));
    assert!(!engine.release_adl_account(uid, first));
    assert_eq!(engine.adl_reservation(uid), Some(next));
    assert!(engine.release_adl_account(uid, next));
    assert_eq!(engine.check_and_reserve_margin(uid, 1), Ok(1));
}

mod lazy_valuation {
    use super::*;

    /// Two engines with the same long position; one values eagerly, the other when read.
    fn pair() -> (Arc<RiskEngine>, Arc<RiskEngine>, i64) {
        let engines = [RiskEngine::new(), RiskEngine::new()];
        for engine in &engines {
            engine.initialize_account(7, 100_000 * A);
            engine.check_and_reserve_margin(7, 20_000 * A).unwrap();
            engine.on_fill(7, btc_sym(), Side::Buy, 5_000_000, 100_000, 20_000 * A, NOTIONAL_SCALE, LEVERAGE, MAINT_BPS, 0);
        }
        engines[1].enable_lazy_valuation(vec![(btc_sym(), NOTIONAL_SCALE)]);
        let [eager, lazy] = engines;
        (eager, lazy, 7)
    }

    #[test]
    fn a_mark_change_leaves_the_stored_values_and_the_view_still_follows_the_mark() {
        let (eager, lazy, uid) = pair();
        for engine in [&eager, &lazy] {
            engine.set_mark_price(btc_sym(), 4_900_000, NOTIONAL_SCALE);
        }
        assert_ne!(eager.accounts.get(&uid).unwrap().unrealized_pnl, 0);
        assert_eq!(lazy.accounts.get(&uid).unwrap().unrealized_pnl, 0, "lazy mode must not revalue on a mark change");
        let (e, l) = (eager.account_view(uid).unwrap(), lazy.account_view(uid).unwrap());
        assert_eq!((l.equity, l.unrealized_pnl, l.transferable), (e.equity, e.unrealized_pnl, e.transferable));
        let position = lazy.positions.get(&lazy.legacy_key(uid, btc_sym())).unwrap().clone();
        assert_eq!(lazy.position_at_mark(&position), (4_900_000, e.unrealized_pnl));
    }

    #[test]
    fn admission_follows_the_mark_at_order_entry_without_any_sweep() {
        let (_, lazy, uid) = pair();
        lazy.set_mark_price(btc_sym(), 5_000_000, NOTIONAL_SCALE);
        assert!(lazy.check_and_reserve_margin(uid, 1).is_ok());
        lazy.release_order_margin(uid, 1);
        // Down far enough that equity is below maintenance.
        lazy.set_mark_price(btc_sym(), 4_000_000, NOTIONAL_SCALE);
        assert_eq!(lazy.check_and_reserve_margin(uid, 1), Err(lightning_model::OrderReason::AccountRestricted));
        // The price recovers: the same user is admitted again, nothing else ran.
        lazy.set_mark_price(btc_sym(), 5_000_000, NOTIONAL_SCALE);
        assert!(lazy.check_and_reserve_margin(uid, 1).is_ok());
    }

    #[test]
    fn lazy_admission_equals_the_eager_sweep_over_a_price_walk() {
        let (eager, lazy, uid) = pair();
        let mut state = 99u64;
        for _ in 0..300 {
            state ^= state << 13; state ^= state >> 7; state ^= state << 17;
            let price = 3_800_000 + (state % 1_400_000) as i64;
            for engine in [&eager, &lazy] {
                engine.set_mark_price(btc_sym(), price, NOTIONAL_SCALE);
            }
            eager.update_external_admission();
            lazy.refresh_admission(uid);
            assert_eq!(eager.accounts.get(&uid).unwrap().status, lazy.accounts.get(&uid).unwrap().status, "price {price}");
        }
    }

    #[test]
    fn with_a_feed_admission_reads_the_atomic_slot_and_never_the_mark_maps() {
        use crate::risk::mark_snapshot::{FeedMarks, MarkClock};
        let engine = RiskEngine::new();
        let clock = MarkClock::new(std::time::Instant::now(), 100_000);
        let feed = Arc::new(FeedMarks::new([btc_sym()], clock));
        engine.attach_feed_marks(feed.clone()).unwrap();
        engine.enable_lazy_valuation(vec![(btc_sym(), NOTIONAL_SCALE)]);
        engine.initialize_account(7, 100_000 * A);
        engine.check_and_reserve_margin(7, 20_000 * A).unwrap();
        engine.on_fill(7, btc_sym(), Side::Buy, 5_000_000, 100_000, 20_000 * A, NOTIONAL_SCALE, LEVERAGE, MAINT_BPS, 0);
        let now = || clock.timestamp(std::time::Instant::now());
        // No quote yet: the account is guarded.
        assert_eq!(engine.check_and_reserve_margin(7, 1), Err(lightning_model::OrderReason::AccountRestricted));
        // A healthy quote, published to the slot only; the projection never ran.
        feed.snapshots.publish(btc_sym(), Some(5_000_000), now(), 1);
        assert_eq!(engine.mark_updated_symbols.len(), 0);
        assert!(engine.check_and_reserve_margin(7, 1).is_ok());
        engine.release_order_margin(7, 1);
        // The price falls below maintenance: refused with no projection and no sweep.
        feed.snapshots.publish(btc_sym(), Some(4_000_000), now(), 1);
        assert_eq!(engine.check_and_reserve_margin(7, 1), Err(lightning_model::OrderReason::AccountRestricted));
        // The feed withdraws the quote (dispute / upstream down): still guarded after recovery of the price only if eligible again.
        feed.snapshots.publish(btc_sym(), None, now(), 2);
        assert_eq!(engine.check_and_reserve_margin(7, 1), Err(lightning_model::OrderReason::AccountRestricted));
        feed.snapshots.publish(btc_sym(), Some(5_000_000), now(), 2);
        assert!(engine.check_and_reserve_margin(7, 1).is_ok());
    }
}

#[test]
fn account_controls_gate_new_risk_without_blocking_close_or_settlement() {
    use lightning_model::OrderReason::AccountRestricted;
    let (engine, uid) = make_engine_with_account(1000);
    engine.on_fill(uid, 1, Side::Buy, 100, 10, 0, NOTIONAL_SCALE, 10, 50, 0);
    let reserve = |leverage| engine.reserve_order(uid, 10, leverage, Some((1, Side::Buy)));
    let close = || engine.reserve_close(uid, 42, 1, Side::Sell, 5);
    engine.accounts.get_mut(&uid).unwrap().max_leverage = Some(5);
    assert_eq!(reserve(10), Err(AccountRestricted));
    assert_eq!(reserve(5), Ok(10));
    engine.accounts.get_mut(&uid).unwrap().close_only = true;
    assert_eq!(reserve(1), Err(AccountRestricted));
    assert_eq!(close(), Err(AccountRestricted));
    engine.release_order_margin(uid, 10);
    assert_eq!(close(), Ok(()));
    assert_eq!(close(), Err(AccountRestricted));
    engine.charge_fee(uid, 3);
    assert_eq!(engine.accounts.get(&uid).unwrap().equity, 997);
    engine.set_liquidation_blocked(uid, true);
    assert_eq!(close(), Err(AccountRestricted));
}

#[test]
fn fill_uses_posted_mark_for_open_add_partial_and_flip() {
    let (engine, uid) = make_engine_with_account(24 * 100_000_000);
    engine.set_mark_price(1, 8000, NOTIONAL_SCALE);
    let fill = |side, ticks, lots| engine.on_fill_reserved(
        uid, 1, side, ticks, lots, 0, 0, NOTIONAL_SCALE, 10, 50, 0);
    let check = |upnl| {
        let p = engine.positions.get(&engine.legacy_key(uid, 1)).unwrap();
        assert_eq!(p.mark_price_ticks, 8000);
        assert_eq!(p.unrealized_pnl, upnl);
        let s = engine.account_snapshot(uid).unwrap();
        assert_eq!(s.equity, s.cash + upnl);
    };
    fill(Side::Buy, 7900, 1_000_000);
    check(100_000_000);
    fill(Side::Buy, 8100, 1_000_000);
    check(0);
    fill(Side::Sell, 6200, 1_000_000);
    check(0);
    assert_eq!(engine.account_snapshot(uid).unwrap().cash, 600_000_000);
    fill(Side::Sell, 7900, 2_000_000);
    check(-100_000_000);
}

#[test]
fn reserved_close_lots_survive_partial_fills_and_block_conflicting_trades_and_adl() {
    use lightning_model::OrderReason;
    use crate::risk::AdlReservation;
    let (engine, uid) = make_engine_with_account(1000);
    engine.on_fill(uid, 1, Side::Buy, 8000, 10, 0, NOTIONAL_SCALE, 10, 50, 0);
    let close = |id, qty| engine.reserve_close(uid, id, 1, Side::Sell, qty);
    close(10, 6).unwrap();
    close(11, 4).unwrap();
    assert_eq!(engine.reserve_order(uid, 1, 10, Some((1, Side::Sell))), Err(OrderReason::AccountRestricted));
    let adl = AdlReservation { mode: lightning_model::MarginKind::Cross, instrument_id: 1, bankrupt_user_id: 11, bankrupt_epoch: 1, ioc_order_id: 9, bankrupt: false };
    assert!(!engine.try_reserve_adl_account(uid, adl));
    engine.on_fill(uid, 1, Side::Sell, 8000, 2, 0, NOTIONAL_SCALE, 10, 50, 0);
    engine.release_close(uid, 10, Some(2));
    assert_eq!(close(12, 1), Err(OrderReason::ReduceOnlyWouldIncrease));
    engine.release_close(uid, 10, None);
    close(12, 4).unwrap();
    engine.release_close(uid, 11, None);
    engine.release_close(uid, 12, None);
    assert!(engine.try_reserve_adl_account(uid, adl));
    assert_eq!(close(13, 1), Err(OrderReason::AccountRestricted));
}

#[test]
fn insured_ioc_collects_spread_and_deficit_once() {
    for isolated in [false, true] {
        let (engine, uid) = make_engine_with_account(if isolated { 1000 } else { 10 });
        let sym = btc_sym();
        if isolated { engine.set_isolated_markets([(uid, sym)]).unwrap(); }
        engine.on_fill(uid, sym, Side::Buy, 100, 2, 10, NOTIONAL_SCALE, 10, 50, 0);
        let worst = engine.preview_adl_close(uid, sym, PositionSide::Long, 2, 80, true,
            NOTIONAL_SCALE, 50).unwrap().insurance_delta_atoms;
        assert!(worst < 0);
        engine.begin_insured_ioc(uid, 42);
        for price in [81, 82] {
            engine.on_fill(uid, sym, Side::Sell, price, 1, 0, NOTIONAL_SCALE, 10, 50, 80);
        }
        assert_eq!(engine.insurance_fund(), 0);
        assert_eq!(engine.finish_insured_ioc(uid, 43), None);
        assert_eq!(engine.finish_insured_ioc(uid, 42), Some(worst + 3));
        assert_eq!(engine.finish_insured_ioc(uid, 42), None);
    }
}

#[test]
fn dual_margin_marks_limits_and_close_reservations_are_independent() {
    use lightning_model::MarginKind::{Cross, Isolated};
    use lightning_model::OrderReason;
    let (engine, uid) = make_engine_with_account(1000);
    let iso = (uid, btc_sym(), Isolated);
    let cross = (uid, btc_sym(), Cross);
    for (key, side, qty) in [(iso, Side::Buy, 3), (cross, Side::Sell, 2)] {
        engine.on_fill_for(key, side, 100, qty, 10 * qty, 0, NOTIONAL_SCALE, 10, 50, 0);
    }
    assert_eq!(engine.held_positions(uid).as_slice(), &[(btc_sym(), Cross), (btc_sym(), Isolated)]);
    assert!(engine.held_positions(uid + 1).is_empty());
    engine.set_mark_price(btc_sym(), 105, NOTIONAL_SCALE);
    let view = engine.account_view(uid).unwrap();
    assert_eq!((view.equity, view.available, view.transferable), (1005, 950, 940));
    assert_eq!(engine.stored_account_view(uid).unwrap().transferable, 940);
    assert_eq!(engine.positions.get(&iso).unwrap().unrealized_pnl, 15);
    assert_eq!(engine.positions.get(&cross).unwrap().unrealized_pnl, -10);
    assert_eq!(engine.symbol_open_interest_lots(btc_sym()), 5);
    assert_eq!(engine.check_position_limit(uid, btc_sym(), 1, 5), Err(OrderReason::PositionLimit));
    engine.reserve_close_for(iso, 11, Side::Sell, 2).unwrap();
    engine.reserve_close_for(cross, 12, Side::Buy, 2).unwrap();
    assert_eq!(engine.reserve_close_for(iso, 13, Side::Sell, 2), Err(OrderReason::ReduceOnlyWouldIncrease));
    engine.on_fill_for(iso, Side::Sell, 103, 1, 0, 0, NOTIONAL_SCALE, 10, 50, 0);
    engine.release_close(uid, 11, Some(1));
    engine.reserve_close_for(iso, 14, Side::Sell, 1).unwrap();
    engine.on_fill_for(cross, Side::Buy, 104, 2, 0, 0, NOTIONAL_SCALE, 10, 50, 0);
    engine.release_close(uid, 12, None);
    assert!(!engine.positions.contains_key(&cross));
    engine.set_mark_price(btc_sym(), 102, NOTIONAL_SCALE);
    assert_eq!(engine.positions.get(&iso).unwrap().unrealized_pnl, 4);
    assert_eq!(engine.account_view(uid).unwrap().equity, 999);
    assert_eq!(engine.symbol_open_interest_lots(btc_sym()), 2);
}

#[test]
fn dual_margin_same_side_flip_does_not_touch_the_other_position() {
    use lightning_model::MarginKind::{Cross, Isolated};
    let (engine, uid) = make_engine_with_account(1000);
    let iso = (uid, btc_sym(), Isolated);
    let cross = (uid, btc_sym(), Cross);
    for key in [iso, cross] {
        engine.on_fill_for(key, Side::Buy, 100, 2, 20, 0, NOTIONAL_SCALE, 10, 50, 0);
    }
    engine.on_fill_for(cross, Side::Sell, 101, 3, 30, 0, NOTIONAL_SCALE, 10, 50, 0);
    let pos = |key| {
        let p = engine.positions.get(&key).unwrap();
        (p.side, p.qty_lots, p.cost_atoms, p.initial_margin)
    };
    assert_eq!(pos(iso), (PositionSide::Long, 2, 200, 20));
    assert_eq!(pos(cross), (PositionSide::Short, 1, 101, 10));
    assert_eq!(engine.symbol_open_interest_lots(btc_sym()), 3);
}

#[test]
fn dual_margin_concurrent_reservations_and_restored_close() {
    use lightning_model::MarginKind::{Cross, Isolated};
    let (engine, uid) = make_engine_with_account(100);
    let iso = (uid, btc_sym(), Isolated);
    let cross = (uid, btc_sym(), Cross);
    for key in [iso, cross] {
        engine.on_fill_for(key, Side::Buy, 100, 2, 20, 0, NOTIONAL_SCALE, 10, 50, 0);
    }
    std::thread::scope(|scope| {
        let reserve = |mode| engine.reserve_order_for(uid, 40, 10, Some((btc_sym(), mode, Side::Buy)));
        let a = scope.spawn(move || reserve(Cross));
        let b = scope.spawn(move || reserve(Isolated));
        assert_ne!(a.join().unwrap().is_ok(), b.join().unwrap().is_ok());
        let a = scope.spawn(|| engine.reserve_close_for(iso, 1, Side::Sell, 2));
        let b = scope.spawn(|| engine.reserve_close_for(iso, 2, Side::Sell, 2));
        assert_ne!(a.join().unwrap().is_ok(), b.join().unwrap().is_ok());
    });
    engine.restore_close_for(cross, 3, Side::Sell, 1);
    engine.reserve_close_for(cross, 4, Side::Sell, 1).unwrap();
    assert!(engine.reserve_close_for(cross, 5, Side::Sell, 1).is_err());
    assert_eq!(engine.account_view(uid).unwrap().available, 20);
}

#[test]
fn dual_margin_cross_loss_preserves_same_market_isolated_cash() {
    use lightning_model::MarginKind::{Cross, Isolated};
    let (engine, uid) = make_engine_with_account(20);
    let cross = (uid, btc_sym(), Cross);
    for key in [cross, (uid, btc_sym(), Isolated)] {
        engine.on_fill_for(key, Side::Buy, 100, 1, 10, 0, NOTIONAL_SCALE, 10, 50, 0);
    }
    engine.set_mark_price(btc_sym(), 105, NOTIONAL_SCALE);
    assert_eq!(engine.stored_account_view(uid).unwrap().transferable, 0);
    engine.on_fill_for(cross, Side::Sell, 80, 1, 0, 0, NOTIONAL_SCALE, 10, 50, 80);
    assert_eq!(engine.accounts.get(&uid).unwrap().cash(), 10);
    assert_eq!(engine.insurance_fund(), -10);
}

#[test]
fn dual_margin_restricted_close_is_scoped_to_leg() {
    use lightning_model::MarginKind::{Cross, Isolated};
    let (engine, uid) = make_engine_with_account(100);
    engine.accounts.get_mut(&uid).unwrap().close_only = true;
    for mode in [Cross, Isolated] {
        let key = (uid, btc_sym(), mode);
        engine.on_fill_for(key, Side::Buy, 100, 1, 10, 0, NOTIONAL_SCALE, 10, 50, 0);
        engine.reserve_close_for(key, mode as u64, Side::Sell, 1).unwrap();
    }
}

#[test]
fn dual_margin_legacy_adl_keeps_isolated_counterparty() {
    use lightning_model::MarginKind::{Cross, Isolated};
    let (engine, uid) = make_engine_with_account(100);
    let other = uid + 1;
    engine.set_isolated_markets([(other, btc_sym())]).unwrap();
    engine.accounts.insert(other, AccountRiskState::new(other, 100));
    for (user, mode, side) in [(uid, Cross, Side::Buy), (other, Isolated, Side::Sell)] {
        engine.on_fill_for((user, btc_sym(), mode), side, 100, 1, 10, 0, NOTIONAL_SCALE, 10, 50, 0);
    }
    engine.accounts.get_mut(&uid).unwrap().status = RiskStatus::Bankruptcy;
    assert_eq!(engine.run_adl(btc_sym(), NOTIONAL_SCALE, 10, 50, |_| ()).len(), 1);
    assert!(engine.positions.is_empty());
}
