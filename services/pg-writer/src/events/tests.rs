use super::*;
use lightning_transport::wire::persist_event::MatchingEventPayload;

fn event(seq: u64) -> PersistFrame {
    let mut frame = PersistFrame::matching_event(MatchingEventPayload {
        sequence: seq,
        response_stream_id: 7,
        event_kind: 1,
        order_id: 42,
        client_order_id: 0,
        participant_id: 1,
        counterparty_order_id: 0,
        instrument_id: 1,
        price_ticks: 1,
        quantity_lots: 1,
        remaining_lots: 1,
        ts_ns: 1,
    });
    frame.seq = seq;
    frame.publisher_id = 2;
    frame
}

#[test]
fn disabled_then_enabled_and_saturated() {
    let (tx, mut rx) = mpsc::channel(1);
    let output = Output {
        tx,
        stats: Arc::default(),
    };
    output.route(&event(1));
    assert!(rx.try_recv().is_err());
    output.stats.enabled.store(true, Relaxed);
    output.route(&event(2));
    output.route(&event(3));
    assert_eq!(output.stats.dropped.load(Relaxed), 1);
    assert_eq!(rx.try_recv().unwrap().as_bytes(), event(2).as_bytes());
    output.stats.enabled.store(false, Relaxed);
    output.route(&event(4));
    assert_eq!(output.stats.skipped.load(Relaxed), 2);
}

#[test]
fn reject_public_admin_and_zero_queue() {
    let mut config: Config =
        serde_json::from_str(include_str!("../../events.example.json")).unwrap();
    config.validate().unwrap();
    config.listen = Some("0.0.0.0:9000".parse().unwrap());
    assert!(config.validate().is_err());
    config.listen = None;
    config.queue_capacity = 0;
    assert!(config.validate().is_err());
}

#[tokio::test]
#[ignore = "requires a fresh disposable PostgreSQL database and a two-partition Redpanda topic"]
async fn external_events_smoke() -> Result<()> {
    use lightning_storage::pg::pg_store::PgWriteLanes;
    let config: Config =
        serde_json::from_slice(&std::fs::read(std::env::var("PG_WRITER_EVENTS_CONFIG")?)?)?;
    let url = format!("http://{}/mgmt/v1/matching-events", config.listen.unwrap());
    let token = std::env::var("PG_WRITER_EVENTS_TOKEN")?;
    let http = reqwest::Client::new();
    let output = Output::start(config).await?;
    let pg = lightning_infra::db::create_pool_sized(&std::env::var("EVENTS_TEST_DATABASE_URL")?, 4)
        .await?;
    lightning_infra::db::run_migrations(&pg).await?;
    let user: i64 = sqlx::query_scalar(
        "INSERT INTO users (email,password_hash) VALUES ('audit@test.invalid','x') RETURNING id",
    )
    .fetch_one(&pg)
    .await?;
    sqlx::query("INSERT INTO orders_active(id,user_id,instrument_id,side,order_type,time_in_force,source,quantity_atoms,status) VALUES (42,$1,instrument_id_of('BTC_USDT'),1,1,1,3,100,1)").bind(user).execute(&pg).await?;
    let mut batch = PgWriteLanes::load(&pg, 2).await?;
    assert_eq!(
        http.put(&url)
            .json(&serde_json::json!({"enabled":true}))
            .send()
            .await?
            .status(),
        401
    );
    for (seq, enabled) in [(1, false), (2, true), (3, false)] {
        let state = http
            .put(&url)
            .bearer_auth(&token)
            .json(&serde_json::json!({"enabled":enabled}))
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await?;
        assert_eq!(state["enabled"], enabled);
        let frame = event(seq);
        assert!(batch.admit_external_event(&frame));
        output.route(&frame);
        assert!(!batch.admit_external_event(&frame));
        assert_eq!(batch.len(), 1);
        batch.flush(&pg).await?;
    }
    let mut restored = PgWriteLanes::load(&pg, 2).await?;
    assert!(!restored.admit_external_event(&event(3)));
    assert!(restored.admit_external_event(&event(4)));
    assert_eq!(restored.seq_gap_frames, 0);
    let row: (bool,i64,i64) = sqlx::query_as("SELECT trigger_match_seen,(SELECT COUNT(*) FROM matching_events_recent),(SELECT COUNT(*) FROM persist_checkpoints WHERE last_seq=3) FROM orders_active WHERE id=42").fetch_one(&pg).await?;
    assert_eq!(row, (true, 0, 2));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while output.stats.delivered.load(Relaxed) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    let state = http
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json::<serde_json::Value>()
        .await?;
    assert_eq!(
        state,
        serde_json::json!({"enabled":false,"queued":1,"delivered":1,"skipped":2,"dropped":0})
    );
    Ok(())
}
