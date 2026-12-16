use super::*;

/// SET list that moves an order row `old` to the state `new` (both carry
/// `status`, `reason` and `filled_atoms`): the fill never shrinks and,
/// when `old` is an `orders` row, never passes its quantity (a larger
/// fill is clamped, see [`overfill`], instead of failing the CHECK and
/// wedging the lane); a live
/// `new` whose fill is behind the row's, or a `pending` `new` over an
/// `open` / `partially_filled` row, keeps the row's status and reason;
/// otherwise status and reason come from `new`. Callers only touch rows
/// that are not terminal ([`not_terminal`]), so a terminal row never
/// changes again: a late or replayed frame cannot reopen it.
fn advance_order_state(old: &str, new: &str, clamp_to_quantity: bool) -> String {
    let keep = format!(
        "({new}.status IN (1, 2, 3) AND {old}.filled_atoms > {new}.filled_atoms)
         OR ({new}.status = 1 AND {old}.status IN (2, 3))"
    );
    let filled = format!("GREATEST({old}.filled_atoms, {new}.filled_atoms)");
    let filled = if clamp_to_quantity {
        format!("LEAST({old}.quantity_atoms, {filled})")
    } else {
        filled
    };
    format!(
        "filled_atoms = {filled},
         status = CASE WHEN {keep} THEN {old}.status ELSE {new}.status END,
         reason = CASE WHEN {keep} THEN {old}.reason ELSE {new}.reason END"
    )
}

/// RETURNING expression of an `orders` update from `new`: true when the
/// fill was clamped to the quantity.
fn overfill(new: &str) -> String {
    format!("{new}.filled_atoms > o.quantity_atoms")
}

/// Row filter of [`advance_order_state`]: filled (4), canceled (5) and
/// rejected (6) rows never change, and neither do untriggered (7) trigger
/// rows, which only the OMS trigger SQL writes (no frame carries a trigger
/// id; this guards against an id collision).
fn not_terminal(alias: &str) -> String {
    format!("{alias}.status NOT IN (4, 5, 6, 7)")
}

/// Insert order rows (the OMS publishes the full row as the first frame of
/// every order, already terminal when the order filled, closed or was
/// rejected on arrival). An existing row is only advanced, never reopened.
/// Then apply the status/fill changes that were parked because they
/// arrived before their insert.
///
/// Returns the rows written, how many rows were stored without their
/// client order id because another order already holds it (see
/// [`clear_taken_client_ids`]), and how many parked fills were clamped to
/// the order's quantity.
pub(crate) async fn flush_upserts(
    conn: &mut PgConnection,
    rows: &[UpsertRow],
) -> anyhow::Result<(usize, u64, u64)> {
    // One row per id — PG's ON CONFLICT DO UPDATE rejects batches that
    // touch the same row twice — and the most advanced state of the batch.
    let keep_idx = dedup_most_advanced_indices(rows, |r| (r.id, r.status, r.filled_atoms));
    // Pivot to column arrays for UNNEST — single SQL, server-side join.
    let n = keep_idx.len();
    let mut ids = Vec::with_capacity(n);
    let mut user_ids = Vec::with_capacity(n);
    let mut account_nos = Vec::with_capacity(n);
    let mut instruments = Vec::with_capacity(n);
    let mut sides = Vec::with_capacity(n);
    let mut order_types = Vec::with_capacity(n);
    let mut tifs = Vec::with_capacity(n);
    let mut flags = Vec::with_capacity(n);
    let mut sources = Vec::with_capacity(n);
    let mut price_atoms: Vec<Option<i64>> = Vec::with_capacity(n);
    let mut qty_atoms = Vec::with_capacity(n);
    let mut filled_atoms = Vec::with_capacity(n);
    let mut parents: Vec<Option<i64>> = Vec::with_capacity(n);
    let mut statuses = Vec::with_capacity(n);
    let mut reasons: Vec<Option<i16>> = Vec::with_capacity(n);
    let mut coids: Vec<Option<String>> = Vec::with_capacity(n);
    let mut createds = Vec::with_capacity(n);

    for i in keep_idx {
        let r = &rows[i];
        ids.push(r.id);
        user_ids.push(r.user_id);
        account_nos.push(r.trading_account_no);
        instruments.push(r.instrument_id);
        sides.push(r.side);
        order_types.push(r.order_type);
        tifs.push(r.time_in_force);
        flags.push(r.flags);
        sources.push(r.source);
        price_atoms.push(r.price_atoms);
        qty_atoms.push(r.quantity_atoms);
        filled_atoms.push(r.filled_atoms);
        parents.push(r.parent_order_id);
        statuses.push(r.status);
        reasons.push(r.reason);
        coids.push(r.client_order_id.clone());
        createds.push(r.created_at);
    }
    let coid_conflicts = clear_taken_client_ids(&mut *conn, &ids, &user_ids, &mut coids).await?;

    // Finished orders go straight to the recent tier (and leave the active
    // tier if an earlier frame put them there); live ones are upserted into
    // the active tier unless they already finished (a replayed insert frame
    // must not bring an order back).
    let unnest = r#"UNNEST(
            $1::bigint[], $2::bigint[], $3::smallint[], $4::int[], $5::smallint[],
            $6::smallint[], $7::smallint[], $8::smallint[], $9::smallint[], $10::bigint[],
            $11::bigint[], $12::bigint[], $13::bigint[], $14::smallint[], $15::smallint[],
            $16::varchar[], $17::timestamptz[]
        ) AS t(id, user_id, trading_account_no, instrument_id, side, order_type, time_in_force,
               flags, source, price_atoms, quantity_atoms, filled_atoms, parent_order_id,
               status, reason, client_order_id, created_at)"#;
    macro_rules! bind_order_arrays {
        ($q:expr) => {
            $q.bind(&ids)
                .bind(&user_ids)
                .bind(&account_nos)
                .bind(&instruments)
                .bind(&sides)
                .bind(&order_types)
                .bind(&tifs)
                .bind(&flags)
                .bind(&sources)
                .bind(&price_atoms)
                .bind(&qty_atoms)
                .bind(&filled_atoms)
                .bind(&parents)
                .bind(&statuses)
                .bind(&reasons)
                .bind(&coids)
                .bind(&createds)
        };
    }
    let finished = bind_order_arrays!(sqlx::query(&format!(
        r#"
        WITH t AS (SELECT * FROM {unnest} WHERE t.status IN (4, 5, 6)),
        gone AS (
            DELETE FROM orders_active a USING t
             WHERE a.user_id = t.user_id AND a.id = t.id AND {guard_a}
            RETURNING a.id
        )
        INSERT INTO orders_recent (id, user_id, trading_account_no, instrument_id, side,
                order_type, time_in_force, flags, source, price_atoms, quantity_atoms,
                filled_atoms, parent_order_id, status, reason, client_order_id, created_at,
                updated_at, closed_at)
        SELECT t.*, NOW(), NOW() FROM t
        ON CONFLICT (user_id, id) DO NOTHING
        "#,
        guard_a = not_terminal("a"),
    )))
    .execute(&mut *conn)
    .await?;
    let live = bind_order_arrays!(sqlx::query(&format!(
        r#"
        INSERT INTO orders_active (id, user_id, trading_account_no, instrument_id, side,
                order_type, time_in_force, flags, source, price_atoms, quantity_atoms,
                filled_atoms, parent_order_id, status, reason, client_order_id, created_at,
                updated_at)
        SELECT t.*, NOW() FROM {unnest}
         WHERE t.status NOT IN (4, 5, 6)
           AND NOT EXISTS (SELECT 1 FROM orders_recent r WHERE r.user_id = t.user_id AND r.id = t.id)
        ON CONFLICT (user_id, id) DO UPDATE SET
            {advance},
            updated_at = NOW()
        WHERE {guard}
        "#,
        advance = advance_order_state("orders_active", "EXCLUDED", false),
        guard = not_terminal("orders_active"),
    )))
    .execute(&mut *conn)
    .await?;
    // Every id now has a row, so whatever was parked for it applies.
    let parked: Vec<FillRow> = sqlx::query(
        "DELETE FROM order_parked_updates WHERE id = ANY($1::bigint[])
         RETURNING id, user_id, filled_atoms, status, reason",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|r| FillRow {
        id: sqlx::Row::get(r, 0),
        user_id: sqlx::Row::get(r, 1),
        filled_atoms: sqlx::Row::get(r, 2),
        status: sqlx::Row::get(r, 3),
        reason: sqlx::Row::get(r, 4),
    })
    .collect();
    let (applied, clamped) = apply_order_changes(&mut *conn, &parked).await?;
    Ok((
        finished.rows_affected() as usize + live.rows_affected() as usize + applied,
        coid_conflicts,
        clamped,
    ))
}

