//! Customer fill lists: one row per side of a trade (`fills`, migration 042),
//! newest first. Shared by the OMS and the query service.

use lightning_domain::user::models::DbFill;
use sqlx::PgConnection;

/// Which of a user's fills to list. `limit` / `offset` page the result.
pub struct FillFilter {
    pub user_id: i64,
    pub symbol: Option<String>,
    pub order_id: Option<i64>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(sqlx::FromRow)]
struct FillRow {
    #[sqlx(flatten)]
    fill: DbFill,
    client_order_id: Option<String>,
}

/// The predicate shared by the list and the count.
macro_rules! fill_filter {
    () => {
        "f.user_id = $1
       AND ($2::text IS NULL OR f.symbol = $2)
       AND ($3::bigint IS NULL OR f.order_id = $3)"
    };
}

/// The list query; `idx_fills_user_created` serves its order (the last key,
/// `liquidity`, only orders the two fills of one trade, e.g. a self-trade).
pub const LIST_SQL: &str = concat!(
    "SELECT f.*, o.client_order_id
     FROM fills_readable f LEFT JOIN orders o ON o.id = f.order_id
     WHERE ",
    fill_filter!(),
    "
     ORDER BY f.created_at DESC, f.instrument_id, f.trade_id DESC, f.liquidity
     LIMIT $4 OFFSET $5"
);

/// The user's fills (a self-trade lists both sides), newest first, each with
/// its order's `client_order_id`.
pub async fn list_user_fills(
    conn: &mut PgConnection,
    f: &FillFilter,
) -> sqlx::Result<Vec<(DbFill, Option<String>)>> {
    let rows = sqlx::query_as::<_, FillRow>(LIST_SQL)
        .bind(f.user_id)
        .bind(&f.symbol)
        .bind(f.order_id)
        .bind(f.limit)
        .bind(f.offset)
        .fetch_all(conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.fill, r.client_order_id))
        .collect())
}

/// How many fills match, reading at most `max` rows (paging totals).
pub async fn count_user_fills(
    conn: &mut PgConnection,
    f: &FillFilter,
    max: i64,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(concat!(
        "SELECT COUNT(*) FROM (SELECT 1 FROM fills_readable f WHERE ",
        fill_filter!(),
        " LIMIT $4) capped"
    ))
    .bind(f.user_id)
    .bind(&f.symbol)
    .bind(f.order_id)
    .bind(max)
    .fetch_one(conn)
    .await
}
