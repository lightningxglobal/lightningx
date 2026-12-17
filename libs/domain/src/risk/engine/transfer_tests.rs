use super::*;
use lightning_model::Side;
use lightning_model::TransferRejectReason;
use std::sync::atomic::Ordering::Relaxed;

const UID: i64 = 1;
// One lot at notional_scale 1e6: uPnL in atoms equals the mark move in ticks.
const SCALE: i64 = 1_000_000;

fn sym(name: &[u8]) -> u16 {
    match name {
        b"BTC_USDT" => 1,
        b"ETH_USDT" => 2,
        _ => panic!("unknown test instrument"),
    }
}

fn engine_with(amount: i64) -> Arc<RiskEngine> {
    let engine = RiskEngine::new();
    engine.transfer_in(UID, amount, |_| {}).unwrap();
    engine
}

/// Opens a one-lot long at `price` ticks with `margin` atoms of initial margin.
fn open_long(engine: &RiskEngine, symbol: u16, price: i64, margin: i64) {
    engine.check_and_reserve_margin(UID, margin).unwrap();
    engine.on_fill(UID, symbol, Side::Buy, price, 1, margin, SCALE, 10, 50, 0);
}

fn available(engine: &RiskEngine) -> i64 {
    engine
        .accounts
        .get(&UID)
        .unwrap()
        .available_margin
        .load(Relaxed)
}

fn state(engine: &RiskEngine) -> (i64, i64, u64) {
    let a = engine.accounts.get(&UID).unwrap();
    (
        a.equity,
        a.available_margin.load(Relaxed),
        a.version.load(Relaxed),
    )
}

#[test]
fn ensure_account_never_overwrites() {
    let engine = engine_with(500);
    engine.ensure_account(UID);
    assert_eq!(engine.accounts.get(&UID).unwrap().equity, 500);
    engine.ensure_account(2);
    assert_eq!(engine.accounts.get(&2).unwrap().equity, 0);
}

#[test]
fn transferable_excludes_order_and_position_margin() {
    let engine = engine_with(1000);
    engine.check_and_reserve_margin(UID, 200).unwrap();
    // Half of the reserved order fills: 100 becomes position margin, 100 stays reserved.
    engine.on_fill(
        UID,
        sym(b"BTC_USDT"),
        Side::Buy,
        1000,
        1,
        100,
        SCALE,
        10,
        50,
        0,
    );
    engine.update_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    let view = engine.account_view(UID).unwrap();
    assert_eq!(view.order_margin, 100);
    assert_eq!(view.used_margin, 100);
    assert_eq!(view.transferable, 800);
}

#[test]
fn transferable_excludes_unrealized_profit() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    // First mark update takes the price as is → +50 on one lot.
    engine.update_mark_price(sym(b"BTC_USDT"), 1050, SCALE);
    let view = engine.account_view(UID).unwrap();
    assert_eq!(view.unrealized_pnl, 50);
    assert_eq!(view.equity, 1050);
    assert_eq!(view.transferable, 900);
}

#[test]
fn transferable_subtracts_unrealized_loss() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    // First mark update takes the price as is → −50 on one lot.
    engine.update_mark_price(sym(b"BTC_USDT"), 950, SCALE);
    let view = engine.account_view(UID).unwrap();
    assert_eq!(view.unrealized_pnl, -50);
    assert_eq!(view.transferable, 850);
}

#[test]
fn transferable_is_zero_when_available_is_negative() {
    let engine = engine_with(100);
    engine.charge_fee(UID, 300);
    let view = engine.account_view(UID).unwrap();
    assert_eq!(view.available, -200);
    assert_eq!(view.transferable, 0);
}

#[test]
fn transfer_out_rejects_more_than_transferable() {
    let engine = engine_with(1000);
    let before = state(&engine);
    assert_eq!(
        engine.transfer_out(UID, 1001, |_| {}),
        Err(TransferRejectReason::InsufficientTransferable)
    );
    assert_eq!(state(&engine), before);
    assert_eq!(engine.transfer_out(UID, 1000, |_| {}), Ok(()));
    assert_eq!(state(&engine).0, 0);
}

