use super::*;
use lightning_limits::control::{self, Owner};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    reason: String,
    version: i64,
    body: Value,
}

pub(super) async fn read(State(s): State<AppState>) -> Result<Json<Value>> {
    control::snapshot(&s.db, Owner::Account)
        .await
        .map(Json)
        .map_err(|_| Failure::Busy)
}

pub(super) async fn write(
    State(s): State<AppState>,
    Extension(actor): Extension<Operator>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Change>,
) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let (op, replay) = Operation::begin(
        &mut tx,
        actor,
        &h,
        "admission",
        0,
        r.reason,
        json!([r.version, r.body]),
    )
    .await?;
    if let Some(old) = replay {
        return Ok(old);
    }
    let version = control::change(&mut tx, Owner::Account, r.version, r.body, &op.id)
        .await
        .map_err(|_| Failure::Busy)?
        .ok_or(Failure::Conflict)?;
    op.commit(tx, version, json!({"version":version})).await
}
