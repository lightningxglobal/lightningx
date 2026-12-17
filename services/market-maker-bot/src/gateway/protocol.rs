use super::latency::Receipt;
use crate::{
    book::{BATCH_SIZE, Book, Command, PREFIX, batch_id},
    config::Pair,
};
use anyhow::{Context, Result, bail, ensure};
use lightning_domain::money::AmountAtoms;
use lightning_model::{OrderStatus, Side};
use lightning_transport::wire::ws_sbe;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub struct RestOrder {
    client_order_id: Option<String>,
    order_id: String,
    side: String,
    price: Option<String>,
    quantity: String,
}

impl RestOrder {
    pub fn owned(&self) -> bool {
        self.client_order_id
            .as_deref()
            .is_some_and(|id| id.starts_with(PREFIX))
    }

    pub fn id(&self) -> Result<u64> {
        self.order_id.parse().context("invalid order ID")
    }
}

pub fn cancel(ids: &[u64]) -> Value {
    json!({"type":"batch_cancel","order_ids":ids})
}

pub fn restore(book: &mut Book, pair: &Pair, rows: Vec<RestOrder>) -> Result<()> {
    for row in rows.into_iter().filter(RestOrder::owned) {
        let id = row.id()?;
        let client = row.client_order_id.context("missing client ID")?;
        let side = Side::from_name(&row.side).context("invalid side")?;
        let price = AmountAtoms::from_decimal_str(row.price.as_deref().context("missing price")?)?;
        let quantity = AmountAtoms::from_decimal_str(&row.quantity)?;
        book.adopt(client, id, (side, price.atoms()), quantity == pair.quantity);
    }
    Ok(())
}

pub fn frames(pair: &Pair, command: Command) -> Vec<Value> {
    match command {
        Command::Cancel(ids) => ids.chunks(BATCH_SIZE).map(cancel).collect(),
        Command::Place { orders } => orders
            .chunks(BATCH_SIZE)
            .map(|chunk| place_frame(pair, chunk))
            .collect(),
    }
}

fn place_frame(pair: &Pair, chunk: &[(String, crate::ladder::Level)]) -> Value {
    let quantity = pair.quantity.to_decimal_string();
    let entries: Vec<_> = chunk
        .iter()
        .map(|(client, (side, price))| {
            json!({
                "margin_mode":"cross","symbol": pair.symbol, "side": side.name(), "client_order_id": client,
                "order_type": "limit", "time_in_force": "post_only",
                "price": AmountAtoms::from_atoms(*price).to_decimal_string(), "qty": quantity,
            })
        })
        .collect();
    json!({"type":"place_orders","batch_id":batch_id(chunk),"orders":entries})
}

// ORDERS_PLACED has a fixed 16-byte batch ID. Text client IDs have a zero
// numeric slot, so OMS preserves request order even for partial rejections.
fn batch_reply(books: &mut [Book], frame: &[u8]) -> Result<Option<Receipt>> {
    const HEADER: usize = 25;
    const ENTRY: usize = 24;
    ensure!(frame.len() >= HEADER, "short ORDERS_PLACED");
    let batch_id = std::str::from_utf8(&frame[1..17])?;
    let count = usize::from(u16::from_le_bytes([frame[17], frame[18]]));
    ensure!(
        frame.len() == HEADER + ENTRY * count,
        "invalid ORDERS_PLACED"
    );
    let Some(book) = books.iter_mut().find(|book| book.pending_batch(batch_id)) else {
        return Ok(None);
    };
    let mut results = Vec::with_capacity(count);
    let mut rejected = 0;
    for row in frame[HEADER..].chunks_exact(ENTRY) {
        let id = u64::from_le_bytes(row[8..16].try_into()?);
        let status = OrderStatus::from_code(row[16]).context("invalid batch status")?;
        ensure!(status.is_terminal() || id > 0, "missing order id");
        if status == OrderStatus::Rejected {
            rejected += 1;
        }
        results.push((id, status));
    }
    let sent = book.ack(batch_id, results)?;
    Ok(sent.map(|sent| Receipt::Ack {
        sent,
        accepted: count as u64 - rejected,
        rejected,
    }))
}

pub fn handle(books: &mut [Book], frame: &[u8]) -> Result<Option<Receipt>> {
    match ws_sbe::decode_msg_type(frame) {
        Some(ws_sbe::ORDER_UPDATE) => {
            let event = ws_sbe::decode_order_update(frame).context("invalid ORDER_UPDATE")?;
            let client = event.client_order_id.as_ref().map(|c| c.as_str());
            for book in books {
                if let Some(sent) = book.update(client, event.order_id, event.status) {
                    return Ok(Some(Receipt::OrderNew(sent)));
                }
            }
        }
        Some(ws_sbe::ORDERS_PLACED) => return batch_reply(books, frame),
        Some(ws_sbe::ERROR_MSG | ws_sbe::AUTH_ERROR) => bail!(
            "gateway error: {}",
            String::from_utf8_lossy(frame.get(2..).unwrap_or_default())
        ),
        _ => {}
    }
    Ok(None)
}
