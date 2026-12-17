use sqlx::{PgPool, Postgres, pool::PoolConnection, postgres::PgPoolOptions};

/// Resolve the database URL, preferring `DATABASE_URL_FILE` (Docker/K8s
/// secret mount) over `DATABASE_URL`. Trailing newline trimmed. Panics if
/// `_FILE` is set but unreadable — a misconfigured secret must fail loudly,
/// never silently fall back to an env var an attacker might control.
pub fn database_url_from_env() -> Option<String> {
    if let Ok(path) = std::env::var("DATABASE_URL_FILE") {
        match std::fs::read_to_string(&path) {
            Ok(s) => return Some(s.trim_end_matches(['\n', '\r']).to_string()),
            Err(e) => panic!("DATABASE_URL_FILE set to {path:?} but unreadable: {e}"),
        }
    }
    std::env::var("DATABASE_URL").ok()
}

pub async fn create_pool(database_url: &str) -> Result<PgPool, sqlx::Error> {
    create_pool_sized(database_url, 20).await
}

/// Create a PG pool that enforces durable commits.
///
/// Every pooled connection runs `SET synchronous_commit = on` on connect,
/// overriding any weaker server/database/role-level default (benchmark
/// setups commonly flip it off globally). Settled funds and trade records
/// must be in the WAL before COMMIT returns — a crash right after an
/// acknowledged settle must never lose it. The setting is then verified
/// once so a misconfigured server fails fast at startup instead of
/// silently running with reduced durability.
/// `(instrument_id, symbol)` of every symbol that has an allocated id.
pub async fn load_instrument_rows(pool: &PgPool) -> Result<Vec<(i32, String)>, sqlx::Error> {
    sqlx::query_as("SELECT instrument_id, symbol FROM symbols WHERE instrument_id IS NOT NULL ORDER BY instrument_id")
        .fetch_all(pool)
        .await
}

/// Tests and tools: the id of `symbol`, adding an inactive `symbols` row (the
/// next free id) when it has none. Callers then reload the id table.
pub async fn register_instrument(pool: &PgPool, symbol: &str) -> Result<i32, sqlx::Error> {
    sqlx::query(
        "INSERT INTO symbols (symbol, base_asset, quote_asset, active) VALUES ($1, 'X', 'USDT', FALSE)
         ON CONFLICT (symbol) DO NOTHING",
    )
    .bind(symbol)
    .execute(pool)
    .await?;
    sqlx::query_scalar("SELECT instrument_id FROM symbols WHERE symbol = $1")
        .bind(symbol)
        .fetch_one(pool)
        .await
}

pub async fn create_pool_sized(database_url: &str, max_conns: u32) -> Result<PgPool, sqlx::Error> {
    let pool = PgPoolOptions::new()
        .max_connections(max_conns)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET synchronous_commit = on")
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
        .connect(database_url)
        .await?;

    let (value,): (String,) = sqlx::query_as("SHOW synchronous_commit")
        .fetch_one(&pool)
        .await?;
    if value != "on" {
        return Err(sqlx::Error::Configuration(
            format!("synchronous_commit must be 'on', server reports '{value}'").into(),
        ));
    }
    Ok(pool)
}

/// Run all migrations. Uses raw_sql to support multi-statement migration files.
///
/// Several processes may start against one database at once (pg-writer,
/// OMS shards, account service): a session advisory lock on one connection
/// makes them migrate one after another, so none races another creating
/// the same table. The lock is released before the connection returns to
/// the pool; otherwise the connection is closed instead. A waiter logs the
/// holder's pid about every 10 s.
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut guard = MigrationLockConn {
        conn: Some(pool.acquire().await?),
        unlocked: false,
    };
    let conn = guard.conn.as_mut().expect("held until drop");
    // Polled, not a blocking pg_advisory_lock: a waiting statement is an
    // open transaction, and a migration with CREATE INDEX CONCURRENTLY
    // waits for every open transaction to end — a deadlock.
    let mut last_log = std::time::Instant::now();
    while !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
        .bind(MIGRATIONS_LOCK_KEY)
        .fetch_one(&mut **conn)
        .await?
    {
        if last_log.elapsed() >= std::time::Duration::from_secs(10) {
            last_log = std::time::Instant::now();
            let holder = migration_lock_holder(conn).await;
            tracing::warn!(holder_pid = ?holder, "still waiting for the migration lock");
        }
        // Short, so a concurrent index build waits at most this long.
        sqlx::query("SELECT pg_sleep(0.05)")
            .execute(&mut **conn)
            .await?;
    }
    let applied = apply_all_migrations(conn).await;
    let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATIONS_LOCK_KEY)
        .fetch_one(&mut **conn)
        .await;
    guard.unlocked = matches!(unlocked, Ok(true));
    applied
}

