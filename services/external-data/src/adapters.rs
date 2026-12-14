use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Market, proto::InstrumentType};

pub(crate) const BINANCE_SPOT: &str = "wss://stream.binance.com:443/ws";
pub(crate) const BINANCE_USDM: &str = "wss://fstream.binance.com/public/ws";
pub(crate) const BINANCE_COINM: &str = "wss://dstream.binance.com/ws";
pub(crate) const OKX: &str = "wss://ws.okx.com:8443/ws/v5/public";

pub(crate) struct Route {
    pub name: &'static str,
    pub url: &'static str,
    pub max_symbols: usize,
    pub adapter: &'static dyn Adapter,
}

pub(crate) fn route(market: &Market) -> Option<Route> {
    let (name, url, max_symbols, adapter): (_, _, _, &dyn Adapter) = match market.exchange.as_str()
    {
        "binance" => {
            let (name, url) = match market.instrument_type {
                InstrumentType::Spot => ("binance_spot", BINANCE_SPOT),
                InstrumentType::LinearPerpetual | InstrumentType::LinearFuture => {
                    ("binance_usdm", BINANCE_USDM)
                }
                InstrumentType::InversePerpetual | InstrumentType::InverseFuture => {
                    ("binance_coinm", BINANCE_COINM)
                }
                InstrumentType::Unspecified => return None,
            };
            (name, url, 1024, &Binance)
        }
        // OKX caps args at 64 KiB per request. With <=64-byte ASCII
        // symbols, 600 args fit in that envelope.
        "okx" if market.instrument_type != InstrumentType::Unspecified => ("okx", OKX, 600, &Okx),
        _ => return None,
    };
    Some(Route {
        name,
        url,
        max_symbols,
        adapter,
    })
}

pub(crate) trait Adapter: Sync {
    fn subscription(&self, symbols: &[&str]) -> String;
    fn parse<'a>(&self, frame: &'a [u8]) -> Option<Event<'a>>;
    fn idle_timeout(&self) -> Duration;
    fn ping(&self) -> Option<&'static str> {
        None
    }
}

pub(crate) enum Event<'a> {
    Quote(&'a str, Option<Levels<'a>>),
    Rejected,
}

pub(crate) struct Levels<'a> {
    pub bid: (&'a str, &'a str),
    pub ask: (&'a str, &'a str),
}

struct Binance;

impl Adapter for Binance {
    fn subscription(&self, symbols: &[&str]) -> String {
        let params: Vec<_> = symbols
            .iter()
            .map(|s| format!("{}@bookTicker", s.to_ascii_lowercase()))
            .collect();
        json!({"method":"SUBSCRIBE","params":params,"id":1}).to_string()
    }

    fn parse<'a>(&self, frame: &'a [u8]) -> Option<Event<'a>> {
        // Spot omits the event type and time. Futures adds both and, on COIN-M,
        // the underlying pair. The market key is s, never the pair ps.
        #[derive(Deserialize)]
        struct Ticker<'a> {
            #[serde(rename = "s")]
            symbol: &'a str,
            #[serde(rename = "b")]
            bid: &'a str,
            #[serde(rename = "B")]
            bid_size: &'a str,
            #[serde(rename = "a")]
            ask: &'a str,
            #[serde(rename = "A")]
            ask_size: &'a str,
        }

        if let Ok(quote) = serde_json::from_slice::<Ticker<'a>>(frame) {
            return Some(Event::Quote(
                quote.symbol,
                Some(Levels {
                    bid: (quote.bid, quote.bid_size),
                    ask: (quote.ask, quote.ask_size),
                }),
            ));
        }
        let control: Value = serde_json::from_slice(frame).ok()?;
        control.get("code").map(|_| Event::Rejected)
    }

    fn idle_timeout(&self) -> Duration {
        Duration::from_secs(240)
    }
}

struct Okx;

impl Adapter for Okx {
    fn subscription(&self, symbols: &[&str]) -> String {
        let args: Vec<_> = symbols
            .iter()
            .map(|s| json!({"channel":"bbo-tbt","instId":s}))
            .collect();
        json!({"op":"subscribe","args":args}).to_string()
    }

