use aeron_wrapper::AeronClient;
use lightning_matching_core::recovery::execution_log::ExecutionLog;
use std::path::{Path, PathBuf};

mod execution_journal;
mod guards;
mod leadership;
mod os;
mod publish;
mod streams;
mod symbol_thread;

use guards::*;
use leadership::*;
use os::*;
use publish::*;
use streams::*;
use symbol_thread::*;

use execution_journal::Event as ExecutionEvent;
use lightning_domain::user::models::DbOrder;
use lightning_domain::symbol_rules::SymbolRules;
use lightning_infra::db;
use lightning_matching_core::engine::{MatchingEngine, OrderStatus, PoolConfig};
use lightning_matching_core::market_data::DepthSnapshotEvent;
use lightning_matching_core::order::{Order, Side, TimeInForce};
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_transport::{
    InboundMsg, MarketDataPublisher, OrderSubscriber, OrderUpdateMsg, OrderUpdatePublisher,
    TradePublisher,
};
use lightning_transport::aeron::aeron_channels::{
    DEPTH50_STREAM, DEPTH_STREAM, LEVEL2_STREAM, METRICS_CHANNEL, METRICS_STREAM,
    ORDER_UPDATE_STREAM_BASE, TRADE_STREAM, aeron_dir, depth_channel, order_update_channel,
    order_update_stream_for_desk, orders_channel, orders_stream_for_symbol, trade_channel,
};
use lightning_transport::aeron::aeron_transport::{
    AeronMarketDataPublisher, AeronOrderSubscriber, AeronOrderUpdatePublisher,
    AeronTradePublisher, separate_ipc_order_sessions_enabled,
};
use lightning_transport::wire::sbe::TradeNotification;
use lightning_transport::tracer::{ENGINE_INSTANCE_ID, spawn_tracer};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_matching_core::engine::PoolConfig;

    #[test]
    fn price_band_rejects_only_aggressive_extremes() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Buy, 90, 5, TimeInForce::GTC, 0))
            .unwrap();
        engine
            .place_order(Order::new(2, Side::Sell, 110, 5, TimeInForce::GTC, 0))
            .unwrap();

        assert!(outside_price_band(&engine, Side::Buy, 250, 10_000, 0));
        assert!(outside_price_band(&engine, Side::Sell, 49, 5_000, 0));
        assert!(!outside_price_band(&engine, Side::Buy, 50, 10_000, 0));
        assert!(!outside_price_band(&engine, Side::Sell, 250, 10_000, 0));
        assert!(!outside_price_band(&engine, Side::Sell, 0, 10_000, 0));
        assert!(!outside_price_band(&engine, Side::Sell, -1, 10_000, 0));
        assert!(!outside_price_band(&engine, Side::Buy, 250, 0, 0));
    }

    #[test]
    fn price_band_falls_back_to_last_trade_when_book_is_empty() {
        let engine = MatchingEngine::new(PoolConfig::default()).unwrap();

        // Empty book + no last trade → no reference, no protection (cold start).
        assert_eq!(band_reference_ticks(&engine, 0), None);
        assert!(!outside_price_band(&engine, Side::Buy, 1_000_000, 10_000, 0));

        // Empty book + last trade at 100 → band anchors on the last trade.
        assert_eq!(band_reference_ticks(&engine, 100), Some(100));
        assert!(outside_price_band(&engine, Side::Buy, 201, 10_000, 100));
        assert!(!outside_price_band(&engine, Side::Buy, 200, 10_000, 100));
        assert!(outside_price_band(&engine, Side::Sell, 49, 5_000, 100));
        assert!(!outside_price_band(&engine, Side::Sell, 50, 5_000, 100));
    }

    #[test]
    fn price_band_falls_back_when_book_is_one_sided() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Buy, 90, 5, TimeInForce::GTC, 0))
            .unwrap();

        // Only a bid in the book → mid is undefined → last trade anchors.
        assert_eq!(band_reference_ticks(&engine, 100), Some(100));
        assert!(outside_price_band(&engine, Side::Buy, 201, 10_000, 100));
    }

    #[test]
    fn price_band_prefers_book_mid_over_last_trade() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Buy, 90, 5, TimeInForce::GTC, 0))
            .unwrap();
        engine
            .place_order(Order::new(2, Side::Sell, 110, 5, TimeInForce::GTC, 0))
            .unwrap();

        // Stale last trade at 10_000 must NOT widen the band: mid (100) wins.
        assert_eq!(band_reference_ticks(&engine, 10_000), Some(100));
        assert!(outside_price_band(&engine, Side::Buy, 250, 10_000, 10_000));
    }

    #[test]
    fn circuit_breaker_trips_on_extreme_move_and_recovers() {
        const MS: u64 = 1_000_000;
        // 10% threshold, 10s window, 60s cooldown.
        let mut cb = CircuitBreaker::new(1_000, 10_000 * MS, 60_000 * MS);

        // First trade anchors the window; no trip.
        assert!(!cb.on_trade(0, 100));
        // 9.99% move within window: no trip.
        assert!(!cb.on_trade(1_000 * MS, 109));
        assert!(!cb.is_halted(1_001 * MS));
        // 11% move within window: trip.
        assert!(cb.on_trade(2_000 * MS, 111));
        assert!(cb.is_halted(2_001 * MS));
        assert!(cb.is_halted(2_000 * MS + 59_999 * MS));
        // Cooldown elapsed: trading resumes.
        assert!(!cb.is_halted(2_000 * MS + 60_000 * MS));
        // Post-halt anchor is the halt price (111): a return to 100 (~9.9%)
        // does NOT instantly re-trip.
        assert!(!cb.on_trade(63_000 * MS, 100));
    }

    #[test]
    fn circuit_breaker_window_expiry_reanchors() {
        const MS: u64 = 1_000_000;
        let mut cb = CircuitBreaker::new(1_000, 10_000 * MS, 60_000 * MS);
        assert!(!cb.on_trade(0, 100));
        // 50% move but AFTER the window expired → re-anchor, no trip.
        // (Slow drifts are legitimate; the breaker targets sudden moves.)
        assert!(!cb.on_trade(20_000 * MS, 150));
        // Now a fast 11% move from the new anchor trips.
        assert!(cb.on_trade(21_000 * MS, 167));
    }

    #[test]
    fn circuit_breaker_disabled_never_trips() {
        let mut cb = CircuitBreaker::new(0, 1, 1);
        assert!(!cb.on_trade(0, 100));
        assert!(!cb.on_trade(1, 100_000));
        assert!(!cb.is_halted(2));
    }

    #[test]
    fn order_limits_enforce_lots_and_notional() {
        // Disabled limits pass everything.
        assert!(!exceeds_order_limits(1_000_000, 1_000_000, 0, 0));
        // Lots cap applies to limit and market orders alike.
        assert!(exceeds_order_limits(100, 11, 10, 0));
        assert!(exceeds_order_limits(0, 11, 10, 0)); // market order
        assert!(!exceeds_order_limits(100, 10, 10, 0));
        // Notional cap (ticks × lots) applies to priced orders only.
        assert!(exceeds_order_limits(100, 11, 0, 1_000));
        assert!(!exceeds_order_limits(100, 10, 0, 1_000));
        assert!(!exceeds_order_limits(0, 1_000_000, 0, 1_000)); // market: lots-only
        // i128 product cannot overflow even at i64 extremes.
        assert!(exceeds_order_limits(i64::MAX, i64::MAX, 0, 1));
    }

    #[test]
    fn open_order_counts_track_inserts_and_removes_exactly() {
        let mut counts: HashMap<u64, u32> = HashMap::new();
        open_count_inc(&mut counts, 42);
        open_count_inc(&mut counts, 42);
        open_count_inc(&mut counts, 7);
        assert_eq!(counts.get(&42), Some(&2));
        assert_eq!(counts.get(&7), Some(&1));

        open_count_dec(&mut counts, 42);
        assert_eq!(counts.get(&42), Some(&1));
        open_count_dec(&mut counts, 42);
        assert_eq!(counts.get(&42), None, "zero entries are evicted");
        // Underflow and unknown ids are no-ops, not panics.
        open_count_dec(&mut counts, 42);
        open_count_dec(&mut counts, 999);
        // participant 0 (unattributed) is never tracked.
        open_count_inc(&mut counts, 0);
        assert!(!counts.contains_key(&0));
    }
}

