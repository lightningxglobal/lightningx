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
        "amount": lightning_domain::money::AmountAtoms::from_atoms(row.amount_atoms).to_decimal_string(),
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
    p: Result<Query<PageParams>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let Query(p) = match p {
        Ok(p) => p,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    let paging = match Paging::parse(&p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted =
            TransferRepository::count_for_user_on(&mut *tx, user_id, COUNT_CAP + 1).await?;
        let rows = TransferRepository::page_for_user_on(
            &mut *tx,
            user_id,
            paging.read_limit(),
            paging.offset(),
        )
        .await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };
    match read.await {
        Ok((counted, rows)) => {
            let items = rows.iter().map(transfer_json).collect();
            (StatusCode::OK, Json(page_body(items, paging, counted))).into_response()
        }
        Err(e) => db_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_amount_is_a_decimal_string() {
        let row = TransferRow {
            id: 1,
            user_id: 7,
            trading_account_no: 1,
            asset: "USDT".into(),
            direction: 1,
            amount_atoms: 150_000_000,
            status: 2,
            reject_reason: None,
            client_transfer_id: "t-1".into(),
            created_at: chrono::Utc::now(),
            finished_at: None,
        };
        let json = transfer_json(&row);
        assert_eq!(json["amount"], json!("1.5"));
        assert!(json.get("amount_atoms").is_none());
    }
}
