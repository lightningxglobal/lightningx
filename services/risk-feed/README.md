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

`RISK_FEED_GRPC_ADDR` defaults to `127.0.0.1:50051`. Build prerequisites include `protoc`. To simulate changes, append entries in order and atomically replace the file. The fixture treats its current prices as valid while reads succeed. To simulate an unavailable mark, append a zero-price update or stop the feed.

Call `riskfeed.v1.MarkFeed/GetMarkPrices` with `after_sequence=0` to bootstrap. A response with `snapshot=true` replaces the entire local set. Later calls pass the previous response's `sequence` and receive intervening updates in order. An empty delta leaves the local quote set unchanged. This test provider's sequence is the fixture length, so start clients at cursor zero when replacing the history with an unrelated fixture.

Each fixture entry may specify `source` and `source_sequence`. The defaults are `risk-feed` and the entry's one-based position. The OMS validates source sequences per symbol independently of the transport cursor. Upgrade `risk-feed` before an OMS that expects these fields. An older OMS and either liquidator version can still read this feed. To roll back `risk-feed` to a version that omits the fields, roll back the OMS consumers first. This change does not alter persisted data.
