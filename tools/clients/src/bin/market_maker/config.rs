use super::*;

// ── Configuration ─────────────────────────────────────────────────────────────

pub(super) fn exchange_url() -> String {
    std::env::var("EXCHANGE_URL").unwrap_or_else(|_| "http://localhost:4003".to_string())
}

pub(super) fn exchange_ws_url() -> String {
    let base = exchange_url();
    if base.starts_with("https://") {
        format!("{}/ws", base.replacen("https://", "wss://", 1))
    } else {
        format!("{}/ws", base.replacen("http://", "ws://", 1))
    }
}

pub(super) const BINANCE_WS_BASE: &str = "wss://fstream.binance.com/ws";
/// API key sent to the exchange WS on every connect. Configure via ROBOT_API_KEY env var.
pub(super) fn robot_api_key() -> String {
    std::env::var("ROBOT_API_KEY").unwrap_or_else(|_| "robot_ak_2026_lightningx".to_string())
}
/// Binance depth stream to mirror. Default is `depth20@100ms` for the dev box
/// (full 20-level mirror at 10 Hz). On EC2 t3.small the resulting ~1200 DB
/// ops/s blows the desk-server connection pool, so prod overrides to a slower
/// cadence (e.g. `btcusdt@depth5@500ms` → ~50 ops/s).
pub(super) fn binance_stream() -> String {
    std::env::var("BINANCE_STREAM").unwrap_or_else(|_| "btcusdt@depth20@100ms".to_string())
}
/// How long to wait for cancel confirmations before forcing placement (engine-restart safety).
pub(super) const CANCEL_TIMEOUT: Duration = Duration::from_millis(800);

/// Per-symbol quoting parameters. This MM mirrors Binance depth verbatim
/// (price + qty per level) — there is no spread, skew, or qty munging.
/// The Binance stream is configured via the `BINANCE_STREAM` env var
/// (see `binance_stream()`); the symbol field is our internal exchange
/// symbol and `max_position` is the hard inventory safety stop.
pub(super) struct SymbolConfig {
    /// Our exchange symbol (e.g. "BTC_USDT").
    pub(super) symbol: &'static str,
    /// Hard position limit (base currency, both long and short).
    pub(super) max_position: f64,
}

pub(super) const SYMBOLS: &[SymbolConfig] = &[SymbolConfig {
    symbol: "BTC_USDT",
    max_position: 5.0,
}];