/// The connection holding (or about to hold) the migration lock. Unless the
/// lock was released, dropping it — on an error, a panic or a cancelled
/// future — closes the connection instead of returning it to the pool, so
/// no pooled connection keeps the lock.
struct MigrationLockConn {
    conn: Option<PoolConnection<Postgres>>,
    unlocked: bool,
}

impl Drop for MigrationLockConn {
    fn drop(&mut self) {
        if !self.unlocked {
            if let Some(conn) = self.conn.take() {
                drop(conn.detach());
            }
        }
    }
}

/// Backend pid holding the migration lock, if it can be read.
async fn migration_lock_holder(conn: &mut PoolConnection<Postgres>) -> Option<i32> {
    sqlx::query_scalar::<_, i32>(
        "SELECT pid FROM pg_locks
          WHERE locktype = 'advisory' AND granted AND objsubid = 1
            AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
            AND ((classid::bigint << 32) | objid::bigint) = $1
          LIMIT 1",
    )
    .bind(MIGRATIONS_LOCK_KEY)
    .fetch_optional(&mut **conn)
    .await
    .ok()
    .flatten()
}

/// Advisory-lock key serializing `run_migrations` across processes.
const MIGRATIONS_LOCK_KEY: i64 = 0x6c69_6768_746e_6d67; // "lightnmg"