#[test]
fn transfer_rejects_invalid_amount_and_unknown_account() {
    let engine = engine_with(1000);
    assert_eq!(
        engine.transfer_in(UID, 0, |_| {}),
        Err(TransferRejectReason::InvalidAmount)
    );
    assert_eq!(
        engine.transfer_out(UID, -1, |_| {}),
        Err(TransferRejectReason::InvalidAmount)
    );
    assert_eq!(
        engine.transfer_out(99, 1, |_| {}),
        Err(TransferRejectReason::UnknownAccount)
    );
    assert!(engine.accounts.get(&99).is_none());
}

#[test]
fn transfer_out_rejects_without_mark_price() {
    let engine = engine_with(1000);
    // on_fill seeds mark_prices with the fill price; that is not a mark update.
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::NoMarkPrice)
    );
}

#[test]
fn transfer_out_needs_a_mark_for_every_held_symbol() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    open_long(&engine, sym(b"ETH_USDT"), 1000, 100);
    engine.update_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::NoMarkPrice)
    );
    engine.update_mark_price(sym(b"ETH_USDT"), 1000, SCALE);
    assert_eq!(engine.transfer_out(UID, 1, |_| {}), Ok(()));
}

#[test]
fn transfer_out_rejects_restricted_account() {
    let engine = engine_with(1000);
    assert!(engine.set_account_status(UID, RiskStatus::MarginCall));
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::AccountRestricted)
    );
    assert_eq!(engine.transfer_in(UID, 1, |_| {}), Ok(()));
    assert_eq!(state(&engine).0, 1001);
}

#[test]
fn transfer_out_and_reserve_cannot_both_take_the_last_margin() {
    let engine = engine_with(1000);
    let e1 = engine.clone();
    let mover = std::thread::spawn(move || {
        for _ in 0..10_000 {
            let all = e1.account_view(UID).unwrap().transferable;
            if all > 0 && e1.transfer_out(UID, all, |_| {}).is_ok() {
                e1.transfer_in(UID, all, |_| {}).unwrap();
            }
            assert!(available(&e1) >= 0);
        }
    });
    let e2 = engine.clone();
    let reserver = std::thread::spawn(move || {
        for _ in 0..10_000 {
            let all = available(&e2);
            if all > 0 && e2.check_and_reserve_margin(UID, all).is_ok() {
                e2.release_order_margin(UID, all);
            }
            assert!(available(&e2) >= 0);
        }
    });
    mover.join().unwrap();
    reserver.join().unwrap();
    let view = engine.account_view(UID).unwrap();
    assert_eq!(
        (view.equity, view.available, view.order_margin),
        (1000, 1000, 0)
    );
}

#[test]
fn reserve_all_then_transfer_out_fails() {
    let engine = engine_with(1000);
    engine.check_and_reserve_margin(UID, 1000).unwrap();
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::InsufficientTransferable)
    );
}

#[test]
fn transfer_out_all_then_reserve_fails() {
    let engine = engine_with(1000);
    engine.transfer_out(UID, 1000, |_| {}).unwrap();
    assert!(engine.check_and_reserve_margin(UID, 1).is_err());
}

#[test]
fn transfer_bumps_version() {
    let engine = engine_with(1000);
    let v0 = state(&engine).2;

    let mut emitted = None;
    engine
        .transfer_out(UID, 400, |s| emitted = Some(s))
        .unwrap();
    let s = emitted.take().unwrap();
    assert_eq!(s.version, v0 + 1);
    assert_eq!((s.user_id, s.equity, s.cash), (UID, 600, 600));

    engine.transfer_in(UID, 100, |s| emitted = Some(s)).unwrap();
    let s = emitted.take().unwrap();
    assert_eq!(s.version, v0 + 2);
    assert_eq!((s.equity, s.cash), (700, 700));

    let mut called = false;
    assert!(engine.transfer_out(UID, 10_000, |_| called = true).is_err());
    assert!(engine.transfer_in(UID, 0, |_| called = true).is_err());
    assert!(!called);
    assert_eq!(state(&engine).2, v0 + 2);
}

