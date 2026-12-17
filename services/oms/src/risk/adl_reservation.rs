//! Reconcile an in-memory account reservation with the durable ADL decision.

use anyhow::Context;
use lightning_domain::risk::{AdlReservation, RiskEngine};
use lightning_storage::pg::adl::AdlPostedLeg;
use lightning_transport::wire::persist_event::{PersistFrame, pack_str, unpack_str};
use sqlx::{PgConnection, PgPool, types::Json};
use std::collections::HashMap;

/// Account hydration and the unapplied-leg read must share one snapshot.
pub(super) async fn restore_committed(
    conn: &mut PgConnection, engine: &RiskEngine, shard: Option<(u16, u16)>, external_adl: bool,
    open_orders: &crate::runtime::OrderIndex<crate::runtime::OrderRuntimeMeta>,
) -> anyhow::Result<()> {
    let owner = shard.map(|(owner, _)| i16::try_from(owner)).transpose()?;
    let legs: Vec<(i64, String, i64, String, String, bool, i16)> = sqlx::query_as(
        "SELECT leg.user_id, a.symbol, a.bankrupt_user_id, a.bankrupt_epoch::text,
                a.ioc_order_id::text, leg.bankrupt,
                CASE WHEN leg.bankrupt THEN a.bankrupt_mode ELSE a.counterparty_mode END
         FROM adl_cases_readable a CROSS JOIN LATERAL (VALUES
             (a.bankrupt_owner, a.bankrupt_user_id, a.bankrupt_applied_at, TRUE),
             (a.counterparty_owner, a.counterparty_user_id, a.counterparty_applied_at, FALSE)
         ) AS leg(owner, user_id, applied_at, bankrupt)
         WHERE a.status='committed' AND ($1::smallint IS NULL OR leg.owner=$1) AND leg.applied_at IS NULL",
    ).bind(owner).fetch_all(conn).await?;
    if legs.is_empty() { return Ok(()); }
    let (shard, shard_count) = shard.filter(|_| external_adl)
        .context("unposted committed ADL legs require external ADL before opening accounts")?;
    for (user_id, symbol, bankrupt_user_id, epoch, ioc, bankrupt, mode) in legs {
        anyhow::ensure!(user_id > 0 && user_id % i64::from(shard_count) == i64::from(shard)
            && !symbol.is_empty() && symbol.len() <= 16, "invalid owner or symbol for recovered ADL leg");
        let mode = lightning_model::MarginKind::from_code(mode.try_into()?).context("invalid ADL mode")?;
        let instrument_id = lightning_transport::wire::instruments::id_of(&pack_str(&symbol));
        anyhow::ensure!(instrument_id != 0, "unknown instrument for recovered ADL leg");
        let reservation = AdlReservation { mode, instrument_id, bankrupt_user_id,
            bankrupt_epoch: epoch.parse()?, ioc_order_id: ioc.parse()?, bankrupt };
        anyhow::ensure!(engine.try_reserve_adl_account(user_id, reservation),
            "cannot restore committed ADL reservation for account {user_id}");
    }
    anyhow::ensure!(!open_orders.iter().any(|order| engine.adl_account_reserved(order.user_id)),
        "a recovered ADL reservation has an open order");
    Ok(())
}

/// A commit that wins the row lock cannot be canceled. True confirms the
/// case is aborted, including after a lost response to an earlier attempt.
pub(crate) async fn abort(
    pool: &PgPool, user_id: i64, reservation: AdlReservation,
) -> sqlx::Result<bool> {
    let result = sqlx::query(
        "UPDATE adl_cases SET status='aborted'
         WHERE instrument_id=instrument_id_of($1) AND bankrupt_user_id=$2 AND bankrupt_epoch=$3::text::numeric
           AND ioc_order_id=$4::text::numeric AND status IN ('pending', 'aborted')
           AND CASE WHEN $6 THEN bankrupt_user_id=$5 ELSE counterparty_user_id=$5 END",
    ).bind(unpack_str(&lightning_transport::wire::instruments::symbol_bytes(reservation.instrument_id))).bind(reservation.bankrupt_user_id)
        .bind(reservation.bankrupt_epoch.to_string()).bind(reservation.ioc_order_id.to_string())
        .bind(user_id).bind(reservation.bankrupt).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

pub(crate) struct HeldAdl {
    pub reservation: AdlReservation,
    pub uncertain: bool,
    pub prepare: Option<PersistFrame>,
    pub reported_receipt_mismatch: bool,
}

/// Read the outcome of this owner's current holds, with only its own leg.
pub(crate) async fn preparation_results(
    pool: &PgPool, held: &HashMap<i64, HeldAdl>, owner: u16, owner_epoch: u64, decision_epoch: u64,
) -> anyhow::Result<Vec<(i64, bool, Option<Json<AdlPostedLeg>>)>> {
    if held.is_empty() { return Ok(Vec::new()); }
    let mut users = Vec::with_capacity(held.len());
    let mut symbols = Vec::with_capacity(held.len());
    let mut bankrupt_users = Vec::with_capacity(held.len());
    let mut epochs = Vec::with_capacity(held.len());
    let mut iocs = Vec::with_capacity(held.len());
    let mut bankrupt = Vec::with_capacity(held.len());
    for (&user_id, hold) in held {
        let reservation = &hold.reservation;
        users.push(user_id);
        symbols.push(lightning_transport::wire::instruments::symbol_string(reservation.instrument_id).unwrap_or_default());
        bankrupt_users.push(reservation.bankrupt_user_id);
        epochs.push(reservation.bankrupt_epoch.to_string());
        iocs.push(reservation.ioc_order_id.to_string());
        bankrupt.push(reservation.bankrupt);
    }
    sqlx::query_as(
        "SELECT held.user_id, a.status='aborted',
                a.ledger_receipt->(CASE WHEN held.bankrupt THEN 'bankrupt' ELSE 'counterparty' END)
         FROM UNNEST($1::bigint[], $2::text[], $3::bigint[], $4::text[], $5::text[], $6::boolean[])
             AS held(user_id, symbol, bankrupt_user_id, epoch, ioc, bankrupt)
         JOIN adl_cases a ON a.instrument_id=instrument_id_of(held.symbol) AND a.bankrupt_user_id=held.bankrupt_user_id
           AND a.bankrupt_epoch=held.epoch::numeric AND a.ioc_order_id=held.ioc::numeric
         WHERE (CASE WHEN held.bankrupt THEN a.bankrupt_user_id ELSE a.counterparty_user_id END)=held.user_id
           AND (CASE WHEN held.bankrupt THEN a.bankrupt_owner ELSE a.counterparty_owner END)=$7
           AND (CASE WHEN held.bankrupt THEN a.bankrupt_epoch ELSE a.counterparty_epoch END)=$8::text::numeric
           AND a.decision_epoch=$9::text::numeric
           AND (a.status='aborted' OR CASE WHEN held.bankrupt THEN a.bankrupt_commit_safe
                                         ELSE a.counterparty_commit_safe END)",
    ).bind(&users).bind(&symbols).bind(&bankrupt_users).bind(&epochs).bind(&iocs)
        .bind(&bankrupt).bind(owner as i16).bind(owner_epoch.to_string()).bind(decision_epoch.to_string())
        .fetch_all(pool).await.context("read ADL preparation results")
}