    fn parse<'a>(&self, frame: &'a [u8]) -> Option<Event<'a>> {
        if frame == b"pong" {
            return None;
        }
        #[derive(Deserialize)]
        struct Arg<'a> {
            channel: &'a str,
            #[serde(rename = "instId")]
            symbol: &'a str,
        }

        #[derive(Deserialize)]
        struct Depth<'a> {
            // OKX bbo-tbt is a full snapshot at depth one.
            #[serde(borrow)]
            bids: Vec<[&'a str; 4]>,
            #[serde(borrow)]
            asks: Vec<[&'a str; 4]>,
        }

        #[derive(Deserialize)]
        struct Envelope<'a> {
            #[serde(borrow)]
            arg: Option<Arg<'a>>,
            #[serde(borrow)]
            data: Option<Vec<Depth<'a>>>,
            event: Option<&'a str>,
        }

        let msg: Envelope<'a> = serde_json::from_slice(frame).ok()?;
        if msg.event == Some("error") {
            return Some(Event::Rejected);
        }
        let arg = msg.arg?;
        if arg.channel != "bbo-tbt" {
            return None;
        }
        let snapshot = msg.data?.into_iter().last()?;
        let levels = snapshot
            .bids
            .first()
            .zip(snapshot.asks.first())
            .map(|(b, a)| Levels {
                bid: (b[0], b[1]),
                ask: (a[0], a[1]),
            });
        Some(Event::Quote(arg.symbol, levels))
    }

    fn idle_timeout(&self) -> Duration {
        Duration::from_secs(20)
    }

    fn ping(&self) -> Option<&'static str> {
        Some("ping")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn market(exchange: &str, instrument_type: InstrumentType) -> Market {
        Market {
            exchange: exchange.into(),
            symbol: "BTCUSDT".into(),
            instrument_type,
        }
    }

    #[test]
    fn product_uses_the_venue_endpoint_and_subscription() {
        for (instrument_type, url) in [
            (InstrumentType::Spot, "wss://stream.binance.com:443/ws"),
            (
                InstrumentType::LinearPerpetual,
                "wss://fstream.binance.com/public/ws",
            ),
            (
                InstrumentType::LinearFuture,
                "wss://fstream.binance.com/public/ws",
            ),
            (
                InstrumentType::InversePerpetual,
                "wss://dstream.binance.com/ws",
            ),
            (
                InstrumentType::InverseFuture,
                "wss://dstream.binance.com/ws",
            ),
        ] {
            let route = route(&market("binance", instrument_type)).unwrap();
            assert_eq!(route.url, url);
            assert_eq!(
                serde_json::from_str::<Value>(&route.adapter.subscription(&["BTCUSD_PERP"]))
                    .unwrap(),
                json!({"method":"SUBSCRIBE","params":["btcusd_perp@bookTicker"],"id":1})
            );
        }
        let route = route(&market("okx", InstrumentType::InversePerpetual)).unwrap();
        assert_eq!(route.url, "wss://ws.okx.com:8443/ws/v5/public");
        assert_eq!(
            serde_json::from_str::<Value>(
                &route.adapter.subscription(&["BTC-USD-SWAP", "BTC-USDT"])
            )
            .unwrap(),
            json!({"op":"subscribe","args":[{"channel":"bbo-tbt","instId":"BTC-USD-SWAP"},{"channel":"bbo-tbt","instId":"BTC-USDT"}]})
        );
    }

    #[test]
    fn binance_uses_native_contract_symbol_and_spot_needs_no_event_type() {
        for (symbol, frame) in [
            ("BTCUSDT", br#"{"u":1,"s":"BTCUSDT","b":"100.1","B":"0.014","a":"100.2","A":"0.15"}"#.as_slice()),
            ("BTCUSD_PERP", br#"{"e":"bookTicker","u":1,"E":3,"T":2,"s":"BTCUSD_PERP","ps":"BTCUSD","b":"100.1","B":"0.014","a":"100.2","A":"0.15"}"#.as_slice()),
        ] {
            let Some(Event::Quote(name, Some(levels))) = Binance.parse(frame) else { panic!("missing {symbol} quote"); };
            assert_eq!(name, symbol);
            assert_eq!((levels.bid, levels.ask), (("100.1", "0.014"), ("100.2", "0.15")));
        }
        assert!(Binance.parse(br#"{"result":null,"id":1}"#).is_none());
    }

    #[test]
    fn okx_empty_side_is_unavailable_and_pong_does_not_change_bbo() {
        let valid = br#"{"arg":{"channel":"bbo-tbt","instId":"BTC-USDT-SWAP"},"data":[{"bids":[["100.2","20","0","1"]],"asks":[["100.3","30","0","1"]]}]}"#;
        let Some(Event::Quote("BTC-USDT-SWAP", Some(levels))) = Okx.parse(valid) else {
            panic!("missing swap quote");
        };
        assert_eq!((levels.bid, levels.ask), (("100.2", "20"), ("100.3", "30")));

        let one_sided = br#"{"arg":{"channel":"bbo-tbt","instId":"BTC-USDT-SWAP"},"data":[{"bids":[],"asks":[["100.3","30","0","1"]]}]}"#;
        assert!(matches!(
            Okx.parse(one_sided),
            Some(Event::Quote("BTC-USDT-SWAP", None))
        ));
        assert!(Okx.parse(b"pong").is_none());
        assert!(matches!(
            Okx.parse(br#"{"event":"error","code":"60012"}"#),
            Some(Event::Rejected)
        ));
    }
}
