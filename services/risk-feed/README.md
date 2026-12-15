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
    "min_weight_bps": 10000,
    "basis_samples": 60,
    "basis_interval_ms": 1000,
    "max_source_deviation_bps": 500,
    "sources": [
      {"source": "internal", "max_age_ms": 1000},
      {"source": "external", "base_asset": "BTC", "quote_asset": "USDT", "weight_bps": 5000, "max_age_ms": 5000,
       "market": {"exchange": "binance", "symbol": "BTCUSDT", "instrument_type": "spot"}},
      {"source": "external", "base_asset": "BTC", "quote_asset": "USDT", "weight_bps": 5000, "max_age_ms": 5000,
       "market": {"exchange": "okx", "symbol": "BTC-USDT", "instrument_type": "spot"}}
    ]
  }]
}
```

Use `marks[].symbol` to map source feeds to a catalog symbol. Declare the venue's
base and quote asset codes. They must match the assets referenced by the
instrument's IDs. The catalog supplies the price grid and validates its precision.
Only spot feeds are accepted as external price sources. Enable both spot
subscriptions in external-data, keeping any perpetual subscriptions required
by other consumers. External weights must sum to 10,000 bps. The internal
source has no index weight.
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

## Index and mark

Fresh external spot BBO midpoints form the index. Their combined configured
weight must reach `min_weight_bps`. The example requires both venues. A single
eligible source may be used only when it meets the threshold. Two venues
receive equal weight and must agree within `max_source_deviation_bps` relative
to their mean. With at least three, a strict majority must be within the
median band and agree with each other. Replace outliers with the median of
that group and apply configured weights.

The mark is the current index plus the rolling average of the local perpetual
midpoint minus its simultaneous index. The default window covers 60 one-second
slots. The minimum interval is the 25 ms computation cadence. Each slot accepts
one valid book sample within the configured deviation band. Divide by the full
window even during warmup. Missing or stale books cause existing samples to
age out, eventually leaving the index rounded to the tick. Index loss resets
the basis and invalidates both prices. Restart also resets the window.
The final mark rounds to the tick only once. See
[docs/risk_feed_pricing_review.md](../../docs/risk_feed_pricing_review.md).

The public gateway reads `riskfeed.v1.ReferencePrices/GetPrices` every 100 ms.
In the gateway's `CATALOG_CONFIG`, set `risk_feed_grpc_url` to the risk-feed
gRPC endpoint used by OMS and liquidator. Leave it unset to disable publication.
The browser uses `GET /api/pub/v1/prices?symbol=BTC_USDT` and subscribes to
`prices.BTC_USDT` on `/api/pub/v1/ws`. Only public symbols are eligible.
HTTP returns decimal strings `index_price` and `mark_price`. The 33-byte
WebSocket frame contains tag 25, a zero-padded 16-byte ASCII symbol, then
little-endian signed 64-bit index and mark atoms (scale 8). A zero means
unavailable. The gateway repeats unchanged pairs every second. The trading
page clears both after three seconds of silence.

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

## Perpetual funding

For a listed linear perpetual, set catalog `funding.enabled` and configure both
the internal book and external spot index. Use a whole-minute interval and an
RFC 3339 anchor. Each minute relative to the anchor contributes at most one
sample. Both sides must fill the catalog quote-currency impact notional.
Missing, stale or insufficient depth leaves the minute unsampled. A missing
index also prevents sampling.

The rolling premium average weights samples from oldest to newest by 1, 2,
…, N. Add the difference between the eight-hour interest rate and the average,
bounded by the symmetric premium clamp. Multiply by the interval divided by
eight hours, then apply the catalog floor and cap. Rates use signed integers
scaled by 10⁹. `ReferencePrices.GetPrices` reports the prediction during
warmup with its sample count. A missing current sample clears the prediction.
Only committed `funding_history` rows supply the latest settled rate.

Without `DATABASE_URL`, sampling is in memory only. With PostgreSQL migrated
through `064_funding`, the service stores samples and reloads the rolling
window on startup. To enable settlement, also set `FUNDING_CONFIG` to a JSON
file such as `{"brokers":["127.0.0.1:9092"],"topic":"lightning.funding"}`.
Use a dedicated single-partition topic on every OMS and on risk-feed.
All decisions go to partition zero. Each OMS shard consumes independently
so pg-writer sees the same cross-instrument boundary order on every shard. A durable decision
requires every minute of the preceding window and a valid current mark in
the boundary minute. Missing minutes are never reconstructed from later
prices. A decision alone does not confirm account settlement.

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
