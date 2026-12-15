/// Aeron channel and stream ID constants shared by all binaries.
///
/// Transport selection — AERON_TRANSPORT env var
/// ───────────────────────────────────────────────
///   ipc  (default) — shared memory, same machine, ~1–5μs RTT, stable
///   udp             — UDP sockets, simulates cross-machine production topology
///
/// Production topology (udp mode)
/// ───────────────────────────────
///   Engine machine  : exchange_engine  +  kline_service  +  beacon
///   Desk machine    : desk_server
///
/// For cross-machine deployment set ENGINE_HOST to the engine's IP.
/// On macOS, UDP loopback has unavoidable jitter (scheduler, BSD network stack).
/// For accurate UDP latency measurements, run on Linux with:
///   AERON_SENDER_IDLE_STRATEGY=noop AERON_RECEIVER_IDLE_STRATEGY=noop
///   ethtool -C <nic> rx-usecs 0 tx-usecs 0   (disable interrupt coalescing)

/// Aeron media driver directory.
/// Linux default: /dev/shm/aeron (tmpfs, zero disk I/O).
/// macOS default: /tmp/aeron (no /dev/shm on macOS).
/// Override with AERON_DIR env var.
pub fn aeron_dir() -> String {
    if let Ok(v) = std::env::var("AERON_DIR") {
        return v;
    }
    if cfg!(target_os = "linux") {
        "/dev/shm/aeron".to_string()
    } else {
        "/tmp/aeron".to_string()
    }
}

/// Keep AERON_DIR as a legacy constant for macOS builds that still use /tmp/aeron.
/// New code should call aeron_dir() instead.
pub const AERON_DIR: &str = "/tmp/aeron";

/// Resolve the engine host: ENGINE_HOST env var, defaulting to localhost.
fn engine_host() -> String {
    std::env::var("ENGINE_HOST").unwrap_or_else(|_| "localhost".to_string())
}

/// Build a channel URI for a given local port.
/// ipc mode  → "aeron:ipc"  (ignores port, same channel for all)
/// udp mode  → "aeron:udp?endpoint=<ENGINE_HOST>:<port>"
/// udp mode extras for cross-machine deployment:
///   ENGINE_HOST          unicast peer IP, or a multicast group (e.g.
///                        224.10.9.8) so leader + standby + both archives
///                        all receive the same stream;
///   AERON_UDP_INTERFACE  local interface spec appended as `|interface=…`
///                        — REQUIRED for multicast on multi-NIC hosts
///                        (e.g. 10.0.0.5/24).
fn channel(port: u16) -> String {
    match std::env::var("AERON_TRANSPORT").as_deref() {
        Ok("udp") => {
            let mut c = format!("aeron:udp?endpoint={}:{}", engine_host(), port);
            if let Ok(iface) = std::env::var("AERON_UDP_INTERFACE") {
                if !iface.is_empty() {
                    c.push_str("|interface=");
                    c.push_str(&iface);
                }
            }
            c
        }
        _ => "aeron:ipc".to_string(), // default: IPC
    }
}

// ── Per-channel accessors ──────────────────────────────────────────────────

/// Desk → Engine: NewOrder / CancelOrder (SBE)
/// Per-symbol streams start at ORDERS_STREAM_BASE (10000, 10001, 10002 …).
/// Stream 1 is kept as a legacy fallback for unknown symbols.
pub fn orders_channel() -> String {
    channel(20121)
}
pub const ORDERS_STREAM: i32 = 1; // legacy / unknown-symbol fallback
/// Per-symbol order streams: base + sorted index. They start at 10000 to
/// stay clear of the Aeron Archive's default stream ids (control and local
/// control 10, control response 20, recording events 30): with the old base
/// 10, an ArchivingMediaDriver's local control endpoint (`aeron:ipc`, stream
/// 10) subscribed to the first symbol's orders, logged each as a bad control
/// request and held back that order stream whenever the Archive thread
/// stalled, so order publishing timed out.
pub const ORDERS_STREAM_BASE: i32 = 10_000;

