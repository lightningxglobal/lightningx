//! Optional publisher for shadow comparison during the liquidator rollout.
use crate::gateway_link::{UserLock, user_state_lock};
use aeron_wrapper::{AeronClient, Error, Pub};
use lightning_domain::risk::RiskEngine;
use lightning_domain::symbol_rules::SymbolRules;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use lightning_transport::wire::persist_event::pack_str;
use liquidator::{MarginMode, Position, wire::{AccountFrame, STATE_STREAM, Sweep}};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

fn snapshot(
    engine: &RiskEngine, symbols: &[([u8; 16], i64)], owner: u16, owner_epoch: u64,
    sequence: u64, user_id: i64, max_age: Duration,
) -> Option<AccountFrame> {
    let acct = engine.accounts.get(&user_id)?;
    let cash_atoms = acct.cash();
    let account_version = acct.version.load(Ordering::Relaxed);
    drop(acct);
    let mut positions = Vec::new();
    for &(symbol, notional_scale) in symbols {
        let Some(p) = engine.positions.get(&(user_id, symbol)).map(|p| p.clone()) else { continue };
        let current = engine.mark_updated_symbols.get(&symbol)
            .is_some_and(|m| m.at.elapsed() <= max_age)
            && !engine.posted_mark_is_stale(&symbol) && !engine.mark_disputed(&symbol);
        let mark_ticks = current.then(|| engine.mark_prices.get(&symbol).map(|m| *m)).flatten();
        let mode = if engine.is_isolated(user_id, &symbol) {
            MarginMode::Isolated { collateral_atoms: p.initial_margin }
        } else {
            MarginMode::Cross
        };
        positions.push(Position { symbol, mode, side: p.side,
            qty_lots: p.qty_lots, entry_ticks: p.entry_price_ticks, cost_atoms: Some(p.cost_atoms),
            initial_margin_atoms: Some(p.initial_margin), notional_scale,
            mark_ticks, maintenance_atoms: p.maintenance_margin,
            liquidation_remainder: p.liquidation_remainder });
    }
    Some(AccountFrame { owner, owner_epoch, sequence, user_id, trading_account_no: 0,
        account_version, cash_atoms, positions })
}

fn configured_symbols(configured: &str) -> Vec<([u8; 16], i64)> {
    let mut symbols: Vec<_> = configured.split(',').map(str::trim).filter(|s| !s.is_empty())
        .map(|s| (pack_str(s), SymbolRules::for_symbol(s).notional_scale)).collect();
    symbols.sort_unstable_by_key(|(symbol, _)| *symbol);
    symbols.dedup_by_key(|(symbol, _)| *symbol);
    symbols
}

fn order_users(users: &mut Vec<i64>, next: Option<i64>) {
    users.sort_unstable();
    users.dedup();
    if let Some(uid) = next {
        let start = users.partition_point(|candidate| *candidate < uid);
        users.rotate_left(start);
    }
}

