//! Moves finished orders, trades, fills and matching events that are older
//! than the retention from the recent tables to the monthly archive tables
//! (P-026). Each batch is one statement, so it is atomic: a row is in the
//! recent table or the archive, never both, never neither. Running it again
//! changes nothing.

use sqlx::PgPool;

/// Rows moved by one [`archive_once`] call.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveStats {
    pub orders: u64,
    pub trades: u64,
    pub fills: u64,
    pub events: u64,
}

const ORDER_COLUMNS: &str = "id, user_id, trading_account_no, side, order_type, time_in_force, \
    flags, source, price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, \
    trigger_direction, parent_order_id, status, reason, client_order_id, created_at, \
    updated_at, instrument_id, closed_at";
const TRADE_COLUMNS: &str = "trade_id, buy_order_id, sell_order_id, taker_side, price_atoms, \
    quantity_atoms, created_at, instrument_id";
const FILL_COLUMNS: &str = "trade_id, liquidity, order_id, user_id, trading_account_no, side, \
    price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id, margin_mode";
const EVENT_COLUMNS: &str = "sequence, response_stream_id, event_kind, order_id, client_order_id, \
    participant_id, counterparty_order_id, price_ticks, quantity_lots, remaining_lots, ts_ns, \
    payload_version, created_at, instrument_id";

/// One table pair: `recent` rows whose `age_column` is older than the
/// retention move to `archive`, identified by `key` (the recent table's
/// unique columns).
struct Tier {
    recent: &'static str,
    archive: &'static str,
    age_column: &'static str,
    key: &'static str,
    columns: &'static str,
}

const TIERS: [Tier; 4] = [
    Tier {
        recent: "orders_recent",
        archive: "orders_archive",
        age_column: "closed_at",
        key: "user_id, id",
        columns: ORDER_COLUMNS,
    },
    Tier {
        recent: "trades_recent",
        archive: "trades_archive",
        age_column: "created_at",
        key: "instrument_id, trade_id",
        columns: TRADE_COLUMNS,
    },
    Tier {
        recent: "fills_recent",
        archive: "fills_archive",
        age_column: "created_at",
        key: "user_id, instrument_id, trade_id, liquidity",
        columns: FILL_COLUMNS,
    },
    Tier {
        recent: "matching_events_recent",
        archive: "matching_events_archive",
        age_column: "created_at",
        key: "instrument_id, response_stream_id, sequence",
        columns: EVENT_COLUMNS,
    },
];

/// Move every row older than `keep_secs` seconds, at most `batch` rows per
/// statement, until none is left. Uses one connection from `pool`.
pub async fn archive_once(
    pool: &PgPool,
    keep_secs: i64,
    batch: i64,
) -> anyhow::Result<ArchiveStats> {
    let mut conn = pool.acquire().await?;
    let mut moved = [0u64; 4];
    for (n, tier) in TIERS.iter().enumerate() {
        // Archive partitions exist for every month about to be written.
        let months: Vec<chrono::NaiveDate> = sqlx::query_scalar(&format!(
            "SELECT DISTINCT date_trunc('month', {age})::date FROM {recent}
              WHERE {age} < now() - make_interval(secs => $1)",
            age = tier.age_column,
            recent = tier.recent,
        ))
        .bind(keep_secs as f64)
        .fetch_all(&mut *conn)
        .await?;
        for month in months {
            sqlx::query("SELECT p026_ensure_month($1, $2)")
                .bind(tier.archive)
                .bind(month)
                .execute(&mut *conn)
                .await?;
        }
        loop {
            let done = sqlx::query(&format!(
                "WITH picked AS (
                     SELECT {key} FROM {recent}
                      WHERE {age} < now() - make_interval(secs => $1)
                      ORDER BY {age} LIMIT $2
                 ), gone AS (
                     DELETE FROM {recent} r USING picked p
                      WHERE ({rkey}) = ({pkey})
                     RETURNING r.*
                 )
                 INSERT INTO {archive} ({columns})
                 SELECT {columns} FROM gone
                 ON CONFLICT DO NOTHING",
                key = tier.key,
                recent = tier.recent,
                archive = tier.archive,
                age = tier.age_column,
                columns = tier.columns,
                rkey = qualify("r", tier.key),
                pkey = qualify("p", tier.key),
            ))
            .bind(keep_secs as f64)
            .bind(batch)
            .execute(&mut *conn)
            .await?
            .rows_affected();
            moved[n] += done;
            if (done as i64) < batch {
                break;
            }
        }
    }
    Ok(ArchiveStats {
        orders: moved[0],
        trades: moved[1],
        fills: moved[2],
        events: moved[3],
    })
}

fn qualify(alias: &str, columns: &str) -> String {
    columns
        .split(',')
        .map(|c| format!("{alias}.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}
