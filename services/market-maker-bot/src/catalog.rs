use anyhow::{Result, ensure};
use lightning_domain::money::{AMOUNT_SCALE, AmountAtoms};
use serde::Deserialize;
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone)]
pub struct Market(watch::Sender<Option<Grid>>);

impl Default for Market {
    fn default() -> Self {
        Self(watch::channel(None).0)
    }
}

impl Market {
    pub fn grid(&self) -> Option<Grid> {
        *self.0.borrow()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub tick: i64,
    min_price: i64,
    max_price: i64,
    step: i64,
    min_qty: i64,
    max_qty: i64,
    min_value: i64,
    max_value: i64,
}

impl Grid {
    pub fn allows(&self, price: i64, qty: i64) -> bool {
        let value = i128::from(price) * i128::from(qty);
        let scale = i128::from(AMOUNT_SCALE);
        (self.min_price..=self.max_price).contains(&price)
            && price % self.tick == 0
            && (self.min_qty..=self.max_qty).contains(&qty)
            && qty % self.step == 0
            && value >= i128::from(self.min_value) * scale
            && value <= i128::from(self.max_value) * scale
    }
}

#[derive(Deserialize)]
struct Snapshot {
    version: u64,
    instruments: Vec<Instrument>,
}

#[derive(Deserialize)]
struct Instrument {
    symbol: String,
    instrument_id: u16,
    lifecycle: String,
    trading_mode: String,
    rules: Option<Rules>,
}

#[derive(Deserialize)]
struct Rules {
    tick_size: String,
    min_price: String,
    max_price: Option<String>,
    limit_qty_step: String,
    limit_min_qty: String,
    limit_max_qty: Option<String>,
    min_notional: Option<String>,
    max_notional: Option<String>,
    allowed_order_types: Option<u32>,
    allowed_limit_tifs: Option<u32>,
}

impl Rules {
    fn grid(&self) -> Option<Grid> {
        // The public protocol does not yet define bit positions.
        if self.allowed_order_types.is_some() || self.allowed_limit_tifs.is_some() {
            return None;
        }
        let atoms = |s: &str| {
            AmountAtoms::from_decimal_str(s)
                .ok()
                .map(|a| a.atoms())
                .filter(|n| *n > 0)
        };
        let max = |s: &Option<String>| s.as_deref().map_or(Some(i64::MAX), atoms);
        Some(Grid {
            tick: atoms(&self.tick_size)?,
            min_price: atoms(&self.min_price)?,
            max_price: max(&self.max_price)?,
            step: atoms(&self.limit_qty_step)?,
            min_qty: atoms(&self.limit_min_qty)?,
            max_qty: max(&self.limit_max_qty)?,
            min_value: match &self.min_notional {
                Some(n) => AmountAtoms::from_decimal_str(n)
                    .ok()
                    .filter(|n| n.atoms() >= 0)?
                    .atoms(),
                None => 0,
            },
            max_value: max(&self.max_notional)?,
        })
    }
}

struct Target {
    symbol: String,
    id: Option<u16>,
    market: Market,
}

impl Target {
    fn apply(&mut self, snapshot: Option<&Snapshot>) {
        let grid = snapshot.and_then(|s| {
            let i = s.instruments.iter().find(|i| i.symbol == self.symbol)?;
            if i.instrument_id == 0
                || *self.id.get_or_insert(i.instrument_id) != i.instrument_id
                || i.lifecycle != "LISTED"
                || i.trading_mode != "OPEN"
            {
                return None;
            }
            i.rules.as_ref()?.grid()
        });
        if self.market.grid() != grid {
            tracing::info!(symbol = %self.symbol, enabled = grid.is_some(), "public trading rules changed");
            self.market.0.send_replace(grid);
        }
    }
}

pub fn subscribe(origin: &str, pairs: Vec<(String, Market)>) -> Result<()> {
    let url = reqwest::Url::parse(origin)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected public gateway HTTP origin"
    );
    let url = url.join("/api/pub/v1/instruments")?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()?;
    let mut targets: Vec<_> = pairs
        .into_iter()
        .map(|(symbol, market)| Target {
            symbol,
            market,
            id: None,
        })
        .collect();
    tokio::spawn(async move {
        let mut version = 0;
        loop {
            let result: Result<Snapshot> = async {
                let s: Snapshot = client
                    .get(url.clone())
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                ensure!(
                    s.version > 0 && s.version >= version,
                    "public catalog version regressed"
                );
                Ok(s)
            }
            .await;
            if let Ok(s) = &result {
                version = s.version;
            }
            for target in &mut targets {
                target.apply(result.as_ref().ok());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    Ok(())
}

#[cfg(test)]
fn sample() -> Snapshot {
    serde_json::from_value(serde_json::json!({"version":1,"instruments":[{
        "instrument_id":1,"symbol":"BTC_USDT","lifecycle":"LISTED","trading_mode":"OPEN",
        "rules":{"tick_size":"0.01","min_price":"0.01","limit_qty_step":"0.000001",
                 "limit_min_qty":"0.000001","min_notional":"0.01"}
    }]}))
    .unwrap()
}

#[cfg(test)]
pub fn test_market() -> Market {
    let mut target = Target {
        symbol: "BTC_USDT".into(),
        market: Market::default(),
        id: None,
    };
    target.apply(Some(&sample()));
    target.market
}

#[test]
fn public_updates_control_quotes() {
    let mut s = sample();
    let mut target = Target {
        symbol: "BTC_USDT".into(),
        market: Market::default(),
        id: None,
    };
    let mut update = |snapshot: Option<&Snapshot>| {
        target.apply(snapshot);
        target.market.grid()
    };
    let grid = update(Some(&s)).unwrap();
    assert!(grid.allows(100_000_000, 1_000_000));
    assert!(!grid.allows(100_000_001, 1_000_000));
    assert!(!grid.allows(100_000_000, 1));
    assert!(!grid.allows(100_000_000, 100));
    for mode in ["HALTED", "CLOSE_ONLY"] {
        s.instruments[0].trading_mode = mode.into();
        assert!(update(Some(&s)).is_none());
    }
    assert!(update(None).is_none());
    s.instruments[0].trading_mode = "OPEN".into();
    let r = s.instruments[0].rules.as_mut().unwrap();
    r.tick_size = "0.5".into();
    r.allowed_limit_tifs = Some(2);
    r.min_notional = Some("0".into());
    r.max_notional = Some("1".into());
    assert!(update(Some(&s)).is_none());
    s.instruments[0].rules.as_mut().unwrap().allowed_limit_tifs = None;
    let grid = update(Some(&s)).unwrap();
    assert_eq!(grid.tick, 50_000_000);
    assert!(!grid.allows(200_000_000, 100_000_000));
    s.instruments[0].instrument_id = 2;
    assert!(update(Some(&s)).is_none());
    s.instruments.clear();
    assert!(update(Some(&s)).is_none());
}

#[tokio::test]
#[ignore = "requires an isolated public gateway and a controlled halt/resume"]
async fn public_gateway_halt_and_resume() {
    let market = Market::default();
    subscribe(
        &std::env::var("CATALOG_PUBLIC_ORIGIN").unwrap(),
        vec![("BTC_USDT".into(), market.clone())],
    )
    .unwrap();
    for enabled in [true, false, true] {
        tokio::time::timeout(Duration::from_secs(8), async {
            while market.grid().is_some() != enabled {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        println!("catalog enabled={enabled}");
    }
}
