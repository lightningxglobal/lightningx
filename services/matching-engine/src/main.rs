use aeron_wrapper::AeronClient;
use lightning_matching_core::recovery::execution_log::ExecutionLog;
use std::path::{Path, PathBuf};

mod boot;
mod catalog;
mod execution_journal;
mod matching;
mod process;

use matching::*;
use process::*;

use execution_journal::Event as ExecutionEvent;
use lightning_domain::symbol_rules::SymbolRules;
use lightning_domain::user::models::DbOrder;
use lightning_infra::db;
use lightning_matching_core::engine::{MatchingEngine, PoolConfig};
use lightning_matching_core::market_data::DepthSnapshotEvent;
use lightning_matching_core::order::{Order, Side};
use lightning_model::{OrderReason, OrderStatus};
use lightning_transport::aeron::aeron_channels::{
    DEPTH_STREAM, DEPTH50_STREAM, LEVEL2_STREAM, METRICS_CHANNEL, METRICS_STREAM,
    ORDER_UPDATE_STREAM_BASE, TRADE_STREAM, aeron_dir, depth_channel, order_update_channel,
    order_update_stream_for_desk, orders_channel, orders_stream_for_symbol, trade_channel,
};
use lightning_transport::aeron::aeron_transport::{
    AeronMarketDataPublisher, AeronOrderSubscriber, AeronOrderUpdatePublisher, AeronTradePublisher,
    separate_ipc_order_sessions_enabled,
};
use lightning_transport::tracer::{ENGINE_INSTANCE_ID, spawn_tracer};
use lightning_transport::wire::sbe::TradeNotification;
use lightning_transport::{
    InboundMsg, MarketDataPublisher, OrderSubscriber, OrderUpdateMsg, OrderUpdatePublisher,
    TradePublisher, side_to_wire,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The price at which a live stored order rests in a book, or None for
/// one that never rests: a market order, an IOC or FOK limit, or a limit
/// with no price.
fn resting_price_atoms(order: &DbOrder) -> Option<i64> {
    use lightning_model::{OrderType, TimeInForce as ModelTif};
    let limit = order.order_type == i16::from(OrderType::Limit.code());
    let rests = [ModelTif::GTC, ModelTif::PostOnly]
        .iter()
        .any(|tif| order.time_in_force == i16::from(tif.code()));
    order.price_atoms.filter(|_| limit && rests)
}

/// Every stored live order (pending, open, partially filled), as stored.
async fn load_live_orders(pool: &sqlx::PgPool) -> sqlx::Result<Vec<DbOrder>> {
    sqlx::query_as::<_, DbOrder>("SELECT * FROM orders_active_readable WHERE status IN (1, 2, 3) ORDER BY id ASC")
        .fetch_all(pool)
        .await
}

/// PG-seeded boot: each engine continues its symbol's trade ids after the
/// highest `trade_id` stored in `trades` or `fills` (a fill row can land
/// without its trade row), whatever binary wrote them (so a
/// roll-back-then-forward also continues). Ids of trades not yet flushed by
/// pg-writer at boot are not seen; pg-writer counts any resulting
/// collision. Journal and execution-log boots restore the sequence
/// exactly and never call this (an empty journal uses
/// [`stored_last_trade_ids`] instead: see `empty_journal_trade_seed`).
async fn seed_trade_sequences(
    pool: &sqlx::PgPool,
    engines: &mut HashMap<String, MatchingEngine>,
) -> anyhow::Result<()> {
    let symbols: Vec<String> = engines.keys().cloned().collect();
    let stored = stored_last_trade_ids(pool, &symbols).await?;
    for (symbol, engine) in engines.iter_mut() {
        let last = stored.get(symbol).copied().unwrap_or(0);
        engine.seed_trade_sequence(last);
        if last > 0 {
            tracing::info!("[{symbol}] trade ids continue after {last}");
        }
    }
    Ok(())
}

/// Per symbol, the highest `trade_id` stored in `trades` or `fills`.
async fn stored_last_trade_ids(
    pool: &sqlx::PgPool,
    symbols: &[String],
) -> anyhow::Result<HashMap<String, u64>> {
    let mut stored = HashMap::with_capacity(symbols.len());
    for symbol in symbols {
        let last: i64 = sqlx::query_scalar(
            "SELECT GREATEST(
                 (SELECT COALESCE(MAX(trade_id), 0) FROM trades_readable WHERE symbol = $1),
                 (SELECT COALESCE(MAX(trade_id), 0) FROM fills_readable WHERE symbol = $1))",
        )
        .bind(symbol.as_str())
        .fetch_one(pool)
        .await?;
        stored.insert(symbol.clone(), stored_last_trade_id(symbol, last)?);
    }
    Ok(stored)
}

