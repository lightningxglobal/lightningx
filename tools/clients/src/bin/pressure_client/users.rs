use super::*;

// ── Setup phase ──────────────────────────────────────────────────────────────

#[derive(Clone)]
pub(super) struct UserToken {
    pub(super) user_id: i64,
    pub(super) token: String,
}

pub(super) async fn ensure_user(
    http: &reqwest::Client,
    base_url: &str,
    idx: usize,
) -> anyhow::Result<UserToken> {
    let email = format!("pressure_{idx}@stress.test");
    let password = "pressure-secret-2026";

    // Try login first.
    let login = http
        .post(format!("{base_url}/api/auth/login"))
        .json(&json!({"email": &email, "password": password}))
        .send()
        .await?;
    let token: String;
    let user_id: i64;
    if login.status().is_success() {
        let body: Value = login.json().await?;
        token = body["token"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("login: no token"))?
            .to_string();
        user_id = body["user"]["id"]
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("login: no user.id"))?;
    } else {
        // Register on cold pool.
        let reg = http
            .post(format!("{base_url}/api/auth/register"))
            .json(&json!({"email": &email, "password": password}))
            .send()
            .await?;
        if !reg.status().is_success() {
            anyhow::bail!(
                "register failed: {} {}",
                reg.status(),
                reg.text().await.unwrap_or_default()
            );
        }
        let body: Value = reg.json().await?;
        token = body["token"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("register: no token"))?
            .to_string();
        user_id = body["user"]["id"]
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("register: no user.id"))?;
        // Fresh accounts: fund via /api/test-funds (10000 USDT).
        let _ = http
            .post(format!("{base_url}/api/test-funds"))
            .bearer_auth(&token)
            .send()
            .await;
    }
    transfer_to_trading(http, base_url, user_id, &token).await?;
    Ok(UserToken { user_id, token })
}

/// Move 10,000 USDT from the user's wallet into the trading account. A
/// wallet already emptied by an earlier run is only a warning; any other
/// failure fails this user's setup.
async fn transfer_to_trading(
    http: &reqwest::Client,
    base_url: &str,
    user_id: i64,
    token: &str,
) -> anyhow::Result<()> {
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let client_transfer_id = format!(
        "pressure-{user_id}-{}-{}",
        std::process::id(),
        started.as_secs()
    );
    let resp = http
        .post(format!("{base_url}/api/transfers"))
        .bearer_auth(token)
        .json(&json!({
            "direction": "to_trading",
            "amount": "10000",
            "client_transfer_id": client_transfer_id,
        }))
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        anyhow::bail!("transfer {client_transfer_id} failed: {status} {text}");
    }
    let body: Value = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("transfer {client_transfer_id}: {e}: {status} {text}"))?;
    match body["status"].as_str() {
        Some("pending" | "done") => Ok(()),
        Some("rejected") if body["reject_reason"] == "insufficient_funding" => {
            warn!("transfer {client_transfer_id} rejected: wallet has too little");
            Ok(())
        }
        _ => anyhow::bail!("transfer {client_transfer_id} failed: {status} {body}"),
    }
}

