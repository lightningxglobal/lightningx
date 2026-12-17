use lightning_transport::wire::persist_event::{AdlPreparePayload, unpack_str};
use sqlx::PgConnection;

/// Called in the writer's transaction, after the preceding ledger group has
/// committed. A conflicting ledger value leaves that leg unprepared.
pub(crate) async fn record_preparations(
    conn: &mut PgConnection, frames: &[AdlPreparePayload],
) -> sqlx::Result<usize> {
    let symbols: Vec<_> = frames.iter().map(|frame| unpack_str(&frame.symbol)).collect();
    let numeric_column = |field: fn(&AdlPreparePayload) -> u64| {
        frames.iter().map(|frame| field(frame).to_string()).collect::<Vec<_>>()
    };
    let column = |field: fn(&AdlPreparePayload) -> i64| frames.iter().map(field).collect::<Vec<_>>();
    let rows = sqlx::query(
        "WITH input AS (
            SELECT u.*, (SELECT s.instrument_id FROM symbols s WHERE s.symbol=u.symbol) AS instrument_id FROM UNNEST(
                $1::text[], $2::bigint[], $3::bigint[], $4::text[], $5::text[], $6::text[],
                $7::text[], $8::text[], $9::bigint[], $10::bigint[], $11::bigint[],
                $12::bigint[], $13::bigint[], $14::bigint[], $15::bigint[], $16::int[],
                $17::smallint[], $18::boolean[], $19::smallint[]
            ) AS u(symbol, user_id, bankrupt_user_id, ioc, bankrupt_epoch, owner_epoch,
                decision_epoch, account_version, price_ticks, qty_lots, cash_atoms,
                used_margin_atoms, position_lots, cost_atoms, position_margin_atoms,
                owner, side, bankrupt, margin_mode)
        ), locked AS MATERIALIZED (
            SELECT a.* FROM adl_cases a
            JOIN (SELECT DISTINCT instrument_id, bankrupt_user_id, bankrupt_epoch, ioc FROM input) i
              ON a.instrument_id=i.instrument_id AND a.bankrupt_user_id=i.bankrupt_user_id
             AND a.bankrupt_epoch=i.bankrupt_epoch::numeric AND a.ioc_order_id=i.ioc::numeric
            WHERE a.status='pending' AND a.settlement_plan IS NOT NULL
            ORDER BY a.instrument_id, a.bankrupt_user_id, a.bankrupt_epoch, a.ioc_order_id
            FOR UPDATE OF a
        ), legs AS (
            SELECT DISTINCT a.instrument_id, a.bankrupt_user_id, a.bankrupt_epoch, a.ioc_order_id, i.bankrupt,
                jsonb_build_object('margin_mode',p.margin_mode,'version',r.version,'cash_atoms',r.cash_atoms,'equity_atoms',r.equity_atoms,
                    'used_margin_atoms',r.used_margin_atoms,'side',p.side,'qty_lots',p.qty_lots,
                    'cost_atoms',p.cost_atoms,'position_margin_atoms',p.used_margin_atoms) AS book
            FROM locked a JOIN input i ON a.instrument_id=i.instrument_id AND a.bankrupt_user_id=i.bankrupt_user_id
              AND a.bankrupt_epoch=i.bankrupt_epoch::numeric AND a.ioc_order_id=i.ioc::numeric
            JOIN risk_accounts r ON r.user_id=i.user_id
            JOIN positions p ON p.user_id=i.user_id AND p.instrument_id=i.instrument_id AND p.margin_mode=i.margin_mode
            WHERE i.margin_mode=CASE WHEN i.bankrupt THEN a.bankrupt_mode ELSE a.counterparty_mode END
              AND a.decision_epoch=i.decision_epoch::numeric AND a.qty_lots=i.qty_lots
              AND a.settlement_price_ticks=i.price_ticks
              AND CASE WHEN i.bankrupt THEN a.bankrupt_user_id=i.user_id AND a.bankrupt_owner=i.owner
                    AND a.bankrupt_epoch=i.owner_epoch::numeric AND a.bankrupt_version=i.account_version::numeric
                    AND a.bankrupt_prepared_until > clock_timestamp() AND NOT a.bankrupt_commit_safe
                  ELSE a.counterparty_user_id=i.user_id AND a.counterparty_owner=i.owner
                    AND a.counterparty_epoch=i.owner_epoch::numeric AND a.counterparty_version=i.account_version::numeric
                    AND a.counterparty_prepared_until > clock_timestamp() AND NOT a.counterparty_commit_safe END
              AND r.cash_atoms=i.cash_atoms AND r.used_margin_atoms=i.used_margin_atoms
              AND r.order_margin_atoms=0 AND r.version >= 0 AND r.version<=i.account_version::numeric
              AND p.side=CASE i.side WHEN 0 THEN 'long' WHEN 1 THEN 'short' END
              AND (a.bankrupt_side=i.side)=i.bankrupt
              AND p.qty_lots=i.position_lots AND p.qty_lots>=i.qty_lots
              AND p.cost_atoms=i.cost_atoms AND p.used_margin_atoms=i.position_margin_atoms
        ), prepared AS (
            SELECT instrument_id, bankrupt_user_id, bankrupt_epoch, ioc_order_id,
                (jsonb_agg(book) FILTER (WHERE bankrupt))->0 AS bankrupt_book,
                (jsonb_agg(book) FILTER (WHERE NOT bankrupt))->0 AS counterparty_book
            FROM legs GROUP BY instrument_id, bankrupt_user_id, bankrupt_epoch, ioc_order_id
        )
        UPDATE adl_cases a
        SET bankrupt_commit_safe=a.bankrupt_commit_safe OR prep.bankrupt_book IS NOT NULL,
            counterparty_commit_safe=a.counterparty_commit_safe OR prep.counterparty_book IS NOT NULL,
            bankrupt_prepared_book=COALESCE(a.bankrupt_prepared_book,prep.bankrupt_book),
            counterparty_prepared_book=COALESCE(a.counterparty_prepared_book,prep.counterparty_book)
        FROM prepared prep WHERE a.instrument_id=prep.instrument_id AND a.bankrupt_user_id=prep.bankrupt_user_id
            AND a.bankrupt_epoch=prep.bankrupt_epoch AND a.ioc_order_id=prep.ioc_order_id",
    )
    .bind(symbols)
    .bind(column(|p| p.user_id))
    .bind(column(|p| p.bankrupt_user_id))
    .bind(numeric_column(|p| p.ioc_order_id))
    .bind(numeric_column(|p| p.bankrupt_epoch))
    .bind(numeric_column(|p| p.owner_epoch))
    .bind(numeric_column(|p| p.decision_epoch))
    .bind(numeric_column(|p| p.account_version))
    .bind(column(|p| p.price_ticks))
    .bind(column(|p| p.qty_lots))
    .bind(column(|p| p.cash_atoms))
    .bind(column(|p| p.used_margin_atoms))
    .bind(column(|p| p.position_lots))
    .bind(column(|p| p.cost_atoms))
    .bind(column(|p| p.position_margin_atoms))
    .bind(frames.iter().map(|p| i32::from(p.owner)).collect::<Vec<_>>())
    .bind(frames.iter().map(|p| i16::from(p.position_side)).collect::<Vec<_>>())
    .bind(frames.iter().map(|p| p.bankrupt == 1).collect::<Vec<_>>())
    .bind(frames.iter().map(|p| i16::from(p.margin_mode)).collect::<Vec<_>>())
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows as usize)
}