#[test]
fn fill_off_mark_does_not_hide_a_floating_loss() {
    let engine = engine_with(10_000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    engine.update_mark_price(sym(b"BTC_USDT"), 500, SCALE); // first mark: exactly 500
    // Adding at 1000 keeps both lots valued at the mark of 500.
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    assert_eq!(
        engine
            .positions
            .get(&engine.legacy_key(UID, sym(b"BTC_USDT")))
            .unwrap()
            .unrealized_pnl,
        -1000
    );
    let view = engine.account_view(UID).unwrap();
    assert_eq!(view.unrealized_pnl, -1000); // 2 lots × (500 − 1000)
    assert_eq!(view.equity, 9000);
    assert_eq!(view.transferable, 9800 - 1000);
    assert_eq!(
        engine.transfer_out(UID, 8801, |_| {}),
        Err(TransferRejectReason::InsufficientTransferable)
    );
    assert_eq!(engine.transfer_out(UID, 8800, |_| {}), Ok(()));
}

#[test]
fn first_mark_ignores_a_fill_seeded_price() {
    let engine = engine_with(5000);
    // Off-market fill at 2000 seeds mark_prices with 2000.
    open_long(&engine, sym(b"BTC_USDT"), 2000, 100);
    engine.update_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    assert_eq!(engine.mark_price_ticks(sym(b"BTC_USDT")), Some(1000));
    let view = engine.account_view(UID).unwrap();
    assert_eq!(view.unrealized_pnl, -1000);
    assert_eq!(view.transferable, 4900 - 1000);
}

#[test]
fn transfer_overflow_is_an_invalid_amount() {
    let engine = engine_with(1000);
    let before = state(&engine);
    let mut called = false;
    assert_eq!(
        engine.transfer_in(UID, i64::MAX, |_| called = true),
        Err(TransferRejectReason::InvalidAmount)
    );
    assert!(!called);
    assert_eq!(state(&engine), before);
}

#[test]
fn stored_view_matches_the_marked_view_once_marks_are_applied() {
    let engine = engine_with(1000);
    engine.check_and_reserve_margin(UID, 300).unwrap();
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    engine.update_mark_price(sym(b"BTC_USDT"), 950, SCALE);
    let stored = engine.stored_account_view(UID).unwrap();
    assert_eq!(stored, engine.account_view(UID).unwrap());
    assert_eq!((stored.unrealized_pnl, stored.order_margin), (-50, 300));
    assert_eq!(engine.stored_account_view(2), None);
}

/// The fill snapshot uses the current mark. A subsequent price drop can
/// still lower transferable cash before the customer submits a transfer.
#[test]
fn stored_transferable_is_indicative_and_the_transfer_rechecks() {
    let engine = engine_with(1000);
    engine.update_mark_price(sym(b"BTC_USDT"), 950, SCALE);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    let stored = engine.stored_account_view(UID).unwrap();
    assert_eq!(stored.transferable, 850);
    engine.set_mark_price(sym(b"BTC_USDT"), 900, SCALE);
    let marked = engine.account_view(UID).unwrap();
    assert_eq!(marked.transferable, 800);
    assert!(
        stored.transferable > marked.transferable,
        "{stored:?} vs {marked:?}"
    );
    assert_eq!(
        engine.transfer_out(UID, stored.transferable, |_| {}),
        Err(TransferRejectReason::InsufficientTransferable),
    );
    assert_eq!(
        engine.transfer_out(UID, marked.transferable, |_| {}),
        Ok(())
    );
}

/// What a query reports must match what a transfer would do: while a held
/// symbol has never been marked, a transfer out is refused, so both views
/// report nothing transferable and say the mark is missing.
#[test]
fn nothing_is_transferable_while_a_held_symbol_is_unmarked() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    for view in [
        engine.account_view(UID).unwrap(),
        engine.stored_account_view(UID).unwrap(),
    ] {
        assert_eq!(
            (view.transferable, view.mark_available),
            (0, false),
            "{view:?}"
        );
        assert_eq!(view.available, 900);
    }
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::NoMarkPrice)
    );

    engine.update_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    for view in [
        engine.account_view(UID).unwrap(),
        engine.stored_account_view(UID).unwrap(),
    ] {
        assert_eq!(
            (view.transferable, view.mark_available),
            (900, true),
            "{view:?}"
        );
    }
    // Another user's unmarked symbol does not matter.
    engine.transfer_in(2, 1000, |_| {}).unwrap();
    engine.check_and_reserve_margin(2, 100).unwrap();
    engine.on_fill(
        2,
        sym(b"ETH_USDT"),
        Side::Buy,
        1000,
        1,
        100,
        SCALE,
        10,
        50,
        0,
    );
    assert!(engine.account_view(UID).unwrap().mark_available);
    assert!(!engine.stored_account_view(2).unwrap().mark_available);
}

