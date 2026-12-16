use super::*;
use lightning_domain::money::{AccountBalance, AmountAtoms};

/// GET /api/funding-account (alias GET /api/accounts) — the funding
/// wallet: one row per asset the user has a row for, USDT and coins
/// alike, amounts as decimal strings (D2). `frozen` is held by in-flight
/// withdrawals; available is balance − frozen, from the stored columns only.
pub(super) async fn handle_funding_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    p: Result<Query<PageParams>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(p) = match p {
        Ok(p) => p,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    let paging = match Paging::parse(&p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let user_id=lightning_domain::counter_shard::account_owner(user_id);
    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&capped_count_sql(
            "SELECT 1 FROM accounts WHERE user_id = $1",
        ))
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        let rows = sqlx::query_as::<_, DbAccount>(
            "SELECT * FROM accounts WHERE user_id = $1 ORDER BY asset, id LIMIT $2 OFFSET $3",
        )
        .bind(user_id)
        .bind(paging.read_limit())
        .bind(paging.offset())
        .fetch_all(&mut *tx)
        .await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };
    match read.await {
        Ok((counted, rows)) => {
            let items = rows
                .iter()
                .map(|a| {
                    let amount = AccountBalance::from_atoms(a.balance_atoms, a.frozen_atoms);
                    let decimal = |atoms| AmountAtoms::from_atoms(atoms).to_decimal_string();
                    json!({
                        "id": a.id,
                        "user_id": a.user_id,
                        "asset": a.asset,
                        "balance": decimal(a.balance_atoms),
                        "frozen": decimal(a.frozen_atoms),
                        "available": decimal(amount.available_atoms()),
                        "updated_at": a.updated_at,
                    })
                })
                .collect();
            (StatusCode::OK, Json(page_body(items, paging, counted))).into_response()
        }
        Err(e) => db_error(e),
    }
}
