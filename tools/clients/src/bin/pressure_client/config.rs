pub(super) fn env_usize(k: &str, default: usize) -> usize {
    std::env::var(k)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}
pub(super) fn env_f64(k: &str, default: f64) -> f64 {
    std::env::var(k)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}
pub(super) fn env_string(k: &str, default: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| default.to_string())
}

pub(super) fn default_run_id() -> String {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    let mut buf = [0u8; 13];
    let mut n = micros;
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        let digit = (n % 36) as u8;
        buf[i] = if digit < 10 {
            b'0' + digit
        } else {
            b'a' + (digit - 10)
        };
        n /= 36;
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0").to_string()
}

pub(super) struct Config {
    pub(super) users: usize,
    pub(super) conns: usize,
    pub(super) ops_per_sec: f64,
    pub(super) duration_s: u64,
    pub(super) ramp_s: u64,
    pub(super) base_url: String,
    pub(super) user_offset: usize,
    pub(super) symbol: String,
    pub(super) price: f64,
    pub(super) qty: f64,
    pub(super) run_id: String,
    pub(super) owner_shard: Option<u16>,
    pub(super) owner_shard_count: u16,
    /// Comma-separated list of source IPs to bind each connection's
    /// socket to. With multiple loopback aliases (127.0.0.1, 127.0.0.2,
    /// …) we can scale past the single-IP ~16K ephemeral-port cap on
    /// macOS. Empty → kernel picks (default 127.0.0.1).
    pub(super) source_ips: Vec<std::net::IpAddr>,
}

impl Config {
    pub(super) fn from_env() -> Self {
        Self {
            users: env_usize("PRESSURE_USERS", 10_000),
            conns: env_usize("PRESSURE_CONNS", 5_000),
            ops_per_sec: env_f64("PRESSURE_OPS_PER_SEC", 0.2),
            duration_s: env_usize("PRESSURE_DURATION_S", 60) as u64,
            ramp_s: env_usize("PRESSURE_RAMP_S", 30) as u64,
            base_url: env_string("PRESSURE_BASE_URL", "http://localhost:4003"),
            user_offset: env_usize("PRESSURE_USER_OFFSET", 0),
            symbol: env_string("PRESSURE_SYMBOL", "BTC_USDT"),
            // Default price 5000 × qty 0.001 = $5 notional (BTC_USDT
            // min_notional is $5). Far below market (~74k) → orders rest
            // without filling, won't affect MM quotes.
            price: env_f64("PRESSURE_PRICE", 5000.0),
            qty: env_f64("PRESSURE_QTY", 0.001),
            run_id: std::env::var("PRESSURE_RUN_ID").unwrap_or_else(|_| default_run_id()),
            owner_shard: std::env::var("PRESSURE_OWNER_SHARD")
                .ok()
                .and_then(|s| s.parse::<u16>().ok()),
            owner_shard_count: std::env::var("PRESSURE_OWNER_SHARD_COUNT")
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|&v| v > 0)
                .unwrap_or_else(lightning_domain::counter_shard::counter_shard_count),
            source_ips: env_string("PRESSURE_SOURCE_IPS", "")
                .split(',')
                .filter_map(|s| {
                    let s = s.trim();
                    if s.is_empty() {
                        None
                    } else {
                        s.parse::<std::net::IpAddr>().ok()
                    }
                })
                .collect(),
        }
    }
}