pub(super) fn start_shadow(
    engine: Arc<RiskEngine>, locks: Arc<[UserLock]>, shard: u16, count: u16,
    configured: &str, max_age: Duration,
) -> anyhow::Result<()> {
    let Ok(channel) = std::env::var("LIQUIDATOR_STATE_CHANNEL") else { return Ok(()) };
    let epoch: u64 = std::env::var("LIQUIDATOR_OWNER_EPOCH")?.parse()?;
    anyhow::ensure!(epoch > 0 && !channel.is_empty(), "invalid liquidator shadow configuration");
    let symbols = configured_symbols(configured);
    std::thread::Builder::new().name("liq-state".into()).spawn(move || {
        let run = || -> anyhow::Result<()> {
            let client = AeronClient::new(&aeron_dir())?;
            let mut publisher = client.add_exclusive_publication(&channel, STATE_STREAM)?;
            let mut sequence = 0u64;
            let mut next_user = None;
            loop {
                client.do_work();
                if publisher.is_connected() {
                    let mut users: Vec<_> = engine.positions.iter().map(|p| p.key().0)
                        .filter(|uid| *uid > 0 && *uid % i64::from(count) == i64::from(shard)).collect();
                    order_users(&mut users, next_user.take());
                    let first = sequence + 1;
                    let mut complete = true;
                    for uid in users {
                        let frame = {
                            let Ok(_guard) = user_state_lock(&locks, uid).state.try_lock() else {
                                complete = false;
                                continue;
                            };
                            snapshot(&engine, &symbols, shard, epoch, sequence + 1, uid, max_age)
                        };
                        if let Some(frame) = frame {
                            let bytes = frame.encode().map_err(|_| anyhow::anyhow!("oversized liquidator snapshot"))?;
                            match publisher.send(&bytes) {
                                Ok(()) => sequence += 1,
                                Err(Error::NotConnected | Error::BackPressured) => {
                                    complete = false;
                                    next_user = Some(uid);
                                    break;
                                }
                                Err(e) => return Err(e.into()),
                            }
                        } else {
                            complete = false;
                        }
                    }
                    if complete {
                        let marker = Sweep { owner: shard, epoch, first, end: sequence + 1 };
                        match publisher.send(&marker.encode()) {
                            Ok(()) => sequence = marker.end,
                            Err(Error::NotConnected | Error::BackPressured) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        if let Err(e) = run() {
            tracing::error!(error = %e, "liquidator shadow state publisher stopped");
        }
    })?;
    Ok(())
}

pub(super) struct CommandInput {
    pub queue: Arc<crossbeam_queue::ArrayQueue<liquidator::command::LiquidationCommand>>,
    shard: u16,
    count: u16,
    owner_epoch: u64,
    decision_epoch: u64,
    symbols: Vec<([u8; 16], i64)>,
    max_age: Duration,
}

impl CommandInput {
    pub fn start(shard: u16, count: u16, configured: &str, max_age: Duration) -> anyhow::Result<Option<Self>> {
        let Ok(channel) = std::env::var("LIQUIDATOR_COMMAND_CHANNEL") else { return Ok(None) };
        anyhow::ensure!(std::env::var("LIQUIDATOR_STATE_CHANNEL").is_ok(), "external liquidation needs a state channel");
        let owner_epoch = std::env::var("LIQUIDATOR_OWNER_EPOCH")?.parse()?;
        let decision_epoch = std::env::var("LIQUIDATOR_EPOCH")?.parse()?;
        anyhow::ensure!(owner_epoch > 0 && decision_epoch > 0, "invalid liquidator epochs");
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1024));
        let send = Arc::clone(&queue);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().name("liq-command".into()).spawn(move || {
            let run = || -> anyhow::Result<()> {
                let client = AeronClient::new(&aeron_dir())?;
                let mut sub = client.add_local_subscription(&channel, liquidator::command::COMMAND_STREAM, 64, |bytes| {
                    if let Some(c) = liquidator::command::LiquidationCommand::decode(bytes) {
                        if c.owner == shard && c.owner_epoch == owner_epoch &&
                            c.liquidator_epoch == decision_epoch && c.user_id % i64::from(count) == i64::from(shard) {
                            // Only poll a batch when the queue can hold every fragment.
                            let _ = send.push(c);
                        }
                    }
                })?;
                ready_tx.send(())?;
                loop {
                    client.do_work();
                    if send.capacity() - send.len() < 64 || sub.poll() == 0 {
                        std::thread::sleep(Duration::from_micros(100));
                    }
                }
            };
            if let Err(e) = run() { tracing::error!(error = %e, "liquidator command receiver stopped"); }
        })?;
        ready_rx.recv()?;
        Ok(Some(Self { queue, shard, count, owner_epoch, decision_epoch, symbols: configured_symbols(configured), max_age }))
    }

    /// Caller holds the user's state lock until the IOC enters the matching queue.
    pub fn recheck(&self, engine: &RiskEngine, cmd: &liquidator::command::LiquidationCommand)
        -> Option<lightning_domain::risk::LiquidationEvent> {
        if cmd.user_id % i64::from(self.count) != i64::from(self.shard) { return None; }
        let current = snapshot(engine, &self.symbols, self.shard, self.owner_epoch, cmd.sequence,
            cmd.user_id, self.max_age)?;
        let qty_lots = cmd.rechecked_lots(&current, self.decision_epoch)?;
        let position = engine.positions.get(&(cmd.user_id, cmd.symbol))?;
        Some(lightning_domain::risk::LiquidationEvent { user_id: cmd.user_id, symbol: cmd.symbol,
            side: position.side, qty_lots, liq_price_ticks: position.liquidation_price_ticks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::Side;

    #[test]
    fn owner_snapshot_exposes_cash_and_refuses_fill_seeded_mark() {
        let engine = RiskEngine::new();
        engine.initialize_account(7, 200);
        let symbol = pack_str("BTC_USDT");
        engine.on_fill(7, symbol, Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        let symbols = [(symbol, 1_000_000)];
        let read = || snapshot(&engine, &symbols, 1, 3, 5, 7, Duration::from_secs(5)).unwrap();
        assert_eq!(read().positions[0].mark_ticks, None);
        engine.set_mark_price(symbol, 120, 1_000_000);
        let state = read();
        assert_eq!(state.cash_atoms, 200);
        assert_eq!(state.positions[0].mark_ticks, Some(120));
        engine.dispute_mark(symbol);
        assert_eq!(read().positions[0].mark_ticks, None);
    }

    #[test]
    fn duplicate_configured_symbols_do_not_duplicate_open_positions() {
        let symbols = configured_symbols("BTC_USDT, ETH_USDT, BTC_USDT");
        assert_eq!(symbols.len(), 2);
        assert_eq!(symbols.iter().filter(|(s, _)| *s == pack_str("BTC_USDT")).count(), 1);
    }

    #[test]
    fn backpressure_resumes_from_first_unsent_user() {
        let mut cursor = None;
        let mut sent = Vec::new();
        for _ in 0..3 {
            let mut users = vec![3, 1, 2, 2];
            order_users(&mut users, cursor);
            sent.push(users[0]);
            cursor = Some(users[1]);
        }
        assert_eq!(sent, [1, 2, 3]);
    }

    /// Run with a dedicated media driver and a liquidator subscriber.
    #[test]
    #[ignore = "requires the liquidator IPC integration harness"]
    fn publish_insolvent_owner_over_ipc() {
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        engine.initialize_account(7, 1_000);
        engine.on_fill(7, symbol, Side::Buy, 100_000, 1, 1_000, 1_000_000, 10, 50, 0);
        engine.set_mark_price(symbol, 98_000, 1_000_000);
        start_shadow(engine, crate::gateway_link::new_user_locks(), 1, 2, "BTC_USDT",
            Duration::from_secs(30)).unwrap();
        // The IPC harness closes stdin after receiving the decision.
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
    }

}
