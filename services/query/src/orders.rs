use super::*;
use axum::extract::rejection::QueryRejection;
use lightning_domain::user::models::DbOrder;
use lightning_storage::pg::fills::{FillFilter, count_user_fills, list_user_fills};

#[derive(Deserialize)]
pub(super) struct OrderQuery {
    pub(super) client_order_id: Option<String>,
    pub(super) symbol: Option<String>,
    pub(super) status: Option<String>,
    /// One order by id; another user's id gives an empty page, like an
    /// id that does not exist.
    pub(super) order_id: Option<String>,
    pub(super) start_ms: Option<i64>,
    pub(super) end_ms: Option<i64>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// GET /api/orders — newest first (created_at, then id), each item in the
/// customer shape of `order_json`. `status=` is `open` (codes 1, 2, 3),
/// `history` (4, 5, 6) or one status name; anything else is a 400. The
/// codes are written as literals so the open filter matches the partial
/// index `idx_orders_live`. `order_id=` selects one order (0 or 1 items).
pub(super) async fn handle_orders(
    State(s): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<OrderQuery>, QueryRejection>,
) -> Response {
    let Query(q) = match q {
        Ok(q) => q,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    if time_window(q.start_ms, q.end_ms).is_err() {
        return bad_request("invalid time range");
    }
    let paging = match Paging::parse(&q.paging) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let order_id = match q.order_id.as_deref().map(str::parse::<i64>) {
        None => None,
        Some(Ok(id)) if id > 0 => Some(id),
        Some(_) => return bad_request("order_id must be a positive integer"),
    };
    let status_clause = match q.status.as_deref() {
        None => String::new(),
        Some(name) => match lightning_storage::api_json::parse_status_filter(name) {
            Some(codes) => {
                let list: Vec<String> = codes.iter().map(i16::to_string).collect();
                format!(" AND status IN ({})", list.join(", "))
            }
            None => return bad_request("status must be open, history or an order status name"),
        },
    };
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let filter = format!(
        "WHERE user_id = $1 AND ($2::text IS NULL OR symbol = $2)
           AND ($3::bigint IS NULL OR id = $3)
           AND ($4::text IS NULL OR client_order_id = $4)
           AND ($5::bigint IS NULL OR created_at >= to_timestamp($5/1000.0))
           AND ($6::bigint IS NULL OR created_at < to_timestamp($6/1000.0)){status_clause}"
    );
    let count_sql = capped_count_sql(&format!("SELECT 1 FROM orders_readable {filter}"));
    let page_sql = format!(
        "SELECT * FROM orders_readable {filter} ORDER BY created_at DESC, id DESC LIMIT $7 OFFSET $8"
    );

    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&count_sql)
            .bind(user_id)
            .bind(&q.symbol)
            .bind(order_id)
            .bind(&q.client_order_id)
            .bind(q.start_ms)
            .bind(q.end_ms)
            .fetch_one(&mut *tx)
            .await?;
        let rows = sqlx::query_as::<_, DbOrder>(&page_sql)
            .bind(user_id)
            .bind(&q.symbol)
            .bind(order_id)
            .bind(&q.client_order_id)
            .bind(q.start_ms)
            .bind(q.end_ms)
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
                .map(lightning_storage::api_json::order_json)
                .collect();
            (StatusCode::OK, Json(page_body(items, paging, counted))).into_response()
        }
        Err(e) => db_error(e),
    }
}

#[derive(Deserialize)]
pub(super) struct FillQuery {
    pub(super) side: Option<String>,
    pub(super) symbol: Option<String>,
    /// Only the fills of one order; another user's order gives an empty page.
    pub(super) order_id: Option<String>,
    pub(super) start_ms: Option<i64>,
    pub(super) end_ms: Option<i64>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// GET /api/fills and GET /api/trades — the caller's fills, one per side of
/// a trade (a self-trade lists both), newest first, each in the customer
/// shape of `fill_json`. `symbol=` and `order_id=` filter.
pub(super) async fn handle_fills(
    State(s): State<AppState>,
    headers: HeaderMap,
    q: Result<Query<FillQuery>, QueryRejection>,
) -> Response {
    let Query(q) = match q {
        Ok(q) => q,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    if time_window(q.start_ms, q.end_ms).is_err() {
        return bad_request("invalid time range");
    }
    let paging = match Paging::parse(&q.paging) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let order_id = match q.order_id.as_deref().map(str::parse::<i64>) {
        None => None,
        Some(Ok(id)) if id > 0 => Some(id),
        Some(_) => return bad_request("order_id must be a positive integer"),
    };
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let filter = FillFilter {
        start_ms: q.start_ms,
        end_ms: q.end_ms,
        side: match fill_side(q.side.as_deref()) {
            Ok(side) => side,
            Err(()) => return bad_request("side must be buy or sell"),
        },
        user_id,
        symbol: q.symbol,
        order_id,
        limit: paging.read_limit(),
        offset: paging.offset(),
    };

    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = count_user_fills(&mut *tx, &filter, COUNT_CAP + 1).await?;
        let rows = list_user_fills(&mut *tx, &filter).await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };
    match read.await {
        Ok((counted, rows)) => {
            let items = rows
                .iter()
                .map(|(fill, coid)| lightning_storage::api_json::fill_json(fill, coid.as_deref()))
                .collect();
            (StatusCode::OK, Json(page_body(items, paging, counted))).into_response()
        }
        Err(e) => db_error(e),
    }
}

fn time_window(start: Option<i64>, end: Option<i64>) -> Result<(), ()> {
    if start.zip(end).is_some_and(|(a,b)| a >= b)
        || [start,end].into_iter().flatten().any(|t| !(0..=253402300799999).contains(&t)) {
        return Err(());
    }
    Ok(())
}

fn fill_side(raw: Option<&str>) -> Result<Option<i16>, ()> {
    match raw {
        None => Ok(None),
        Some("buy") => Ok(Some(1)),
        Some("sell") => Ok(Some(2)),
        _ => Err(()),
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;
    #[test]
    fn validates_time_range_and_side() {
        assert!(time_window(Some(-1), None).is_err());
        assert!(time_window(Some(100), Some(99)).is_err());
        assert!(time_window(Some(100), Some(101)).is_ok());
        assert!(fill_side(Some("both")).is_err());
        assert_eq!(fill_side(Some("buy")).unwrap(), Some(1));
    }
}
