use super::{
    AdlBookBefore, AdlCaseKey, AdlCommitEpochs, AdlLeg, AdlLegPosting, AdlPostResult,
    apply_adl_leg, commit_ready_adl, lock_funding_and_adl,
};
use anyhow::{Context, ensure};
use lightning_domain::risk::RiskStatus;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, types::Json};

/// The owning OMS computes these derived values at preparation. Cash and
/// position changes come from the liquidator's persisted settlement plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdlProjection {
    pub equity_atoms: i64,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct AdlPostedLeg {
    #[serde(default)]
    pub margin_mode: i16,
    pub user_id: i64,
    pub version: i64,
    pub cash_atoms: i64,
    pub equity_atoms: i64,
    pub used_margin_atoms: i64,
    pub status: String,
    pub position_lots: i64,
    pub position_cost_atoms: i64,
    pub position_margin_atoms: i64,
}

/// The original result stays available after the accounts trade again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdlLedgerReceipt {
    pub bankrupt: AdlPostedLeg,
    pub counterparty: AdlPostedLeg,
}

#[derive(sqlx::FromRow)]
struct PreparedCase {
    status: String,
    bankrupt_owner: i16,
    counterparty_owner: i16,
    counterparty_user_id: i64,
    bankrupt_version: String,
    counterparty_version: String,
    bankrupt_prepared_book: Option<Json<AdlBookBefore>>,
    counterparty_prepared_book: Option<Json<AdlBookBefore>>,
    bankrupt_projection: Option<Json<AdlProjection>>,
    counterparty_projection: Option<Json<AdlProjection>>,
    ledger_receipt: Option<Json<AdlLedgerReceipt>>,
}

fn posting(
    owner: i16, user_id: i64, leg: AdlLeg, prepared_version: &str,
    before: AdlBookBefore, projection: AdlProjection,
) -> anyhow::Result<AdlLegPosting> {
    let version = prepared_version.parse::<i64>()?.checked_add(1).context("ADL account version overflow")?;
    let status = RiskStatus::from_db_str(&projection.status).context("unknown ADL projected status")?;
    Ok(AdlLegPosting {
        owner: u16::try_from(owner)?, user_id, leg, before, version,
        equity_atoms: projection.equity_atoms, status,
    })
}

/// Settle both prepared legs and their insurance movement in the shared
/// PostgreSQL ledger. Legacy per-leg cases stay on their existing recovery path.
pub async fn settle_prepared_adl(
    conn: &mut PgConnection, key: AdlCaseKey<'_>, epochs: AdlCommitEpochs,
) -> anyhow::Result<Option<AdlLedgerReceipt>> {
    if key.bankrupt_epoch != epochs.bankrupt {
        return Ok(None);
    }
    let mut tx = conn.begin().await?;
    match settle_in_transaction(&mut tx, key, epochs).await {
        Ok(receipt) => {
            tx.commit().await?;
            Ok(receipt)
        }
        Err(error) => {
            // Release the funding lock even if the caller keeps its connection.
            tx.rollback().await.context("rolling back paired ADL settlement")?;
            Err(error)
        }
    }
}

