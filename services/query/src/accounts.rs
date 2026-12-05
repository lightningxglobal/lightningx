use super::*;
use lightning_domain::money::{AMOUNT_SCALE, AccountBalance};

/// Every asset is stored in atoms of 1e-8 (`AMOUNT_SCALE`); a client
/// divides by 10^decimals to display it.
const ASSET_DECIMALS: u32 = AMOUNT_SCALE.ilog10();

/// GET /api/funding-account (alias GET /api/accounts) — the funding
/// wallet: one row per asset the user has a row for, USDT and coins
/// alike. `frozen_atoms` is held by in-flight withdrawals; available is
/// balance − frozen, from the stored columns only.
pub(super) async fn handle_funding_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(p): Query<PageParams>,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let paging = match Paging::parse(&p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let total = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM accounts WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(s.db.as_ref())
        .await;
    let rows = sqlx::query_as::<_, DbAccount>(
        "SELECT * FROM accounts WHERE user_id = $1 ORDER BY asset, id LIMIT $2 OFFSET $3",
    )
    .bind(user_id)
    .bind(paging.page_size)
    .bind(paging.offset())
    .fetch_all(s.db.as_ref())
    .await;
    match (total, rows) {
        (Ok(total), Ok(rows)) => {
            let items = rows
                .iter()
                .map(|a| {
                    let amount = AccountBalance::from_atoms(a.balance_atoms, a.frozen_atoms);
                    json!({
                        "id": a.id,
                        "user_id": a.user_id,
                        "asset": a.asset,
                        "balance_atoms": a.balance_atoms,
                        "frozen_atoms": a.frozen_atoms,
                        "available_atoms": amount.available_atoms(),
                        "decimals": ASSET_DECIMALS,
                        "updated_at": a.updated_at,
                    })
                })
                .collect();
            (StatusCode::OK, Json(page_body(items, paging, total))).into_response()
        }
        (Err(e), _) | (_, Err(e)) => db_error(e),
    }
}
