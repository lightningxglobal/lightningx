use super::*;
use aeron_wrapper::{ExclusivePublisher, Pub};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::sync::atomic::Ordering;

pub(super) fn slot_stream(orders: i32, slot: usize) -> i32 { -2 * orders - slot as i32 }

/// While held, the OMS subscription stays open. Aeron's bounded term buffers
/// preserve arrivals and apply ordinary backpressure if the handoff outlasts them.
pub(super) fn run(
    client: Arc<AeronClient>, mut sub: AeronOrderSubscriber<wal::OrderBody>, pubs: [ExclusivePublisher; 2],
    history: u64, mut wal: wal::InputWal, endpoint: control::Endpoint,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> Result<()> {
    let mut seq = 0;
    let mut active = None;
    let mut previous = None;
    let mut epoch = 0u64;
    let mut pending = None;
    loop {
        client.do_work();
        endpoint.serve(|req| {
            match req["cmd"].as_str() {
                Some("hold") => {
                    ensure!(req["epoch"].as_u64() == Some(epoch), "stale ingress epoch");
                    ensure!(pending.is_none(), "active worker has an outstanding delivery");
                    if active.is_some() { previous = active.take(); }
                }
                Some("resume") => {
                    let owner = match req["slot"].as_str() {
                        Some("a") => Some(0), Some("b") => Some(1), _ => anyhow::bail!("invalid slot"),
                    };
                    ensure!(req["epoch"] == epoch && (active == owner || (active.is_none() && previous == owner)),
                        "cannot resume a different writer");
                    active = owner;
                }
                Some("release") => {
                    let next = req["epoch"].as_u64().context("missing epoch")?;
                    let slot = match req["slot"].as_str() {
                        Some("a") => 0, Some("b") => 1, _ => anyhow::bail!("invalid slot"),
                    };
                    if active != Some(slot) || epoch != next {
                        ensure!(active.is_none() && next == epoch + 1 && req["cut"].as_u64() == Some(seq),
                            "ingress release conflicts with current cut");
                        ensure!(pubs[slot].is_connected(), "active worker is disconnected");
                        previous = None;
                        active = Some(slot);
                        epoch = next;
                    }
                }
                Some("status") => (),
                _ => anyhow::bail!("unknown ingress command"),
            }
            Ok(json!({"seq": seq, "durable": wal.durable_through(), "epoch": epoch,
                "pending":pending.is_some(), "active": active.map(|slot| ["a", "b"][slot]), "history": history}))
        });
        if stop.load(Ordering::Acquire) && !sub.has_pending() && pending.is_none() { break; }
        let Some(slot) = active else {
            if stop.load(Ordering::Acquire) { break; }
            std::hint::spin_loop(); continue;
        };
        for _ in 0..256 {
            if pending.is_none() {
                if !wal.has_capacity()? { break; }
                let Some(body) = sub.poll_frame() else { break };
                seq += 1;
                let frame = body.sequenced(seq, now_ns());
                wal.append_frame(seq, frame)?;
                pending = Some(frame);
            }
            let frame = pending.as_ref().unwrap();
            if !replica::send(&pubs[slot], history, frame) { break; }
            replica::send(&pubs[1-slot], history, frame);
            pending = None;
            if stop.load(Ordering::Relaxed) && !sub.has_pending() { break; }
        }
    }
    ensure!(wal.finish()? == seq, "ingress WAL shutdown endpoint");
    Ok(())
}