/// Wait until a symbol thread ends — panicked (boot failure, replay
/// divergence, …) or returned — and describe it. Polls `is_finished`, so the
/// symbol threads themselves are untouched.
async fn watch_symbol_threads(
    handles: &mut Vec<(String, std::thread::JoinHandle<()>)>,
    poll: Duration,
) -> String {
    loop {
        if let Some(i) = handles.iter().position(|(_, handle)| handle.is_finished()) {
            let (symbol, handle) = handles.swap_remove(i);
            return match handle.join() {
                Ok(()) => format!("matching thread for {symbol} returned"),
                Err(_) => format!("matching thread for {symbol} panicked"),
            };
        }
        tokio::time::sleep(poll).await;
    }
}

/// The stored `MAX(trade_id)` as the engine's last trade id. trades.trade_id
/// has CHECK (> 0), so a negative max means the table is not what this
/// engine expects: refuse rather than restart ids at 1.
fn stored_last_trade_id(symbol: &str, max: i64) -> anyhow::Result<u64> {
    u64::try_from(max)
        .map_err(|_| anyhow::anyhow!("[{symbol}] negative MAX(trade_id) {max} in trades"))
}

/// SYMBOLS is the shared routing directory. MATCHER_SYMBOLS selects which
/// entries this process hosts without changing their positions in the directory.
fn hosted_symbols(directory: &str, selected: Option<&str>) -> anyhow::Result<Vec<String>> {
    let mut symbols = Vec::new();
    for symbol in selected.unwrap_or(directory).split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if selected.is_some() {
            anyhow::ensure!(directory.split(',').any(|entry| entry.trim() == symbol),
                "MATCHER_SYMBOLS contains {symbol:?}, absent from SYMBOLS");
            anyhow::ensure!(!symbols.iter().any(|entry| entry == symbol),
                "MATCHER_SYMBOLS repeats {symbol:?}");
        }
        symbols.push(symbol.to_owned());
    }
    anyhow::ensure!(selected.is_none() || !symbols.is_empty(), "MATCHER_SYMBOLS is empty");
    Ok(symbols)
}

