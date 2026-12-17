//! Durable ADL decisions and per-owner ledger writes. The writer must call
//! these operations in the account's persistence order.
use lightning_domain::risk::{PositionSide, RiskStatus, calc::SettlementPlan};
use sqlx::{Connection, PgConnection, types::Json};

mod prepare;
mod settle;
pub(crate) use prepare::record_preparations;
pub use settle::{AdlLedgerReceipt, AdlPostedLeg, AdlProjection, settle_prepared_adl};

/// Funding must read positions and post its deltas within the same lock as
/// paired ADL. Accounts can be affected by funding on more than one symbol.
pub(crate) async fn lock_funding_and_adl(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('lightning:funding-adl', 0))")
        .execute(conn).await?;
    Ok(())
}

#[derive(Clone, Copy)]
pub struct AdlCaseKey<'a> {
    pub symbol: &'a str,
    pub bankrupt_user_id: i64,
    pub bankrupt_epoch: u64,
    pub ioc_order_id: u64,
}

#[derive(Clone, Copy)]
pub struct AdlCommitEpochs {
    pub bankrupt: u64,
    pub counterparty: u64,
    pub decision: u64,
}

/// True means this exact decision is durable, including on a retry.
/// Serialize a new commit with expiry and check the lease clock after locking.
pub async fn commit_ready_adl(
    conn: &mut PgConnection, key: AdlCaseKey<'_>, epochs: AdlCommitEpochs,
) -> anyhow::Result<bool> {
    let mut tx = conn.begin().await?;
    let bankrupt_epoch = key.bankrupt_epoch.to_string();
    let ioc = key.ioc_order_id.to_string();
    let locked = sqlx::query_as::<_, (bool, Option<Json<serde_json::Value>>)>(
        "SELECT committed_at IS NOT NULL, settlement_plan FROM adl_cases
         WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2 AND bankrupt_epoch=$3::text::numeric
           AND ioc_order_id=$4::text::numeric AND bankrupt_epoch=$5::text::numeric
           AND counterparty_epoch=$6::text::numeric AND decision_epoch=$7::text::numeric FOR UPDATE",
    ).bind(key.symbol).bind(key.bankrupt_user_id).bind(&bankrupt_epoch).bind(&ioc)
        .bind(epochs.bankrupt.to_string()).bind(epochs.counterparty.to_string()).bind(epochs.decision.to_string())
        .fetch_optional(&mut *tx).await?;
    let Some((committed, plan)) = locked else {
        tx.commit().await?;
        return Ok(false);
    };
    if committed || !plan.is_some_and(|plan| serde_json::from_value::<SettlementPlan>(plan.0).is_ok()) {
        tx.commit().await?;
        return Ok(committed);
    }
    let ready = sqlx::query(
        "UPDATE adl_cases SET status='committed', committed_at=clock_timestamp()
         WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2 AND bankrupt_epoch=$3::text::numeric
           AND ioc_order_id=$4::text::numeric AND status='pending'
           AND bankrupt_commit_safe AND counterparty_commit_safe
           AND bankrupt_prepared_until > clock_timestamp() AND counterparty_prepared_until > clock_timestamp()",
    ).bind(key.symbol).bind(key.bankrupt_user_id).bind(&bankrupt_epoch).bind(&ioc)
        .execute(&mut *tx).await?.rows_affected() == 1;
    tx.commit().await?;
    Ok(ready)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdlLeg {
    Bankrupt,
    Counterparty,
}

#[derive(sqlx::FromRow)]
pub struct PendingAdlLeg {
    pub margin_mode: i16,
    pub symbol: String,
    pub bankrupt_user_id: i64,
    pub bankrupt_epoch: String,
    pub ioc_order_id: String,
    pub user_id: i64,
    pub owner_epoch: String,
    pub decision_epoch: String,
    pub qty_lots: i64,
    pub bankrupt_side: i16,
    pub settlement_plan: Json<serde_json::Value>,
    #[sqlx(try_from = "bool")]
    pub leg: AdlLeg,
}

impl From<bool> for AdlLeg {
    fn from(bankrupt: bool) -> Self {
        if bankrupt { Self::Bankrupt } else { Self::Counterparty }
    }
}

pub async fn pending_adl_legs(
    conn: &mut PgConnection, owner: u16, limit: u16,
) -> anyhow::Result<Vec<PendingAdlLeg>> {
    let legs = sqlx::query_as(
        "SELECT a.symbol, a.bankrupt_user_id, a.bankrupt_epoch::text, a.ioc_order_id::text,
                leg.user_id, leg.owner_epoch::text, a.decision_epoch::text, a.qty_lots,
                a.bankrupt_side, a.settlement_plan, leg.is_bankrupt AS leg,
                CASE WHEN leg.is_bankrupt THEN a.bankrupt_mode ELSE a.counterparty_mode END AS margin_mode
         FROM adl_cases_readable a
         CROSS JOIN LATERAL (VALUES
             (a.bankrupt_owner, a.bankrupt_user_id, a.bankrupt_epoch, a.bankrupt_applied_at, TRUE),
             (a.counterparty_owner, a.counterparty_user_id, a.counterparty_epoch, a.counterparty_applied_at, FALSE)
         ) AS leg(owner, user_id, owner_epoch, applied_at, is_bankrupt)
         WHERE a.status='committed' AND leg.owner=$1 AND leg.applied_at IS NULL
         ORDER BY a.committed_at, a.instrument_id, a.bankrupt_user_id, a.bankrupt_epoch, a.ioc_order_id,
                  leg.is_bankrupt DESC LIMIT $2",
    ).bind(i16::try_from(owner)?).bind(i64::from(limit)).fetch_all(conn).await?;
    Ok(legs)
}

#[derive(serde::Deserialize)]
pub struct AdlBookBefore {
    pub margin_mode: i16,
    pub version: i64,
    pub cash_atoms: i64,
    pub equity_atoms: i64,
    pub used_margin_atoms: i64,
    #[serde(deserialize_with = "position_side_from_book")]
    pub side: PositionSide,
    pub qty_lots: i64,
    pub cost_atoms: i64,
    pub position_margin_atoms: i64,
}

fn position_side_from_book<'de, D: serde::Deserializer<'de>>(d: D) -> Result<PositionSide, D::Error> {
    match <String as serde::Deserialize>::deserialize(d)?.as_str() {
        "long" => Ok(PositionSide::Long),
        "short" => Ok(PositionSide::Short),
        value => Err(serde::de::Error::unknown_variant(value, &["long", "short"])),
    }
}

pub struct AdlLegPosting {
    pub owner: u16,
    pub user_id: i64,
    pub leg: AdlLeg,
    pub before: AdlBookBefore,
    pub version: i64,
    /// OMS equity after recalculating the remaining position's unrealized PnL.
    pub equity_atoms: i64,
    pub status: RiskStatus,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AdlPostResult {
    Applied,
    AlreadyApplied,
}

#[derive(sqlx::FromRow)]
struct LedgerLeg {
    margin_mode: i16,
    owner: i16,
    user_id: i64,
    version: String,
    applied: bool,
    status: String,
    qty_lots: i64,
    bankrupt_side: i16,
    settlement_plan: Option<Json<SettlementPlan>>,
}

/// Apply stored deltas, never caller-supplied cash movements. The local book
/// witness must follow all prior writes for this user. A caller's existing
/// transaction gets a savepoint so failures also leave that transaction clean.
pub async fn apply_adl_leg(
    conn: &mut PgConnection, key: AdlCaseKey<'_>, posting: &AdlLegPosting,
) -> anyhow::Result<AdlPostResult> {
    use anyhow::{Context, ensure};

    let mut tx = conn.begin().await?;
    let bankrupt_epoch = key.bankrupt_epoch.to_string();
    let ioc = key.ioc_order_id.to_string();
    let bankrupt = posting.leg == AdlLeg::Bankrupt;
    let row = sqlx::query_as::<_, LedgerLeg>(
        "SELECT CASE WHEN $5 THEN bankrupt_mode ELSE counterparty_mode END AS margin_mode,
                CASE WHEN $5 THEN bankrupt_owner ELSE counterparty_owner END AS owner,
                CASE WHEN $5 THEN bankrupt_user_id ELSE counterparty_user_id END AS user_id,
                (CASE WHEN $5 THEN bankrupt_version ELSE counterparty_version END)::text AS version,
                (CASE WHEN $5 THEN bankrupt_applied_at ELSE counterparty_applied_at END) IS NOT NULL AS applied,
                status, qty_lots, bankrupt_side, settlement_plan
         FROM adl_cases WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2 AND bankrupt_epoch=$3::text::numeric
           AND ioc_order_id=$4::text::numeric FOR UPDATE",
    ).bind(key.symbol).bind(key.bankrupt_user_id).bind(&bankrupt_epoch).bind(&ioc).bind(bankrupt)
        .fetch_optional(&mut *tx).await?.context("no such ADL case")?;
    ensure!(row.margin_mode == posting.before.margin_mode, "ADL leg mode mismatch");
    ensure!(row.owner == i16::try_from(posting.owner)? && row.user_id == posting.user_id,
        "ADL leg belongs to another account owner");
    if row.applied {
        tx.commit().await?;
        return Ok(AdlPostResult::AlreadyApplied);
    }
    ensure!(row.status == "committed", "ADL case is not committed");
    let Json(plan) = row.settlement_plan.context("committed ADL case has no settlement plan")?;
    let amounts = if bankrupt { plan.bankrupt } else { plan.counterparty };
    let before = &posting.before;
    let prepared_version = row.version.parse::<i64>()?;
    ensure!(before.version >= 0 && before.version <= prepared_version && posting.version > prepared_version,
        "ADL posting versions do not match the prepared account");
    let bankrupt_side = PositionSide::from_u8(u8::try_from(row.bankrupt_side)?).context("invalid ADL side")?;
    ensure!((before.side == bankrupt_side) == bankrupt, "ADL leg direction mismatch");
    ensure!(row.qty_lots > 0 && row.qty_lots <= before.qty_lots
        && (0..=before.cost_atoms).contains(&amounts.cost_reduction_atoms)
        && (0..=before.position_margin_atoms).contains(&amounts.margin_release_atoms)
        && before.position_margin_atoms <= before.used_margin_atoms
        && amounts.insurance_delta_atoms <= 0
        && (bankrupt || amounts.insurance_delta_atoms == 0)
        && amounts.realized_pnl_atoms.checked_sub(amounts.insurance_delta_atoms) == Some(amounts.cash_delta_atoms),
        "invalid committed ADL amounts");
    let remaining_lots = before.qty_lots - row.qty_lots;
    let remaining_cost = before.cost_atoms - amounts.cost_reduction_atoms;
    let remaining_margin = before.position_margin_atoms - amounts.margin_release_atoms;
    ensure!(remaining_lots != 0 || (remaining_cost == 0 && remaining_margin == 0),
        "closed ADL position retains cost or margin");
    let cash_after = before.cash_atoms.checked_add(amounts.cash_delta_atoms).context("ADL cash overflow")?;

    let account = sqlx::query_as::<_, (Option<i64>, i64, i64, i64, i64)>(
        "SELECT cash_atoms,equity_atoms,used_margin_atoms,order_margin_atoms,version
         FROM risk_accounts WHERE user_id=$1 FOR UPDATE",
    ).bind(posting.user_id).fetch_optional(&mut *tx).await?;
    ensure!(account == Some((Some(before.cash_atoms), before.equity_atoms, before.used_margin_atoms, 0, before.version)),
        "ADL account ledger baseline changed");
    let position = sqlx::query_as::<_, (String, i64, i64, i64, i64, i16)>(
        "SELECT side,qty_lots,cost_atoms,used_margin_atoms,entry_price_ticks,leverage FROM positions WHERE user_id=$1 AND instrument_id=instrument_id_of($2) AND margin_mode=$3 FOR UPDATE",
    ).bind(posting.user_id).bind(key.symbol).bind(row.margin_mode).fetch_optional(&mut *tx).await?;
    ensure!(position.as_ref().is_some_and(|(side, qty, cost, margin, ..)|
        (side.as_str(), *qty, *cost, *margin) ==
        (before.side.as_db_str(), before.qty_lots, before.cost_atoms, before.position_margin_atoms)),
        "ADL position ledger baseline changed");

    if remaining_lots == 0 {
        sqlx::query("DELETE FROM positions WHERE user_id=$1 AND instrument_id=instrument_id_of($2) AND margin_mode=$3")
            .bind(posting.user_id).bind(key.symbol).bind(row.margin_mode).execute(&mut *tx).await?;
    } else {
        use lightning_domain::{risk::calc, symbol_rules::SymbolRules};
        let (_, _, _, _, entry, leverage) = position.context("missing ADL position")?;
        let rules = SymbolRules::try_for_symbol(key.symbol).context("unknown ADL instrument")?;
        let notional = calc::calc_notional_atoms(entry, remaining_lots, rules.notional_scale);
        let maintenance = calc::calc_maintenance_margin_atoms(notional, rules.maintenance_rate_bps);
        ensure!(leverage > 0, "invalid ADL leverage");
        let bankruptcy = calc::calc_bankruptcy_price_ticks(entry, u8::try_from(leverage)?, before.side);
        sqlx::query(
            "UPDATE positions SET qty_lots=$3,cost_atoms=$4,used_margin_atoms=$5,updated_at=NOW(),
                    maintenance_atoms=$6,bankruptcy_price_ticks=$7,remainder_order_id=0,remainder_qty_lots=0
             WHERE user_id=$1 AND instrument_id=instrument_id_of($2) AND margin_mode=$8",
        ).bind(posting.user_id).bind(key.symbol).bind(remaining_lots).bind(remaining_cost).bind(remaining_margin)
            .bind(maintenance).bind(bankruptcy).bind(row.margin_mode)
            .execute(&mut *tx).await?;
    }
    sqlx::query(
        "UPDATE risk_accounts SET cash_atoms=$2,equity_atoms=$3,used_margin_atoms=$4,status=$5,version=$6,
                updated_at=NOW() WHERE user_id=$1",
    ).bind(posting.user_id).bind(cash_after).bind(posting.equity_atoms)
        .bind(before.used_margin_atoms - amounts.margin_release_atoms)
        .bind(posting.status.as_db_str()).bind(posting.version).execute(&mut *tx).await?;
    if amounts.insurance_delta_atoms != 0 {
        let fund = sqlx::query(
            "UPDATE insurance_fund SET balance_atoms=balance_atoms+$1,updated_at=NOW() WHERE id=1",
        ).bind(amounts.insurance_delta_atoms).execute(&mut *tx).await?;
        ensure!(fund.rows_affected() == 1, "ADL insurance fund is missing");
    }
    sqlx::query(
        "UPDATE adl_cases
         SET bankrupt_applied_at=CASE WHEN $5 THEN clock_timestamp() ELSE bankrupt_applied_at END,
             counterparty_applied_at=CASE WHEN $5 THEN counterparty_applied_at ELSE clock_timestamp() END,
             status=CASE WHEN (CASE WHEN $5 THEN counterparty_applied_at ELSE bankrupt_applied_at END)
                         IS NOT NULL THEN 'completed' ELSE 'committed' END
         WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2 AND bankrupt_epoch=$3::text::numeric AND ioc_order_id=$4::text::numeric",
    ).bind(key.symbol).bind(key.bankrupt_user_id).bind(&bankrupt_epoch).bind(&ioc).bind(bankrupt).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(AdlPostResult::Applied)
}
