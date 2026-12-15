use aeron_wrapper::AeronClient;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::command::{LiquidationBatch, batch_stream};
use lightning_infra::db;
use std::cell::RefCell;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Liquidator(Child);

impl Drop for Liquidator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a dedicated Aeron IPC media driver"]
async fn a_mark_move_sends_real_oms_batches_for_accounts_loaded_from_the_database() {
    let directory = aeron_dir();
    let client = AeronClient::new(&directory).unwrap();
    let command_channel = "aeron:ipc?term-length=128m";
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let pg = db::create_pool_sized(&database_url, 2).await.unwrap();
    db::run_migrations(&pg).await.unwrap();
    let btc_id: i32 = sqlx::query_scalar("SELECT instrument_id_of('BTC_USDT')")
        .fetch_one(&pg).await.unwrap();
    // Users 5 and 7 belong to owner 1 of 2. User 7 has the lower trigger, so the price index emits it first.
    for (user_id, collateral_atoms) in [(5i64, 6i64), (7, 11)] {
        sqlx::query("INSERT INTO users (id, email, password_hash) VALUES ($1, $2, 'x') ON CONFLICT DO NOTHING")
            .bind(user_id).bind(format!("trigger-{user_id}@test.invalid")).execute(&pg).await.unwrap();
        sqlx::query("DELETE FROM positions WHERE user_id = $1").bind(user_id).execute(&pg).await.unwrap();
        sqlx::query("INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status, cash_atoms, version)
                     VALUES ($1, 100, $2, 0, 'normal', 100, 20)
                     ON CONFLICT (user_id) DO UPDATE SET equity_atoms=100, used_margin_atoms=$2, cash_atoms=100, version=20")
            .bind(user_id).bind(collateral_atoms).execute(&pg).await.unwrap();
        sqlx::query("INSERT INTO positions (user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage, used_margin_atoms,
                                            cost_atoms, maintenance_atoms)
                     VALUES ($1, instrument_id_of('BTC_USDT'), 'long', 1, 100, 10, $2, 100, 4)")
            .bind(user_id).bind(collateral_atoms).execute(&pg).await.unwrap();
        sqlx::query("INSERT INTO isolated_margin_markets (user_id, instrument_id) VALUES ($1, instrument_id_of('BTC_USDT')) ON CONFLICT DO NOTHING")
            .bind(user_id).execute(&pg).await.unwrap();
    }
    let output = RefCell::new(Vec::new());
    let mut orders = client.add_local_subscription(command_channel, batch_stream(1), 4, |bytes| {
        let batch = LiquidationBatch::decode(bytes).unwrap();
        assert_eq!((batch.owner, batch.owner_epoch, batch.liquidator_epoch), (1, 1, 3));
        output.borrow_mut().extend(batch.commands());
    }).unwrap();
    let mut other_owner = client.add_local_subscription(command_channel, batch_stream(0), 4, |_| {
        panic!("owner 0 received an instruction for owner 1");
    }).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().join("marks.json");
    let initial = r#"{"symbol":"BTC_USDT","price_atoms":100000000}"#;
    std::fs::write(&fixture, format!("[{initial}]")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopping) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(risk_feed::serve_fixture(listener, fixture.clone(), async move {
        let _ = stopping.await;
    }));
    let catalog = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog_url = format!("http://{}/api/instruments", catalog.local_addr().unwrap());
    let (stop_catalog, stopping_catalog) = tokio::sync::oneshot::channel();
    let catalog = tokio::spawn(async move {
        let router = axum::Router::new().route("/api/instruments", axum::routing::get(move || async move {
            axum::Json(serde_json::json!([{"instrument_id": btc_id, "symbol": "BTC_USDT"}]))
        }));
        axum::serve(catalog, router).with_graceful_shutdown(async {
            let _ = stopping_catalog.await;
        }).await.unwrap();
    });
    use lightning_transport::aeron::aeron_channels::{PERSIST_CHANNEL, PERSIST_STREAM};
    use lightning_transport::wire::persist_event::PersistFrame;
    let publisher = client.add_exclusive_publication(PERSIST_CHANNEL, PERSIST_STREAM).unwrap();
    let mut process = Liquidator(Command::new(env!("CARGO_BIN_EXE_liquidator"))
        .env("LIQUIDATOR_COMMAND_CHANNEL", command_channel)
        .env("LIQUIDATOR_DB_URL", &database_url)
        .env("LIQUIDATOR_OWNER_EPOCH", "1")
        .env("LIQUIDATOR_BATCH_COMMANDS", "1")
        .env("LIQUIDATOR_EPOCH", "3")
        .env("OMS_SHARD_COUNT", "2")
        .env("RISK_FEED_GRPC_URL", url)
        .env("MARK_INSTRUMENT_CATALOG_URL", catalog_url)
        .env_remove("LIQUIDATOR_RECORD_ADL")
        .spawn().unwrap());
    let symbol = lightning_transport::pack_str16("BTC_USDT");
    // Start-up reads the database first; give it time so the crossing arrives as a change, not as the first quote.
    for tick in 0..1500 {
        if tick % 50 == 0 {
            for owner in 0..2 {
                let frame = PersistFrame::idle_watermark(owner, 0);
                let _ = liquidator::snapshot_claims::claim_bytes(&publisher, frame.as_bytes());
            }
        }
        client.do_work();
        orders.poll();
        other_owner.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(output.borrow().is_empty());
    let writing = temp.path().join("next.json");
    let crossing = r#"{"symbol":"BTC_USDT","price_atoms":90000000}"#;
    std::fs::write(&writing, format!("[{initial},{crossing}]")).unwrap();
    std::fs::rename(writing, fixture).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while output.borrow().len() < 2 {
        assert!(Instant::now() < deadline, "mark crossing did not emit both positions");
        assert!(process.0.try_wait().unwrap().is_none());
        client.do_work();
        orders.poll();
        other_owner.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    let received = output.borrow();
    assert_eq!(received.iter().map(|cmd| (cmd.user_id, cmd.account_version, cmd.symbol))
        .collect::<Vec<_>>(), [(7, 20, symbol), (5, 20, symbol)]);
    drop(process);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    stop_catalog.send(()).unwrap();
    catalog.await.unwrap();
}
