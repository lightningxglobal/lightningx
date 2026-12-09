use aeron_wrapper::{AeronClient, Error, Pub};
use lightning_domain::risk::PositionSide;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::command::{LiquidationBatch, batch_stream};
use liquidator::snapshot_claims::{AccountClaims, claim_bytes};
use liquidator::wire::{AccountFrame, MARK_STREAM, MarkFrame, STATE_STREAM, Sweep};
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

#[test]
#[ignore = "requires a dedicated Aeron IPC media driver"]
fn a_mark_move_sends_real_oms_batches_without_another_account_sweep() {
    let directory = aeron_dir();
    let client = AeronClient::new(&directory).unwrap();
    let state_channel = liquidator::channel::with_term_length("aeron:ipc").unwrap();
    let command_channel = "aeron:ipc?term-length=128m";
    let snapshots = client.add_exclusive_publication(&state_channel, STATE_STREAM).unwrap();
    let marks = client.add_exclusive_publication(&state_channel, MARK_STREAM).unwrap();
    let output = RefCell::new(Vec::new());
    let mut orders = client.add_local_subscription(command_channel, batch_stream(1), 4, |bytes| {
        let batch = LiquidationBatch::decode(bytes).unwrap();
        assert_eq!((batch.owner, batch.owner_epoch, batch.liquidator_epoch), (1, 1, 3));
        output.borrow_mut().extend(batch.commands());
    }).unwrap();
    let mut other_owner = client.add_local_subscription(command_channel, batch_stream(0), 4, |_| {
        panic!("owner 0 received an instruction for owner 1");
    }).unwrap();
    let mut process = Liquidator(Command::new(env!("CARGO_BIN_EXE_liquidator"))
        .env("LIQUIDATOR_COMMAND_CHANNEL", command_channel)
        .env("LIQUIDATOR_STATE_CHANNEL", "aeron:ipc")
        .env("LIQUIDATOR_BATCH_COMMANDS", "1")
        .env("LIQUIDATOR_EPOCH", "3")
        .env("OMS_SHARD_COUNT", "2")
        .env_remove("LIQUIDATOR_RECORD_ADL")
        .spawn().unwrap());
    let symbol = [1; 16];
    // User 7 has a lower trigger, so the price index emits snapshot 2 before snapshot 1.
    for (user_id, sequence, collateral_atoms) in [(5, 1, 6), (7, 2, 11)] {
        let snapshot = AccountFrame {
            owner: 1, owner_epoch: 1, sequence, user_id, trading_account_no: 0,
            account_version: 20, cash_atoms: 100, used_margin_atoms: None,
            positions: vec![Position {
                symbol, mode: MarginMode::Isolated { collateral_atoms }, side: PositionSide::Long,
                qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(collateral_atoms),
                notional_scale: 1_000_000, mark_ticks: Some(100), maintenance_atoms: 4,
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
    let mark = MarkFrame { owner: 1, epoch: 1, sequence: 1, symbol, price_ticks: Some(100) }.encode();
    publish(&client, || claim_bytes(&marks, &mark));
    // A dedicated driver with 4 KiB file pages maps three terms plus metadata per publication.
    let mut log_sizes: Vec<_> = std::fs::read_dir(std::path::Path::new(&directory).join("publications"))
        .unwrap().map(|entry| entry.unwrap().metadata().unwrap().len()).collect();
    log_sizes.sort_unstable();
    assert_eq!(log_sizes, [201_330_688, 201_330_688, 402_657_280, 402_657_280]);
    for _ in 0..10 {
        client.do_work();
        orders.poll();
        other_owner.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(output.borrow().is_empty());
    let mark = MarkFrame { owner: 1, epoch: 1, sequence: 2, symbol, price_ticks: Some(90) }.encode();
    publish(&client, || claim_bytes(&marks, &mark));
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
}