async fn apply_all_migrations(conn: &mut PoolConnection<Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(&mut **conn)
    .await?;

    apply_migration(
        conn,
        "001_initial",
        include_str!("../../../migrations/001_initial.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "002_nullable_trade_order_ids",
        include_str!("../../../migrations/002_nullable_trade_order_ids.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "003_symbols",
        include_str!("../../../migrations/003_symbols.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "004_freeze_price",
        include_str!("../../../migrations/004_freeze_price.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "005_klines",
        include_str!("../../../migrations/005_klines.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "006_client_order_id",
        include_str!("../../../migrations/006_client_order_id.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "007_trades_composite_index",
        include_str!("../../../migrations/007_trades_composite_index.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "008_user_registration_ip",
        include_str!("../../../migrations/008_user_registration_ip.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "009_client_order_id_unique",
        include_str!("../../../migrations/009_client_order_id_unique.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "010_api_keys",
        include_str!("../../../migrations/010_api_keys.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "011_drop_trades_order_fk",
        include_str!("../../../migrations/011_drop_trades_order_fk.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "012_account_amount_atoms",
        include_str!("../../../migrations/012_account_amount_atoms.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "013_matching_events",
        include_str!("../../../migrations/013_matching_events.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "014_order_trade_amount_atoms",
        include_str!("../../../migrations/014_order_trade_amount_atoms.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "015_persist_checkpoints",
        include_str!("../../../migrations/015_persist_checkpoints.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "016_api_key_secrets",
        include_str!("../../../migrations/016_api_key_secrets.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "017_audit_log",
        include_str!("../../../migrations/017_audit_log.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "018_drop_legacy_float_accounts",
        include_str!("../../../migrations/018_drop_legacy_float_accounts.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "019_trade_atomicity_fund_audit",
        include_str!("../../../migrations/019_trade_atomicity_fund_audit.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "020_leader_lease",
        include_str!("../../../migrations/020_leader_lease.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "021_orders_trades_atoms_only",
        include_str!("../../../migrations/021_orders_trades_atoms_only.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "022_swap_positions",
        include_str!("../../../migrations/022_swap_positions.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "023_insurance_fund_signed",
        include_str!("../../../migrations/023_insurance_fund_signed.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "024_position_cost_basis",
        include_str!("../../../migrations/024_position_cost_basis.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "025_funding",
        include_str!("../../../migrations/025_funding.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "026_trigger_orders",
        include_str!("../../../migrations/026_trigger_orders.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "027_order_type_width",
        include_str!("../../../migrations/027_order_type_width.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "028_exchange_config",
        include_str!("../../../migrations/028_exchange_config.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "029_engine_snapshots",
        include_str!("../../../migrations/029_engine_snapshots.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "030_chain_deposits",
        include_str!("../../../migrations/030_chain_deposits.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "031_withdrawals",
        include_str!("../../../migrations/031_withdrawals.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "033_trade_side_pnl",
        include_str!("../../../migrations/033_trade_side_pnl.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "034_transfers",
        include_str!("../../../migrations/034_transfers.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "035_transfers_table",
        include_str!("../../../migrations/035_transfers_table.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "036_orders_open_index",
        include_str!("../../../migrations/036_orders_open_index.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "037_order_parked_updates",
        include_str!("../../../migrations/037_order_parked_updates.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "038_orders_user_created_index",
        include_str!("../../../migrations/038_orders_user_created_index.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "039_trade_fees",
        include_str!("../../../migrations/039_trade_fees.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "040_orders_codes",
        include_str!("../../../migrations/040_orders_codes.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "041_drop_trigger_orders",
        include_str!("../../../migrations/041_drop_trigger_orders.sql"),
    )
    .await?;
    // Applied in list order, each skipped by name once recorded: a fresh
    // database runs 042 before 043, and one that already has 043 still
    // runs 042 (043 touches only `orders`).
    apply_migration(
        conn,
        "042_trade_ids_fills",
        include_str!("../../../migrations/042_trade_ids_fills.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "043_orders_client_order_id_index",
        include_str!("../../../migrations/043_orders_client_order_id_index.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "044_engine_snapshots_position_kind",
        include_str!("../../../migrations/044_engine_snapshots_position_kind.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "045_matching_events_symbol_identity",
        include_str!("../../../migrations/045_matching_events_symbol_identity.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "046_isolated_margin_markets",
        include_str!("../../../migrations/046_isolated_margin_markets.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "047_adl_cases",
        include_str!("../../../migrations/047_adl_cases.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "048_adl_settlement_price",
        include_str!("../../../migrations/048_adl_settlement_price.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "049_adl_preparation",
        include_str!("../../../migrations/049_adl_preparation.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "050_instrument_ids",
        include_str!("../../../migrations/050_instrument_ids.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "051_adl_settlement_plan",
        include_str!("../../../migrations/051_adl_settlement_plan.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "052_adl_commit",
        include_str!("../../../migrations/052_adl_commit.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "053_adl_prepared_books",
        include_str!("../../../migrations/053_adl_prepared_books.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "054_adl_ledger_receipts",
        include_str!("../../../migrations/054_adl_ledger_receipts.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "055_position_liquidation_inputs",
        include_str!("../../../migrations/055_position_liquidation_inputs.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "056_instrument_id_sequential",
        include_str!("../../../migrations/056_instrument_id_sequential.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "057_instrument_id_batch1",
        include_str!("../../../migrations/057_instrument_id_batch1.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "058_instrument_id_batch2",
        include_str!("../../../migrations/058_instrument_id_batch2.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "059_instrument_id_batch3",
        include_str!("../../../migrations/059_instrument_id_batch3.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "060_tiered_tables",
        include_str!("../../../migrations/060_tiered_tables.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "061_tiered_cutover",
        include_str!("../../../migrations/061_tiered_cutover.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "062_instrument_catalog",
        include_str!("../../../migrations/062_instrument_catalog.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "063_catalog_events",
        include_str!("../../../migrations/063_catalog_events.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "064_funding",
        include_str!("../../../migrations/064_funding.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "065_reusable_client_order_id",
        include_str!("../../../migrations/065_reusable_client_order_id.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "066_oms_order_ids",
        include_str!("../../../migrations/066_oms_order_ids.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "067_trigger_match_seen",
        include_str!("../../../migrations/067_trigger_match_seen.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "068_account_identity",
        include_str!("../../../migrations/068_account_identity.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "069_account_email",
        include_str!("../../../migrations/069_account_email.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "070_account_mfa",
        include_str!("../../../migrations/070_account_mfa.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "071_account_security",
        include_str!("../../../migrations/071_account_security.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "072_account_keys",
        include_str!("../../../migrations/072_account_keys.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "073_trading_directory",
        include_str!("../../../migrations/073_trading_directory.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "074_account_admin",
        include_str!("../../../migrations/074_account_admin.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "075_account_tiers_coins",
        include_str!("../../../migrations/075_account_tiers_coins.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "076_google_totp",
        include_str!("../../../migrations/076_google_totp.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "077_account_security_upgrade",
        include_str!("../../../migrations/077_account_security_upgrade.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "078_account_expiry",
        include_str!("../../../migrations/078_account_expiry.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "079_account_mail_delivery",
        include_str!("../../../migrations/079_account_mail_delivery.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "080_account_login_analysis",
        include_str!("../../../migrations/080_account_login_analysis.sql"),
    )
    .await?;
    apply_migration(
        conn,
        "081_passkey_name",
        include_str!("../../../migrations/081_passkey_name.sql"),
    )
    .await?;
    apply_migration(conn,"082_account_projection",
        include_str!("../../../migrations/082_account_projection.sql")).await?;
    apply_migration(conn,"083_account_maintenance",
        include_str!("../../../migrations/083_account_maintenance.sql")).await?;
    apply_migration(conn,"084_account_events",
        include_str!("../../../migrations/084_account_events.sql")).await?;
    apply_migration(conn,"085_account_governance",
        include_str!("../../../migrations/085_account_governance.sql")).await?;
    apply_migration(conn,"086_oms_controls",
        include_str!("../../../migrations/086_oms_controls.sql")).await?;
    apply_migration(conn,"087_insurance_budget",
        include_str!("../../../migrations/087_insurance_budget.sql")).await?;
    apply_migration(conn,"088_position_margin_mode",
        include_str!("../../../migrations/088_position_margin_mode.sql")).await?;
    apply_migration(conn,"089_active_order_margin",
        include_str!("../../../migrations/089_active_order_margin.sql")).await?;
    apply_migration(conn,"090_funding_margin",
        include_str!("../../../migrations/090_funding_margin.sql")).await?;
    apply_migration(conn,"091_adl_margin",
        include_str!("../../../migrations/091_adl_margin.sql")).await?;
    apply_migration(conn,"092_admin_margin",
        include_str!("../../../migrations/092_admin_margin.sql")).await?;
    apply_migration(conn,"093_fill_margin",
        include_str!("../../../migrations/093_fill_margin.sql")).await?;
    apply_migration(conn,"094_catalog_receipts",
        include_str!("../../../migrations/094_catalog_receipts.sql")).await?;
    apply_migration(conn,"095_admission_operations",
        include_str!("../../../migrations/095_admission_operations.sql")).await?;
    apply_migration(conn,"096_admission_instances",
        include_str!("../../../migrations/096_admission_instances.sql")).await?;
    Ok(())
}

async fn apply_migration(
    conn: &mut PoolConnection<Postgres>,
    version: &str,
    sql: &str,
) -> Result<(), sqlx::Error> {
    let already_applied: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM _schema_migrations WHERE version=$1")
            .bind(version)
            .fetch_optional(&mut **conn)
            .await?;
    if already_applied.is_some() {
        return Ok(());
    }

    sqlx::raw_sql(sql).execute(&mut **conn).await?;
    sqlx::query("INSERT INTO _schema_migrations (version) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(version)
        .execute(&mut **conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Every file in `migrations/` is applied by `run_migrations`: a file
    /// left out of the list above never runs anywhere.
    #[test]
    fn every_migration_file_is_registered() {
        let source = include_str!("db.rs");
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations");
        let mut missing = Vec::new();
        for entry in std::fs::read_dir(dir).expect("migrations dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("sql") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("utf-8 name");
            let registered =
                format!("\"{stem}\",\n        include_str!(\"../../../migrations/{stem}.sql\")");
            if !source.contains(&registered) {
                missing.push(stem.to_string());
            }
        }
        missing.sort();
        assert!(
            missing.is_empty(),
            "migrations not registered in run_migrations: {missing:?}"
        );
    }
}
