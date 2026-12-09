//! Consumes owner state and sends commands to the owning OMS.
mod cases;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use aeron_wrapper::{AeronClient, Error, Pub};
use liquidator::command::{COMMAND_STREAM, LiquidationCommand};
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::{Decision, assess, roster::{MarkEvaluation, Roster}, wire::{AccountFrame, MARK_STREAM, MarkFrame, Sweep}};
use std::cell::RefCell;
use lightning_domain::risk::RiskStatus;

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
    let record_adl = std::env::var("LIQUIDATOR_RECORD_ADL").as_deref() == Ok("1") && output.is_some();
    let roster = if record_adl || output.is_none() {
        match std::env::var("OMS_SHARD_COUNT") {
        Ok(value) => {
            let count = value.parse::<u16>()?;
            if !(1..=100).contains(&count) { return Err("invalid OMS_SHARD_COUNT".into()); }
            let roster = Roster::new(count);
            Some(if output.is_none() { roster.with_mark_boundaries() } else { roster })
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
        }
    } else {
        None
    };
    let recorder = match (std::env::var("LIQUIDATOR_RECORD_ADL").as_deref(), &output) {
        (Ok("1"), Some((_, epoch))) => {
            if roster.is_none() { return Err("ADL requires OMS_SHARD_COUNT".into()); }
            Some(cases::start(*epoch)?)
        }
        _ => None,
    };
    let roster = RefCell::new(roster);
    let shadow = output.is_none();
    let mut marks = if shadow {
        Some(client.add_local_subscription(&channel, MARK_STREAM, 64, |bytes| {
            let Some(frame) = MarkFrame::decode(bytes) else { return };
            if let Some(roster) = roster.borrow_mut().as_mut() {
                let evaluated = roster.evaluate_mark(frame, Instant::now(), Duration::from_millis(500));
                log_mark_evaluation(frame, &evaluated);
            }
        })?)
    } else {
        None
    };
    let mut last_case_enqueued = None;
    let mut retry_ioc = BTreeSet::new();
    let mut terminal_iocs = BTreeMap::new();
    let mut input = client.add_local_subscription(&channel, liquidator::wire::STATE_STREAM, 64, |bytes| {
        if let Some(sweep) = Sweep::decode(bytes) {
            if let Some(roster) = roster.borrow_mut().as_mut() {
                let now = Instant::now();
                for (_, (quote, evaluated)) in roster.complete(sweep, now) {
                    log_mark_evaluation(quote, &evaluated);
                }
                {
                    let max_age = Duration::from_millis(500);
                    retry_ioc.clear();
                    if let Some((pairs, accounts)) = roster.ready(Instant::now(), max_age) {
                        if !roster.fresh(Instant::now(), max_age) {
                            return;
                        }
                        if let Some(recorder) = &recorder {
                            {
                                let mut seen = BTreeSet::new();
                                for account in accounts {
                                    for position in &account.positions {
                                        if let Some(remainder) = position.liquidation_remainder {
                                            seen.insert((account.user_id, position.symbol));
                                            if !pairs.iter().any(|pair| pair.bankrupt.user_id == account.user_id
                                                && pair.symbol == position.symbol) {
                                                retry_ioc.insert((account.user_id, position.symbol, remainder.order_id));
                                            }
                                        }
                                    }
                                }
                                terminal_iocs.retain(|key, _| seen.contains(key));
                            }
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
        let now = Instant::now();
        match AccountFrame::decode(bytes) {
            Ok(frame) => {
                for decision in assess(frame.cash_atoms, &frame.positions) {
                    if let Some((publisher, epoch)) = output.as_mut() {
                        if let Decision::Liquidate { symbol, status } = decision {
                            if let Some(p) = frame.positions.iter().find(|p| p.symbol == symbol) {
                                // Decide ADL on the complete owner roster before
                                // another IOC can replace this terminal remainder.
                                if recorder.is_some() && status == RiskStatus::Bankruptcy {
                                    if let Some(remainder) = p.liquidation_remainder {
                                        let grace_elapsed = ioc_grace_elapsed(
                                            terminal_iocs.entry((frame.user_id, symbol))
                                                .or_insert((remainder.order_id, now)),
                                            remainder.order_id, now,
                                        );
                                        if !grace_elapsed && !retry_ioc.remove(&(frame.user_id, symbol, remainder.order_id)) {
                                            continue;
                                        }
                                    }
                                }
                                send_ioc(publisher, LiquidationCommand::new(&frame, p, *epoch));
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
                if let Some(roster) = roster.borrow_mut().as_mut() {
                    roster.account(frame, Instant::now());
                }
            }
            Err(_) => eprintln!("liquidator rejected invalid account frame"),
        }
    })?;
    loop {
        client.do_work();
        let account_frames = input.poll();
        let mark_frames = marks.as_mut().map_or(0, |marks| marks.poll());
        if account_frames < 0 || mark_frames < 0 {
            return Err("liquidator state or mark subscription poll failed".into());
        }
        if account_frames == 0 && mark_frames == 0 {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}


fn log_mark_evaluation(frame: MarkFrame, evaluated: &MarkEvaluation) {
    if !evaluated.isolated.is_empty() {
        let accounts = &evaluated.isolated;
        eprintln!("liquidator shadow isolated mark owner={} epoch={} sequence={} symbol={:?} price={:?} accounts={accounts:?}",
            frame.owner, frame.epoch, frame.sequence, frame.symbol, frame.price_ticks);
    }
    if !evaluated.cross.is_empty() {
        eprintln!("liquidator shadow cross mark owner={} epoch={} sequence={} symbol={:?} accounts={:?}",
            frame.owner, frame.epoch, frame.sequence, frame.symbol, evaluated.cross);
    }
}

fn send_ioc(publisher: &mut impl Pub, command: LiquidationCommand) {
    match publisher.send(&command.encode()) {
        Ok(()) | Err(Error::BackPressured | Error::NotConnected) => {}
        Err(error) => eprintln!("liquidator command publication failed: {error}"),
    }
}


fn ioc_grace_elapsed(state: &mut (u64, Instant), order_id: u64, now: Instant) -> bool {
    if state.0 != order_id {
        *state = (order_id, now);
    }
    now.duration_since(state.1) >= Duration::from_secs(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_owner_updates_do_not_extend_the_ioc_grace_period() {
        let first = Instant::now();
        let mut state = (42, first);
        assert!(!ioc_grace_elapsed(&mut state, 42, first));
        let next = first + Duration::from_millis(1200);
        assert!(ioc_grace_elapsed(&mut state, 42, next));
        assert!(!ioc_grace_elapsed(&mut state, 43, next));
    }
}
