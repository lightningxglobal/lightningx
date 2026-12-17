use super::*;
use axum::http::HeaderMap;
use sqlx::{Postgres, Transaction};

#[derive(Clone, Default)]
pub(super) struct Operation(Option<(String, i64, Value)>);

pub(super) fn identity(h: &HeaderMap) -> Result<Option<(String, i64)>> {
    let invalid = || Error::Invalid("invalid operation identity or catalog version".into());
    let (id, version) = match (h.get("x-operation-id"), h.get("x-catalog-version")) {
        (None, None) => return Ok(None),
        (Some(a), Some(b)) => (
            a.to_str().map_err(|_| invalid())?,
            b.to_str().map_err(|_| invalid())?,
        ),
        _ => return Err(invalid()),
    };
    if !(32..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let v = version.parse::<i64>().map_err(|_| invalid())?;
    if v < 0 {
        return Err(invalid());
    }
    Ok(Some((id.to_owned(), v)))
}

pub(super) async fn attach(req: Request, next: Next) -> Result<Response> {
    let op = identity(req.headers())?;
    let (mut parts, body) = req.into_parts();
    let (op, body) = if let Some((id, version)) = op {
        let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| Error::Invalid("invalid request body".into()))?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::Invalid("expected JSON".into()))?;
        let key = json!([parts.method.as_str(), parts.uri.path(), version, value]);
        (
            Operation(Some((id, version, key))),
            axum::body::Body::from(bytes),
        )
    } else {
        (Operation::default(), body)
    };
    parts.extensions.insert(op);
    Ok(next.run(Request::from_parts(parts, body)).await)
}

impl Operation {
    pub(super) async fn replay(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<Option<Json<Value>>> {
        let Some((id, expected, key)) = &self.0 else {
            return Ok(None);
        };
        let version =
            sqlx::query_scalar::<_, i64>("SELECT version FROM instrument_catalog_head FOR UPDATE")
                .fetch_one(&mut **tx)
                .await?;
        if let Some((same,result))=sqlx::query_as::<_,(bool,Value)>("SELECT request_hash=sha256(convert_to($2,'UTF8')),result FROM catalog_operation_receipts WHERE operation_id=$1")
            .bind(id).bind(key.to_string()).fetch_optional(&mut **tx).await? {
            if !same{return Err(Error::Conflict("operation parameters changed"))}
            return Ok(Some(Json(result)))
        }
        if version != *expected {
            return Err(Error::Conflict("catalog version changed"));
        }
        Ok(None)
    }

    pub(super) async fn commit(
        self,
        mut tx: Transaction<'_, Postgres>,
        result: Value,
    ) -> Result<Json<Value>> {
        if let Some((id, _, key)) = self.0 {
            sqlx::query("INSERT INTO catalog_operation_receipts(operation_id,request_hash,result) VALUES ($1,sha256(convert_to($2,'UTF8')),$3)")
                .bind(id).bind(key.to_string()).bind(&result).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(Json(result))
    }
}

pub(super) async fn read(State(db): State<PgPool>, Path(id): Path<String>) -> Result<Json<Value>> {
    sqlx::query_scalar::<_, Value>(
        "SELECT result FROM catalog_operation_receipts WHERE operation_id=$1",
    )
    .bind(id)
    .fetch_optional(&db)
    .await?
    .map(Json)
    .ok_or(Error::Missing)
}