/// Deterministic stream ID for a given symbol.
/// Both desk_server (publisher) and exchange_engine (subscriber) call this function
/// so they always agree on which stream carries which symbol's orders.
/// Unknown symbols fall back to ORDERS_STREAM (1) so old single-engine deploys still work.
pub fn orders_stream_for_symbol(symbol: &str) -> i32 {
    if let Ok(symbols) = std::env::var("SYMBOLS") {
        let mut configured: Vec<&str> = symbols
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        configured.sort_unstable();
        configured.dedup();
        if let Some(index) = configured.iter().position(|s| *s == symbol) {
            return ORDERS_STREAM_BASE + index as i32;
        }
    }

    // Sorted alphabetically so the mapping is stable regardless of SYMBOLS env ordering.
    const TABLE: &[(&str, i32)] = &[
        ("BTC_USDT", ORDERS_STREAM_BASE),
        ("ETH_USDT", ORDERS_STREAM_BASE + 1),
        ("SOL_USDT", ORDERS_STREAM_BASE + 2),
    ];
    TABLE
        .iter()
        .find(|(s, _)| *s == symbol)
        .map(|(_, id)| *id)
        .unwrap_or(ORDERS_STREAM)
}

/// Engine → Desk: OrderUpdate (SBE)
pub fn order_update_channel() -> String {
    channel(20122)
}
pub const ORDER_UPDATE_STREAM: i32 = 2; // legacy single-desk stream
pub const ORDER_UPDATE_STREAM_BASE: i32 = 200; // sharded private updates: base + desk_id

/// Private response stream owned by one desk/counter.
///
/// New orders and cancels carry this stream id in their SBE request, so the
/// matching thread publishes private updates only to the desk that owns the
/// client session. This avoids broadcasting every private update to every desk.
pub fn order_update_stream_for_desk(desk_id: u16) -> i32 {
    ORDER_UPDATE_STREAM_BASE + desk_id as i32
}

/// Engine → Desk + kline_service: TradeNotification (SBE)
/// Multiple subscribers share the same Aeron media driver at /tmp/aeron,
/// so both receive every message from a single UDP socket.
pub fn trade_channel() -> String {
    channel(20123)
}
pub const TRADE_STREAM: i32 = 3;

/// Engine → Desk: depth snapshots (10-level / 50-level / 400-level on streams 4/5/6)
/// All three depth tiers share one channel; stream ID distinguishes the tier.
pub fn depth_channel() -> String {
    channel(20124)
}
pub const DEPTH_STREAM: i32 = 4;
pub const DEPTH50_STREAM: i32 = 5;
pub const LEVEL2_STREAM: i32 = 6;

/// Tracing checkpoint publisher → Beacon (GSL metrics)
/// Always IPC: the beacon runs co-located with the publisher.
/// 128 MiB terms: the tracing publisher is refused (and drops the checkpoint) once the beacon lags half a term.
pub const METRICS_CHANNEL: &str = "aeron:ipc?term-length=128m";
pub const METRICS_STREAM: i32 = 1001;

/// Desk → persistence consumers: `PersistEvent` (orders / accounts / trades
/// state changes). Subscribed by redis-writer and (later) pg-writer so
/// neither lives on the hot path. Always IPC — both writers co-locate with
/// desk-server.
pub const PERSIST_CHANNEL: &str = "aeron:ipc";
pub const PERSIST_STREAM: i32 = 30;

/// The single funding scheduler publishes each boundary to the OMS owners.
pub const OMS_FUNDING_STREAM: i32 = 20_200;

/// Desk ↔ Desk private forwarding for wrong-counter client sessions.
///
/// Commands are published to `COUNTER_FORWARD_CMD_STREAM_BASE + owner_desk_id`.
/// Owner desks process the request and publish binary WS frames back to
/// `COUNTER_FORWARD_RESP_STREAM_BASE + ingress_desk_id`.
pub fn counter_forward_channel() -> String {
    channel(20125)
}
pub const COUNTER_FORWARD_CMD_STREAM_BASE: i32 = 300;
pub const COUNTER_FORWARD_RESP_STREAM_BASE: i32 = 400;

