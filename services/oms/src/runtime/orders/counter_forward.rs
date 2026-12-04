use super::*;

pub(crate) fn order_meta_from_forward(
    meta: CounterForwardOrderMeta,
) -> lightning_transport::OrderMeta {
    let symbol = meta.symbol;
    let side = meta.side;
    let order_type = meta.order_type;
    let price = meta.price;
    let qty = meta.qty;
    let freeze_price = meta.freeze_price;
    let initial_margin_atoms = meta.initial_margin_atoms;
    lightning_transport::OrderMeta {
        user_id: meta.user_id,
        symbol,
        side,
        order_type,
        price: if price > 0.0 { Some(price) } else { None },
        qty,
        client_order_id: meta.client_order_id_string(),
        freeze_price,
        initial_margin_atoms,
        provisional_persisted: false,
        first_reply_slot: None,
        liq_price_ticks: 0,
    }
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
