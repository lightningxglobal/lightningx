use super::*;
use axum::extract::Query;
use data_encoding::BASE64;
use ipnet::Ipv4Net;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    public_key: String,
    scope: Vec<String>,
    #[serde(default)]
    ip_allowlist: Vec<String>,
    #[serde(default)]
    label: String,
    password: String,
    #[serde(default)]
    totp: String,
}

pub fn valid_label(label: &str) -> bool {
    static INVALID: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{Cc}\p{Cf}\x{FFFD}]").unwrap());
    label.chars().count() <= 64 && !INVALID.is_match(label)
}
fn valid_ips(ips: &[String]) -> bool {
    ips.len() <= 20
        && ips.iter().enumerate().all(|(i, s)| {
            !ips[..i].contains(s)
                && s.parse::<Ipv4Net>()
                    .is_ok_and(|n| n.trunc().to_string() == *s)
        })
}

async fn entries(tx: &mut Tx, uid: i64, key: Option<&str>) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('key_id',key_id,'account_id',trading_id::text,'label',label,'scope',scope,'ip_allowlist',ip_allowlist,
 'created_at',created_at,'expires_at',expires_at,'revoked',revoked_at IS NOT NULL OR expires_at<=now(),
 'public_key_fingerprint',left(encode(sha256(public_key),'hex'),32))
 FROM account_public_keys WHERE user_id=$1 AND ($2::text IS NULL OR key_id=$2) ORDER BY created_at DESC")
 .bind(uid).bind(key).fetch_all(&mut **tx).await?)
}
pub async fn list(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let keys = entries(&mut tx, a.uid, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"keys":keys})))
}

pub async fn create(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Create>,
) -> Result<Json<Value>> {
    let pk = BASE64
        .decode(r.public_key.as_bytes())
        .map_err(|_| Failure::Input)?;
    if pk.len() != 32
        || pk.iter().all(|&x| x == 0)
        || !valid_label(&r.label)
        || r.scope.is_empty()
        || !r.scope.iter().enumerate().all(|(i, v)| {
            matches!(v.as_str(), "read" | "trade" | "transfer") && !r.scope[..i].contains(v)
        })
        || !valid_ips(&r.ip_allowlist)
    {
        return Err(Failure::Input);
    }
    let op = settings::operation(&h)?;
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let fp = user_service::operation_fingerprint(
        json!([a.trading,r.public_key, r.scope, r.ip_allowlist, r.label])
            .to_string()
            .as_bytes(),
    );
    if sessions::read_only(&mut tx, a.uid).await? {
        return Err(Failure::Unauthorized);
    }
    let kind = "key_created";
    let id = if let Some(id) = settings::previous(&mut tx, a.uid, kind, op, &fp).await? {
        id
    } else {
        tx = sessions::prove(tx, a.uid, r.password).await?;
        if r.scope.iter().any(|v| v == "transfer") {
            tx = totp::check(tx, a.uid, &r.totp, totp::Proof::OrRecovery).await?
        }
        let id = data_encoding::HEXLOWER.encode(&uuid::Uuid::new_v4().as_bytes()[..12]);
        sqlx::query("INSERT INTO account_public_keys(key_id,user_id,public_key,scope,ip_allowlist,label,trading_id) VALUES ($1,$2,$3,$4,$5,$6,$7)")
 .bind(&id).bind(a.uid).bind(pk).bind(r.scope).bind(r.ip_allowlist).bind(r.label).bind(a.trading).execute(&mut *tx).await?;
        settings::record(&mut tx, a.uid, kind, op, &fp, &id).await?;
        id
    };
    let result = entries(&mut tx, a.uid, Some(&id))
        .await?
        .pop()
        .ok_or(Failure::Internal)?;
    tx.commit().await?;
    Ok(Json(result))
}
pub async fn disable(tx: &mut Tx, uid: i64, id: Option<&str>) -> Result<()> {
    sqlx::query("WITH revoked AS (UPDATE account_public_keys SET revoked_at=now() WHERE user_id=$1 AND revoked_at IS NULL AND ($2::text IS NULL OR key_id=$2) RETURNING key_id)
 INSERT INTO account_revoked_keys(fingerprint) SELECT encode(sha256(convert_to(key_id,'UTF8')),'hex') FROM revoked ON CONFLICT DO NOTHING")
 .bind(uid).bind(id).execute(&mut **tx).await?;
    Ok(())
}
#[derive(Deserialize)]
pub struct Id {
    key_id: String,
}
#[derive(Deserialize)]
pub struct Code {
    #[serde(default)]
    totp: String,
}
pub async fn revoke(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(id): Query<Id>,
    body: Option<Json<Code>>,
) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let(transfer,active):(bool,bool)=sqlx::query_as("SELECT 'transfer'=ANY(scope),revoked_at IS NULL FROM account_public_keys WHERE user_id=$1 AND key_id=$2")
 .bind(a.uid).bind(&id.key_id).fetch_optional(&mut *tx).await?.ok_or(Failure::NotFound)?;
    if active {
        if transfer {
            tx = totp::check(
                tx,
                a.uid,
                &body.map(|v| v.0.totp).unwrap_or_default(),
                totp::Proof::OrRecovery,
            )
            .await?
        }
        disable(&mut tx, a.uid, Some(&id.key_id)).await?;
        audit(&mut tx, a.uid, "key_revoked").await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"revoked":true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_use_characters() {
        assert!(valid_label(&"测".repeat(64)));
        for s in ["\u{202e}", "\u{fffd}", "\n", &"测".repeat(65)] {
            assert!(!valid_label(s))
        }
    }
    #[test]
    fn only_unique_canonical_ipv4_networks() {
        assert!(valid_ips(&["10.0.0.0/8".into()]));
        for v in ["10.1.0.0/8", "::/0", "10.0.0.0/8", "0.0.0.0/00"] {
            assert!(!valid_ips(&["10.0.0.0/8".into(), v.into()]))
        }
    }
}