/// Read PRESSURE_TOKENS_CSV (lines `user_id,idx`), self-sign JWT for each
/// using the desk-server's hardcoded JWT_SECRET — bypasses HTTP login
/// entirely. Drops setup for 400K users from ~10 min (bcrypt-bound) to
/// ~10 s (local HMAC-SHA256 signing).
pub(super) fn setup_users_from_csv(
    cfg: &Config,
    path: &str,
) -> anyhow::Result<Arc<Vec<UserToken>>> {
    use jsonwebtoken::{EncodingKey, Header, encode};
    use serde::Serialize;
    #[derive(Serialize)]
    struct Claims {
        sub: i64,
        email: String,
        exp: usize,
    }
    // Matches src/desk/user_service.rs::JWT_SECRET — hardcoded there, not
    // env-derived, so the stress client must use the same bytes.
    const JWT_SECRET: &[u8] = b"exchange_jwt_secret_change_in_prod";
    let exp = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        + 86400) as usize;
    let key = EncodingKey::from_secret(JWT_SECRET);
    let header = Header::default();

    info!(
        "setup: loading user→id map from {path}, self-signing tokens for {} users at offset {}…",
        cfg.users, cfg.user_offset,
    );
    let started = Instant::now();
    let raw = std::fs::read_to_string(path)?;
    let mut rows: Vec<(usize, i64)> = Vec::with_capacity(raw.lines().count());
    for line in raw.lines() {
        let mut it = line.split(',');
        let uid: i64 = it
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("bad CSV row: {line}"))?;
        let idx: usize = it
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("bad CSV row: {line}"))?;
        rows.push((idx, uid));
    }
    rows.sort_unstable_by_key(|(idx, _)| *idx);

    let mut users = Vec::with_capacity(cfg.users);
    let selected: Vec<(usize, i64)> = if let Some(owner_shard) = cfg.owner_shard {
        rows.into_iter()
            .filter(|(_, uid)| (*uid as u64 % cfg.owner_shard_count as u64) as u16 == owner_shard)
            .skip(cfg.user_offset)
            .take(cfg.users)
            .collect()
    } else {
        rows.into_iter()
            .filter(|(idx, _)| *idx >= cfg.user_offset)
            .take(cfg.users)
            .collect()
    };
    if selected.len() < cfg.users {
        anyhow::bail!(
            "CSV selected {} users, need {} (owner_shard={:?} offset={})",
            selected.len(),
            cfg.users,
            cfg.owner_shard,
            cfg.user_offset
        );
    }

    for (idx, user_id) in selected {
        let email = format!("pressure_{idx}@stress.test");
        let claims = Claims {
            sub: user_id,
            email,
            exp,
        };
        let token = encode(&header, &claims, &key)?;
        users.push(UserToken { user_id, token });
    }
    info!(
        "setup: {} users via CSV+self-sign in {:?}",
        users.len(),
        started.elapsed()
    );
    Ok(Arc::new(users))
}

pub(super) async fn setup_users(cfg: &Config) -> anyhow::Result<Arc<Vec<UserToken>>> {
    // Fast path: pre-built CSV + local JWT sign. Used for 400K+ load tests
    // where HTTP register/login would dominate setup time.
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(64)
        .build()?;
    use futures::stream::{FuturesUnordered, StreamExt};
    let parallel = env_usize("PRESSURE_SETUP_PARALLEL", 32).max(1);

    if let Ok(path) = std::env::var("PRESSURE_TOKENS_CSV") {
        // The self-signed tokens are bearer tokens too: fund each user's
        // trading account the same way, dropping a user whose transfer fails
        // as ensure_user does.
        let loaded = setup_users_from_csv(cfg, &path)?;
        let started = Instant::now();
        let funded: Vec<UserToken> = futures::stream::iter(loaded.iter().cloned())
            .map(|u| {
                let http = &http;
                async move {
                    match transfer_to_trading(http, &cfg.base_url, u.user_id, &u.token).await {
                        Ok(()) => Some(u),
                        Err(e) => {
                            warn!("user {}: {e}", u.user_id);
                            None
                        }
                    }
                }
            })
            .buffer_unordered(parallel)
            .filter_map(|u| async move { u })
            .collect()
            .await;
        info!(
            "setup: funded {} / {} CSV users in {:?}",
            funded.len(),
            loaded.len(),
            started.elapsed()
        );
        return Ok(Arc::new(funded));
    }

    info!(
        "setup: ensuring {} test users at offset {}…",
        cfg.users, cfg.user_offset
    );
    let started = Instant::now();
    let mut users = Vec::with_capacity(cfg.users);

    // Run setup in bounded parallel batches; this is outside the measured
    // WebSocket path.
    let mut pending: FuturesUnordered<_> = (0..parallel.min(cfg.users))
        .map(|i| ensure_user(&http, &cfg.base_url, cfg.user_offset + i))
        .collect();
    let mut next_idx = parallel.min(cfg.users);

    while let Some(res) = pending.next().await {
        match res {
            Ok(u) => users.push(u),
            Err(e) => warn!("ensure_user failed: {e}"),
        }
        if next_idx < cfg.users {
            pending.push(ensure_user(
                &http,
                &cfg.base_url,
                cfg.user_offset + next_idx,
            ));
            next_idx += 1;
        }
        if users.len() % 1000 == 0 && users.len() > 0 {
            info!("  setup: {} / {} users ready", users.len(), cfg.users);
        }
    }
    info!(
        "setup: {} users in {:?} ({:.0} users/s)",
        users.len(),
        started.elapsed(),
        users.len() as f64 / started.elapsed().as_secs_f64()
    );
    Ok(Arc::new(users))
}
