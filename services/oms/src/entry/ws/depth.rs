use super::*;

/// Broadcast the last depth snapshot for the given symbol.
pub fn broadcast_depth_pub(state: &AppState, symbol: &str) {
    if let Some(depth_bytes) = state.last_depth.get(symbol) {
        // last_depth stores SBE bytes — send directly.
        state.market_fanout.send_bytes(depth_bytes.clone());
    }
}
