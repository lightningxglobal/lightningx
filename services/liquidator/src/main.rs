//! Consumes owner state and sends commands to the owning OMS.
mod cases;
use std::time::{Duration, Instant};

use aeron_wrapper::{AeronClient, Error, Pub};
use liquidator::command::{COMMAND_STREAM, LiquidationCommand};
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::{assess, roster::Roster, wire::{AccountFrame, Sweep}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = AeronClient::new(&aeron_dir())?;
    let channel = std::env::var("LIQUIDATOR_STATE_CHANNEL")
        .unwrap_or_else(|_| "aeron:ipc".to_owned());
    let mut output = match std::env::var("LIQUIDATOR_COMMAND_CHANNEL") {
        Ok(channel) => {
            let epoch: u64 = std::env::var("LIQUIDATOR_EPOCH")?.parse()?;
            if epoch == 0 { return Err("LIQUIDATOR_EPOCH must be positive".into()); }
            Some((client.add_exclusive_publication(&channel, COMMAND_STREAM)?, epoch))
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let mut roster = match std::env::var("OMS_SHARD_COUNT") {
        Ok(value) => {
            let count = value.parse::<u16>()?;
            if !(1..=100).contains(&count) { return Err("invalid OMS_SHARD_COUNT".into()); }
            Some(Roster::new(count))
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let recorder = match (std::env::var("LIQUIDATOR_RECORD_ADL").as_deref(), &output) {
        (Ok("1"), Some((_, epoch))) => {
            if roster.is_none() { return Err("ADL requires OMS_SHARD_COUNT".into()); }
            Some(cases::start(*epoch)?)
        }
        _ => None,
    };
    let mut last_case_enqueued = None;
    let mut input = client.add_local_subscription(&channel, liquidator::wire::STATE_STREAM, 64, |bytes| {
        if let Some(sweep) = Sweep::decode(bytes) {
            if let Some(roster) = roster.as_mut() {
                let now = Instant::now();
                roster.complete(sweep, now);
                if recorder.is_some() || output.is_none() {
                    if let Some(accounts) = roster.ready(now, Duration::from_millis(500)) {
                        let pairs = liquidator::adl::propose(accounts);
                        if let Some(recorder) = &recorder {
                            cases::enqueue(recorder, pairs, &mut last_case_enqueued);
                        } else {
                            for pair in pairs {
                                eprintln!("liquidator shadow ADL pair {pair:?}");
                            }
                        }
                    }
                }
            }
            return;
        }
        match AccountFrame::decode(bytes) {
            Ok(frame) => {
                for decision in assess(frame.cash_atoms, &frame.positions) {
                    if let Some((publisher, epoch)) = output.as_mut() {
                        if let liquidator::Decision::Liquidate { symbol, .. } = decision {
                            if let Some(p) = frame.positions.iter().find(|p| p.symbol == symbol) {
                                let cmd = LiquidationCommand::new(&frame, p, *epoch);
                                match publisher.send(&cmd.encode()) {
                                    Ok(()) | Err(Error::BackPressured | Error::NotConnected) => {}
                                    Err(e) => eprintln!("liquidator command publication failed: {e}"),
                                }
                            }
                        }
                    } else {
                        let remainder = match decision {
                            liquidator::Decision::Liquidate { symbol, .. } => frame.positions.iter()
                                .find(|position| position.symbol == symbol)
                                .and_then(|position| position.liquidation_remainder),
                            _ => None,
                        };
                        eprintln!("liquidator shadow owner={} epoch={} seq={} user={} account={} version={} decision={decision:?} ioc_remainder={remainder:?}",
                        frame.owner, frame.owner_epoch, frame.sequence, frame.user_id,
                        frame.trading_account_no, frame.account_version);
                    }
                }
                if let Some(roster) = roster.as_mut() {
                    roster.account(frame, Instant::now());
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
