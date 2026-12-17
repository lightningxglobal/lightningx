//! The liquidator's state at start-up, read from the database the pg-writer maintains.
//! After this it only applies the OMS's change events (see `persist_intake`).

use crate::wire::AccountFrame;
use crate::{MarginMode, Position};
use lightning_domain::risk::{LiquidationRemainder, PositionSide};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;

/// Default owner epoch. Marks are matched to accounts by the owner epoch, and the OMS checks it on
/// every command, so the liquidator runs with the OMS's `LIQUIDATOR_OWNER_EPOCH` (this default only
/// serves tests and shadow runs without one).
pub const BASELINE_EPOCH: u64 = 1;

pub struct Baseline {
    /// pg-writer's applied-up-to sequence per publisher at the moment of the read.
    pub checkpoints: BTreeMap<i64, i64>,
    pub accounts: BTreeMap<i64, AccountFrame>,
}

/// Cash, positions and margin mode of every account, in one REPEATABLE READ snapshot together
/// with the pg-writer checkpoints. `count` is the number of OMS shards (owner = user_id % count);
/// `symbols` are the configured symbols with their notional scale.
pub async fn read_baseline(
    pool: &PgPool, count: u16, epoch: u64, symbols: &[([u8; 16], i64)],
) -> anyhow::Result<Baseline> {
    anyhow::ensure!(count > 0, "owner count must be positive");
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *tx).await?;

    // One row per (publisher, writer lane), keyed `publisher | lane << 16`: a publisher is written up
    // to its slowest lane.
    let mut checkpoints = BTreeMap::<i64, i64>::new();
    for row in sqlx::query("SELECT publisher_id, last_seq FROM persist_checkpoints").fetch_all(&mut *tx).await? {
        let publisher = i64::from(row.get::<i32, _>(0)) & 0xFFFF;
        let seq = row.get::<i64, _>(1);
        checkpoints.entry(publisher).and_modify(|floor| *floor = (*floor).min(seq)).or_insert(seq);
    }

    let mut accounts = BTreeMap::new();
    for row in sqlx::query(
        "SELECT user_id, COALESCE(cash_atoms, equity_atoms), used_margin_atoms, COALESCE(version, 0)
           FROM risk_accounts WHERE user_id > 0")
        .fetch_all(&mut *tx).await?
    {
        let user_id: i64 = row.get(0);
        accounts.insert(user_id, AccountFrame {
            owner: (user_id % i64::from(count)) as u16,
            owner_epoch: epoch,
            sequence: 0,
            user_id,
            trading_account_no: 0,
            account_version: row.get::<i64, _>(3) as u64,
            cash_atoms: row.get(1),
            used_margin_atoms: Some(row.get(2)),
            positions: Vec::new(),
        });
    }

    for row in sqlx::query(
        "SELECT user_id, symbol, side, qty_lots, entry_price_ticks, used_margin_atoms, cost_atoms,
                maintenance_atoms, bankruptcy_price_ticks, remainder_order_id, remainder_qty_lots, margin_mode
           FROM positions_readable ORDER BY user_id, symbol, margin_mode")
        .fetch_all(&mut *tx).await?
    {
        let user_id: i64 = row.get(0);
        let name: String = row.get(1);
        let Some(&(symbol, notional_scale)) = symbols.iter().find(|(s, _)| symbol_name(s) == name) else {
            continue;
        };
        let Some(account) = accounts.get_mut(&user_id) else { continue };
        let side = match row.get::<String, _>(2).as_str() {
            "long" => PositionSide::Long,
            "short" => PositionSide::Short,
            other => anyhow::bail!("unknown position side {other:?} for user {user_id}"),
        };
        let kind = lightning_model::MarginKind::from_code(u8::try_from(row.get::<i16, _>("margin_mode"))?)
            .ok_or_else(|| anyhow::anyhow!("invalid position margin mode"))?;
        let used_margin: i64 = row.get(5);
        let bankruptcy: i64 = row.get(8);
        let (remainder_id, remainder_qty): (i64, i64) = (row.get(9), row.get(10));
        account.positions.push(Position {
            symbol,
            mode: MarginMode::from_kind(kind, used_margin),
            side,
            qty_lots: row.get(3),
            entry_ticks: row.get(4),
            cost_atoms: Some(row.get(6)),
            initial_margin_atoms: Some(used_margin),
            notional_scale,
            mark_ticks: None,
            maintenance_atoms: row.get(7),
            liquidation_remainder: (remainder_qty > 0)
                .then_some(LiquidationRemainder { order_id: remainder_id as u64, qty_lots: remainder_qty }),
            bankruptcy_ticks: (bankruptcy > 0).then_some(bankruptcy),
        });
    }
    tx.commit().await?;
    Ok(Baseline { checkpoints, accounts })
}

fn symbol_name(symbol: &[u8; 16]) -> &str {
    let end = symbol.iter().position(|b| *b == 0).unwrap_or(symbol.len());
    std::str::from_utf8(&symbol[..end]).unwrap_or("")
}