async fn settle_in_transaction(
    conn: &mut PgConnection, key: AdlCaseKey<'_>, epochs: AdlCommitEpochs,
) -> anyhow::Result<Option<AdlLedgerReceipt>> {
    lock_funding_and_adl(conn).await?;
    let bankrupt_epoch = key.bankrupt_epoch.to_string();
    let ioc = key.ioc_order_id.to_string();
    let case = sqlx::query_as::<_, PreparedCase>(
        "SELECT status,bankrupt_owner,counterparty_owner,counterparty_user_id,
                bankrupt_version::text,counterparty_version::text,bankrupt_prepared_book,
                counterparty_prepared_book,bankrupt_projection,counterparty_projection,ledger_receipt
         FROM adl_cases WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2 AND bankrupt_epoch=$3::text::numeric
           AND ioc_order_id=$4::text::numeric AND counterparty_epoch=$5::text::numeric
           AND decision_epoch=$6::text::numeric FOR UPDATE",
    ).bind(key.symbol).bind(key.bankrupt_user_id).bind(&bankrupt_epoch).bind(&ioc)
        .bind(epochs.counterparty.to_string()).bind(epochs.decision.to_string())
        .fetch_optional(&mut *conn).await?;
    let Some(case) = case else {
        return Ok(None);
    };
    if case.status != "pending" {
        return Ok(case.ledger_receipt.map(|receipt| receipt.0));
    }
    let (Some(Json(bankrupt_before)), Some(Json(counterparty_before)),
        Some(Json(bankrupt_projection)), Some(Json(counterparty_projection))) = (
        case.bankrupt_prepared_book, case.counterparty_prepared_book,
        case.bankrupt_projection, case.counterparty_projection,
    ) else {
        return Ok(None);
    };
    ensure!(key.bankrupt_user_id != case.counterparty_user_id, "both ADL legs belong to the same user");
    let bankrupt = posting(case.bankrupt_owner, key.bankrupt_user_id, AdlLeg::Bankrupt,
        &case.bankrupt_version, bankrupt_before, bankrupt_projection)?;
    let counterparty = posting(case.counterparty_owner, case.counterparty_user_id, AdlLeg::Counterparty,
        &case.counterparty_version, counterparty_before, counterparty_projection)?;
    let users = [bankrupt.user_id, counterparty.user_id];
    let modes = [bankrupt.before.margin_mode, counterparty.before.margin_mode];

    // The ordinary persistence writer locks positions before risk accounts.
    // Take both users' rows in that order before applying either savepoint.
    let positions: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM positions WHERE instrument_id=instrument_id_of($1) AND (user_id,margin_mode) IN
            (SELECT * FROM UNNEST($2::bigint[], $3::smallint[]))
         ORDER BY user_id FOR UPDATE",
    ).bind(key.symbol).bind(&users[..]).bind(&modes[..]).fetch_all(&mut *conn).await?;
    let accounts: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id FROM risk_accounts WHERE user_id=ANY($1) ORDER BY user_id FOR UPDATE",
    ).bind(&users[..]).fetch_all(&mut *conn).await?;
    if positions.len() != 2 || accounts.len() != 2 || !commit_ready_adl(conn, key, epochs).await? {
        return Ok(None);
    }
    for leg in [&bankrupt, &counterparty] {
        ensure!(apply_adl_leg(conn, key, leg).await? == AdlPostResult::Applied,
            "pending ADL case already had a posted leg");
    }

    let mut posted = sqlx::query_as::<_, AdlPostedLeg>(
        "SELECT leg.margin_mode,r.user_id,r.version,r.cash_atoms,r.equity_atoms,r.used_margin_atoms,r.status,
                COALESCE(p.qty_lots,0) AS position_lots,COALESCE(p.cost_atoms,0) AS position_cost_atoms,
                COALESCE(p.used_margin_atoms,0) AS position_margin_atoms
         FROM UNNEST($2::bigint[], $3::smallint[]) WITH ORDINALITY AS leg(user_id,margin_mode,idx)
         JOIN risk_accounts r USING (user_id)
         LEFT JOIN positions p ON p.user_id=r.user_id AND p.instrument_id=instrument_id_of($1)
             AND p.margin_mode=leg.margin_mode
         ORDER BY leg.idx",
    ).bind(key.symbol).bind(&users[..]).bind(&modes[..]).fetch_all(&mut *conn).await?.into_iter();
    let receipt = AdlLedgerReceipt {
        bankrupt: posted.next().context("missing posted bankrupt account")?,
        counterparty: posted.next().context("missing posted counterparty account")?,
    };
    let recorded = sqlx::query(
        "UPDATE adl_cases SET ledger_receipt=$5 WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2
           AND bankrupt_epoch=$3::text::numeric AND ioc_order_id=$4::text::numeric AND status='completed'",
    ).bind(key.symbol).bind(key.bankrupt_user_id).bind(&bankrupt_epoch).bind(&ioc)
        .bind(Json(&receipt)).execute(&mut *conn).await?;
    ensure!(recorded.rows_affected() == 1, "ADL ledger result did not attach to its completed case");
    Ok(Some(receipt))
}