/// A posted mark is set as given, with no smoothing, and replaces the
/// previous one outright.
#[test]
fn a_posted_mark_is_set_directly() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    engine.set_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    engine.set_mark_price(sym(b"BTC_USDT"), 1200, SCALE);
    assert_eq!(engine.mark_price_ticks(sym(b"BTC_USDT")), Some(1200));
    assert_eq!(engine.account_view(UID).unwrap().unrealized_pnl, 200);
    assert_eq!(engine.accounts.get(&UID).unwrap().unrealized_pnl, 200);
    assert!(engine.mark_is_posted(sym(b"BTC_USDT")));
    // A depth update afterwards smooths from the posted value.
    engine.update_mark_price(sym(b"BTC_USDT"), 2200, SCALE);
    assert_eq!(engine.mark_price_ticks(sym(b"BTC_USDT")), Some(1300));
    assert!(!engine.mark_is_posted(sym(b"BTC_USDT")));
}

/// A posted mark older than the stale threshold counts as no mark for the
/// holders of that symbol: the transfer out is refused and both views
/// report nothing transferable. A fresh post makes it usable again.
#[test]
fn a_stale_posted_mark_counts_as_no_mark() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    engine.set_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    assert_eq!(engine.account_view(UID).unwrap().transferable, 900);
    // Aged by the threshold, not by racing the clock: at 0 ms any mark at
    // least 1 ms old is stale.
    engine.set_mark_stale_after_ms(0);
    std::thread::sleep(std::time::Duration::from_millis(2));
    for view in [
        engine.account_view(UID).unwrap(),
        engine.stored_account_view(UID).unwrap(),
    ] {
        assert_eq!(
            (view.transferable, view.mark_available),
            (0, false),
            "{view:?}"
        );
    }
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::NoMarkPrice)
    );
    // The last mark is still the one liquidation uses.
    assert_eq!(engine.mark_price_ticks(sym(b"BTC_USDT")), Some(1000));

    engine.set_mark_stale_after_ms(30_000);
    engine.set_mark_price(sym(b"BTC_USDT"), 1000, SCALE);
    assert_eq!(engine.transfer_out(UID, 900, |_| {}), Ok(()));
}

/// While posts of a symbol are being refused as out of band, its mark
/// counts as no mark. Only a mark accepted after the latest dispute clears
/// it: one accepted earlier but applied later does not.
#[test]
fn a_disputed_mark_counts_as_no_mark_until_a_later_accepted_one() {
    let engine = engine_with(1000);
    open_long(&engine, sym(b"BTC_USDT"), 1000, 100);
    let btc = sym(b"BTC_USDT");
    let before = engine.mark_dispute_epoch(btc);
    engine.set_mark_price(btc, 1000, SCALE);
    let epoch = engine.dispute_mark(btc);
    for view in [
        engine.account_view(UID).unwrap(),
        engine.stored_account_view(UID).unwrap(),
    ] {
        assert_eq!(
            (view.transferable, view.mark_available),
            (0, false),
            "{view:?}"
        );
    }
    assert_eq!(
        engine.transfer_out(UID, 1, |_| {}),
        Err(TransferRejectReason::NoMarkPrice)
    );
    engine.clear_mark_dispute(btc, before);
    assert!(
        !engine.account_view(UID).unwrap().mark_available,
        "accepted before the dispute"
    );
    engine.clear_mark_dispute(btc, epoch);
    assert!(engine.account_view(UID).unwrap().mark_available);
    assert_eq!(engine.transfer_out(UID, 900, |_| {}), Ok(()));
}