/// Drop the client order id of every row whose (user_id, client_order_id)
/// another order already holds, in PG or earlier in this batch. The unique
/// index on that pair would otherwise fail the whole batch on every retry
/// and stop the lane for good. The first holder keeps the id; the
/// newcomer's order is still stored, without it. Returns how many ids
/// were dropped.
async fn clear_taken_client_ids(
    conn: &mut PgConnection,
    ids: &[i64],
    user_ids: &[i64],
    coids: &mut [Option<String>],
) -> anyhow::Result<u64> {
    if coids.iter().all(Option::is_none) {
        return Ok(0);
    }
    // Keep both lookups correlated. Joining the combined tiers can scan
    // and sort the entire recent history for a single incoming batch.
    let taken: std::collections::HashSet<i64> = sqlx::query_scalar(
        "SELECT t.id
           FROM UNNEST($1::bigint[], $2::bigint[], $3::varchar[]) AS t(id, user_id, coid)
          WHERE t.coid IS NOT NULL AND EXISTS (
              SELECT 1 FROM orders_active o
               WHERE o.user_id = t.user_id AND o.client_order_id = t.coid AND o.id <> t.id
              UNION ALL
              SELECT 1 FROM orders_recent o
               WHERE o.user_id = t.user_id AND o.client_order_id = t.coid AND o.id <> t.id
          )",
    )
    .bind(ids)
    .bind(user_ids)
    .bind(&*coids)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let mut seen = std::collections::HashSet::new();
    let mut dropped = 0;
    for ((id, user_id), coid) in ids.iter().zip(user_ids).zip(coids.iter_mut()) {
        let Some(c) = coid.as_deref() else { continue };
        if taken.contains(id) || !seen.insert((*user_id, c.to_owned())) {
            tracing::debug!(
                order_id = id,
                user_id,
                client_order_id = c,
                "client order id already taken; stored without it"
            );
            *coid = None;
            dropped += 1;
        }
    }
    Ok(dropped)
}

/// Apply status/fill changes (fills, cancels, rejections). Only rows that
/// are not terminal move, and only forward; an order that turns terminal
/// moves from the active tier to the recent tier in the same transaction. A
/// change for an order found in neither tier (it overtook the insert frame)
/// is parked in `order_parked_updates`, reason included, and applied when the
/// insert lands; one for an order already in the recent tier is dropped (it
/// finished long ago; a replay). Returns the rows written and how many fills
/// were clamped to their order's quantity.
pub(crate) async fn flush_order_fills(
    conn: &mut PgConnection,
    rows: &[FillRow],
) -> anyhow::Result<(usize, u64)> {
    // UPDATE FROM (UNNEST...) silently joins one VALUES row to the same
    // target row twice when duplicates exist; result is "one of the values
    // wins, undefined which." Keep one row per id: the most advanced.
    let keep_idx = dedup_most_advanced_indices(rows, |r| (r.id, r.status, r.filled_atoms));
    let kept: Vec<FillRow> = keep_idx
        .into_iter()
        .map(|i| {
            let r = &rows[i];
            FillRow {
                id: r.id,
                user_id: r.user_id,
                filled_atoms: r.filled_atoms,
                status: r.status,
                reason: r.reason,
            }
        })
        .collect();
    let (updated, clamped) = apply_order_changes(&mut *conn, &kept).await?;
    // Every id moved a row: nothing can need parking.
    if updated == kept.len() {
        return Ok((updated, clamped));
    }
    let ids: Vec<i64> = kept.iter().map(|r| r.id).collect();
    let users: Vec<Option<i64>> = kept.iter().map(|r| r.user_id).collect();
    let filled: Vec<i64> = kept.iter().map(|r| r.filled_atoms).collect();
    let statuses: Vec<i16> = kept.iter().map(|r| r.status).collect();
    let reasons: Vec<Option<i16>> = kept.iter().map(|r| r.reason).collect();
    let parked = sqlx::query(&format!(
        r#"
        INSERT INTO order_parked_updates AS p (id, user_id, filled_atoms, status, reason)
        SELECT v.id, v.user_id, v.filled_atoms, v.status, v.reason
          FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::smallint[], $5::smallint[])
            AS v(id, user_id, filled_atoms, status, reason)
         WHERE NOT EXISTS (SELECT 1 FROM orders_active a WHERE a.id = v.id)
           AND NOT EXISTS (SELECT 1 FROM orders_recent r WHERE r.id = v.id)
        ON CONFLICT (id) DO UPDATE SET
            {advance},
            user_id = COALESCE(EXCLUDED.user_id, p.user_id),
            parked_at = NOW()
        WHERE {guard}
        "#,
        advance = advance_order_state("p", "EXCLUDED", false),
        guard = not_terminal("p"),
    ))
    .bind(&ids)
    .bind(&users)
    .bind(&filled)
    .bind(&statuses)
    .bind(&reasons)
    .execute(&mut *conn)
    .await?;
    if parked.rows_affected() > 0 {
        tracing::debug!(
            parked = parked.rows_affected(),
            "order status changes parked until their insert frame lands"
        );
    }
    Ok((updated + parked.rows_affected() as usize, clamped))
}

