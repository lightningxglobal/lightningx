use super::*;

/// The order meta of a forwarded order; `None` when its terms carry a code
/// this build does not know.
pub(crate) fn order_meta_from_forward(
    meta: CounterForwardOrderMeta,
    side: Side,
) -> Option<lightning_transport::OrderMeta> {
    let terms = meta.terms()?;
    let symbol = meta.symbol;
    let price = meta.price;
    let qty = meta.qty;
    let freeze_price = meta.freeze_price;
    let initial_margin_atoms = meta.initial_margin_atoms;
    Some(lightning_transport::OrderMeta {
        user_id: meta.user_id,
        symbol,
        side,
        terms,
        created_at_ms: meta.created_at_ms,
        parent_order_id: None,
        price: if price > 0.0 { Some(price) } else { None },
        qty,
        client_order_id: meta.client_order_id_string(),
        freeze_price,
        initial_margin_atoms,
        provisional_persisted: false,
        first_reply_slot: None,
        liq_price_ticks: 0,
    })
}

pub(crate) fn log_counter_forward_publish_failure(counter: &AtomicU64, path: &str) {
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n % 10_000 == 0 {
        tracing::warn!("counter-forward publish failed: path={path} total={n}");
    }
}

pub(crate) fn new_counter_forward_publisher_with_retry(
    client: Arc<AeronClient>,
    channel: &str,
    stream: i32,
    label: &str,
) -> CounterForwardPublisher {
    let mut attempts = 0u32;
    loop {
        match CounterForwardPublisher::new(client.clone(), channel, stream) {
            Ok(pub_) => return pub_,
            Err(e) => {
                attempts += 1;
                if attempts == 1 || attempts % 100 == 0 {
                    tracing::warn!(
                        "counter-forward publisher registration retry: label={} stream={} attempts={} error={}",
                        label,
                        stream,
                        attempts,
                        e
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

pub(crate) fn counter_forward_debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("COUNTER_FORWARD_DEBUG")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    })
}
