use super::*;

pub(super) const DEFAULT_PAGE_SIZE: i64 = 20;
pub(super) const MAX_PAGE_SIZE: i64 = 200;
/// Lists count at most this many rows and never return rows past it:
/// `total` stops here (`total_capped`), and reads stop at this row.
pub(super) const COUNT_CAP: i64 = 10_000;
pub(super) const SOURCE: &str = "postgres";
pub(super) const LAG_NOTE: &str =
    "written by pg-writer asynchronously; may trail the live OMS by seconds";
/// The trading account is margined only in the asset transfers move (USDT).
pub(super) const MARGIN_ASSET: &str = lightning_storage::pg::transfer_repository::TRANSFER_ASSET;

/// Paging parameters as sent. Strings, so a bad value gets a JSON 400
/// from [`Paging::parse`] instead of the extractor's plain-text one.
/// `limit` is an accepted alias of `page_size` (the first-step API used it).
#[derive(Deserialize, Default)]
pub(super) struct PageParams {
    pub(super) page: Option<String>,
    pub(super) page_size: Option<String>,
    pub(super) limit: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Paging {
    pub(super) page: i64,
    pub(super) page_size: i64,
}

impl Paging {
    /// Validated paging: `page` >= 1 (default 1), `page_size` in
    /// 1..=200 (default 20). Out-of-range values are refused, not clamped.
    pub(super) fn parse(p: &PageParams) -> Result<Self, Response> {
        let size = match (&p.page_size, &p.limit) {
            (Some(_), Some(_)) => {
                return Err(bad_request("give page_size or its alias limit, not both"));
            }
            (Some(v), None) | (None, Some(v)) => v,
            (None, None) => return Self::with(p, DEFAULT_PAGE_SIZE),
        };
        match size.parse::<i64>() {
            Ok(n) if (1..=MAX_PAGE_SIZE).contains(&n) => Self::with(p, n),
            _ => Err(bad_request(format!(
                "page_size must be an integer from 1 to {MAX_PAGE_SIZE}"
            ))),
        }
    }

    fn with(p: &PageParams, page_size: i64) -> Result<Self, Response> {
        let page = match &p.page {
            None => 1,
            Some(v) => match v.parse::<i64>() {
                Ok(n) if n >= 1 => n,
                _ => return Err(bad_request("page must be an integer of at least 1")),
            },
        };
        let paging = Self { page, page_size };
        if (page - 1).checked_mul(page_size).is_none() {
            return Err(bad_request("page is too large"));
        }
        Ok(paging)
    }

    pub(super) fn offset(self) -> i64 {
        (self.page - 1) * self.page_size
    }

    /// Rows to read for this page: never past row `COUNT_CAP`, so a page
    /// is empty when `(page - 1) * page_size >= COUNT_CAP` and a deep
    /// offset is never scanned.
    pub(super) fn read_limit(self) -> i64 {
        self.page_size.min(COUNT_CAP - self.offset()).max(0)
    }
}

/// `SELECT COUNT(*)` over `inner` (a query whose rows are counted), reading
/// at most `COUNT_CAP + 1` of them.
pub(super) fn capped_count_sql(inner: &str) -> String {
    format!(
        "SELECT COUNT(*) FROM ({inner} LIMIT {}) capped",
        COUNT_CAP + 1
    )
}

/// A read-only REPEATABLE READ transaction, so a list's count and its page
/// see the same snapshot. Dropped without commit (nothing to commit).
pub(super) async fn snapshot(
    db: &PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(super) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

pub(super) fn bad_request(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, message)
}

/// A database failure: the detail is logged, the customer sees a generic
/// message. 503 for a statement cut off by `statement_timeout` (SQLSTATE
/// 57014), no free pool connection within the acquire timeout, or an
/// unreachable / reset database; 500 for anything else.
pub(super) fn db_error(e: sqlx::Error) -> Response {
    let timed_out = e
        .as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("57014"));
    if timed_out {
        tracing::warn!("query timed out: {e}");
        error(StatusCode::SERVICE_UNAVAILABLE, "query timed out")
    } else if matches!(e, sqlx::Error::PoolTimedOut | sqlx::Error::Io(_)) {
        tracing::warn!("database unavailable: {e}");
        error(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
    } else {
        tracing::error!("database error: {e}");
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

/// List envelope: one page of rows plus the total under the same filters.
/// `counted` is the capped count (at most `COUNT_CAP + 1`); `total` is
/// at most `COUNT_CAP`, with `total_capped` saying whether there are more.
pub(super) fn page_body(items: Vec<Value>, paging: Paging, counted: i64) -> Value {
    let total = counted.min(COUNT_CAP);
    let total_pages = (total + paging.page_size - 1) / paging.page_size;
    json!({
        "items": items,
        "page": paging.page,
        "page_size": paging.page_size,
        "total": total,
        "total_capped": counted > COUNT_CAP,
        "total_pages": total_pages,
        "as_of": chrono::Utc::now(),
        "source": SOURCE,
        "lag_note": LAG_NOTE,
    })
}

/// Detail body: the object's own fields plus the same freshness fields.
pub(super) fn detail_body(mut item: Value) -> Value {
    if let Some(map) = item.as_object_mut() {
        map.insert("as_of".into(), json!(chrono::Utc::now()));
        map.insert("source".into(), json!(SOURCE));
        map.insert("lag_note".into(), json!(LAG_NOTE));
    }
    item
}
