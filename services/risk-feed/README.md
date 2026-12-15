# risk-feed

Set `RISK_FEED_CONFIG` to a JSON file and run `cargo run -p risk-feed`.
`RISK_FEED_GRPC_ADDR` defaults to `127.0.0.1:50051`. This example uses
external-data via gRPC and the public gateway via WebSocket. Configure
external-data with the exact external market keys used here.

```json
{
  "catalog": {
    "grpc_endpoints": ["http://127.0.0.1:45002"],
    "redpanda": {"brokers": ["127.0.0.1:9092"], "topic": "lightning.catalog.events"}
  },
  "external_data_grpc_url": "http://127.0.0.1:50052",
  "pub_gateway_bbo_url": "ws://127.0.0.1:4011/ws/bbo",
  "marks": [{
    "symbol": "BTC_USDT",
    "min_weight_bps": 5000,
    "max_source_deviation_bps": 500,
    "sources": [
      {"source": "internal", "weight_bps": 4000, "max_age_ms": 1000},
      {"source": "external", "base_asset": "BTC", "quote_asset": "USDT", "weight_bps": 4000, "max_age_ms": 70000,
       "market": {"exchange": "binance", "symbol": "BTCUSDT", "instrument_type": "linear_perpetual"}},
      {"source": "external", "base_asset": "BTC", "quote_asset": "USDT", "weight_bps": 2000, "max_age_ms": 70000,
       "market": {"exchange": "okx", "symbol": "BTC-USDT-SWAP", "instrument_type": "linear_perpetual"}}
    ]
  }]
}
```

Use `marks[].symbol` to map source feeds to a catalog symbol. Declare the venue's
base and quote asset codes. They must match the assets referenced by the
instrument's IDs. The catalog supplies the price grid and validates its precision.
The weighted BBO shown here is the current calculation. See
[docs/risk_feed_pricing_review.md](../../docs/risk_feed_pricing_review.md)
for the proposed separation of the spot index and the perpetual basis.
Each mark's source weights must add to 10,000 basis points.
A URL is required when at least one mark uses its transport. To enable BBO
on pub-gateway, set `MARKET_BBO_ADDR=127.0.0.1:4011` for same-host deployment
or bind an explicit private-network IP for a remote risk-feed. The public
listener has no `/ws/bbo` route. Leave `MARKET_BBO_ADDR` unset if the gateway
has no internal BBO consumer.

The engine sends two-sided depth about every 10 ms while the book is live,
including when its best prices are unchanged. When either side is empty or
the engine stops publishing, the last gateway quote expires after
`max_age_ms`. Start with 1000 ms for the internal source and adjust based on
actual deployment delay.

Both BBO providers compute quote age using their own monotonic clocks.
risk-feed uses these ages instead of comparing remote wall clocks. The
gateway's age is measured when it sends the quote. It excludes network
transit. Keep NTP enabled on risk-feed, OMS and liquidator for the Unix
timestamp in the published mark-price protocol.

Risk-feed collects fresh quotes and uses the external midpoints as its
reference. Two external prices farther apart than
`max_source_deviation_bps` give an unavailable mark. For three or more
external prices the reference is their median. A quote outside the same
deviation band around the external reference is excluded, including the
internal quote. Deviation is measured in basis points relative to the mean
of each pair compared.

At least one eligible external source and the configured `min_weight_bps`
are required. In the example, if the internal source is lost and both
external quotes agree, their respective weights become two thirds and one
third. If only the internal source remains, the mark is unavailable. The
weighted midpoint is rounded once to the listed instrument's price grid.

Production marks should configure at least two external sources. With a single
external source there is no cross-check: a wrong or compromised venue feed is
its own reference and sets the mark, with only the internal quote compared
against it. Two or more agreeing venues are what detect a bad one.
With a contributing quote update, an unchanged mark refreshes at most once
per 250 ms. Price and contributing-source changes publish promptly.