/// Apply status/fill changes to the orders in the active tier: a change to
/// a live state updates in place, one to a terminal state moves the order to
/// the recent tier (`closed_at` = now). Frames with a user look the order up
/// by `(user_id, id)`; those without by `id` alone. Returns the orders
/// changed and how many fills were clamped to the order's quantity.
async fn apply_order_changes(
    conn: &mut PgConnection,
    rows: &[FillRow],
) -> anyhow::Result<(usize, u64)> {
    let (mut applied, mut clamped) = (0usize, 0u64);
    for with_user in [true, false] {
        for terminal in [true, false] {
            let group: Vec<&FillRow> = rows
                .iter()
                .filter(|r| {
                    r.user_id.is_some() == with_user && matches!(r.status, 4 | 5 | 6) == terminal
                })
                .collect();
            if group.is_empty() {
                continue;
            }
            let ids: Vec<i64> = group.iter().map(|r| r.id).collect();
            let users: Vec<i64> = group.iter().map(|r| r.user_id.unwrap_or(0)).collect();
            let filled: Vec<i64> = group.iter().map(|r| r.filled_atoms).collect();
            let statuses: Vec<i16> = group.iter().map(|r| r.status).collect();
            let reasons: Vec<Option<i16>> = group.iter().map(|r| r.reason).collect();
            let matches = if with_user {
                "o.user_id = v.user_id AND o.id = v.id"
            } else {
                "o.id = v.id"
            };
            let values = "UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::smallint[],
                                 $5::smallint[]) AS v(id, user_id, filled_atoms, status, reason)";
            if terminal {
                let (moved, over): (i64, i64) = sqlx::query_as(&format!(
                    r#"
                    WITH moved AS (
                        DELETE FROM orders_active AS o USING {values}
                         WHERE {matches} AND {guard}
                        RETURNING o.id, o.user_id, o.trading_account_no, o.side, o.order_type,
                                  o.time_in_force, o.flags, o.source, o.price_atoms,
                                  o.quantity_atoms, o.filled_atoms, o.trigger_price_atoms,
                                  o.trigger_direction, o.parent_order_id, o.client_order_id,
                                  o.created_at, o.instrument_id,
                                  v.filled_atoms AS new_filled, v.status AS new_status,
                                  v.reason AS new_reason
                    ), ins AS (
                        INSERT INTO orders_recent (id, user_id, trading_account_no, side,
                                order_type, time_in_force, flags, source, price_atoms,
                                quantity_atoms, filled_atoms, trigger_price_atoms,
                                trigger_direction, parent_order_id, status, reason,
                                client_order_id, created_at, updated_at, instrument_id,
                                closed_at)
                        SELECT m.id, m.user_id, m.trading_account_no, m.side, m.order_type,
                               m.time_in_force, m.flags, m.source, m.price_atoms,
                               m.quantity_atoms,
                               LEAST(m.quantity_atoms, GREATEST(m.filled_atoms, m.new_filled)),
                               m.trigger_price_atoms, m.trigger_direction, m.parent_order_id,
                               m.new_status, m.new_reason, m.client_order_id, m.created_at,
                               NOW(), m.instrument_id, NOW()
                          FROM moved m
                        ON CONFLICT (user_id, id) DO NOTHING
                        RETURNING 1
                    )
                    SELECT (SELECT COUNT(*) FROM moved),
                           (SELECT COUNT(*) FROM moved WHERE new_filled > quantity_atoms)
                    "#,
                    guard = not_terminal("o"),
                ))
                .bind(&ids)
                .bind(&users)
                .bind(&filled)
                .bind(&statuses)
                .bind(&reasons)
                .fetch_one(&mut *conn)
                .await?;
                applied += moved as usize;
                clamped += over as u64;
            } else {
                let updated = sqlx::query(&format!(
                    r#"
                    UPDATE orders_active AS o SET
                        {advance},
                        updated_at = NOW()
                    FROM {values}
                    WHERE {matches} AND {guard}
                    RETURNING {overfill}
                    "#,
                    advance = advance_order_state("o", "v", true),
                    guard = not_terminal("o"),
                    overfill = overfill("v"),
                ))
                .bind(&ids)
                .bind(&users)
                .bind(&filled)
                .bind(&statuses)
                .bind(&reasons)
                .fetch_all(&mut *conn)
                .await?;
                applied += updated.len();
                clamped += updated
                    .iter()
                    .filter(|r| sqlx::Row::get::<bool, _>(*r, 0))
                    .count() as u64;
            }
        }
    }
    Ok((applied, clamped))
}

