//! Shadow consumer for the first stage of the OMS migration.
use std::time::Duration;

use aeron_wrapper::AeronClient;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::{assess, wire::AccountFrame};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = AeronClient::new(&aeron_dir())?;
    let channel = std::env::var("LIQUIDATOR_STATE_CHANNEL")
        .unwrap_or_else(|_| "aeron:ipc".to_owned());
    let mut input = client.add_local_subscription(&channel, liquidator::wire::STATE_STREAM, 64, |bytes| {
        match AccountFrame::decode(bytes) {
            Ok(frame) => {
                for decision in assess(frame.cash_atoms, &frame.positions) {
                    eprintln!("liquidator shadow owner={} epoch={} seq={} user={} account={} version={} decision={decision:?}",
                        frame.owner, frame.owner_epoch, frame.sequence, frame.user_id,
                        frame.trading_account_no, frame.account_version);
                }
            }
            Err(_) => eprintln!("liquidator rejected invalid account frame"),
        }
    })?;
    loop {
        client.do_work();
        match input.poll() {
            0 => std::thread::sleep(Duration::from_micros(100)),
            n if n < 0 => return Err("liquidator state subscription poll failed".into()),
            _ => {}
        }
    }
}