fn pair_initializer(root: &Path, symbols: &[String], designated: bool) -> anyhow::Result<bool> {
    let mut existing = 0;
    for symbol in symbols {
        let stream = orders_stream_for_symbol(symbol);
        let wal = matching::wal::exists(&root.join(format!("{stream}.wal")))?;
        let origin = root.join(format!("{stream}.origin")).try_exists()?;
        anyhow::ensure!(wal == origin, "incomplete history for {symbol}");
        existing += usize::from(wal);
    }
    anyhow::ensure!(existing == symbols.len() || (existing == 0 && designated),
        "incomplete pair history or no designated initializer");
    Ok(existing == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_matching_core::engine::PoolConfig;
    use lightning_matching_core::order::TimeInForce;

    fn stored(order_type: i16, time_in_force: i16, price_atoms: Option<i64>) -> DbOrder {
        let now = sqlx::types::chrono::Utc::now();
        DbOrder {
            id: 1,
            user_id: 1,
            trading_account_no: 0,
            symbol: "BTC_USDT".into(),
            side: 1,
            order_type,
            time_in_force,
            flags: 0,
            source: 1,
            price_atoms,
            quantity_atoms: 1_000_000,
            filled_atoms: 0,
            trigger_price_atoms: None,
            trigger_direction: None,
            parent_order_id: None,
            status: 2,
            reason: None,
            client_order_id: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn hosted_symbols_are_a_subset_of_the_shared_routing_directory() {
        let directory = "BTC_USDT,ETH_USDT";
        assert_eq!(hosted_symbols(directory, Some(" ETH_USDT ")).unwrap(), ["ETH_USDT"]);
        assert_eq!(hosted_symbols("ETH_USDT", None).unwrap(), ["ETH_USDT"]);
        assert_eq!(hosted_symbols(directory, None).unwrap(), ["BTC_USDT", "ETH_USDT"]);
        for invalid in ["", "BTC_USDT,BTC_USDT", "SOL_USDT"] {
            assert!(hosted_symbols(directory, Some(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn pair_boot_requires_an_explicit_fresh_history_and_rejects_partial_state() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let symbols = vec!["BTC_USDT".to_string()];
        assert!(pair_initializer(&root, &symbols, true).unwrap());
        assert!(pair_initializer(&root, &symbols, false).is_err());
        let stream = orders_stream_for_symbol(&symbols[0]);
        std::fs::write(root.join(format!("{stream}.wal")), []).unwrap();
        assert!(pair_initializer(&root, &symbols, true).is_err());
        std::fs::create_dir(root.join(format!("{stream}.origin"))).unwrap();
        assert!(!pair_initializer(&root, &symbols, true).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Only a priced limit GTC or post-only order rests in a book.
    #[test]
    fn only_resting_orders_are_seeded() {
        let price = Some(5_000_000_000_000);
        assert_eq!(
            resting_price_atoms(&stored(1, 1, price)),
            price,
            "limit gtc"
        );
        assert_eq!(
            resting_price_atoms(&stored(1, 4, price)),
            price,
            "limit post_only"
        );
        assert_eq!(resting_price_atoms(&stored(1, 2, price)), None, "limit ioc");
        assert_eq!(resting_price_atoms(&stored(1, 3, price)), None, "limit fok");
        assert_eq!(
            resting_price_atoms(&stored(2, 2, price)),
            None,
            "capped market"
        );
        assert_eq!(resting_price_atoms(&stored(2, 2, None)), None, "market");
    }

    /// A PG-seeded boot loads the stored rows as they are and writes none:
    /// it seeds an open GTC order, leaves a pending one pending, plans a
    /// canceled update for this engine's rows that cannot rest (market,
    /// IOC, a price off the tick grid), and ignores closed rows and another
    /// engine's symbol. Only the test user's rows are used, so other tests'
    /// rows in the shared DB are safe.
    #[tokio::test]
    async fn pg_seed_loads_rows_as_is_and_plans_closes() {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let Ok(pool) = db::create_pool_sized(&url, 2).await else {
            println!("skip: no PostgreSQL");
            return;
        };
        db::run_migrations(&pool).await.unwrap();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("engine_boot_{nanos}@lightning.test"))
        .fetch_one(&pool)
        .await
        .unwrap();
        // (symbol, order_type, time_in_force, status, price_atoms): open GTC,
        // pending GTC, open market, partially filled IOC, open GTC off the
        // tick grid, filled GTC, and an open market another engine serves.
        let rows = [
            ("BTC_USDT", 1, 1, 2, 5_000_000_000_000_i64),
            ("BTC_USDT", 1, 1, 1, 5_000_000_000_000),
            ("BTC_USDT", 2, 2, 2, 5_000_000_000_000),
            ("BTC_USDT", 1, 2, 3, 5_000_000_000_000),
            ("BTC_USDT", 1, 1, 2, 5_000_000_000_001),
            ("BTC_USDT", 1, 1, 4, 5_000_000_000_000),
            ("ETH_USDT", 2, 2, 2, 300_000_000_000),
        ];
        let base = 940_000_000_000 + user * 10;
        for (i, (symbol, order_type, tif, status, price)) in rows.iter().enumerate() {
            sqlx::query(
                "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                     price_atoms, quantity_atoms, filled_atoms)
                 VALUES ($1, $2, instrument_id_of($6), 1, $3, $4, 1, $5, $7, 1000000,
                         CASE WHEN $5 = 4 THEN 1000000 ELSE 0 END)",
            )
            .bind(base + i as i64)
            .bind(user)
            .bind(*order_type as i16)
            .bind(*tif as i16)
            .bind(*status as i16)
            .bind(*symbol)
            .bind(*price)
            .execute(&pool)
            .await
            .unwrap();
        }
        let stored = || async {
            sqlx::query_as::<_, (i16, Option<i16>)>(
                "SELECT status, reason FROM orders WHERE user_id = $1 ORDER BY id",
            )
            .bind(user)
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let before = stored().await;

        let loaded = load_live_orders(&pool).await;
        let mut engines: HashMap<String, MatchingEngine> = [(
            "BTC_USDT".to_string(),
            MatchingEngine::new(PoolConfig::default()).unwrap(),
        )]
        .into();
        let mut uid_maps = HashMap::new();
        let mine: Vec<DbOrder> = loaded
            .unwrap()
            .into_iter()
            .filter(|o| o.user_id == user)
            .collect();
        let outcome = boot::seed_books(&mine, &mut engines, &mut uid_maps);
        let after = stored().await;
        for sql in [
            "DELETE FROM orders WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(&pool).await;
        }

        assert_eq!(after, before, "the boot writes no order row");
        assert_eq!(
            (outcome.restored, outcome.pending, outcome.unlisted),
            (1, 1, 0)
        );
        let close = |i: i64| boot::BootClose {
            order_id: (base + i) as u64,
            user_id: user as u64,
            remaining_qty: 0.01,
        };
        assert_eq!(
            outcome.closes,
            HashMap::from([("BTC_USDT".to_string(), vec![close(2), close(3), close(4)])])
        );
        assert!(
            engines["BTC_USDT"].contains_order(base as u64),
            "the open GTC order rests"
        );
        assert!(
            !engines["BTC_USDT"].contains_order(base as u64 + 1),
            "the pending one does not"
        );
    }

    /// A journal-mode thread seeds its trade ids from PG only when nothing
    /// replays (no snapshot, no prior recording, empty execution log).
    #[test]
    fn empty_journal_seeds_trade_ids_from_the_stored_max() {
        use crate::matching::empty_journal_trade_seed as seed;
        assert_eq!(
            seed(false, 0, 0, Some(41)),
            Some(41),
            "empty journal: continue after PG"
        );
        assert_eq!(seed(false, 0, 0, Some(0)), None, "nothing stored");
        assert_eq!(seed(false, 0, 0, None), None, "not journal mode");
        assert_eq!(
            seed(true, 0, 0, Some(41)),
            None,
            "the snapshot carries the sequence"
        );
        assert_eq!(
            seed(false, 2, 0, Some(41)),
            None,
            "the replay restores the sequence"
        );
        assert_eq!(
            seed(false, 0, 7, Some(41)),
            None,
            "the execution log restores the sequence"
        );
    }

    /// A PG-seeded engine continues after its own symbol's highest stored
    /// trade id, in `trades` or `fills`, and ignores other symbols'; a
    /// symbol without trades starts at 1.
    #[tokio::test]
    async fn pg_seed_continues_trade_ids_after_stored_max() {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let Ok(pool) = db::create_pool_sized(&url, 2).await else {
            println!("skip: no PostgreSQL");
            return;
        };
        db::run_migrations(&pool).await.unwrap();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let (mine, other, empty) = (
            format!("TS{nanos}"),
            format!("TO{nanos}"),
            format!("TE{nanos}"),
        );
        for symbol in [&mine, &other] {
            sqlx::query("INSERT INTO symbols (symbol, base_asset, quote_asset, active) VALUES ($1, 'X', 'USDT', FALSE) ON CONFLICT (symbol) DO NOTHING")
                .bind(symbol).execute(&pool).await.unwrap();
        }
        for (symbol, trade_id) in [(&mine, 5_i64), (&mine, 9), (&other, 100)] {
            sqlx::query(
                "INSERT INTO trades (instrument_id, trade_id, buy_order_id, sell_order_id, taker_side,
                                     price_atoms, quantity_atoms)
                 VALUES (instrument_id_of($1), $2, 1, 2, 1, 100000000, 100000000)",
            )
            .bind(symbol.as_str())
            .bind(trade_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        // A fill whose trade row is missing, above every stored trade.
        sqlx::query(
            "INSERT INTO fills (instrument_id, trade_id, liquidity, order_id, user_id, side,
                                price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at)
             VALUES (instrument_id_of($1), 12, 2, 1, 1, 1, 100000000, 100000000, 0, 0, NOW())",
        )
        .bind(mine.as_str())
        .execute(&pool)
        .await
        .unwrap();
        let mut engines: HashMap<String, MatchingEngine> = [&mine, &empty]
            .into_iter()
            .map(|s| {
                (
                    s.clone(),
                    MatchingEngine::new(PoolConfig::default()).unwrap(),
                )
            })
            .collect();
        let seeded = seed_trade_sequences(&pool, &mut engines).await;
        for table in ["trades", "fills"] {
            let _ = sqlx::query(&format!("DELETE FROM {table} WHERE symbol = ANY($1)"))
                .bind(vec![mine.clone(), other.clone()])
                .execute(&pool)
                .await;
        }
        seeded.unwrap();
        assert_eq!(engines[&mine].last_trade_id(), 12);
        assert_eq!(engines[&empty].last_trade_id(), 0);
        let engine = engines.get_mut(&mine).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 1, TimeInForce::GTC, 1))
            .unwrap();
        let fill = engine
            .place_order(Order::new(2, Side::Buy, 100, 1, TimeInForce::IOC, 2))
            .unwrap();
        assert_eq!((fill.fills.len(), fill.first_trade_id), (1, 13));
    }

    /// The watchdog reports the first symbol thread that ends, panicked or
    /// returned, while the others keep running.
    #[tokio::test]
    async fn watchdog_reports_a_dead_symbol_thread() {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let alive = std::thread::spawn(move || {
            let _ = stop_rx.recv();
        });
        let dead = std::thread::spawn(|| panic!("boot failed"));
        let mut handles = vec![
            ("AAA_USDT".to_string(), alive),
            ("BBB_USDT".to_string(), dead),
        ];
        let report = tokio::time::timeout(
            Duration::from_secs(5),
            watch_symbol_threads(&mut handles, Duration::from_millis(10)),
        )
        .await
        .expect("watchdog fires");
        assert!(
            report.contains("BBB_USDT") && report.contains("panicked"),
            "{report}"
        );
        let _ = stop_tx.send(());

        let returned = std::thread::spawn(|| {});
        let report = watch_symbol_threads(
            &mut vec![("CCC_USDT".to_string(), returned)],
            Duration::from_millis(10),
        )
        .await;
        assert!(
            report.contains("CCC_USDT") && report.contains("returned"),
            "{report}"
        );
    }

    #[test]
    fn negative_stored_trade_id_max_fails_the_boot() {
        assert_eq!(stored_last_trade_id("BTC_USDT", 0).unwrap(), 0);
        assert_eq!(stored_last_trade_id("BTC_USDT", 41).unwrap(), 41);
        let err = stored_last_trade_id("BTC_USDT", -1)
            .unwrap_err()
            .to_string();
        assert!(err.contains("BTC_USDT") && err.contains("-1"), "{err}");
    }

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
        assert!(!outside_price_band(
            &engine,
            Side::Buy,
            1_000_000,
            10_000,
            0
        ));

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

    if std::env::args().nth(1).as_deref() == Some("verify-input-wal") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        anyhow::ensure!(matches!(args.len(), 3 | 4), "usage: verify-input-wal PATH SYMBOL HISTORY [FIRST]");
        // Without FIRST, verify from the oldest segment retention has left.
        let first = match args.get(3) {
            Some(first) => first.parse()?,
            None => matching::wal::oldest_first(Path::new(&args[0]))?,
        };
        let last = matching::wal::replay(Path::new(&args[0]), &args[1], args[2].parse()?, first, |_, _, _| Ok(()))?;
        println!("last_sequence={last}");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("repair-input-wal") {
        let mut args: Vec<_> = std::env::args().skip(2).collect();
        let apply = args.last().is_some_and(|arg| arg == "--apply");
        if apply { args.pop(); }
        anyhow::ensure!(args.len() == 3, "usage: repair-input-wal PATH SYMBOL HISTORY [--apply]");
        let report = matching::wal::repair_tail(Path::new(&args[0]), &args[1], args[2].parse()?, apply)?;
        println!("last_sequence={} durable_sequence={} kept_bytes={} discarded_bytes={} applied={}",
            report.last, report.durable, report.kept_bytes, report.discarded_bytes, apply && report.discarded_bytes > 0);
        return Ok(());
    }
    let journal_mode = lightning_transport::aeron::journal::archive_config_from_env().is_some();
    let execution_dir = std::env::var_os("MATCHER_EXECUTION_DIR").map(PathBuf::from);
    let leader_election = std::env::var("EXCHANGE_LEADER_ELECT").as_deref() == Ok("1");
    let replica_role = std::env::var("MATCHER_ROLE").or_else(|_| std::env::var("MATCHER_EXPERIMENT_ROLE")).ok();
    let managed = matches!(replica_role.as_deref(), Some("a" | "b"));
    if managed {
        anyhow::ensure!(std::env::var_os("MATCHER_CONTROL_DIR").is_some() && std::env::var_os("MATCHER_WAL_DIR").is_some()
            && std::env::var_os("MATCHER_DR_DIR").is_some(), "invalid managed matcher directories");
    }
    let dr_boot = std::env::var_os("MATCHER_DR_DIR").is_some();
    if std::env::var_os("MATCHER_WAL_DIR").is_some() {
        anyhow::ensure!(matches!(replica_role.as_deref(), Some("primary")) || dr_boot,
            "MATCHER_WAL_DIR requires a primary or a recovering standby");
    }
    if dr_boot {
        anyhow::ensure!((matches!(replica_role.as_deref(), Some("standby" | "secondary")) || managed)
            && std::env::var_os("MATCHER_WAL_DIR").is_some(), "DR standby requires a sequenced WAL");
    }
    if let Some(role) = replica_role.as_deref() {
        anyhow::ensure!(managed || (matches!(role, "primary" | "standby" | "secondary") && orders_channel() == "aeron:ipc"),
            "unknown matcher role or non-IPC fixed-role experiment");
        anyhow::ensure!(!journal_mode && !leader_election && execution_dir.is_none(),
            "sequenced matcher roles use local WAL and matcher-side ownership");
    }
    if separate_ipc_order_sessions_enabled(&orders_channel()) && (journal_mode || leader_election) {
        anyhow::bail!(
            "Separate IPC order sessions require a single engine without Archive or leader election"
        );
    }

    if let Some(dir) = &execution_dir {
        anyhow::ensure!(
            !journal_mode && !leader_election,
            "local execution logging requires a single matcher without Archive"
        );
        std::fs::create_dir_all(dir)?;
    }

    let database_url = db::database_url_from_env()
        .unwrap_or_else(|| "postgres://user:password@localhost:5432/mydb".to_string());

    let directory = std::env::var("SYMBOLS").unwrap_or_else(|_| "ETH_USDT,BTC_USDT,SOL_USDT".to_string());
    let symbols = hosted_symbols(&directory, std::env::var("MATCHER_SYMBOLS").ok().as_deref())?;
    let (_catalog, gates) = catalog::start(&symbols).await?;
    // Each symbol thread and the restore below take SymbolRules::for_symbol
    // on these: refuse to start without rules.
    if let Some(symbol) =
        lightning_domain::symbol_rules::first_unlisted(symbols.iter().map(String::as_str))
    {
        anyhow::bail!("SYMBOLS lists {symbol:?}, which has no symbol rules");
    }

    let initialize_pair = if managed {
        let wal_dir = PathBuf::from(std::env::var_os("MATCHER_WAL_DIR").unwrap());
        let initialize = pair_initializer(&wal_dir, &symbols,
            std::env::var("MATCHER_INIT_HISTORY").as_deref() == Ok("1"))?;
        if initialize {
            // An incomplete deployment must be inspected before another initializer runs.
            std::fs::File::create_new(wal_dir.join("pair-initialized"))?.sync_all()?;
            std::fs::File::open(&wal_dir)?.sync_all()?;
        }
        initialize
    } else { false };
    let dr_boot = dr_boot && !initialize_pair;

    let pool = if dr_boot {
        // Workers reconstruct the origin, routing and trade sequence from local files.
        sqlx::PgPool::connect_lazy(&database_url)?
    } else {
        db::create_pool(&database_url).await?
    };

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
        let active_symbols: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT symbol FROM orders_active_readable WHERE status IN (1, 2, 3)")
                .fetch_all(&pool)
                .await?;
        for symbol in active_symbols {
            if symbols.contains(&symbol) {
                let log = ExecutionLog::open(symbol_execution_path(dir, &symbol)?)?;
                anyhow::ensure!(
                    log.last_sequence() > 0,
                    "cannot start durable matching for {symbol}: active PG orders have no execution journal"
                );
            }
        }
    }
    let rows = if dr_boot || journal_mode || execution_dir.is_some() {
        Vec::new()
    } else if std::env::var_os("MATCHER_WAL_DIR").is_some() {
        load_live_orders(&pool).await?
    } else {
        // Still boots on a failed read (owner ruling), but never silently.
        load_live_orders(&pool).await.unwrap_or_else(|error| {
            tracing::error!(
                "loading the stored live orders failed: {error}; the books start EMPTY"
            );
            Vec::new()
        })
    };

    // Rows are loaded as they are: the boot writes no order row. A row
    // that cannot rest is closed through the symbol thread's normal
    // CANCELED update (boot::seed_books).
    let seeded = boot::seed_books(&rows, &mut engines, &mut uid_maps);
    let mut boot_closes = seeded.closes;
    tracing::info!(
        "Restored {} active orders; {} to close canceled, {} left pending, {} in unlisted symbols",
        seeded.restored,
        boot_closes.values().map(Vec::len).sum::<usize>(),
        seeded.pending,
        seeded.unlisted,
    );

    // A crossed book after the seed (an order the engine never matched,
    // e.g. written to PG before a crash) halts its symbol: no order is
    // changed, the symbol thread refuses every input, and the operator
    // fixes the data and restarts. Other symbols run normally.
    let mut halted: Vec<String> = Vec::new();
    for (symbol, engine) in &engines {
        let Some(crossed) = boot::crossed_book(engine) else {
            continue;
        };
        // Listed: engines are built only for SYMBOLS, checked above.
        let rules = SymbolRules::for_symbol(symbol);
        lightning_infra::metrics::counter("engine_crossed_book_halts_total").inc();
        tracing::error!(
            symbol = symbol.as_str(),
            best_bid = rules.ticks_to_price(crossed.best_bid_ticks),
            best_ask = rules.ticks_to_price(crossed.best_ask_ticks),
            crossing_order_ids = ?crossed.order_ids,
            "CROSSED BOOK after the PG seed: {symbol} HALTED (refuses all orders and cancels); \
             fix the stored orders and restart"
        );
        halted.push(symbol.clone());
    }

    // Journal mode: the stored trade ids, for a symbol thread that finds
    // its journal empty (nothing else restores its trade sequence then).
    let mut journal_trade_seeds = if journal_mode {
        stored_last_trade_ids(&pool, &symbols).await?
    } else {
        HashMap::new()
    };

    // PG-seeded boot only: no snapshot or log carries the trade sequence
    // here: continue each symbol's trade ids after the highest stored one.
    if !(dr_boot || journal_mode || execution_dir.is_some()) {
        seed_trade_sequences(&pool, &mut engines).await?;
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
    lightning_transport::trace::start(lightning_transport::trace::Role::Engine);
    // Old beacon client: its own switch, so it never shares an instance id with
    // the per-order path tracing (`TRACER_ENABLED`).
    let tracer = if std::env::var("LEGACY_TRACER_ENABLED")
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
    let lease_holder = format!(
        "engine-{}-{}",
        std::process::id(),
        std::env::var("HOSTNAME").unwrap_or_default()
    );
    let leadership: Option<LeadershipHandle> = if leader_election {
        let epoch = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(-1));
        let handle = LeadershipHandle {
            epoch: epoch.clone(),
        };
        let holder = lease_holder.clone();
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
                match lightning_infra::leader::try_acquire(&lease_pool, "engine", &holder, ttl)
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
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut handles = Vec::new();
    for (idx, symbol) in symbols.iter().enumerate() {
        let mut engine = engines.remove(symbol).expect("engine missing");
        let uid_map = uid_maps.remove(symbol).unwrap_or_default();
        // T4: restore the latest snapshot BEFORE the thread starts; the
        // replay then resumes from the snapshot's journal position rather
        // than genesis. Only in journal mode (a snapshot without bounded
        // replay would be re-applied from genesis and double-count).
        let snap_bound = if journal_mode {
            match lightning_matching_core::recovery::engine_snapshot::load_latest(
                &snapshot_pool,
                symbol,
            )
            .await
            {
                Ok(Some((snap, rec_id, pos))) => {
                    let n = engine.restore_resting(&snap);
                    tracing::info!(
                        "[{}] snapshot restored: {} resting orders, trade_sequence {}, journal recording {} pos {}",
                        symbol,
                        n,
                        snap.trade_sequence,
                        rec_id,
                        pos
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
            symbols.clone(),
            stop.clone(),
            symbol.clone(),
            engine,
            tracer.clone(),
            uid_map,
            leadership.clone(),
            snapshot_pool.clone(),
            snap_bound,
            execution_dir
                .as_ref()
                .map(|dir| symbol_execution_path(dir, symbol))
                .transpose()?,
            journal_trade_seeds.remove(symbol),
            boot_closes.remove(symbol).unwrap_or_default(),
            halted.contains(symbol),
            gates[symbol].clone(),
            initialize_pair,
        );
        handles.push((symbol.clone(), handle));
    }

    // Metrics endpoint (Prometheus text; scraped by VictoriaMetrics).
    if let Ok(addr) = std::env::var("ENGINE_METRICS_ADDR") {
        lightning_infra::metrics::spawn_metrics_listener(addr);
    }

    // A symbol thread that ends (a panic only logs through the panic hook)
    // must take the process down: otherwise it stays up — and, with
    // election, keeps renewing the lease — while that symbol executes
    // nothing. Release a held lease first so a standby takes over without
    // waiting out the TTL (exit alone would leave it to expire).
    let mut termination = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let shutdown = async {
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = termination.recv() => Ok(()),
        }
    };
    tokio::select! {
        signal = shutdown => {
            signal?;
            tracing::info!("Shutting down exchange engine...");
            if std::env::var_os("MATCHER_WAL_DIR").is_some() {
                let control = std::env::var_os("MATCHER_CONTROL_DIR").map(PathBuf::from);
                let slot = replica_role.as_deref().filter(|_| managed);
                matching::drain_and_confirm_stop(&stop, handles, control.as_deref().zip(slot))?;
            }
            Ok(())
        }
        dead = watch_symbol_threads(&mut handles, Duration::from_millis(100)) => {
            tracing::error!("{dead} — exiting");
            if leader_election {
                let release = lightning_infra::leader::release(&lease_pool_keep, "engine", &lease_holder);
                if let Ok(Err(e)) | Err(e) = tokio::time::timeout(Duration::from_secs(1), release)
                    .await
                    .map_err(anyhow::Error::from)
                {
                    tracing::warn!("lease release failed: {e} — it expires after its TTL");
                }
            }
            std::process::exit(70);
        }
    }
}