/// S3.3: apply one funding settlement inside the flush transaction.
/// Reads the symbol's positions (as of this transaction = exactly the
/// frames applied before this one), derives every delta through the
/// SAME funding::compute_settlement the desk mirrors in memory, then:
/// account deltas, truncation residue → insurance fund, history row,
/// schedule advance. All-or-nothing with the checkpoint floor.
pub(crate) async fn apply_funding_settlement(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    f: &lightning_transport::wire::persist_event::FundingSettledPayload,
) -> anyhow::Result<usize> {
    use lightning_domain::risk::PositionSide;
    use lightning_domain::risk::funding::compute_settlement;
    let instrument_id = i32::from(f.instrument_id);

    crate::pg::adl::lock_funding_and_adl(tx).await?;
    if funding_applied(tx, f).await? {
        return Ok(0);
    }

    let rows: Vec<(i64, String, i64)> =
        sqlx::query_as("SELECT user_id, side, qty_lots FROM positions WHERE instrument_id = $1 FOR SHARE")
            .bind(instrument_id)
            .fetch_all(&mut **tx)
            .await?;
    let positions = rows.iter().filter_map(|(uid, side, qty)| {
        let side = match side.as_str() {
            "long" => PositionSide::Long,
            "short" => PositionSide::Short,
            _ => return None,
        };
        Some((*uid, side, *qty))
    });
    let (rate, mark, scale) = (f.rate_e9, f.mark_price_ticks, f.notional_scale);
    let mut settlement = compute_settlement(positions, mark, scale, rate);

    let mut total = 0usize;
    let mut residue = settlement.residue_atoms;
    if !settlement.deltas.is_empty() {
        let users: Vec<i64> = settlement.deltas.iter().map(|d| d.user_id).collect();
        let deltas: Vec<i64> = settlement
            .deltas
            .iter()
            .map(|d| d.equity_delta_atoms)
            .collect();
        // RETURNING tells us exactly which accounts exist. A position
        // without a risk_accounts row is corrupt data; ABORTING here
        // would wedge the whole persist pipeline behind one bad row (a
        // self-inflicted DoS — observed live in the S3 drill), so:
        // skip the orphan (its money does not move), fold its delta out
        // of the residue so the applied set still sums to exactly zero,
        // and scream — the reconcile sweep flags the orphan separately.
        let applied: Vec<i64> = sqlx::query_scalar(
            r#"
            WITH applied AS (
            UPDATE risk_accounts r
               SET equity_atoms = r.equity_atoms + d.delta,
                   cash_atoms = r.cash_atoms + d.delta,
                   updated_at = NOW()
              FROM UNNEST($1::bigint[], $2::bigint[]) AS d(user_id, delta)
             WHERE r.user_id = d.user_id
             RETURNING r.user_id, d.delta
            )
            INSERT INTO funding_payments
                (user_id, instrument_id, settled_at, side, qty_lots, amount_atoms)
            SELECT a.user_id, $3, to_timestamp($4::double precision / 1000.0),
                   p.side, p.qty_lots, a.delta
              FROM applied a JOIN positions p ON p.user_id=a.user_id AND p.instrument_id=$3
            RETURNING user_id
            "#,
        )
        .bind(&users)
        .bind(&deltas)
        .bind(instrument_id)
        .bind(f.settled_at_ms)
        .fetch_all(&mut **tx)
        .await?;
        if applied.len() != settlement.deltas.len() {
            let applied_set: std::collections::HashSet<i64> = applied.iter().copied().collect();
            for d in &settlement.deltas {
                if !applied_set.contains(&d.user_id) {
                    // Two ways to get here: (a) transient ordering — the
                    // position frame beat its RiskAccountSet sibling and
                    // a funding boundary landed in between; the next
                    // absolute-state account frame re-converges PG with
                    // the desk's memory (self-healing, observed in the
                    // S3 drill); (b) genuinely corrupt data, which the
                    // reconcile sweep flags independently. Either way the
                    // money does not move and conservation holds.
                    tracing::warn!(
                        "funding skip: user {} has a position but no risk_accounts row \
                         (delta {} not applied; transient ordering or orphan — see comment)",
                        d.user_id,
                        d.equity_delta_atoms
                    );
                    residue += d.equity_delta_atoms;
                    if d.equity_delta_atoms < 0 {
                        settlement.long_paid_atoms += d.equity_delta_atoms;
                    } else {
                        settlement.short_received_atoms -= d.equity_delta_atoms;
                    }
                }
            }
        }
        total += applied.len();
    }
    let settlement = {
        let mut s = settlement;
        s.residue_atoms = residue;
        s
    };
    if settlement.residue_atoms != 0 {
        sqlx::query(
            "UPDATE insurance_fund SET balance_atoms = balance_atoms + $1, updated_at = NOW()
              WHERE id = 1",
        )
        .bind(settlement.residue_atoms)
        .execute(&mut **tx)
        .await?;
        total += 1;
    }
    sqlx::query(
        r#"
        INSERT INTO funding_history
            (instrument_id, rate_e9, mark_price_ticks, settled_at,
             long_paid_atoms, short_received_atoms, fund_residue_atoms,
             index_price_atoms, premium_avg_e9, interest_rate_e9, interval_secs, sample_count)
        SELECT $1, $2, $3, to_timestamp(b.ms::double precision / 1000.0), $5, $6, $7,
               d.index_price_atoms, d.premium_avg_e9, d.interest_rate_e9, d.interval_secs, d.sample_count
        FROM (SELECT $4::bigint AS ms) b
        LEFT JOIN funding_decisions d ON d.instrument_id=$1 AND d.settled_at_ms=b.ms
        "#,
    )
    .bind(instrument_id)
    .bind(f.rate_e9)
    .bind(f.mark_price_ticks)
    .bind(f.settled_at_ms)
    .bind(settlement.long_paid_atoms)
    .bind(settlement.short_received_atoms)
    .bind(settlement.residue_atoms)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
        INSERT INTO funding_state (instrument_id, next_settlement_at, last_rate_e9, updated_at)
        VALUES ($1, to_timestamp($2::double precision / 1000.0), $3, NOW())
        ON CONFLICT (instrument_id) DO UPDATE SET
            next_settlement_at = EXCLUDED.next_settlement_at,
            last_rate_e9 = EXCLUDED.last_rate_e9,
            updated_at = NOW()
        "#,
    )
    .bind(instrument_id)
    .bind(f.next_settlement_at_ms)
    .bind(f.rate_e9)
    .execute(&mut **tx)
    .await?;
    total += 2;
    Ok(total)
}

