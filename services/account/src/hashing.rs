use super::*;
use argon2::{Algorithm, Argon2, Params, Version, password_hash::PasswordHash};
use std::sync::OnceLock;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cost_limits_and_no_downgrade() {
        let mut cfg = Policy::default();
        assert!(cfg.build().is_ok());
        let old = PasswordHash::new("$argon2id$v=19$m=19456,t=2,p=1").unwrap();
        cfg.memory_kib = 32768;
        assert!(cfg.upgrades(&old));
        cfg.iterations = 1;
        assert!(cfg.build().is_err());
        assert!(!cfg.upgrades(&old));
        cfg.iterations = 2;
        cfg.slots = 0;
        assert!(cfg.build().is_err());
    }

    // Run one process per configuration. Warm up before measuring the bounded login verifier.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "explicit credential load benchmark"]
    async fn argon_load() {
        initialize().unwrap();
        let password = "Bench-Only9!Solar";
        let hash = identity::hash(password.into()).await.unwrap();
        assert!(
            identity::verify(password.into(), hash.clone())
                .await
                .unwrap()
        );
        for workers in [1, 8] {
            let start = std::time::Instant::now();
            let mut tasks = Vec::new();
            for _ in 0..workers {
                let h = hash.clone();
                tasks.push(tokio::spawn(async move {
                    let mut times = vec![];
                    for _ in 0..(128 / workers) {
                        let t = std::time::Instant::now();
                        assert!(identity::verify(password.into(), h.clone()).await.unwrap());
                        times.push(t.elapsed().as_micros());
                    }
                    times
                }));
            }
            let mut times = vec![];
            for task in tasks {
                times.extend(task.await.unwrap());
            }
            let elapsed = start.elapsed().as_secs_f64();
            times.sort_unstable();
            println!(
                "hash-bench memory_kib={} clients={workers} n={} verify_per_s={:.1} p50_us={} p99_us={}",
                policy().memory_kib,
                times.len(),
                times.len() as f64 / elapsed,
                times[63],
                times[126]
            );
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
    pub slots: usize,
    pub wait_ms: u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            memory_kib: 19456,
            iterations: 2,
            parallelism: 1,
            slots: 4,
            wait_ms: 2000,
        }
    }
}
impl Policy {
    fn build(&self) -> anyhow::Result<Argon2<'static>> {
        anyhow::ensure!(
            (19456..=1048576).contains(&self.memory_kib)
                && (2..=32).contains(&self.iterations)
                && (1..=16).contains(&self.parallelism)
                && (1..=1024).contains(&self.slots)
                && (1..=60000).contains(&self.wait_ms),
            "invalid Argon2id configuration"
        );
        let params = Params::new(self.memory_kib, self.iterations, self.parallelism, None)
            .map_err(|_| anyhow::anyhow!("invalid Argon2id costs"))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }
    fn upgrades(&self, hash: &PasswordHash<'_>) -> bool {
        let (Some(m), Some(t), Some(p)) = (
            hash.params.get_decimal("m"),
            hash.params.get_decimal("t"),
            hash.params.get_decimal("p"),
        ) else {
            return false;
        };
        self.memory_kib >= m
            && self.iterations >= t
            && self.parallelism >= p
            && (self.memory_kib > m || self.iterations > t || self.parallelism > p)
    }
}
static CONFIG: OnceLock<Policy> = OnceLock::new();
pub fn initialize() -> anyhow::Result<()> {
    let p: Policy = match std::env::var_os("ACCOUNT_ARGON2_CONFIG") {
        Some(file) => serde_json::from_slice(&std::fs::read(file)?)?,
        None => Policy::default(),
    };
    p.build()?;
    CONFIG
        .set(p)
        .map_err(|_| anyhow::anyhow!("Argon2 already configured"))
}
pub fn policy() -> &'static Policy {
    CONFIG.get_or_init(Policy::default)
}
pub fn hasher() -> Argon2<'static> {
    policy().build().expect("validated password policy")
}
pub fn upgrade(stored: &str) -> bool {
    stored.starts_with("$argon2id$")
        && PasswordHash::new(stored).is_ok_and(|hash| policy().upgrades(&hash))
}
