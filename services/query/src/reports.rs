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
        for name in ["volume", "fill-gaps", "wallet", "fund-policy"] {
            assert!(statement(name, None).is_some());
            assert!(statement(name, Some(123)).is_none());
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
        "volume" if account.is_none()=>Some("SELECT (created_at AT TIME ZONE 'UTC')::date AS day_utc,symbol,
          count(DISTINCT trade_id)::text AS trades,count(*)::text AS fill_rows,sum(fee_atoms)::text AS fee_atoms
          FROM fills_readable WHERE created_at >= $1 AND created_at < $2 AND $3::bigint IS NULL
          AND ($4::text IS NULL OR symbol=$4) GROUP BY 1,2 ORDER BY 1 DESC,2"),
        "fill-gaps" if account.is_none()=>Some("SELECT symbol,trade_id::text,
          string_agg(order_id::text,',' ORDER BY order_id) AS order_ids,
          count(*)::text AS fill_rows,sum(CASE WHEN side=1 THEN quantity_atoms ELSE -quantity_atoms END)::text AS net_atoms,
          min(price_atoms)::text AS min_price_atoms,max(price_atoms)::text AS max_price_atoms
          FROM fills_readable WHERE created_at >= $1 AND created_at < $2 AND $3::bigint IS NULL
          AND ($4::text IS NULL OR symbol=$4) GROUP BY symbol,trade_id
          HAVING count(*)<>2 OR count(*) FILTER(WHERE side=1)<>1 OR count(*) FILTER(WHERE side=2)<>1
          OR min(quantity_atoms)<>max(quantity_atoms) OR min(price_atoms)<>max(price_atoms)
          ORDER BY max(created_at) DESC,symbol,trade_id"),
        "wallet" if account.is_none()=>Some("WITH settled AS (
          SELECT t.*,coalesce(u.owner_id,u.id) AS wallet FROM transfers t LEFT JOIN users u ON t.user_id=u.id
          WHERE t.status=2 AND t.finished_at >= $1 AND t.finished_at < $2 AND $3::bigint IS NULL AND $4::text IS NULL)
          SELECT t.id::text AS transfer_id,t.user_id::text AS account,t.wallet::text,t.asset,t.direction,t.amount_atoms::text,t.finished_at,
          string_agg(a.id::text,',' ORDER BY a.id) AS audit_ids,
          CASE WHEN t.wallet IS NULL OR t.direction NOT IN (1,2) THEN 'unknown'
            WHEN count(a.id)=0 THEN 'missing'
            WHEN bool_or(a.kind='transfer_refund') THEN 'unexpected_refund'
            WHEN count(a.id)>1 THEN 'duplicate'
            WHEN bool_or(a.user_id<>t.wallet OR a.asset<>t.asset OR a.kind<>CASE t.direction WHEN 1 THEN 'transfer_out_w' ELSE 'transfer_in_w' END) THEN 'wrong_leg'
            WHEN bool_or(a.amount_atoms<>t.amount_atoms) THEN 'amount_mismatch' ELSE 'matched' END AS result
          FROM settled t LEFT JOIN fund_audit a ON a.ref_id=t.id AND a.kind IN ('transfer_in_w','transfer_out_w','transfer_refund')
          GROUP BY t.id,t.user_id,t.wallet,t.asset,t.direction,t.amount_atoms,t.finished_at ORDER BY t.finished_at DESC,t.id DESC"),
        "fund-policy" if account.is_none()=>Some("SELECT f.balance_atoms::text,f.updated_at,p.paused_peak::text,
          p.policy->>'reserve_floor_atoms' AS reserve_floor_atoms,p.policy->>'max_drawdown_bps' AS max_drawdown_bps,
          p.policy->>'drawdown_window_secs' AS drawdown_window_secs,p.policy->>'recovery_buffer_bps' AS recovery_buffer_bps,
          (SELECT coalesce(sum(reserved_atoms),0)::text FROM insurance_iocs WHERE state='held') AS held_atoms
          FROM insurance_fund f LEFT JOIN insurance_policy p ON p.id=f.id
          WHERE f.id=1 AND $1::timestamptz < $2::timestamptz AND $3::bigint IS NULL AND $4::text IS NULL"),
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
    sqlx::query("INSERT INTO fills_recent(trade_id,liquidity,order_id,user_id,side,price_atoms,quantity_atoms,fee_atoms,realized_pnl_atoms,created_at,instrument_id)
        VALUES (777,1,100,501,1,100,5,1,0,now(),$1),(777,2,101,502,2,100,5,2,0,now(),$1),
               (778,1,102,501,1,100,5,3,0,now(),$1)").bind(id).execute(&pg).await.unwrap();
    sqlx::raw_sql("INSERT INTO users(id,email,password_hash) VALUES (501,'audit@example.test','x');
        INSERT INTO transfers(id,user_id,asset,direction,amount_atoms,status,client_transfer_id,finished_at)
        SELECT i,501,'USDT',1,100,2,i::text,now() FROM generate_series(1,6) i;
        INSERT INTO fund_audit(user_id,asset,kind,amount_atoms,ref_id,created_at)
        VALUES (501,'USDT','transfer_out_w',100,1,'2019-01-01'),(501,'USDT','transfer_in_w',100,2,now()),
        (501,'USDT','transfer_out_w',99,3,now()),(501,'USDT','transfer_refund',100,4,now()),
        (501,'USDT','transfer_out_w',100,5,now()),(501,'USDT','transfer_out_w',100,5,now());")
        .execute(&pg).await.unwrap();
    for report in ["volume", "fill-gaps", "wallet", "fund-policy"] {
        let response=app.call(axum::http::Request::builder()
            .uri(format!("/internal/v1/reports/{report}?from=2020-01-01T00:00:00Z&to=2099-01-01T00:00:00Z"))
            .header("authorization","Bearer test").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{report}");
        let value: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let items = value["items"].as_array().unwrap();
        match report {
            "volume" => {
                assert_eq!(items[0]["trades"], "2");
                assert_eq!(items[0]["fee_atoms"], "6");
            }
            "fill-gaps" => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0]["trade_id"], "778");
            }
            "wallet" => assert_eq!(
                items
                    .iter()
                    .map(|r| r["result"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                [
                    "missing",
                    "duplicate",
                    "unexpected_refund",
                    "amount_mismatch",
                    "wrong_leg",
                    "matched"
                ]
            ),
            _ => assert!(items[0]["balance_atoms"].is_string()),
        }
    }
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