/// Apply position ops in batch. Keep-last-by-(user,symbol) dedup first:
/// PG's ON CONFLICT DO UPDATE refuses a batch touching the same row twice,
/// and the last op IS the final state (absolute-state frames). Surviving
/// upserts and deletes target disjoint keys by construction.
pub(crate) async fn flush_positions(
    conn: &mut PgConnection,
    ops: &[PositionOp],
) -> anyhow::Result<usize> {
    use std::collections::HashMap;
    let mut keep: HashMap<(i64, i32), usize> = HashMap::with_capacity(ops.len());
    for (i, op) in ops.iter().enumerate() {
        keep.insert(op.key(), i);
    }
    let mut keep_idx: Vec<usize> = keep.into_values().collect();
    keep_idx.sort_unstable();

    let mut up_user = Vec::new();
    let mut up_instrument: Vec<i32> = Vec::new();
    let mut up_side: Vec<String> = Vec::new();
    let mut up_qty = Vec::new();
    let mut up_entry = Vec::new();
    let mut up_lev: Vec<i16> = Vec::new();
    let mut up_margin = Vec::new();
    let mut up_cost = Vec::new();
    let mut up_maint = Vec::new();
    let mut up_bankrupt = Vec::new();
    let mut up_rem_id = Vec::new();
    let mut up_rem_qty = Vec::new();
    let mut del_user = Vec::new();
    let mut del_instrument: Vec<i32> = Vec::new();
    for i in keep_idx {
        match &ops[i] {
            PositionOp::Upsert {
                user_id,
                instrument_id,
                side,
                qty_lots,
                entry_price_ticks,
                leverage,
                used_margin_atoms,
                cost_atoms,
                maintenance_atoms,
                bankruptcy_price_ticks,
                remainder_order_id,
                remainder_qty_lots,
            } => {
                up_user.push(*user_id);
                up_instrument.push(*instrument_id);
                up_side.push((*side).to_string());
                up_qty.push(*qty_lots);
                up_entry.push(*entry_price_ticks);
                up_lev.push(*leverage);
                up_margin.push(*used_margin_atoms);
                up_cost.push(*cost_atoms);
                up_maint.push(*maintenance_atoms);
                up_bankrupt.push(*bankruptcy_price_ticks);
                up_rem_id.push(*remainder_order_id);
                up_rem_qty.push(*remainder_qty_lots);
            }
            PositionOp::Delete { user_id, instrument_id } => {
                del_user.push(*user_id);
                del_instrument.push(*instrument_id);
            }
        }
    }

    let mut total = 0usize;
    if !up_user.is_empty() {
        let res = sqlx::query(
            r#"
            INSERT INTO positions
                (user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage,
                 used_margin_atoms, cost_atoms, maintenance_atoms, bankruptcy_price_ticks,
                 remainder_order_id, remainder_qty_lots, updated_at)
            SELECT *, NOW() FROM UNNEST(
                $1::bigint[], $2::int[], $3::text[], $4::bigint[],
                $5::bigint[], $6::smallint[], $7::bigint[], $8::bigint[],
                $9::bigint[], $10::bigint[], $11::bigint[], $12::bigint[]
            ) AS t(user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage,
                   used_margin_atoms, cost_atoms, maintenance_atoms, bankruptcy_price_ticks,
                   remainder_order_id, remainder_qty_lots)
            ON CONFLICT (user_id, instrument_id) DO UPDATE SET
                side = EXCLUDED.side,
                qty_lots = EXCLUDED.qty_lots,
                entry_price_ticks = EXCLUDED.entry_price_ticks,
                leverage = EXCLUDED.leverage,
                used_margin_atoms = EXCLUDED.used_margin_atoms,
                cost_atoms = EXCLUDED.cost_atoms,
                maintenance_atoms = EXCLUDED.maintenance_atoms,
                bankruptcy_price_ticks = EXCLUDED.bankruptcy_price_ticks,
                remainder_order_id = EXCLUDED.remainder_order_id,
                remainder_qty_lots = EXCLUDED.remainder_qty_lots,
                updated_at = NOW()
            "#,
        )
        .bind(&up_user)
        .bind(&up_instrument)
        .bind(&up_side)
        .bind(&up_qty)
        .bind(&up_entry)
        .bind(&up_lev)
        .bind(&up_margin)
        .bind(&up_cost)
        .bind(&up_maint)
        .bind(&up_bankrupt)
        .bind(&up_rem_id)
        .bind(&up_rem_qty)
        .execute(&mut *conn)
        .await?;
        total += res.rows_affected() as usize;
    }
    if !del_user.is_empty() {
        // Deleting an absent row is a no-op by design: the close may
        // replay after a restart that already applied it (idempotency).
        let res = sqlx::query(
            r#"
            DELETE FROM positions p
            USING UNNEST($1::bigint[], $2::int[]) AS d(user_id, instrument_id)
            WHERE p.user_id = d.user_id AND p.instrument_id = d.instrument_id
            "#,
        )
        .bind(&del_user)
        .bind(&del_instrument)
        .execute(&mut *conn)
        .await?;
        total += res.rows_affected() as usize;
    }
    Ok(total)
}