`riskfeed.v1.MarkFeed/GetMarkPrices` returns the current marks on bootstrap
or provider restart. Incremental reads return the latest changed value per
symbol. Passing back the response's sequence and instance epoch avoids
receiving unchanged marks. If too little eligible weight remains, an incremental read
carries a one-time zero for that symbol to invalidate the previous mark.
Bootstrapping clients see only symbols with an available mark. The service
keeps current quotes and marks in memory.

See [external-data/README.md](../external-data/README.md) for venue subscriptions.

## Catalog and readiness

Normal startup needs the gRPC catalog and its single-partition Redpanda topic.
The SDK retains the latest valid directory during interruptions and repairs gaps
through gRPC. The 25 ms pricing task takes the latest complete directory at a
calculation boundary. It can skip intermediate versions. A status request to
`riskfeed.v1.MarkStatus/GetStatus` on the same private listener returns the
installed catalog version and each listed instrument's ID, symbol and readiness.

| Reason | Meaning |
| --- | --- |
| MISSING_MAPPING | No source configuration for this listing |
| ASSET_MISMATCH | Venue asset pair disagrees with the catalog |
| NO_VALID_PRICE | Awaiting valid BBO or insufficient eligible weight |

Configure sources ahead of listing. Source subscriptions stay fixed until restart.
HALTED and CLOSE_ONLY instruments still require valuations. Complete position
settlement before committing a delisting. Removal invalidates a positive mark
with one zero update. This service follows catalog commits independently of
pub-gateway's display version. OMS and liquidator must also support a new
instrument before enabling it for trading.

Run `cargo test --locked -p risk-feed` for offline coverage. To run
`cargo test --locked -p risk-feed --test catalog_live -- --ignored --nocapture`,
supply `RISK_TEST_DATABASE_URL` for a **fresh disposable database**, `LIGHTNING_DATA_BIN`
for the lightning-data executable and `CATALOG_TEST_CONFIG` for JSON containing
`catalog.redpanda` with an empty disposable single-partition topic. The test
creates catalog records and stops its child processes. Destroy the disposable
database and topic after the run.

## Test fixtures

`RISK_FEED_TEST_MARKS_FILE` starts the deterministic mark-price fixture over unary gRPC. Split OMSes and liquidator each start their own connection and pull the feed. Configure `RISK_FEED_GRPC_URL=http://127.0.0.1:50051` on each consumer. The `http://` prefix selects plaintext gRPC over HTTP/2.

Create `marks.json` with an ordered list of updates in integer price atoms, where one unit is 10⁻⁸ of the quote currency. A zero price invalidates the symbol.

```json
[
  {"symbol":"BTC_USDT","price_atoms":11000000000},
  {"symbol":"ETH_USDT","price_atoms":2000000000}
]
```

```sh
RISK_FEED_TEST_MARKS_FILE="$PWD/marks.json" cargo run --locked --bin risk-feed
```

`RISK_FEED_GRPC_ADDR` defaults to `127.0.0.1:50051`. Build prerequisites include `protoc`. To simulate changes, append entries in order and atomically replace the file. An optional `as_of_unix_ms` gives the original quotation timestamp. Otherwise the fixture records the file modification time when an entry is first seen. Include explicit timestamps when testing preserved observation times across process restarts. Empty deltas never renew a price. To simulate an unavailable mark, append a zero-price update or stop the feed.

Call `riskfeed.v1.MarkFeed/GetMarkPrices` with `after_sequence=0` to bootstrap. Later calls pass the previous response's `sequence` and `instance_epoch` and receive intervening updates in order. A snapshot bootstraps the current generation after an epoch change. The fixture changes epoch when it restarts or its history is replaced. Consumers retain last known positive prices for ordinary forced liquidation while revalidating fresh quotes for other uses.

Each fixture entry may specify `source` and `source_sequence`. The defaults are `risk-feed` and the entry's one-based position. The OMS validates source sequences per symbol independently of the transport cursor. Upgrade `risk-feed` first, then roll the OMS and liquidator consumers independently. To roll back a feed that supplies timestamps and epochs, roll consumers back before the feed. No persisted format changes are required.