/// The reference for a first posted mark: the last mark, else a fill's
/// seed, else a holder's entry price (hydrated positions seed nothing).
#[test]
fn mark_anchor_falls_back_to_a_holders_entry_price() {
    let engine = engine_with(1000);
    let btc = sym(b"BTC_USDT");
    assert_eq!(engine.mark_anchor_ticks(btc), None);
    open_long(&engine, btc, 1000, 100);
    assert_eq!(engine.mark_anchor_ticks(btc), Some(1000));
    engine.mark_prices.remove(&btc); // as after a hydrate
    assert_eq!(engine.mark_anchor_ticks(btc), Some(1000));
    engine.set_mark_price(btc, 1100, SCALE);
    assert_eq!(engine.mark_anchor_ticks(btc), Some(1100));
}

/// Bankruptcy is sticky: the risk tick no longer re-evaluates it. When the
/// mark recovers before ADL runs, an account that is solvent again at the
/// current mark is moved back to MarginCall (as `rearm_liquidation` does),
/// so ADL finds nothing to close; one still insolvent stays bankrupt.
#[test]
fn a_bankrupt_account_solvent_at_the_current_mark_is_reprieved() {
    let engine = engine_with(1000);
    let btc = sym(b"BTC_USDT");
    engine.check_and_reserve_margin(UID, 100).unwrap();
    engine.on_fill(UID, btc, Side::Buy, 1000, 10, 100, SCALE, 10, 50, 0);
    engine.set_mark_price(btc, 800, SCALE); // -2000: equity below zero
    let _ = engine.run_risk_tick();
    assert_eq!(
        engine.accounts.get(&UID).unwrap().status,
        RiskStatus::Bankruptcy
    );
    assert_eq!(engine.reprieve_solvent_bankrupts(btc), 0, "still insolvent");
    assert_eq!(
        engine.accounts.get(&UID).unwrap().status,
        RiskStatus::Bankruptcy
    );

    engine.set_mark_price(btc, 1000, SCALE);
    assert_eq!(engine.reprieve_solvent_bankrupts(btc), 1);
    assert_eq!(
        engine.accounts.get(&UID).unwrap().status,
        RiskStatus::MarginCall
    );
    assert!(engine.run_adl(btc, SCALE, 10, 50, |_| ()).is_empty());
}

#[test]
fn atomic_mark_is_available_for_force_before_projection_without_reopening_admission() {
    use crate::risk::mark_snapshot::{FeedMarks, MarkClock};

    let engine = RiskEngine::new();
    let symbol = sym(b"BTC_USDT");
    let clock = MarkClock::new(std::time::Instant::now(), 100_000);
    let feed = std::sync::Arc::new(FeedMarks::new([symbol], clock));
    engine.attach_feed_marks(feed.clone()).unwrap();
    engine.initialize_account(7, 200);
    engine.on_fill(7, symbol, Side::Buy, 100, 1, 10, SCALE, 10, 50, 0);
    assert_eq!(engine.last_posted_mark_ticks(symbol), None);

    let fresh = clock.timestamp(std::time::Instant::now());
    feed.snapshots.publish(symbol, Some(100), fresh, 1);
    engine.apply_feed_projection(symbol, SCALE);
    let original_version = engine.accounts.get(&7).unwrap().version.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(engine.liquidation_mark_ticks(symbol, std::time::Duration::from_secs(5)), Some(100));
    // The raw mark cache can already carry the next price during projection.
    engine.force_mark_price_for_test(symbol, 115);
    assert_eq!(engine.account_view(7).unwrap().unrealized_pnl, 0);

    feed.snapshots.publish(symbol, Some(110), fresh, 1);
    assert_eq!(engine.last_posted_mark_ticks(symbol), Some(110));
    assert_eq!(engine.liquidation_mark_ticks(symbol, std::time::Duration::from_secs(5)), None);
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&7).unwrap().status, RiskStatus::LiquidationPending);

    // The new price can return to the previous value while the projection
    // is marked in progress. The ineligible flag still keeps the account guarded.
    engine.dispute_mark(symbol);
    feed.snapshots.publish(symbol, Some(100), fresh, 1);
    engine.update_external_admission();
    assert_eq!(engine.accounts.get(&7).unwrap().status, RiskStatus::LiquidationPending);
    engine.apply_feed_projection(symbol, SCALE);
    engine.update_external_admission();
    let account = engine.accounts.get(&7).unwrap();
    assert_eq!(account.status, RiskStatus::Normal);
    assert_eq!(account.version.load(std::sync::atomic::Ordering::Relaxed), original_version);
}
