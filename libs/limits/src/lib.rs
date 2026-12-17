use anyhow::{Result, ensure};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};
mod live;
pub use live::*;
pub mod control;
#[cfg(test)]
mod tests;

#[derive(Default)]
struct Addresses {
    exact: HashSet<IpAddr>,
    nets: Vec<ipnet::IpNet>,
}
impl Addresses {
    fn compile(list: Vec<String>) -> Result<Self> {
        let mut set = Self::default();
        for s in list {
            if let Ok(ip) = s.parse::<IpAddr>() {
                set.exact.insert(ip.to_canonical());
            } else {
                let net = s.parse::<ipnet::IpNet>()?;
                if let ipnet::IpNet::V6(v6) = net
                    && let Some(v4) = v6.addr().to_ipv4_mapped()
                {
                    ensure!(v6.prefix_len() >= 96, "invalid mapped prefix");
                    set.nets
                        .push(ipnet::IpNet::new(v4.into(), v6.prefix_len() - 96)?);
                } else {
                    set.nets.push(net);
                }
            }
        }
        Ok(set)
    }
    fn contains(&self, ip: IpAddr) -> bool {
        self.exact.contains(&ip) || self.nets.iter().any(|net| net.contains(&ip))
    }
}
pub fn key_id(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    orders_10s: u32,
    orders_60s: u32,
}
impl Rate {
    fn validate(self) -> Result<Self> {
        ensure!(
            self.orders_10s > 0 && self.orders_60s > 0,
            "limits must be positive"
        );
        Ok(self)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Override {
    user_id: i64,
    orders_10s: u32,
    orders_60s: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rates {
    enabled: bool,
    default: Rate,
    #[serde(default)]
    tiers: HashMap<String, Rate>,
    #[serde(default)]
    user_tiers: HashMap<i64, String>,
    #[serde(default)]
    overrides: Vec<Override>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    #[serde(default)]
    trusted_proxies: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
    #[serde(default)]
    users: HashMap<i64, Vec<String>>,
    #[serde(default)]
    keys: HashMap<String, Vec<String>>,
    #[serde(default)]
    order_rate_limit: Option<Rates>,
    cancel_rate_limit: Option<Rates>,
    cancel_all_rate_limit: Option<Rates>,
    connections: Option<Connections>,
}
#[derive(Default)]
pub struct Policy {
    pub version: u64,
    trusted: Addresses,
    deny: Addresses,
    users: HashMap<i64, Addresses>,
    keys: HashMap<String, Addresses>,
    orders: Quota,
    cancels: Quota,
    all: Quota,
    connections: Option<Connections>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connections {
    pub login_timeout_secs: u32,
    pub login_attempts: u32,
    pub private_changes_10s: u32,
    pub public_changes_10s: u32,
}

#[derive(Default)]
struct Quota {
    default: Option<Rate>,
    rates: FxHashMap<i64, Rate>,
}
impl Policy {
    pub fn parse(json: &str) -> Result<Self> {
        let doc: Document = serde_json::from_str(json)?;
        ensure!(doc.version > 0, "missing version");
        let mut p = Policy {
            version: doc.version,
            trusted: Addresses::compile(doc.trusted_proxies)?,
            deny: Addresses::compile(doc.deny)?,
            ..Default::default()
        };
        for (u, v) in doc.users {
            ensure!(u > 0, "invalid uid");
            p.users.insert(u, Addresses::compile(v)?);
        }
        for (k, v) in doc.keys {
            ensure!(
                k.len() == 64
                    && k.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "expected lowercase sha256"
            );
            p.keys.insert(k, Addresses::compile(v)?);
        }
        if let Some(c) = doc.connections {
            ensure!(c.login_timeout_secs > 0 && c.login_attempts > 0 &&
                c.private_changes_10s > 0 && c.public_changes_10s > 0, "invalid connection limits");
        }
        p.connections = doc.connections;
        p.orders = Quota::compile(doc.order_rate_limit)?;
        p.cancels = Quota::compile(doc.cancel_rate_limit)?;
        p.all = Quota::compile(doc.cancel_all_rate_limit)?;
        Ok(p)
    }
    pub fn enabled(&self) -> bool {
        self.orders.default.is_some()
    }
    fn source(&self, peer: IpAddr, h: &axum::http::HeaderMap) -> Option<IpAddr> {
        let peer = peer.to_canonical();
        if !self.trusted.contains(peer) {
            return Some(peer);
        }
        let mut ips = h.get_all("x-real-ip").iter();
        let ip = ips.next()?.to_str().ok()?.parse::<IpAddr>().ok()?;
        ips.next().is_none().then_some(ip.to_canonical())
    }
    fn allows(&self, ip: IpAddr, user: Option<i64>, key: Option<&str>) -> bool {
        let ip = ip.to_canonical();
        !self.deny.contains(ip)
            && user
                .and_then(|u| self.users.get(&u))
                .is_none_or(|s| s.contains(ip))
            && key
                .and_then(|k| self.keys.get(k))
                .is_none_or(|s| s.contains(ip))
    }
}

impl Quota {
    fn compile(input: Option<Rates>) -> Result<Self> {
        let mut p = Self::default();
        if let Some(r) = input {
            r.default.validate()?;
            if r.enabled {
                p.default = Some(r.default);
            }
            for t in r.tiers.values() {
                t.validate()?;
            }
            for (u, t) in r.user_tiers {
                ensure!(u > 0, "invalid uid");
                p.rates.insert(
                    u,
                    *r.tiers
                        .get(&t)
                        .ok_or_else(|| anyhow::anyhow!("unknown tier"))?,
                );
            }
            let mut seen = HashSet::new();
            for o in r.overrides {
                ensure!(
                    o.user_id > 0 && seen.insert(o.user_id),
                    "invalid or duplicate override"
                );
                p.rates.insert(
                    o.user_id,
                    Rate {
                        orders_10s: o.orders_10s,
                        orders_60s: o.orders_60s,
                    }
                    .validate()?,
                );
            }
        }
        Ok(p)
    }

    #[inline]
    fn rate(&self, user: i64) -> Option<Rate> {
        let default = self.default?;
        Some(self.rates.get(&user).copied().unwrap_or(default))
    }
}

#[derive(Default, Deserialize, Serialize, Clone, Copy)]
struct Window {
    short: u32,
    long: u32,
    a: u32,
    b: u32,
}
impl Window {
    #[inline]
    fn take(&mut self, now: u64, n: u32, r: Rate) -> bool {
        let short = (now / 10) as u32;
        let long = (now / 60) as u32;
        if short > self.short {
            self.short = short;
            self.a = 0;
        }
        if long > self.long {
            self.long = long;
            self.b = 0;
        }
        let short_full = n > r.orders_10s.saturating_sub(self.a);
        let long_full = n > r.orders_60s.saturating_sub(self.b);
        if short_full || long_full {
            live::count_denied(short_full, long_full);
            return false;
        }
        self.a += n;
        self.b += n;
        true
    }
}
#[derive(Default, Serialize, Deserialize)]
pub struct Book(FxHashMap<i64, Usage>);

// Keep the original order fields at the top level for planned handoffs.
#[derive(Default, Serialize, Deserialize)]
struct Usage {
    #[serde(flatten)]
    orders: Window,
    #[serde(default)]
    cancel: Window,
    #[serde(default)]
    cancel_all: Window,
}
impl Book {
    #[inline]
    pub fn admit(&mut self, p: &Policy, uid: i64, n: u32, now: u64) -> bool {
        let Some(rate) = p.orders.rate(uid) else { return true };
        self.0.entry(uid).or_default().orders.take(now, n, rate)
    }

    #[inline]
    pub fn cancel(&mut self, p: &Policy, uid: i64, n: u32, now: u64, all: bool) -> Option<bool> {
        let rate = if all { &p.all } else { &p.cancels }.rate(uid)?;
        let usage = self.0.entry(uid).or_default();
        let window = if all { &mut usage.cancel_all } else { &mut usage.cancel };
        Some(window.take(now, n, rate))
    }

    pub fn partition(self, n: usize, index: impl Fn(i64) -> usize) -> Vec<Self> {
        let mut parts: Vec<_> = (0..n).map(|_| Self::default()).collect();
        for (u, w) in self.0 {
            parts[index(u)].0.insert(u, w);
        }
        parts
    }
    pub fn extend_owned(&mut self, other: Self, owns: impl Fn(i64) -> bool) -> Result<()> {
        for (u, w) in other.0 {
            if owns(u) {
                ensure!(self.0.insert(u, w).is_none(), "duplicate counter");
            }
        }
        Ok(())
    }
}