// Engine matching loop runs on its own std::thread per symbol (see
// spawn_symbol_thread). Tokio is only used here for sqlx startup queries
// and ctrl-c handling — `current_thread` skips spinning up 14 idle worker
// threads that sit parked the entire process lifetime.
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    lightning_infra::util::install_panic_hook();

    let journal_mode = lightning_transport::aeron::journal::archive_config_from_env().is_some();
    let execution_dir = std::env::var_os("MATCHER_EXECUTION_DIR").map(PathBuf::from);
    let leader_election = std::env::var("EXCHANGE_LEADER_ELECT").as_deref() == Ok("1");
    if separate_ipc_order_sessions_enabled(&orders_channel()) && (journal_mode || leader_election) {
        anyhow::bail!(
            "Separate IPC order sessions require a single engine without Archive or leader election"
        );
    }

    if let Some(dir) = &execution_dir {
        anyhow::ensure!(!journal_mode && !leader_election,
            "local execution logging requires a single matcher without Archive");
        std::fs::create_dir_all(dir)?;
    }

    let database_url = db::database_url_from_env()
        .unwrap_or_else(|| "postgres://user:password@localhost:5432/mydb".to_string());

    let symbols: Vec<String> = std::env::var("SYMBOLS")
        .unwrap_or_else(|_| "ETH_USDT,BTC_USDT,SOL_USDT".to_string())
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();

    tracing::info!("Connecting to database...");
    let pool = db::create_pool(&database_url).await?;
    tracing::info!("DB connected");

    // Cancel stale bot orders from previous session.
    if execution_dir.is_none() {
        let repo = AccountRepository::new(&pool);
        let bot_stale: Vec<(i64, i64, String, String, f64, f64, f64)> = sqlx::query_as(
            "SELECT o.id, o.user_id, o.symbol, o.side, o.quantity, o.filled, COALESCE(o.freeze_price, COALESCE(o.price, 0.0))
             FROM orders o
             JOIN users u ON u.id = o.user_id
             WHERE o.status IN ('PENDING','TRADING')
               AND u.email IN ('robot@lightningx.exchange', 'demo@lightning.exchange')",
        )
        .fetch_all(&pool).await.unwrap_or_default();

        // Release frozen funds per order (must be per-row: different amounts per user/asset),
        // then cancel all stale bot orders in one bulk UPDATE instead of N individual queries.
        for (_, user_id, symbol, side, quantity, filled, per_unit_price) in &bot_stale {
            let remaining = quantity - filled;
            if remaining > 0.0 {
                let sym_parts: Vec<&str> = symbol.splitn(2, '_').collect();
                let base_asset = sym_parts.first().copied().unwrap_or("BTC");
                let quote_asset = sym_parts.last().copied().unwrap_or("USDT");
                if side == "sell" {
                    let _ = repo.release_frozen(*user_id, base_asset, remaining).await;
                } else if *per_unit_price > 0.0 {
                    let _ = repo
                        .release_frozen(*user_id, quote_asset, per_unit_price * remaining)
                        .await;
                }
            }
        }
        if !bot_stale.is_empty() {
            let ids: Vec<i64> = bot_stale.iter().map(|(id, ..)| *id).collect();
            let _ = sqlx::query(
                "UPDATE orders SET status='CANCELED', updated_at=NOW()
                 WHERE id = ANY($1)",
            )
            .bind(&ids)
            .execute(&pool)
            .await;
            tracing::warn!(
                "Canceled {} stale bot orders from previous session",
                bot_stale.len()
            );
        }
    }

    // Restore active limit orders from DB into per-symbol engines.
    let mut engines: HashMap<String, MatchingEngine> = symbols
        .iter()
        .map(|s| {
            let eng = MatchingEngine::new(PoolConfig::default()).expect("engine");
            (s.clone(), eng)
        })
        .collect();

    // uid_maps: symbol → (order_id → participant_id), pre-seeded from restored DB orders
    // so that cancel events for restored orders carry the correct participant_id.
    let mut uid_maps: HashMap<String, HashMap<u64, (u64, i32)>> = HashMap::new();

    // Journal mode rebuilds the book bit-exactly by replaying the recorded
    // input stream inside each symbol thread — seeding from PG as well would
    // double-insert every restored order. PG seed remains the fallback when
    // journaling is disabled.
    if journal_mode {
        tracing::info!("journal mode: skipping PG order-book seed (replay rebuilds state)");
    }
    if let Some(dir) = &execution_dir {
        let active_symbols: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT symbol FROM orders WHERE status IN ('PENDING', 'TRADING')",
        ).fetch_all(&pool).await?;
        for symbol in active_symbols {
            if symbols.contains(&symbol) {
                let log = ExecutionLog::open(symbol_execution_path(dir, &symbol)?)?;
                anyhow::ensure!(log.last_sequence() > 0,
                    "cannot start durable matching for {symbol}: active PG orders have no execution journal");
            }
        }
    }
    let rows = if journal_mode || execution_dir.is_some() {
        Vec::new()
    } else {
        sqlx::query_as::<_, DbOrder>(
            "SELECT * FROM orders WHERE status IN ('PENDING', 'TRADING') ORDER BY id ASC",
        )
        .fetch_all(&pool)
        .await
        .unwrap_or_default()
    };

    let mut restored = 0usize;
    let mut skipped = 0usize;
    for db_order in &rows {
        if db_order.order_type == "market"
            || (db_order.order_type == "ioc" && db_order.price.is_none())
        {
            skipped += 1;
            continue;
        }
        let remaining = db_order.quantity - db_order.filled;
        if remaining <= 0.0 {
            continue;
        }
        let side = if db_order.side == "buy" {
            Side::Buy
        } else {
            Side::Sell
        };
        let rules = SymbolRules::for_symbol(&db_order.symbol);
        let price_ticks = match rules.price_to_ticks(db_order.price.unwrap_or(0.0)) {
            Ok(v) => v,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let quantity_lots = match rules.quantity_to_lots(remaining) {
            Ok(v) => v,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let order = Order::new(
            db_order.id as u64,
            side,
            price_ticks,
            quantity_lots,
            TimeInForce::GTC,
            0,
        );
        if let Some(eng) = engines.get_mut(&db_order.symbol) {
            if eng.add_to_book(order).is_ok() {
                uid_maps.entry(db_order.symbol.clone()).or_default().insert(
                    db_order.id as u64,
                    (db_order.user_id as u64, order_update_stream_for_desk(0)),
                );
                restored += 1;
            }
        }
    }
    tracing::info!(
        "Restored {} active orders ({} non-restable skipped)",
        restored,
        skipped
    );

    // Detect crossed books after restoration: can happen if the engine crashed between
    // desk-server writing an order to DB and the engine receiving it via Aeron.
    // If bid >= ask for any symbol, cancel all orders for that symbol and rebuild fresh.
    {
        let repo = AccountRepository::new(&pool);
        let mut crossed_fixed = 0usize;
        for (sym, eng) in engines.iter_mut() {
            let bids = eng.get_top_levels(1, true);
            let asks = eng.get_top_levels(1, false);
            let crossed = matches!((bids.first(), asks.first()),
                (Some(&(bid, _)), Some(&(ask, _))) if bid >= ask);
            if !crossed {
                continue;
            }

            let rules = SymbolRules::for_symbol(sym);
            let best_bid = bids
                .first()
                .map(|&(p, _)| rules.ticks_to_price(p))
                .unwrap_or(0.0);
            let best_ask = asks
                .first()
                .map(|&(p, _)| rules.ticks_to_price(p))
                .unwrap_or(f64::MAX);
            tracing::warn!(
                "Crossed book for {} (bid={} >= ask={}) — cancelling all open orders and rebuilding",
                sym,
                best_bid,
                best_ask
            );

            #[allow(clippy::type_complexity)]
            let open_orders: Vec<(i64, i64, String, f64, f64, Option<f64>, f64)> = sqlx::query_as(
                "SELECT id, user_id, side, quantity, filled, price, freeze_price
                     FROM orders WHERE symbol=$1 AND status IN ('PENDING','TRADING')",
            )
            .bind(sym.as_str())
            .fetch_all(&pool)
            .await
            .unwrap_or_default();

            let sym_parts: Vec<&str> = sym.splitn(2, '_').collect();
            let base_asset = sym_parts.first().copied().unwrap_or("BTC");
            let quote_asset = sym_parts.last().copied().unwrap_or("USDT");

            for (id, user_id, side, quantity, filled, price, freeze_price) in &open_orders {
                let remaining = quantity - filled;
                if remaining > 0.0 {
                    if side == "sell" {
                        let _ = repo.release_frozen(*user_id, base_asset, remaining).await;
                    } else {
                        let fp = if *freeze_price > 0.0 {
                            Some(*freeze_price)
                        } else {
                            price.filter(|&p| p > 0.0)
                        };
                        if let Some(p) = fp {
                            let _ = repo
                                .release_frozen(*user_id, quote_asset, p * remaining)
                                .await;
                        }
                    }
                }
                let _ = sqlx::query(
                    "UPDATE orders SET status='CANCELED', updated_at=NOW() WHERE id=$1",
                )
                .bind(id)
                .execute(&pool)
                .await;
            }

            *eng = MatchingEngine::new(PoolConfig::default()).expect("engine");
            uid_maps.remove(sym.as_str());
            crossed_fixed += open_orders.len();
        }
        if crossed_fixed > 0 {
            tracing::warn!(
                "Fixed crossed book(s): cancelled {} orders total",
                crossed_fixed
            );
        }
    }

    // Cancel stale market orders from crash.
    {
        let repo = AccountRepository::new(&pool);
        let stale: Vec<(i64, i64, String, String, f64, f64, Option<f64>, f64)> = sqlx::query_as(
            "SELECT id, user_id, symbol, side, quantity, filled, price, freeze_price
             FROM orders WHERE status IN ('PENDING','TRADING') AND order_type='market'",
        )
        .fetch_all(&pool)
        .await
        .unwrap_or_default();

        let mut cleaned = 0usize;
        for (id, user_id, symbol, side, quantity, filled, row_price, freeze_price) in stale {
            let remaining = quantity - filled;
            if remaining > 0.0 {
                let sym_parts: Vec<&str> = symbol.splitn(2, '_').collect();
                let base_asset = sym_parts.first().copied().unwrap_or("BTC");
                let quote_asset = sym_parts.last().copied().unwrap_or("USDT");
                if side == "sell" {
                    let _ = repo.release_frozen(user_id, base_asset, remaining).await;
                } else {
                    let p = if freeze_price > 0.0 {
                        Some(freeze_price)
                    } else {
                        row_price.filter(|p| *p > 0.0)
                    };
                    if let Some(p) = p {
                        let _ = repo
                            .release_frozen(user_id, quote_asset, p * remaining)
                            .await;
                    }
                }
            }
            let _ =
                sqlx::query("UPDATE orders SET status='CANCELED', updated_at=NOW() WHERE id=$1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            cleaned += 1;
        }
        if cleaned > 0 {
            tracing::warn!("Cleaned up {} stale market orders", cleaned);
        }
    }

    // Keep one handle for the leader-election lease task (below).
    let lease_pool_keep = pool.clone();
    let snapshot_pool = pool.clone(); // T4: passed to symbol threads
    drop(pool);

    tracing::info!(
        "Exchange engine started — spawning {} symbol threads",
        symbols.len()
    );

    // ----- Latency tracer (optional, gated by TRACER_ENABLED env) ------------
    // Off by default. At 400K conns the live tracer (3 record_sym per msg)
    // pushed matching-thread batch_dur from ~4µs to ~276ms — the SystemTime
    // calls + unbounded mpsc sends + cache-line invalidation crushed the
    // hot path. Cheap `if let Some` guards remain on every call site so
    // turning it back on with `TRACER_ENABLED=1` requires no code changes.
    let tracer = if std::env::var("TRACER_ENABLED")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        spawn_tracer(
            &aeron_dir(),
            METRICS_CHANNEL,
            METRICS_STREAM,
            ENGINE_INSTANCE_ID,
        )
    } else {
        None
    };
    if tracer.is_some() {
        tracing::info!(
            "Exchange tracer connected (instance_id={})",
            ENGINE_INSTANCE_ID
        );
    }

    // ----- Leader election (EXCHANGE_LEADER_ELECT=1) --------------------------
    // One lease per engine process (role "engine"). The lease task renews
    // every ttl/3; symbol threads read the epoch atomic each loop. Losing a
    // held lease is fatal by design: exit, restart as standby, catch up
    // from the journal (which standby mode requires anyway).
    let leadership: Option<LeadershipHandle> = if leader_election {
        let epoch = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(-1));
        let handle = LeadershipHandle {
            epoch: epoch.clone(),
        };
        let holder = format!(
            "engine-{}-{}",
            std::process::id(),
            std::env::var("HOSTNAME").unwrap_or_default()
        );
        let lease_pool = lease_pool_keep.clone();
        let ttl: f64 = std::env::var("EXCHANGE_LEASE_TTL_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(6.0);
        tokio::spawn(async move {
            let mut was_leader = false;
            let mut tick =
                tokio::time::interval(std::time::Duration::from_secs_f64((ttl / 3.0).max(0.5)));
            loop {
                tick.tick().await;
                match lightning_infra::leader::try_acquire(
                    &lease_pool,
                    "engine",
                    &holder,
                    ttl,
                )
                .await
                {
                    Ok(Some(l)) => {
                        if !was_leader {
                            tracing::info!("LEADERSHIP ACQUIRED (epoch {})", l.epoch);
                            was_leader = true;
                        }
                        epoch.store(l.epoch, std::sync::atomic::Ordering::Relaxed);
                    }
                    Ok(None) => {
                        if was_leader {
                            // Lost a held lease: a new leader may already be
                            // publishing under a higher epoch. Do not linger.
                            tracing::error!("LEADERSHIP LOST — exiting for journal-based rejoin");
                            std::process::exit(17);
                        }
                        epoch.store(-1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(e) => {
                        tracing::warn!("lease check failed: {e}");
                        if was_leader {
                            tracing::error!("cannot renew held lease — exiting");
                            std::process::exit(17);
                        }
                    }
                }
            }
        });
        Some(handle)
    } else {
        None
    };

    // ----- Spawn one independent matching thread per symbol ------------------
    // Each thread creates its own AeronClient so publications don't contend.
    let mut handles = Vec::new();
    for (idx, symbol) in symbols.iter().enumerate() {
        let mut engine = engines.remove(symbol).expect("engine missing");
        let uid_map = uid_maps.remove(symbol).unwrap_or_default();
        // T4: restore the latest snapshot BEFORE the thread starts; the
        // replay then resumes from the snapshot's journal position rather
        // than genesis. Only in journal mode (a snapshot without bounded
        // replay would be re-applied from genesis and double-count).
        let snap_bound = if journal_mode {
            match lightning_matching_core::recovery::engine_snapshot::load_latest(&snapshot_pool, symbol).await {
                Ok(Some((snap, rec_id, pos))) => {
                    let n = engine.restore_resting(&snap);
                    tracing::info!(
                        "[{}] snapshot restored: {} resting orders, journal recording {} pos {}",
                        symbol, n, rec_id, pos
                    );
                    Some((rec_id, pos))
                }
                Ok(None) => None,
                Err(e) => {
                    tracing::warn!("[{}] snapshot load failed: {e} — full replay", symbol);
                    None
                }
            }
        } else {
            None
        };
        let handle = spawn_symbol_thread(
            idx,
            symbol.clone(),
            engine,
            tracer.clone(),
            uid_map,
            leadership.clone(),
            snapshot_pool.clone(),
            snap_bound,
            execution_dir.as_ref().map(|dir| symbol_execution_path(dir, symbol)).transpose()?,
        );
        handles.push(handle);
    }

    // Metrics endpoint (Prometheus text; scraped by VictoriaMetrics).
    if let Ok(addr) = std::env::var("ENGINE_METRICS_ADDR") {
        lightning_infra::metrics::spawn_metrics_listener(addr);
    }

    tokio::signal::ctrl_c().await?;
    tracing::info!("Shutting down exchange engine...");

    Ok(())
}
