use super::*;

pub(super) fn ws_place_profile_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("WS_PLACE_PROFILE")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

pub(super) fn ws_push_bal_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("WS_PUSH_BAL")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

pub(super) fn ws_inline_order_submitted_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("WS_INLINE_ORDER_SUBMITTED")
            .map(|v| v == "1")
            .unwrap_or(false)
    })
}

pub(super) fn ws_personal_queue_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("WS_PERSONAL_QUEUE_CAP")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096)
    })
}

pub(super) fn aeron_cmd_latency_cap() -> Option<usize> {
    static CAP: OnceLock<Option<usize>> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("AERON_CMD_LATENCY_CAP")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&v| v > 0)
    })
}
