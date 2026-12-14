# Test risk-feed

`risk-feed` serves a deterministic mark-price fixture over unary gRPC. Split OMSes and liquidator each start their own connection and pull the feed. Configure `RISK_FEED_GRPC_URL=http://127.0.0.1:50051` on each consumer. The `http://` prefix selects plaintext gRPC over HTTP/2.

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
