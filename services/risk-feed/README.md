# risk-feed

Set `RISK_FEED_CONFIG` to a JSON file and run `cargo run -p risk-feed`.
`RISK_FEED_GRPC_ADDR` defaults to `127.0.0.1:50051`. This example uses
external-data via gRPC and the public gateway via WebSocket. Configure
external-data with the exact external market keys used here.

```json
{
  "external_data_grpc_url": "http://127.0.0.1:50052",
  "pub_gateway_bbo_url": "ws://127.0.0.1:4010/ws/bbo",
  "marks": [{
    "symbol": "BTC_USDT",
    "min_weight_bps": 6000,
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

Use a listed internal symbol. Declare the base and quote assets for each
external source using the venue's listing. They must match the internal symbol. Each mark's source weights must add to 10,000 basis points.
A URL is required when at least one mark uses its transport. Expiry is based
on quote observation time. The services should use synchronized clocks.
The gateway keeps the timestamp already attached to each depth frame. If the
matcher stops publishing two-sided depth, the internal source ages out under
its configured `max_age_ms`.

Risk-feed averages each usable source's best bid and ask, weights the midpoints
and divides by the sum of the usable weights. It rounds the result once to the
listed instrument's price grid. For the example above, loss of the internal
quote leaves weights of two thirds Binance and one third OKX. If the usable
weights add to less than the mark's `min_weight_bps`, the mark is unavailable
(price 0) so a few survivors, such as this exchange's own book alone, never set it.

`riskfeed.v1.MarkFeed/GetMarkPrices` returns the current marks on bootstrap
or provider restart. Incremental reads return the latest changed value per
symbol. Passing back the response's sequence and instance epoch avoids
receiving unchanged marks. If all sources disappear, an incremental read
carries a one-time zero for that symbol to invalidate the previous mark.
Bootstrapping clients see only symbols with an available mark. The service
keeps current quotes and marks in memory.

See [external-data/README.md](../external-data/README.md) for venue subscriptions.