/// Mark each transfer Done, only from Pending. Only when this statement
/// moved the row (exactly one row changed) and the transfer is to-funding
/// is the wallet credited (upsert: the wallet row may not exist yet) and a
/// `transfer_in_w` audit row written. A replayed frame, a second copy in
/// the same batch, or a frame for a row already Rejected changes nothing,
/// not even the account: a replay's snapshot was written by the first
/// copy, and a frame for a Rejected row describes a state the OMS no
/// longer has. Returns the rows written and the indexes in `rows` of the
/// frames that moved their row, whose snapshots the caller writes.
pub(crate) async fn apply_transfers(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rows: &[TransferAppliedRow],
) -> anyhow::Result<(usize, Vec<usize>)> {
    use lightning_model::{TransferDirection, TransferStatus};
    let done = i16::from(TransferStatus::Done.code());
    let pending = i16::from(TransferStatus::Pending.code());
    let to_funding = i16::from(TransferDirection::ToFunding.code());
    let mut total = 0usize;
    let mut moved_idx = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let moved: Option<(i64, String, i16, i64)> = sqlx::query_as(
            "UPDATE transfers SET status = $2, finished_at = NOW()
             WHERE id = $1 AND status = $3
             RETURNING user_id, asset, direction, amount_atoms",
        )
        .bind(r.transfer_id)
        .bind(done)
        .bind(pending)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((user_id, asset, direction, amount)) = moved else {
            let status: Option<i16> =
                sqlx::query_scalar("SELECT status FROM transfers WHERE id = $1")
                    .bind(r.transfer_id)
                    .fetch_optional(&mut **tx)
                    .await?;
            // Done is a normal replay. Rejected or missing means the OMS
            // applied a transfer PG had already settled otherwise.
            if status != Some(done) {
                tracing::error!(
                    transfer_id = r.transfer_id,
                    ?status,
                    "TransferApplied for a transfer that is not Pending: OMS memory and PG disagree; frame ignored"
                );
            }
            continue;
        };
        moved_idx.push(i);
        total += 1;
        if direction == to_funding {
            sqlx::query(
                "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
                 VALUES ($1, $2, $3, 0)
                 ON CONFLICT (user_id, asset) DO UPDATE SET
                    balance_atoms = accounts.balance_atoms + EXCLUDED.balance_atoms,
                    updated_at = NOW()",
            )
            .bind(user_id)
            .bind(&asset)
            .bind(amount)
            .execute(&mut **tx)
            .await?;
            crate::pg::account_repository::fund_audit(
                tx,
                user_id,
                &asset,
                "transfer_in_w",
                amount,
                r.transfer_id,
            )
            .await?;
            total += 1;
        }
    }
    Ok((total, moved_idx))
}

/// The plain account snapshots plus those of the transfers in `moved`
/// (indexes into `transfers`, ascending), in frame order.
pub(crate) fn with_moved_snapshots(
    plain: &[RiskAccountRow],
    transfers: &[TransferAppliedRow],
    moved: &[usize],
) -> Vec<RiskAccountRow> {
    let mut out = Vec::with_capacity(plain.len() + moved.len());
    let mut next = moved.iter().map(|&i| &transfers[i]).peekable();
    for (i, row) in plain.iter().enumerate() {
        while let Some(t) = next.next_if(|t| t.at <= i) {
            out.push(t.account.clone());
        }
        out.push(row.clone());
    }
    out.extend(next.map(|t| t.account.clone()));
    out
}

/// Absolute margin-account rows; one row per user for the same ON CONFLICT
/// reason as accounts/positions. Keeps the highest version (last on ties,
/// so legacy version-0 frames stay keep-last), and the upsert skips any
/// frame not newer than the stored row: a stale snapshot never overwrites
/// a newer one. Version 0 is a legacy frame and always applies.
pub(crate) async fn flush_risk_accounts(
    conn: &mut PgConnection,
    rows: &[RiskAccountRow],
) -> anyhow::Result<usize> {
    use std::collections::HashMap;
    let mut keep: HashMap<i64, usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        match keep.get(&r.user_id) {
            Some(&j) if rows[j].version > r.version => {}
            _ => {
                keep.insert(r.user_id, i);
            }
        }
    }
    let mut keep_idx: Vec<usize> = keep.into_values().collect();
    keep_idx.sort_unstable();

    let mut user = Vec::with_capacity(keep_idx.len());
    let mut equity = Vec::with_capacity(keep_idx.len());
    let mut used = Vec::with_capacity(keep_idx.len());
    let mut order = Vec::with_capacity(keep_idx.len());
    let mut status: Vec<String> = Vec::with_capacity(keep_idx.len());
    let mut cash: Vec<Option<i64>> = Vec::with_capacity(keep_idx.len());
    let mut version: Vec<i64> = Vec::with_capacity(keep_idx.len());
    for i in keep_idx {
        let r = &rows[i];
        user.push(r.user_id);
        equity.push(r.equity_atoms);
        used.push(r.used_margin_atoms);
        order.push(r.order_margin_atoms);
        status.push(r.status.to_string());
        cash.push(r.cash_atoms);
        version.push(r.version as i64);
    }
    // A legacy frame (version 0) leaves the stored version as it is, so
    // the next versioned snapshot still compares against the real counter.
    let res = sqlx::query(
        r#"
        INSERT INTO risk_accounts
            (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status,
             cash_atoms, version, updated_at)
        SELECT *, NOW() FROM UNNEST(
            $1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[], $5::text[],
            $6::bigint[], $7::bigint[]
        ) AS t(user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status,
               cash_atoms, version)
        ON CONFLICT (user_id) DO UPDATE SET
            equity_atoms = EXCLUDED.equity_atoms,
            used_margin_atoms = EXCLUDED.used_margin_atoms,
            order_margin_atoms = EXCLUDED.order_margin_atoms,
            status = EXCLUDED.status,
            cash_atoms = EXCLUDED.cash_atoms,
            version = GREATEST(risk_accounts.version, EXCLUDED.version),
            updated_at = NOW()
        WHERE EXCLUDED.version = 0 OR EXCLUDED.version > risk_accounts.version
        "#,
    )
    .bind(&user)
    .bind(&equity)
    .bind(&used)
    .bind(&order)
    .bind(&status)
    .bind(&cash)
    .bind(&version)
    .execute(&mut *conn)
    .await?;
    Ok(res.rows_affected() as usize)
}

