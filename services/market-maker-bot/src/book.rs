use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use lightning_model::OrderStatus;

use crate::{config::Pair, ladder::Level};

pub const PREFIX: &str = "mm-bot-";
pub const BATCH_SIZE: usize = 40;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

pub enum Command {
    Cancel(Vec<u64>),
    Place { orders: Vec<(String, Level)> },
}

struct Order {
    level: Option<Level>,
    id: Option<u64>,
    canceling: bool,
    sent_at: Option<Instant>,
}

struct Batch {
    clients: Vec<String>,
    sent_at: Option<Instant>,
}

// Use the first client ID suffix as the 16-byte gateway batch ID.
pub fn batch_id(orders: &[(String, Level)]) -> &str {
    &orders[0].0[PREFIX.len()..]
}

#[derive(Default)]
pub struct Book {
    orders: BTreeMap<String, Order>,
    batches: BTreeMap<String, Batch>,
    last_grid: Option<crate::catalog::Grid>,
    last_prices: Option<(i64, i64)>,
    dirty: bool,
    waiting_since: Option<Instant>,
    retry_after: Option<Instant>,
}

impl Book {
    pub fn is_empty(&self) -> bool {
        self.orders.is_empty()
    }

    pub fn adopt(&mut self, client: String, id: u64, level: Level, same_size: bool) {
        // A changed size retires the old order on the first reconciliation.
        self.orders.insert(
            client,
            Order {
                level: same_size.then_some(level),
                id: Some(id),
                canceling: false,
                sent_at: None,
            },
        );
        self.dirty = true;
    }

    // An unchanged BBO needs no work unless an order ended or a batch resolved.
    pub fn reconcile(
        &mut self,
        pair: &Pair,
        prices: Option<(i64, i64)>,
        seq: &mut u64,
    ) -> Result<Option<Command>> {
        if !self.batches.is_empty() && prices.is_some() {
            return Ok(None);
        }
        let retry_due = self
            .retry_after
            .is_some_and(|until| Instant::now() >= until);
        let grid = pair.market.grid();
        if !self.dirty && !retry_due && self.last_prices == prices && self.last_grid == grid {
            return Ok(None);
        }
        if retry_due {
            self.retry_after = None;
        }
        self.dirty = false;
        self.last_grid = grid;
        self.last_prices = prices;
        let levels = prices
            .map(|(bid, ask)| pair.ladder(bid, ask))
            .unwrap_or_default();
        Ok(self.diff(&levels, seq))
    }

    pub fn can_continue_placing(&mut self, pair: &Pair) -> bool {
        if self.last_grid == pair.market.grid() {
            return true;
        }
        self.batches.retain(|_, batch| {
            if batch.sent_at.is_some() {
                return true;
            }
            for client in &batch.clients {
                self.orders.remove(client);
            }
            false
        });
        self.dirty = true;
        false
    }

    pub fn timed_out(&self) -> bool {
        self.waiting_since
            .is_some_and(|t| t.elapsed() >= RESPONSE_TIMEOUT)
    }

    fn diff(&mut self, target: &[Level], seq: &mut u64) -> Option<Command> {
        let mut missing: HashSet<_> = target.iter().copied().collect();
        let mut cancel = Vec::new();
        let mut pending = false;
        for order in self.orders.values_mut() {
            if order.canceling {
                pending = true;
            } else if !order.level.is_some_and(|level| missing.remove(&level)) {
                let Some(id) = order.id else {
                    pending = true;
                    continue;
                };
                cancel.push(id);
                order.canceling = true;
            }
        }
        if !cancel.is_empty() {
            self.waiting_since.get_or_insert_with(Instant::now);
            return Some(Command::Cancel(cancel));
        }
        if pending || !self.batches.is_empty() {
            return None;
        }
        self.waiting_since = None;
        if missing.is_empty() || self.retry_after.is_some_and(|t| Instant::now() < t) {
            return None;
        }

        Some(self.place_missing(target, &missing, seq))
    }

    fn place_missing(
        &mut self,
        target: &[Level],
        missing: &HashSet<Level>,
        seq: &mut u64,
    ) -> Command {
        let mut orders = Vec::with_capacity(missing.len());
        for &(side, price) in target.iter().filter(|level| missing.contains(level)) {
            let client = format!("{PREFIX}{seq:016x}");
            *seq += 1;
            orders.push((client.clone(), (side, price)));
            self.orders.insert(
                client,
                Order {
                    level: Some((side, price)),
                    id: None,
                    canceling: false,
                    sent_at: None,
                },
            );
        }
        for chunk in orders.chunks(BATCH_SIZE) {
            let clients = chunk.iter().map(|(client, _)| client.clone()).collect();
            self.batches.insert(
                batch_id(chunk).to_owned(),
                Batch {
                    clients,
                    sent_at: None,
                },
            );
        }
        self.waiting_since = Some(Instant::now());
        Command::Place { orders }
    }

    // The reader runs on the same task. Attach the timestamp after the write
    // so that per-order correlation work stays out of the send path.
    pub fn sent(&mut self, id: &str, at: Instant) {
        let batch = self.batches.get_mut(id).expect("outgoing batch");
        batch.sent_at = Some(at);
        for client in &batch.clients {
            if let Some(order) = self.orders.get_mut(client) {
                order.sent_at = Some(at);
            }
        }
    }

    pub fn pending_batch(&self, id: &str) -> bool {
        self.batches.contains_key(id)
    }

    pub fn ack(
        &mut self,
        batch_id: &str,
        results: Vec<(u64, OrderStatus)>,
    ) -> Result<Option<Instant>> {
        let Batch { clients, sent_at } =
            self.batches.remove(batch_id).context("no pending batch")?;
        ensure!(clients.len() == results.len(), "batch reply count mismatch");
        self.dirty = true;
        for (client, (id, status)) in clients.iter().zip(results) {
            self.update(Some(client), id, status);
        }
        if self.batches.is_empty() && !self.orders.values().any(|o| o.canceling) {
            self.waiting_since = None;
        }
        Ok(sent_at)
    }

    pub fn update(
        &mut self,
        client: Option<&str>,
        id: u64,
        status: OrderStatus,
    ) -> Option<Instant> {
        let key = match client {
            Some(key) => key,
            None => {
                let (key, _) = self.orders.iter().find(|(_, o)| o.id == Some(id))?;
                &key.clone()
            }
        };
        let order = self.orders.get_mut(key)?;
        if status.is_terminal() {
            self.dirty = true;
            if status == OrderStatus::Rejected
                || (status == OrderStatus::Canceled && !order.canceling)
            {
                self.retry_after = Some(Instant::now() + Duration::from_secs(1));
            }
            self.orders.remove(key);
            if self.orders.is_empty() && self.batches.is_empty() {
                self.waiting_since = None;
            }
        } else {
            order.id = Some(id);
            if self.last_prices.is_none() {
                self.dirty = true;
            }
            if status == OrderStatus::Open {
                return order.sent_at.take();
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
