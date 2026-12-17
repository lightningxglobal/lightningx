use super::*;
use axum::extract::Path;
use security::Sensitive;
use serde_json::Value;

pub fn operation(h: &HeaderMap) -> Result<&str> {
    h.get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.trim().is_empty() && v.len() <= 128)
        .ok_or(Failure::Input)
}
pub async fn previous(
    tx: &mut Tx,
    uid: i64,
    kind: &str,
    id: &str,
    fp: &[u8],
) -> Result<Option<String>> {
    let saved:Option<(Vec<u8>,String)>=sqlx::query_as("SELECT fingerprint,result_id FROM account_operations WHERE owner_id=$1 AND kind=$2 AND operation_id=$3")
        .bind(uid).bind(kind).bind(id).fetch_optional(&mut **tx).await?;
    match saved {
        None => Ok(None),
        Some((old, result)) if old == fp => Ok(Some(result)),
        _ => Err(Failure::Conflict),
    }
}
pub async fn record(
    tx: &mut Tx,
    uid: i64,
    kind: &str,
    id: &str,
    fp: &[u8],
    result: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO account_operations VALUES($1,$2,$3,$4,$5)")
        .bind(uid)
        .bind(kind)
        .bind(id)
        .bind(fp)
        .bind(result)
        .execute(&mut **tx)
        .await?;
    audit(tx, uid, kind).await
}
pub async fn phrase(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let value: String = sqlx::query_scalar("SELECT anti_phishing FROM users WHERE id=$1")
        .bind(a.uid)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"phrase":value})))
}
#[derive(Deserialize)]
pub struct Phrase {
    phrase: String,
    #[serde(flatten)]
    proof: Sensitive,
}
pub async fn set_phrase(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Phrase>,
) -> Result<Json<Value>> {
    let value = req.phrase.trim();
    if value.len() > 32 || value.chars().any(char::is_control) {
        return Err(Failure::Input);
    }
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let kind = "anti_phishing_changed";
    let id = operation(&h)?;
    let fp = user_service::operation_fingerprint(value.as_bytes());
    if previous(&mut tx, a.uid, kind, id, &fp).await?.is_none() {
        tx = security::prove(tx, a.uid, req.proof, Action::Phrase).await?;
        sqlx::query("UPDATE users SET anti_phishing=$1 WHERE id=$2")
            .bind(value)
            .bind(a.uid)
            .execute(&mut *tx)
            .await?;
        record(&mut tx, a.uid, kind, id, &fp, "").await?;
        tx.commit().await?;
    }
    Ok(Json(json!({"phrase":value})))
}
#[derive(Deserialize)]
pub struct Address {
    network: String,
    address: String,
    #[serde(default)]
    label: String,
    #[serde(flatten)]
    proof: Sensitive,
}
fn destination(network: &str, address: &str, label: &str) -> Result<(String, String, String)> {
    let (n, a, l) = (
        network.trim().to_ascii_uppercase(),
        address.trim(),
        label.trim(),
    );
    if n.is_empty()
        || n.len() > 32
        || !n
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        || a.is_empty()
        || a.len() > 128
        || !a.bytes().all(|b| b.is_ascii_graphic())
        || l.len() > 64
        || l.chars().any(char::is_control)
    {
        return Err(Failure::Input);
    }
    Ok((n, a.into(), l.into()))
}
pub async fn addresses(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id::text,'network',network,'address',address,
        'label',label,'created_at',created_at,'available_at',available_at,'removed_at',removed_at) FROM withdrawal_addresses
        WHERE user_id=$1 ORDER BY id DESC LIMIT 200").bind(a.uid).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"addresses":rows})))
}
pub async fn add(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Address>,
) -> Result<Json<Value>> {
    let dest = destination(&req.network, &req.address, &req.label)?;
    let fp = user_service::operation_fingerprint(&serde_json::to_vec(&dest).unwrap());
    let id = operation(&h)?;
    let kind = "withdrawal_address_added";
    let (a, mut tx) = authorize(&s.db, &h).await?;
    if let Some(result) = previous(&mut tx, a.uid, kind, id, &fp).await? {
        return Ok(Json(json!({"id":result})));
    }
    tx = security::prove(tx, a.uid, req.proof, Action::Address).await?;
    let result:String=sqlx::query_scalar("INSERT INTO withdrawal_addresses(user_id,network,address,label)
        SELECT $1,$2,$3,$4 WHERE (SELECT count(*)<200 AND count(*) FILTER (WHERE removed_at IS NULL)<50
            FROM withdrawal_addresses WHERE user_id=$1) RETURNING id::text")
        .bind(a.uid).bind(dest.0).bind(dest.1).bind(dest.2).fetch_optional(&mut *tx).await?.ok_or(Failure::Limited)?;
    record(&mut tx, a.uid, kind, id, &fp, &result).await?;
    tx.commit().await?;
    Ok(Json(json!({"id":result})))
}
pub async fn remove(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(address): Path<i64>,
) -> Result<Json<Value>> {
    let id = operation(&h)?;
    let kind = "withdrawal_address_removed";
    let fp = user_service::operation_fingerprint(&address.to_be_bytes());
    let (a, mut tx) = authorize(&s.db, &h).await?;
    if previous(&mut tx, a.uid, kind, id, &fp).await?.is_none() {
        let n=sqlx::query("UPDATE withdrawal_addresses SET removed_at=now() WHERE user_id=$1 AND id=$2 AND removed_at IS NULL")
            .bind(a.uid).bind(address).execute(&mut *tx).await?.rows_affected();
        if n == 0 {
            return Err(Failure::NotFound);
        }
        record(&mut tx, a.uid, kind, id, &fp, "").await?;
        tx.commit().await?;
    }
    Ok(Json(json!({"removed":true})))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_only_network_case() {
        assert_eq!(
            destination(" erc20 ", " AbC ", " cold ").unwrap(),
            ("ERC20".into(), "AbC".into(), "cold".into())
        );
        assert!(destination("eth", "x y", "").is_err());
        assert!(destination("eth", "x", "a\nb").is_err());
    }
}
