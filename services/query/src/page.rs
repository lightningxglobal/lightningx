use super::*;

pub(super) const DEFAULT_PAGE_SIZE: i64 = 20;
pub(super) const MAX_PAGE_SIZE: i64 = 200;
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
            (Some(_), Some(_)) => return Err(bad_request("give page_size or its alias limit, not both")),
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
}

pub(super) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

pub(super) fn bad_request(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, message)
}

pub(super) fn db_error(e: impl std::fmt::Display) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// List envelope: one page of rows plus the total under the same filters.
pub(super) fn page_body(items: Vec<Value>, paging: Paging, total: i64) -> Value {
    let total_pages = (total + paging.page_size - 1) / paging.page_size;
    json!({
        "items": items,
        "page": paging.page,
        "page_size": paging.page_size,
        "total": total,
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