pub(crate) async fn flush_accounts(
    conn: &mut PgConnection,
    rows: &[AccountRow],
) -> anyhow::Result<usize> {
    // Dedup by (user_id, asset) keeping the last value — same ON CONFLICT
    // constraint as orders.
    let keep_idx = dedup_account_indices_keep_last(rows);
    let mut user_ids = Vec::with_capacity(keep_idx.len());
    let mut assets = Vec::with_capacity(keep_idx.len());
    let mut balance_atoms = Vec::with_capacity(keep_idx.len());
    let mut frozen_atoms = Vec::with_capacity(keep_idx.len());
    for i in keep_idx {
        let r = &rows[i];
        user_ids.push(r.user_id);
        assets.push(r.asset.clone());
        balance_atoms.push(r.balance_atoms);
        frozen_atoms.push(r.frozen_atoms);
    }
    // TODO(F2): add frame_seq guard to prevent stale replayed frames from
    // overwriting newer account state. Migration required first:
    //   ALTER TABLE accounts ADD COLUMN IF NOT EXISTS frame_seq BIGINT NOT NULL DEFAULT 0;
    // Then change the ON CONFLICT clause to:
    //   ON CONFLICT (user_id, asset) DO UPDATE SET
    //       balance_atoms = EXCLUDED.balance_atoms,
    //       frozen_atoms  = EXCLUDED.frozen_atoms,
    //       frame_seq     = EXCLUDED.frame_seq,
    //       updated_at    = NOW()
    //   WHERE EXCLUDED.frame_seq > accounts.frame_seq
    // And bind the Aeron frame sequence as an additional parameter.
    let res = sqlx::query(
        r#"
        INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms, updated_at)
        SELECT * FROM UNNEST(
            $1::bigint[],
            $2::varchar[],
            $3::bigint[],
            $4::bigint[]
        ) AS t(user_id, asset, balance_atoms, frozen_atoms)
        CROSS JOIN LATERAL (SELECT NOW() AS updated_at) u
        ON CONFLICT (user_id, asset) DO UPDATE SET
            balance_atoms = EXCLUDED.balance_atoms,
            frozen_atoms  = EXCLUDED.frozen_atoms,
            updated_at  = NOW()
        "#,
    )
    .bind(&user_ids)
    .bind(&assets)
    .bind(&balance_atoms)
    .bind(&frozen_atoms)
    .execute(&mut *conn)
    .await?;
    Ok(res.rows_affected() as usize)
}

/// Insert trades keyed by (instrument_id, trade_id); a key already stored keeps
/// its row. Returns (rows inserted, collisions): frames whose key holds a
/// trade with other orders, price or quantity, in PG or earlier in this
/// batch. An identical frame (a replay) is not a collision.
pub(crate) async fn flush_trades(
    conn: &mut PgConnection,
    rows: &[TradeRow],
) -> anyhow::Result<(usize, u64)> {
    use std::collections::HashMap;
    let mut first: HashMap<(i32, i64), &TradeRow> = HashMap::with_capacity(rows.len());
    let mut collisions = 0u64;
    let mut keep = Vec::with_capacity(rows.len());
    for r in rows {
        match first.get(&(r.instrument_id, r.trade_id)) {
            None => {
                first.insert((r.instrument_id, r.trade_id), r);
                keep.push(r);
            }
            Some(earlier) if same_trade(earlier, r) => {}
            Some(_) => collisions += 1,
        }
    }
    let mut instruments = Vec::with_capacity(keep.len());
    let mut ids = Vec::with_capacity(keep.len());
    let mut buys = Vec::with_capacity(keep.len());
    let mut sells = Vec::with_capacity(keep.len());
    let mut taker_sides = Vec::with_capacity(keep.len());
    let mut price_atoms = Vec::with_capacity(keep.len());
    let mut qty_atoms = Vec::with_capacity(keep.len());
    let mut createds = Vec::with_capacity(keep.len());
    for r in keep {
        instruments.push(r.instrument_id);
        ids.push(r.trade_id);
        buys.push(r.buy_order_id);
        sells.push(r.sell_order_id);
        taker_sides.push(r.taker_side);
        price_atoms.push(r.price_atoms);
        qty_atoms.push(r.quantity_atoms);
        createds.push(r.created_at);
    }
    // The outer SELECT reads `trades_recent` as it was before this statement, so
    // it compares each frame only against rows stored by earlier flushes.
    let (inserted, stored_collisions): (i64, i64) = sqlx::query_as(
        r#"
        WITH incoming AS (
            SELECT * FROM UNNEST(
                $1::integer[], $2::bigint[], $3::bigint[], $4::bigint[],
                $5::smallint[], $6::bigint[], $7::bigint[], $8::timestamptz[]
            ) AS t(instrument_id, trade_id, buy_order_id, sell_order_id,
                   taker_side, price_atoms, quantity_atoms, created_at)
        ), inserted AS (
            INSERT INTO trades_recent (instrument_id, trade_id, buy_order_id, sell_order_id,
                                taker_side, price_atoms, quantity_atoms, created_at)
            SELECT * FROM incoming
            ON CONFLICT (instrument_id, trade_id) DO NOTHING
            RETURNING 1
        )
        SELECT (SELECT COUNT(*) FROM inserted),
               (SELECT COUNT(*) FROM incoming i
                  JOIN trades_recent t ON t.instrument_id = i.instrument_id AND t.trade_id = i.trade_id
                 WHERE (t.buy_order_id, t.sell_order_id, t.price_atoms, t.quantity_atoms)
                       IS DISTINCT FROM
                       (i.buy_order_id, i.sell_order_id, i.price_atoms, i.quantity_atoms))
        "#,
    )
    .bind(&instruments)
    .bind(&ids)
    .bind(&buys)
    .bind(&sells)
    .bind(&taker_sides)
    .bind(&price_atoms)
    .bind(&qty_atoms)
    .bind(&createds)
    .fetch_one(&mut *conn)
    .await?;
    Ok((inserted as usize, collisions + stored_collisions as u64))
}

/// The columns a trade id collision is judged on.
fn same_trade(a: &TradeRow, b: &TradeRow) -> bool {
    (
        a.buy_order_id,
        a.sell_order_id,
        a.price_atoms,
        a.quantity_atoms,
    ) == (
        b.buy_order_id,
        b.sell_order_id,
        b.price_atoms,
        b.quantity_atoms,
    )
}

