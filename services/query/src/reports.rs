use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_require_a_known_report_and_private_history_requires_an_account() {
        for name in ["orders", "fills", "pnl"] {
            assert!(statement(name, None).is_none());
            assert!(statement(name, Some(123)).is_some());
        }
        assert!(statement("adl", None).is_some());
        assert!(statement("users", Some(1)).is_none());
    }
}

use axum::extract::Path;
use chrono::{DateTime, Utc};

#[derive(Clone)]
struct Reports {
    pool: PgPool,
    credential: Arc<str>,
}

pub async fn start(pool: &PgPool) -> anyhow::Result<()> {
    let Ok(addr) = std::env::var("QUERY_ADMIN_ADDR") else {
        return Ok(());
    };
    let token = std::env::var("QUERY_ADMIN_TOKEN")?;
    anyhow::ensure!(
        token.len() >= 32 && !token.contains(char::is_whitespace),
        "invalid report credential"
    );
    let socket = tokio::net::TcpListener::bind(lightning_catalog::internal_addr(&addr)?).await?;
    let reports = Reports {
        pool: pool.clone(),
        credential: format!("Bearer {token}").into(),
    };
    tokio::spawn(axum::serve(socket, routes(reports)).into_future());
    Ok(())
}

fn routes(reports: Reports) -> Router {
    Router::new()
        .route("/internal/v1/reports/:report", get(read))
        .with_state(reports)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    account: Option<i64>,
    symbol: Option<String>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
}

