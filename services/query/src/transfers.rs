use super::*;
use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
use lightning_storage::pg::transfer_repository::{TransferRepository, TransferRow};

fn transfer_json(row: &TransferRow) -> Value {
    let name = |code: i16, f: fn(u8) -> Option<&'static str>| u8::try_from(code).ok().and_then(f);
    json!({
        "id": row.id,
        "trading_account_no": row.trading_account_no,
        "asset": row.asset,
        "direction": name(row.direction, |c| TransferDirection::from_code(c).map(TransferDirection::name)),
        "amount_atoms": row.amount_atoms,
        "status": name(row.status, |c| TransferStatus::from_code(c).map(TransferStatus::name)),
        "reject_reason": row.reject_reason
            .and_then(|code| name(code, |c| TransferRejectReason::from_code(c).map(TransferRejectReason::name))),
        "client_transfer_id": row.client_transfer_id,
        "created_at": row.created_at,
        "finished_at": row.finished_at,
    })
}

/// GET /api/transfers — funding <-> trading account transfers, newest
/// first (id).
pub(super) async fn handle_transfers(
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
    let repo = TransferRepository::new(&s.db);
    let total = repo.count_for_user(user_id).await;
    let rows = repo.page_for_user(user_id, paging.page_size, paging.offset()).await;
    match (total, rows) {
        (Ok(total), Ok(rows)) => {
            let items = rows.iter().map(transfer_json).collect();
            (StatusCode::OK, Json(page_body(items, paging, total))).into_response()
        }
        (Err(e), _) | (_, Err(e)) => db_error(e),
    }
}
