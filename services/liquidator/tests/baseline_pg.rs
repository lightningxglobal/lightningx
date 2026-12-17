//! The liquidator's start-up read of the database: cash, positions, margin mode and the
//! pg-writer checkpoints, in one snapshot.

use liquidator::baseline::read_baseline;
use liquidator::MarginMode;
use lightning_infra::db;

fn symbol() -> [u8; 16] {
    let mut s = [0u8; 16];
    s[..8].copy_from_slice(b"BTC_USDT");
    s
}

#[tokio::test]
async fn baseline_reads_cash_positions_mode_and_checkpoints() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("skip: no DATABASE_URL");
        return;
    };
    let pg = db::create_pool_sized(&url, 2).await.expect("pool");
    db::run_migrations(&pg).await.expect("migrations");

    // Users 910_001 (shard 1 of 2, cross, with a liquidation remainder),
    // 910_002 (shard 0, isolated) and 910_004 (shard 0, flat). Only shard-owned
    // rows must come back for owner 1 and owner 0 respectively.
    for id in [910_001i64, 910_002, 910_004] {
        sqlx::query("INSERT INTO users (id, email, password_hash) VALUES ($1, $2, 'x') ON CONFLICT DO NOTHING")
            .bind(id).bind(format!("baseline-{id}@test.invalid")).execute(&pg).await.unwrap();
        sqlx::query("DELETE FROM positions WHERE user_id = $1").bind(id).execute(&pg).await.unwrap();
        sqlx::query("DELETE FROM isolated_margin_markets WHERE user_id = $1").bind(id).execute(&pg).await.unwrap();
        sqlx::query("INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status, cash_atoms, version)
                     VALUES ($1, 5000, 100, 0, 'normal', 4000, 7)
                     ON CONFLICT (user_id) DO UPDATE SET equity_atoms=5000, used_margin_atoms=100, cash_atoms=4000, version=7")
            .bind(id).execute(&pg).await.unwrap();
    }
    for (id, remainder_id, remainder_qty) in [(910_001i64, 99i64, 4i64), (910_002, 0, 0)] {
        sqlx::query("INSERT INTO positions (user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage, used_margin_atoms,
                                            cost_atoms, maintenance_atoms, bankruptcy_price_ticks, remainder_order_id, remainder_qty_lots, margin_mode)
                     VALUES ($1, instrument_id_of('BTC_USDT'), 'short', 5, 50000, 10, 100, 2500, 30, 55000, $2, $3, $4)")
            .bind(id).bind(remainder_id).bind(remainder_qty).bind(if id == 910_002 { 2i16 } else { 1i16 }).execute(&pg).await.unwrap();
    }
    sqlx::query("INSERT INTO isolated_margin_markets (user_id, instrument_id) VALUES (910002, instrument_id_of('BTC_USDT'))").execute(&pg).await.unwrap();
    // Publisher 7 has writer lanes 0 and 2 (id | lane << 16); the slower lane decides.
    for (id, seq) in [(7i32, 100i64), (7 | (2 << 16), 50), (8, 42)] {
        sqlx::query("INSERT INTO persist_checkpoints (publisher_id, last_seq) VALUES ($1, $2)
                     ON CONFLICT (publisher_id) DO UPDATE SET last_seq = $2")
            .bind(id).bind(seq).execute(&pg).await.unwrap();
    }

    // The preference remains isolated. The same instrument also has a cross leg.
    sqlx::query("INSERT INTO positions (user_id, instrument_id, margin_mode, side, qty_lots, entry_price_ticks,
                     leverage, used_margin_atoms, cost_atoms, maintenance_atoms)
                 VALUES (910002, instrument_id_of('BTC_USDT'), 1, 'long', 2, 50000, 10, 40, 1000, 12)")
        .execute(&pg).await.unwrap();
    sqlx::query("UPDATE risk_accounts SET used_margin_atoms=140 WHERE user_id=910002")
        .execute(&pg).await.unwrap();

    let symbols = [(symbol(), 1_000_000i64)];
    let baseline = read_baseline(&pg, 2, 5, &symbols).await.expect("baseline");

    assert_eq!(baseline.checkpoints.get(&7), Some(&50), "the slowest writer lane");
    assert_eq!(baseline.checkpoints.get(&8), Some(&42));

    let cross = baseline.accounts.get(&910_001).expect("shard-1 user present");
    assert_eq!((cross.owner, cross.cash_atoms, cross.account_version), (1, 4000, 7));
    assert_eq!(cross.owner_epoch, 5);
    assert_eq!(cross.used_margin_atoms, Some(100));
    let p = &cross.positions[0];
    assert!(p.mode == MarginMode::Cross);
    assert_eq!((p.qty_lots, p.entry_ticks, p.cost_atoms, p.maintenance_atoms, p.notional_scale),
               (5, 50_000, Some(2500), 30, 1_000_000));
    assert_eq!(p.bankruptcy_ticks, Some(55_000));
    let r = p.liquidation_remainder.expect("remainder");
    assert_eq!((r.order_id, r.qty_lots), (99, 4));
    assert_eq!(p.mark_ticks, None);

    let isolated = baseline.accounts.get(&910_002).expect("shard-0 user present");
    assert_eq!(isolated.owner, 0);
    assert_eq!(isolated.used_margin_atoms, Some(140));
    assert_eq!(isolated.positions.len(), 2);
    assert!(isolated.positions[0].mode == MarginMode::Cross);
    assert_eq!(isolated.positions[0].qty_lots, 2);
    assert!(isolated.positions[1].mode == MarginMode::Isolated { collateral_atoms: 100 });
    assert!(isolated.positions[1].liquidation_remainder.is_none());

    // A user with cash and no position is still an account (cash can change what a later fill means).
    let flat = baseline.accounts.get(&910_004).expect("flat user present");
    assert!(flat.positions.is_empty());
}