fn statement(name: &str, account: Option<i64>) -> Option<&'static str> {
    match name {
        "adl"=>Some("SELECT created_at,symbol,ioc_order_id::text,bankrupt_user_id::text,bankrupt_owner,bankrupt_mode,
          counterparty_user_id::text,counterparty_owner,counterparty_mode,qty_lots::text,settlement_price_ticks::text,
          status,bankrupt_applied_at,counterparty_applied_at,ledger_receipt IS NOT NULL AS ledger_recorded,
          CASE WHEN status='aborted' THEN 'aborted'
            WHEN status='completed' AND bankrupt_applied_at IS NOT NULL AND counterparty_applied_at IS NOT NULL THEN 'both_applied'
            ELSE 'pending' END AS settlement
          FROM adl_cases_readable WHERE created_at >= $1 AND created_at < $2
          AND ($3::bigint IS NULL OR bankrupt_user_id=$3 OR counterparty_user_id=$3)
          AND ($4::text IS NULL OR symbol=$4) ORDER BY created_at DESC, ioc_order_id DESC"),
        "insurance"=>Some("SELECT i.created_at,symbol,order_id::text,user_id::text,state,reserved_atoms::text,actual_atoms::text
          FROM insurance_iocs i JOIN symbols USING(instrument_id)
          WHERE i.created_at >= $1 AND i.created_at < $2 AND ($3::bigint IS NULL OR user_id=$3)
          AND ($4::text IS NULL OR symbol=$4) ORDER BY i.created_at DESC,order_id DESC"),
        _ if account.is_none()=>None,
        "orders"=>Some("SELECT created_at,symbol,id::text AS order_id,status,side,price_atoms::text,quantity_atoms::text,filled_atoms::text
          FROM orders_readable WHERE created_at >= $1 AND created_at < $2 AND user_id=$3
          AND ($4::text IS NULL OR symbol=$4) ORDER BY created_at DESC,id DESC"),
        "fills"=>Some("SELECT created_at,symbol,trade_id::text,order_id::text,side,margin_mode,price_atoms::text,quantity_atoms::text,fee_atoms::text,realized_pnl_atoms::text
          FROM fills_readable WHERE created_at >= $1 AND created_at < $2 AND user_id=$3
          AND ($4::text IS NULL OR symbol=$4) ORDER BY created_at DESC,trade_id DESC,order_id DESC"),
        "pnl"=>Some("SELECT (created_at AT TIME ZONE 'UTC')::date AS day_utc,symbol,margin_mode,
          sum(realized_pnl_atoms)::text AS realized_pnl_atoms,sum(fee_atoms)::text AS fee_atoms
          FROM fills_readable WHERE created_at >= $1 AND created_at < $2 AND user_id=$3
          AND ($4::text IS NULL OR symbol=$4) GROUP BY 1,2,3 ORDER BY 1 DESC,2,3"),
        _=>None,
    }
}

async fn read(
    State(s): State<Reports>,
    headers: HeaderMap,
    Path(report): Path<String>,
    Query(f): Query<Filter>,
) -> Result<Json<Value>, StatusCode> {
    let given = headers
        .get("authorization")
        .ok_or(StatusCode::UNAUTHORIZED)?
        .as_bytes();
    if given.len() != s.credential.len()
        || given
            .iter()
            .zip(s.credential.bytes())
            .fold(0u8, |v, (a, b)| v | (a ^ b))
            != 0
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if f.from >= f.to || f.account.is_some_and(|id| id <= 0) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let sql = statement(&report, f.account).ok_or(StatusCode::BAD_REQUEST)?;
    let mut items: Vec<Value> = sqlx::query_scalar(&format!(
        "SELECT to_jsonb(item) FROM ({sql} LIMIT 201) AS item"
    ))
    .bind(f.from)
    .bind(f.to)
    .bind(f.account)
    .bind(f.symbol)
    .fetch_all(&s.pool)
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let truncated = items.len() > 200;
    items.truncate(200);
    Ok(Json(
        json!({"source":"query-service","queried_at":Utc::now(),"watermark":null,"items":items,"truncated":truncated}),
    ))
}

#[tokio::test]
#[ignore = "requires a disposable REPORT_TEST_DATABASE_URL"]
async fn private_reports_keep_one_leg_pending() {
    use tower_service::Service;
    let url = std::env::var("REPORT_TEST_DATABASE_URL").unwrap();
    let pg = PgPool::connect(&url).await.unwrap();
    lightning_infra::db::run_migrations(&pg).await.unwrap();
    let id: i32 = sqlx::query_scalar("SELECT instrument_id FROM symbols WHERE symbol='BTC_USDT'")
        .fetch_one(&pg)
        .await
        .unwrap();
    sqlx::query("INSERT INTO adl_cases(instrument_id,ioc_order_id,bankrupt_user_id,bankrupt_owner,bankrupt_epoch,bankrupt_side,bankrupt_version,
         counterparty_user_id,counterparty_owner,counterparty_epoch,counterparty_version,decision_epoch,qty_lots,status,
         settlement_price_ticks,settlement_plan,bankrupt_prepared_until,counterparty_prepared_until,bankrupt_commit_safe,
         counterparty_commit_safe,committed_at,bankrupt_applied_at,bankrupt_mode,counterparty_mode)
         VALUES($1,9007199254740995,1101,1,1,0,0,1102,0,1,0,1,3,'committed',12,
         '{\"bankrupt\":{},\"counterparty\":{},\"price_ticks\":12}',now(),now(),true,true,now(),now(),1,2)")
         .bind(id).execute(&pg).await.unwrap();
    sqlx::query("INSERT INTO insurance_iocs(order_id,user_id,instrument_id,reserved_atoms,actual_atoms,state,created_at) VALUES
    (9007199254740995,1102,$1,125,99,'settled',now()),(9007199254740996,1102,$1,25,20,'settled','2019-01-01')")
    .bind(id).execute(&pg).await.unwrap();
    let mut app = routes(Reports {
        pool: connect(&url, 2000, 1000).await.unwrap(),
        credential: "Bearer test".into(),
    });
    let mut get = async |path: &str, token: &str, account: i64| {
        app.call(axum::http::Request::builder()
            .uri(format!("/internal/v1/reports/{path}?account={account}&from=2020-01-01T00:00:00Z&to=2099-01-01T00:00:00Z&symbol=BTC_USDT"))
            .header("authorization",token).body(axum::body::Body::empty()).unwrap()).await.unwrap()
    };
    assert_eq!(
        get("adl", "Bearer wrong", 1102).await.status(),
        StatusCode::UNAUTHORIZED
    );
    for path in ["orders", "fills", "insurance", "pnl"] {
        assert_eq!(
            get(path, "Bearer test", 1102).await.status(),
            StatusCode::OK,
            "{path}"
        );
    }
    let parse = async |r: Response| {
        serde_json::from_slice::<Value>(
            &axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(
        parse(get("adl", "Bearer test", 1103).await).await["items"],
        json!([])
    );
    let records = parse(get("insurance", "Bearer test", 1102).await).await;
    assert_eq!(records["items"].as_array().unwrap().len(), 1);
    assert_eq!(records["items"][0]["reserved_atoms"], "125");
    assert_eq!(records["items"][0]["actual_atoms"], "99");
    sqlx::query("DELETE FROM insurance_iocs WHERE order_id IN (9007199254740995,9007199254740996)")
        .execute(&pg)
        .await
        .unwrap();
    let row = &parse(get("adl", "Bearer test", 1102).await).await["items"][0];
    assert_eq!(row["settlement"], "pending");
    assert_eq!(row["ioc_order_id"], "9007199254740995");
    sqlx::query("UPDATE adl_cases SET counterparty_applied_at=now(),status='completed' WHERE bankrupt_user_id=1101 AND instrument_id=$1").bind(id).execute(&pg).await.unwrap();
    assert_eq!(
        parse(get("adl", "Bearer test", 1101).await).await["items"][0]["settlement"],
        "both_applied"
    );
    sqlx::query("DELETE FROM adl_cases WHERE bankrupt_user_id=1101 AND instrument_id=$1")
        .bind(id)
        .execute(&pg)
        .await
        .unwrap();
}