#[inline]
pub fn counter_forward_cmd_stream_for_desk(desk_id: u16) -> i32 {
    COUNTER_FORWARD_CMD_STREAM_BASE + desk_id as i32
}

#[inline]
pub fn counter_forward_resp_stream_for_desk(desk_id: u16) -> i32 {
    COUNTER_FORWARD_RESP_STREAM_BASE + desk_id as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No stream of ours sits on an Aeron Archive default stream id, as
    /// read from the aeron-all 1.52.0 jar (AeronArchive.Configuration):
    /// control request 10 and local control 10 (`aeron:ipc?term-length=64k`),
    /// control response 20, recording events 30. The one exception is
    /// PERSIST_STREAM (30): it is on its own `aeron:ipc` channel while
    /// recording events are on `aeron:udp?control-mode=dynamic|control=localhost:8030`
    /// and disabled in every driver we start, so the two never meet.
    #[test]
    fn no_stream_of_ours_sits_on_an_archive_default() {
        const ARCHIVE_DEFAULTS: [i32; 3] = [10, 20, 30];
        let fixed = [
            ORDERS_STREAM,
            ORDER_UPDATE_STREAM,
            TRADE_STREAM,
            DEPTH_STREAM,
            DEPTH50_STREAM,
            LEVEL2_STREAM,
            METRICS_STREAM,
            OMS_FUNDING_STREAM,
            crate::aeron::journal::PERSIST_REPLAY_STREAM,
        ];
        for id in fixed {
            assert!(!ARCHIVE_DEFAULTS.contains(&id), "stream {id}");
        }
        assert_eq!(PERSIST_STREAM, 30, "the documented exception above");
        let ranges = [
            ORDERS_STREAM_BASE..ORDERS_STREAM_BASE + 1000,
            ORDERS_STREAM_BASE + crate::aeron::journal::ORDERS_REPLAY_STREAM_OFFSET
                ..ORDERS_STREAM_BASE + crate::aeron::journal::ORDERS_REPLAY_STREAM_OFFSET + 1000,
            ORDER_UPDATE_STREAM_BASE..ORDER_UPDATE_STREAM_BASE + 100,
            COUNTER_FORWARD_CMD_STREAM_BASE..COUNTER_FORWARD_CMD_STREAM_BASE + 100,
            COUNTER_FORWARD_RESP_STREAM_BASE..COUNTER_FORWARD_RESP_STREAM_BASE + 100,
        ];
        for range in ranges {
            assert!(
                ARCHIVE_DEFAULTS.iter().all(|id| !range.contains(id)),
                "{range:?}"
            );
        }
    }

    /// Env-var driven: run serially within this test (no other test in the
    /// workspace mutates AERON_TRANSPORT / AERON_UDP_INTERFACE).
    #[test]
    fn channel_udp_multicast_and_interface() {
        unsafe {
            std::env::set_var("AERON_TRANSPORT", "udp");
            std::env::set_var("ENGINE_HOST", "224.10.9.8");
            std::env::set_var("AERON_UDP_INTERFACE", "10.0.0.5/24");
        }
        assert_eq!(
            orders_channel(),
            "aeron:udp?endpoint=224.10.9.8:20121|interface=10.0.0.5/24"
        );
        unsafe {
            std::env::set_var("AERON_UDP_INTERFACE", "");
        }
        assert_eq!(orders_channel(), "aeron:udp?endpoint=224.10.9.8:20121");
        unsafe {
            std::env::remove_var("AERON_TRANSPORT");
            std::env::remove_var("ENGINE_HOST");
            std::env::remove_var("AERON_UDP_INTERFACE");
        }
        assert_eq!(orders_channel(), "aeron:ipc");
    }
}
