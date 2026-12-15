use std::{collections::HashSet, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use external_data::websocket::{Socket, send_text};
use fastwebsockets::OpCode;
use lightning_transport::wire::ws_sbe;
use tokio::time::{sleep, timeout};

use super::{Config, Credentials, PAGE_SIZE, RestOrder, open_orders, protocol};

pub(super) fn owned_ids(rows: Vec<RestOrder>) -> Result<Vec<u64>> {
    let full = rows.len() == PAGE_SIZE;
    let ids = rows
        .iter()
        .filter(|row| row.owned())
        .map(RestOrder::id)
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !full || !ids.is_empty(),
        "open orders truncated, cannot verify startup cleanup"
    );
    Ok(ids)
}

pub(super) fn on_reply(pending: &mut HashSet<u64>, frame: &[u8]) -> Result<()> {
    if ws_sbe::decode_msg_type(frame) == Some(ws_sbe::ORDER_UPDATE) {
        let update = ws_sbe::decode_order_update(frame).context("invalid ORDER_UPDATE")?;
        if update.status.is_terminal() {
            pending.remove(&update.order_id);
        }
    } else {
        protocol::handle(&mut [], frame)?;
    }
    Ok(())
}

async fn cancel_batch(socket: &mut Socket, ids: &[u64]) -> Result<()> {
    let mut pending: HashSet<_> = ids.iter().copied().collect();
    send_text(socket, &protocol::cancel(ids).to_string()).await?;
    while !pending.is_empty() {
        let frame = socket.read_frame().await?;
        match frame.opcode {
            OpCode::Binary => on_reply(&mut pending, &frame.payload)?,
            OpCode::Close => bail!("gateway closed during startup cleanup"),
            _ => {}
        }
    }
    Ok(())
}

// Requery after terminal reports: the gateway projection may lag, and
// removing a full page can reveal older orders on a previous symbol.
pub(super) async fn clear_orders(
    http: &reqwest::Client,
    cfg: &Config,
    credentials: &Credentials,
    socket: &mut Socket,
) -> Result<()> {
    let mut finished = HashSet::new();
    loop {
        let mut ids = owned_ids(open_orders(http, cfg, credentials, None).await?)?;
        if ids.is_empty() {
            return Ok(());
        }
        ids.retain(|id| !finished.contains(id));
        for batch in ids.chunks(crate::book::BATCH_SIZE) {
            timeout(Duration::from_secs(5), cancel_batch(socket, batch))
                .await
                .context("startup cancel timed out, reconnecting to recheck open orders")??;
        }
        finished.extend(ids);
        sleep(Duration::from_millis(50)).await;
    }
}
