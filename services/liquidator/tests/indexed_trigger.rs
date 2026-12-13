use aeron_wrapper::{AeronClient, Error, Pub};
use lightning_domain::risk::PositionSide;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::command::{LiquidationBatch, batch_stream};
use liquidator::snapshot_claims::{AccountClaims, claim_bytes};
use liquidator::wire::{AccountFrame, STATE_STREAM, Sweep};
use liquidator::{MarginMode, Position};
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

fn publish(client: &AeronClient, mut send: impl FnMut() -> Result<(), Error>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        client.do_work();
        match send() {
            Ok(()) => return,
            Err(Error::BackPressured | Error::NotConnected) => {
                assert!(Instant::now() < deadline, "Aeron claim did not complete");
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("Aeron claim failed: {error}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a dedicated Aeron IPC media driver"]
async fn a_mark_move_sends_real_oms_batches_without_another_account_sweep() {
    let directory = aeron_dir();
    let client = AeronClient::new(&directory).unwrap();
    let state_channel = liquidator::channel::with_term_length("aeron:ipc").unwrap();
    let command_channel = "aeron:ipc?term-length=128m";
    let snapshots = client.add_exclusive_publication(&state_channel, STATE_STREAM).unwrap();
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
        let router = axum::Router::new().route("/api/instruments", axum::routing::get(|| async {
            axum::Json(serde_json::json!([{"instrument_id": 65535, "symbol": "BTC_USDT"}]))
        }));
        axum::serve(catalog, router).with_graceful_shutdown(async {
            let _ = stopping_catalog.await;
        }).await.unwrap();
    });
    let mut process = Liquidator(Command::new(env!("CARGO_BIN_EXE_liquidator"))
        .env("LIQUIDATOR_COMMAND_CHANNEL", command_channel)
        .env("LIQUIDATOR_STATE_CHANNEL", "aeron:ipc")
        .env("LIQUIDATOR_BATCH_COMMANDS", "1")
        .env("LIQUIDATOR_EPOCH", "3")
        .env("OMS_SHARD_COUNT", "2")
        .env("RISK_FEED_GRPC_URL", url)
        .env("MARK_INSTRUMENT_CATALOG_URL", catalog_url)
        .env_remove("LIQUIDATOR_RECORD_ADL")
        .spawn().unwrap());
    let symbol = lightning_transport::pack_str16("BTC_USDT");
    // User 7 has a lower trigger, so the price index emits snapshot 2 before snapshot 1.
    for (user_id, sequence, collateral_atoms) in [(5, 1, 6), (7, 2, 11)] {
        let snapshot = AccountFrame {
            owner: 1, owner_epoch: 1, sequence, user_id, trading_account_no: 0,
            account_version: 20, cash_atoms: 100, used_margin_atoms: None,
            positions: vec![Position {
                symbol, mode: MarginMode::Isolated { collateral_atoms }, side: PositionSide::Long,
                qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(collateral_atoms),
                notional_scale: 1_000_000, mark_ticks: Some(90), maintenance_atoms: 4,
                liquidation_remainder: None, bankruptcy_ticks: None,
            }],
        };
        let mut snapshot = snapshot;
        let template = snapshot.positions[0];
        snapshot.positions.extend((2..=16).map(|id| Position { symbol: [id; 16], ..template }));
        assert!(snapshot.encode().unwrap().len() > snapshots.max_payload_length());
        let mut claims = AccountClaims::new(&snapshot, false).unwrap();
        publish(&client, || claims.publish(&snapshots));
    }
    let sweep = Sweep { owner: 1, epoch: 1, first: 1, end: 3 }.encode();
    publish(&client, || claim_bytes(&snapshots, &sweep));
    // A dedicated driver with 4 KiB file pages maps three terms plus metadata per publication.
    let mut log_sizes: Vec<_> = std::fs::read_dir(std::path::Path::new(&directory).join("publications"))
        .unwrap().map(|entry| entry.unwrap().metadata().unwrap().len()).collect();
    log_sizes.sort_unstable();
    assert_eq!(log_sizes, [201_330_688, 402_657_280, 402_657_280]);
    for _ in 0..10 {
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
    assert_eq!(received.iter().map(|cmd| (cmd.user_id, cmd.sequence, cmd.account_version, cmd.symbol))
        .collect::<Vec<_>>(), [(7, 2, 20, symbol), (5, 1, 20, symbol)]);
    drop(process);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    stop_catalog.send(()).unwrap();
    catalog.await.unwrap();
}