/// Insert one row per side of a trade; a (instrument_id, trade_id, liquidity)
/// already stored keeps its row (a replay writes nothing).
pub(crate) async fn flush_trade_fills(
    conn: &mut PgConnection,
    rows: &[TradeFillRow],
) -> anyhow::Result<usize> {
    let mut instruments = Vec::with_capacity(rows.len());
    let mut ids = Vec::with_capacity(rows.len());
    let mut liquidity = Vec::with_capacity(rows.len());
    let mut orders = Vec::with_capacity(rows.len());
    let mut users = Vec::with_capacity(rows.len());
    let mut accounts = Vec::with_capacity(rows.len());
    let mut sides = Vec::with_capacity(rows.len());
    let mut price_atoms = Vec::with_capacity(rows.len());
    let mut qty_atoms = Vec::with_capacity(rows.len());
    let mut fees = Vec::with_capacity(rows.len());
    let mut pnl = Vec::with_capacity(rows.len());
    let mut createds = Vec::with_capacity(rows.len());
    for r in rows {
        instruments.push(r.instrument_id);
        ids.push(r.trade_id);
        liquidity.push(r.liquidity);
        orders.push(r.order_id);
        users.push(r.user_id);
        accounts.push(r.trading_account_no);
        sides.push(r.side);
        price_atoms.push(r.price_atoms);
        qty_atoms.push(r.quantity_atoms);
        fees.push(r.fee_atoms);
        pnl.push(r.realized_pnl_atoms);
        createds.push(r.created_at);
    }
    let res = sqlx::query(
        r#"
        INSERT INTO fills_recent (instrument_id, trade_id, liquidity, order_id, user_id, trading_account_no,
                           side, price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at)
        SELECT * FROM UNNEST(
            $1::integer[], $2::bigint[], $3::smallint[], $4::bigint[], $5::bigint[], $6::smallint[],
            $7::smallint[], $8::bigint[], $9::bigint[], $10::bigint[], $11::bigint[], $12::timestamptz[]
        )
        ON CONFLICT (user_id, instrument_id, trade_id, liquidity) DO NOTHING
        "#,
    )
    .bind(&instruments)
    .bind(&ids)
    .bind(&liquidity)
    .bind(&orders)
    .bind(&users)
    .bind(&accounts)
    .bind(&sides)
    .bind(&price_atoms)
    .bind(&qty_atoms)
    .bind(&fees)
    .bind(&pnl)
    .bind(&createds)
    .execute(&mut *conn)
    .await?;
    Ok(res.rows_affected() as usize)
}

/// Upsert per-publisher checkpoints inside the data transaction.
/// GREATEST guards against another writer instance having advanced further.
pub(crate) async fn flush_checkpoints(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    pending: &std::collections::HashMap<u16, u64>,
    lane: u16,
) -> anyhow::Result<()> {
    let mut ids = Vec::with_capacity(pending.len());
    let mut seqs = Vec::with_capacity(pending.len());
    for (&publisher_id, &seq) in pending {
        ids.push(checkpoint_key(publisher_id, lane));
        seqs.push(seq as i64);
    }
    sqlx::query(
        r#"
        INSERT INTO persist_checkpoints (publisher_id, last_seq, updated_at)
        SELECT t.publisher_id, t.last_seq, NOW()
          FROM UNNEST($1::int[], $2::bigint[]) AS t(publisher_id, last_seq)
        ON CONFLICT (publisher_id) DO UPDATE SET
            last_seq   = GREATEST(persist_checkpoints.last_seq, EXCLUDED.last_seq),
            updated_at = NOW()
        "#,
    )
    .bind(&ids)
    .bind(&seqs)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn flush_matching_events(
    conn: &mut PgConnection,
    rows: &[MatchingEventRow],
) -> anyhow::Result<usize> {
    let mut sequences = Vec::with_capacity(rows.len());
    let mut response_stream_ids = Vec::with_capacity(rows.len());
    let mut event_kinds = Vec::with_capacity(rows.len());
    let mut order_ids = Vec::with_capacity(rows.len());
    let mut client_order_ids = Vec::with_capacity(rows.len());
    let mut participant_ids = Vec::with_capacity(rows.len());
    let mut counterparty_order_ids = Vec::with_capacity(rows.len());
    let mut instruments = Vec::with_capacity(rows.len());
    let mut price_ticks = Vec::with_capacity(rows.len());
    let mut quantity_lots = Vec::with_capacity(rows.len());
    let mut remaining_lots = Vec::with_capacity(rows.len());
    let mut ts_ns = Vec::with_capacity(rows.len());
    for r in rows {
        sequences.push(r.sequence);
        response_stream_ids.push(r.response_stream_id);
        event_kinds.push(r.event_kind);
        order_ids.push(r.order_id);
        client_order_ids.push(r.client_order_id);
        participant_ids.push(r.participant_id);
        counterparty_order_ids.push(r.counterparty_order_id);
        instruments.push(r.instrument_id);
        price_ticks.push(r.price_ticks);
        quantity_lots.push(r.quantity_lots);
        remaining_lots.push(r.remaining_lots);
        ts_ns.push(r.ts_ns);
    }
    let res = sqlx::query(
        r#"
        INSERT INTO matching_events_recent (
            sequence, response_stream_id, event_kind, order_id, client_order_id,
            participant_id, counterparty_order_id, instrument_id, price_ticks,
            quantity_lots, remaining_lots, ts_ns
        )
        SELECT * FROM UNNEST(
            $1::bigint[],
            $2::integer[],
            $3::smallint[],
            $4::bigint[],
            $5::bigint[],
            $6::bigint[],
            $7::bigint[],
            $8::integer[],
            $9::bigint[],
            $10::bigint[],
            $11::bigint[],
            $12::bigint[]
        ) AS t(
            sequence, response_stream_id, event_kind, order_id, client_order_id,
            participant_id, counterparty_order_id, instrument_id, price_ticks,
            quantity_lots, remaining_lots, ts_ns
        )
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(&sequences)
    .bind(&response_stream_ids)
    .bind(&event_kinds)
    .bind(&order_ids)
    .bind(&client_order_ids)
    .bind(&participant_ids)
    .bind(&counterparty_order_ids)
    .bind(&instruments)
    .bind(&price_ticks)
    .bind(&quantity_lots)
    .bind(&remaining_lots)
    .bind(&ts_ns)
    .execute(&mut *conn)
    .await?;
    Ok(res.rows_affected() as usize)
}
