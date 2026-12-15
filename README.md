<p align="center">
  <img src="logo.svg" width="80" height="80" alt="LightningX Logo" />
</p>

# LightningX Exchange

A high-performance crypto exchange built in Rust. The matching engine sustains **6–9M orders/sec** on a single core with sub-microsecond per-order latency, and the full server-side processing path (WS frame received → Aeron IPC → matching → Aeron IPC → WS frame sent) runs at **p50 = 20 µs** at 40K concurrent connections. The production WebSocket hot path uses **SBE binary messages end-to-end** for private order flow.

Live demo with very limited resources and a very very simple market making bot: **https://www.lightningx.global**

LightningX is an experimental low-latency trading infrastructure, where I explore exchange architecture, execution engines, market data distribution, risk systems, replication, persistence, and latency optimization. It is not intended to be a production exchange, but a collection of production-inspired components and design experiments.

---

## System Capabilities

LightningX is more than a matching-engine benchmark. The repository contains a working testnet-style exchange stack with the following subsystems:

| Area | Capability |
|---|---|
| Trading | Limit, market, IOC, FOK, post-only, reduce-only, batch place, cancel, batch cancel |
| Matching | Per-symbol single-threaded matching engines, deterministic symbol routing, restored resting orders |
| Private gateway | JWT auth, owner-sharded users, private order/account/position WebSocket pushes |
| Market data | Public trades, depth, ticker, kline, aggregate trades, Binance depth mirror market maker |
| Risk | Margin reservation, leverage rules, position limits, mark-price driven liquidation checks |
| Perpetual swaps | Positions, funding schedule/view, funding settlement persistence, trigger orders |
| Funds | Test funds, account balances, deposit credit API, two-phase withdrawal state machine |
| Operations | Admin trading halt/config, admin force-close, user token revoke/unrevoke, metrics endpoint |
| Persistence | PostgreSQL migrations, async pg-writer, Redis hot cache, append-style fund audit records |
| Recovery/HA experiments | Input/output journal helpers, journal replay/audit tools, engine snapshots |
| Observability | Beacon latency tracing, HDR histograms, VictoriaMetrics/Grafana integration notes |
| Load testing | Pressure client, Aeron demo scripts, 40K/100K/200K WebSocket connection test paths |

The current implementation is still a demo/testnet system. It is useful for studying low-latency exchange design and operational tradeoffs, not for custody or real-money trading.

---

## Latency

![LightningX end-to-end latency on M4 Mac](lightningx-latency-m4.jpg)

*Internal processing latency: server receives WS frame → Aeron IPC → matching engine → Aeron IPC → result queued for sending. Measured via beacon tracing on an M4 MacBook Pro (14-core) at **40K concurrent WebSocket connections (4 desks × 10K)**. **p50 = 20 µs · p90 = 74 µs.** Network latency (Internet RTT) is not included and dominates user-perceived latency in practice. Further gains are expected on Linux with dedicated core pinning.*

---

## Architecture

```
External clients
  +-- Browser / API client
  +-- market-maker / trade-bot / pressure-client
  +-- chain watcher or admin tooling
        |
        | HTTPS / WSS
        v
nginx / load balancer
        |
        +-- private /api + /ws
        |      v
        |   desk-server
        |      +-- auth, owner-sharded user sessions, private WS pushes
        |      +-- risk engine: margin, positions, liquidations, funding view
        |      +-- trigger orders, admin controls, deposit/withdraw APIs
        |      +-- Redis hot cache writer/reader path
        |      +-- Aeron command publish
        |             |
        |             v
        |   exchange-engine
        |      +-- one spin-loop matching thread per symbol
        |      +-- SkipList order book, fixed-point ticks/lots
        |      +-- SBE command/update frames
        |      +-- depth/trade/order-update/event streams
        |             |
        |             +-- order_update -------> desk-server -------> private WS
        |             +-- depth / trades -----> market-data-gateway -> public WS
        |             +-- persist events -----> pg-writer / redis-writer
        |             +-- journal / snapshots -> replay and audit tools
        |             +-- latency beacons ----> beacon -> VictoriaMetrics -> Grafana
        |
        +-- public /ws
        |      v
        |   market-data-gateway
        |      +-- trades, depth, ticker, kline, aggregate trade fanout
        |
        +-- slow REST /api
               v
            lightning-data
               +-- historical tickers, klines, trades, orders, accounts, positions

PostgreSQL is the durable store for users, orders, balances, positions, trades,
funding, withdrawals, audits, and snapshots. Redis is the low-latency cache for
hot order reads and downstream convergence. Its wallet keys (`acct:*`) are no longer
updated from the persist stream and are stale; read wallets from PostgreSQL
(`GET /api/accounts`) and the trading account from the OMS (`GET /api/trading-account`).
```

`desk-server` and `oms` are private-only by default. A single desk always consumes trades (it
settles its makers from them); `DESK_PUBLIC_MARKET_DATA=1` (or `true`) adds the depth feed,
whose mid feeds the single desk's mark prices. A split OMS gets its marks posted to its
management port (see Mark prices).

The compact owner-shard plan uses four counters: desk 0 for BTC, desk 1 for ETH,
and desks 2/3 for the remaining smaller symbols. Private account ownership stays
deterministic via `user_id % 4`.

```
Browser / API client
    │  private order flow
    ▼
desk-server
    │
    │  Aeron IPC (lock-free ring buffer)
    ▼
exchange-engine
```

**Key design choices:**

| Layer | Technology | Why |
|---|---|---|
| Order book | Lock-free SkipList | O(log N) insert/cancel, cache-friendly, 6–9M TPS |
| Transport | Aeron IPC | Zero-copy ring buffer, sub-microsecond publish latency |
| Encoding | SBE (Simple Binary Encoding) | Fixed-size, no allocation, 16–72 bytes per message |
| API server | axum + tokio | Async, zero-cost WS fan-out to thousands of clients |
| Counter sharding | `user_id % 4` owner shard | Four compact counters: BTC, ETH, and two altcoin groups |
| Market data | diff-based Binance mirror | Only cancel/place changed price levels, ~20× less traffic |

---

## Repository Layout

The root `Cargo.toml` defines the workspace. Run Cargo from the repository root to use the shared lockfile and `target/` directory. Existing binary, example, benchmark, and integration test names work from the root. Use `--workspace` to include the Redpanda library in a workspace-wide build or test.

| Directory | Contents |
|---|---|
| `services/matching-engine` | Aeron-backed `exchange-engine` process |
| `services/oms` | `oms` and the combined `desk-server`: order entry, risk checks, positions, the gateway link |
| `services/pri-gateway` | Private gateway: `gateway`, client WebSocket and REST |
| `services/pub-gateway` | Public gateway: `market-data-gateway` |
| `services/market-data` | `lightning-data` and `kline-service` |
| `services/pg-writer` | PostgreSQL writer |
| `services/redis-writer` | Redis writer |
| `libs/matching-core` | Matching algorithm, order books, pools, matching-side market data, snapshots, execution log |
| `libs/transport` | SBE and WebSocket wire formats, Aeron channels, publishers and subscribers, journal |
| `libs/domain` | Money, symbol rules, users, margin and funding maths |
| `libs/storage` | PostgreSQL and Redis stores, order-state mapping |
| `libs/infra` | Database pool and migrations, leader lease, metrics, ids, idle strategy |
| `libs/redpandalink` | Redpanda backup link library |
| `tools/clients` | `market-maker`, `trade-bot`, and `pressure-client` |
| `tools/journal` | `journal-audit` and `journal-replicate` |
| `test-suite` | Cross-service integration tests, examples, and benchmarks |
| `migrations/`, `scripts/`, `ops/`, `docs/` | SQL migrations, local tooling, operations assets, and documentation |
| `fuzz/` | Standalone cargo-fuzz workspace |

The native `aeron-wrapper` remains a sibling checkout at `../aeron-wrapper`. Compose passes its source, vendor headers, and prebuilt libraries as separate build contexts, including when the native directories are symlinks. The Linux prebuilt library must match the image architecture. To build the image directly, run:

```bash
docker build \
  --build-context aeron-wrapper=../aeron-wrapper \
  --build-context aeron-vendor=../aeron-wrapper/vendor \
  --build-context aeron-prebuilt=../aeron-wrapper/pre-built .
```

Integration tests that launch services build the required workspace binaries on demand using the test's Cargo target directory and profile.

## Components

| Binary | Description |
|---|---|
| `exchange-engine` | Matching engine: one spin-loop thread per symbol, restores resting orders from DB on startup |
| `gateway` | Private REST and WebSocket ingress, authentication, and routing to OMS |
| `oms` | User-sharded order handling, balances, positions, and matching acknowledgments |
| `desk-server` | Combined private counter gateway and OMS |
| `market-data-gateway` | Public live market-data WebSocket: trades, depth, ticker, kline, aggregate trade fanout |
| `lightning-data` | Slow/cold REST data service: public market history (tickers, symbols, klines, trades) from PostgreSQL; `GET /api/market-trades?symbol=&limit=` answers `[{trade_id, symbol, price, quantity, side, time}]` (ids and amounts as strings, `side` the taker's, `time` Unix ms) |
| `query-service` | Read-only REST service for a user's own funding and trading accounts, positions, orders, trades and transfers from PostgreSQL (see [Query service](#query-service)) |
| `market-maker` | Mirrors Binance top-20 depth into LightningX via diff-based order management |
| `kline-service` | Aggregates trades from Aeron into OHLCV candles and persists to PostgreSQL |
| `trade-bot` | Demo user that places random orders to keep the book active |
| `beacon` | Reads HDR histogram latency traces from the engine, pushes `latency_us` metrics to VictoriaMetrics |
| `pg-writer` | Consumes compact persistence frames and writes orders, trades, balances, positions, funding, and risk state to PostgreSQL |
| `redis-writer` | Mirrors hot order state into Redis for low-latency reads and recovery convergence (wallet keys `acct:*` are no longer maintained) |
| `pressure-client` | WebSocket load generator used for connection-count and order-ack latency tests |
| `journal-replicate` | Replicates journal streams for HA/replay experiments |
| `journal-audit` | Audits journal output for sequence and replay consistency checks |

Target HA v2 architecture and operations are defined in
[`docs/plans/high-availability-system-design.md`](docs/plans/high-availability-system-design.md)
and [`docs/ops/ha-v2-runbook.md`](docs/ops/ha-v2-runbook.md). These documents describe
the planned three-replica quorum design; they do not claim that the current binaries
already provide HA v2 commit semantics.

---

## Accounts

Each user has a **funding account** (the wallet) and a **trading account** (margin).

- The wallet lives in PostgreSQL only. Deposits, withdrawals and transfers change it there;
  `GET /api/accounts` reads it. Registration puts 10,000 USDT in the wallet; there is no spot
  trading, so the wallet holds no other asset. Its frozen amount is withdrawal holds only.
- The trading account lives in the owning OMS's memory (`risk_accounts` is its durable copy).
  It starts at zero; money enters and leaves it only by a transfer. Orders reserve margin and
  fills settle only here; fills never touch the wallet.
- `POST /api/transfers` `{direction: "to_trading" | "to_funding", amount, client_transfer_id}`
  moves USDT between the two. `amount` is a decimal string of USDT (`"100.5"`); a JSON number,
  zero or a malformed amount is a 400 `{"error": "invalid_amount"}`. Transfer lists
  (`GET /api/transfers` on the OMS, the gateway and the query service) show `amount` as a
  decimal string too. A repeated `client_transfer_id` converges on
  the first attempt. The reply is `pending`, `done` or `rejected` with a `reject_reason`
  (`insufficient_funding`, `insufficient_transferable`, `account_restricted`, `invalid_amount`,
  `unknown_account`, `no_mark_price`). A transfer out is `done` once the wallet is credited.
- Only free margin can leave the trading account: `transferable = max(0, available +
  min(0, unrealized PnL))`. Floating profit never counts; floating loss does. With an open
  position and no eligible mark (see Mark prices), every transfer out is refused
  (`no_mark_price`). `GET /api/trading-account` then reports `transferable: "0"` and
  `mark_available: false`, and `TRADING_ACCOUNT_UPDATE` reports `transferable` 0.
- Transfers and `GET /api/trading-account` accept a JWT or an API key (`X-API-KEY`, plus
  `X-API-TIMESTAMP` and `X-API-SIGNATURE` for keys with a secret). The market maker, trade bot
  and pressure client transfer into trading at start.
- After a transfer, a fill or a funding settlement the user's WebSocket receives
  `TRADING_ACCOUNT_UPDATE` (16). After fills and funding its `transferable` is indicative (the
  stored uPnL); the transfer re-checks at the mark.
- Conservation: Σ wallets + Σ trading cash + Σ Pending transfers in + insurance fund (fees,
  funding residue, liquidation spread) = deposits − withdrawals paid out − withdrawal fees
  (a pending withdrawal's amount and fee stay in the wallet as frozen until it settles).
- Transfer clients: an accepted transfer usually answers `pending`; poll
  `GET /api/transfers` until it is `done` or `rejected`. On a 5xx or a timeout retry with the
  SAME `client_transfer_id` (the retry converges on the first attempt; a new id could move the
  money twice). Reusing an id with different parameters is a 400.

### Deploying this version

#### Release rule and deploy order (data-model phases 1 and 2)

This release is **roll-forward only**. Migrations 040 (orders recreated with code columns), 041
(`trigger_orders` dropped) and 042 (`trades` re-keyed, `trade_side_pnl` dropped, `fills` added)
drop the tables older binaries read; rolling any process back past them needs another wipe.
Migration 043 only adds the partial index `idx_orders_client_order_id_id` (the split OMS's boot
preload of client order ids) and is safe on its own. The sections below give each change's
details; deploy the release as one wipe deploy in this order:

1. Stop everything and wipe PostgreSQL, Redis, the Aeron archive, the matcher journal and the
   matcher execution logs (`MATCHER_EXECUTION_DIR`).
2. Start aeronmd.
3. Start `pg-writer` and `redis-writer`; the first of them applies migrations 039→043 (the OMS
   and `kline-service` also run the migration list at boot, skipping by name what is applied).
4. Start the matching engine and wait until it is ready. Its version must be at least the OMS's:
   an older engine sends no trade id, so the OMS writes no taker `fills` row (see "Fills and
   trade rows"); its boot SQL also reads the 040 `orders` columns.
5. Start the OMS: `desk-server`, or all `oms` shards together (shards exchange
   `CounterForwardOrderMeta`, whose bytes changed meaning; see the table below).
6. Start the gateways and read services, all at this release: `pri-gateway` (customer WS frames),
   `market-data-gateway` (`TRADE` frame with `trade_id`), `query-service` (reads the 040/042
   `orders`, `trades` and `fills` columns), `lightning-data` (reads `trades.trade_id` and
   `trades.taker_side`; an older binary reads `trades.id` and fails on every trades query once
   042 is applied), `kline-service` (no format change; reads only price, quantity and symbol of
   `TradeNotification`) and `account-service` (refusals are now JSON 400s; reads no table these
   migrations change).
7. Start the market maker and the other customer clients, updated for the customer formats
   below.

#### Engine snapshots are tagged with the last applied order (matching engine only)

In journal mode the engine's periodic snapshot (`engine_snapshots`) is now tagged with the end
position of the last order frame the engine applied, instead of the archive's recorded position,
which under sustained input runs ahead of or behind the engine (the restart then refused to boot,
or would have skipped or repeated orders). The engine also takes up to 4096 inputs per loop
iteration before its periodic work, so snapshots happen under nonstop input at all.

- **Build:** needs `../aeron-wrapper` with `PollCallback::on_frame` (wrapper commits 24d27e3, 59f1201 and 55949ac,
  branch `feat/frame-position`); land it in the wrapper checkout before building this version.
- **Upgrade:** only the matching engine. No wire, journal or archive format changes; migration 044
  (`engine_snapshots.position_kind`) runs at engine boot.
- **Old snapshot rows** (kind 0) are never loaded: the first boot after the upgrade replays the
  whole journal once, then snapshots resume.
- **Rollback:** safe. An older engine ignores `position_kind` and reads the new rows, whose
  positions are correct; the rows it writes are kind 0, which a newer engine ignores again.
- **Journal mode supports one order publisher per symbol (limit, for DR work):** the archive
  records each publisher session as its own recording and a boot replays recordings one after
  another, so concurrent publishers on one symbol's order stream (several OMS shards) lose their
  relative order, and one (recording, position) snapshot tag cannot describe them. With more than
  one publisher on the stream the engine skips snapshots with a WARN. Sequential publishers (an
  OMS restart starting a new session) are fine.

#### Order stream ids start at 10000 (all Aeron-connected processes together)

The per-symbol order streams (OMS → matching engine) moved from `10 + index` to `10000 + index`
(`ORDERS_STREAM_BASE`), and the engine journal's replay streams with them (`11000 + index`).
With the old ids, an ArchivingMediaDriver's Archive local control endpoint (`aeron:ipc`, its
default stream 10) subscribed to the first symbol's orders, logged a driver error for every order
and held that order stream back whenever the Archive thread stalled, so order intake timed out.
The Archive keeps its stock defaults; no other stream id changed.

- **Upgrade together, no mixed versions:** the matching engine, the OMS (`desk-server` or every
  `oms` shard) and `journal-replicate`. An old OMS publishes on streams no new engine reads, and
  the other way round, so orders silently go nowhere.
- **Journal mode:** the engine looks up its journal recordings by order stream id, so recordings
  made on the old ids are not replayed. Wipe the Aeron archive and the matcher journal (or start
  from an empty book) when deploying this change.
- **Rollback point:** rolling the engine or the OMS back past this change needs the same
  together-switch and another archive/journal wipe.

#### Customer order protocol (order entry reasons and client order ids)

This version changes only customer-facing formats on top of the formats listed below. Nothing
between the matching engine and the OMS changes: the engine↔OMS wire bytes keep their meaning
(the OMS's exact reject reason rides in a former pad byte that older readers ignore), so the
engine and the OMS may be upgraded independently for this change.

| Changed format | Who produces / reads it | Upgrade together |
|---|---|---|
| Customer WS frames `ORDER_UPDATE` (6), `ORDER_REJECTED` (4), `ORDERS_PLACED` (14) entries, `ORDER_ACCEPTED` (3) side byte; client `CLIENT_PLACE_ORDER` (50) side/tif bytes now model codes | OMS writes and reads them; `pri-gateway` relays them unchanged except one frame it builds itself (an `ORDER_REJECTED` when it cannot reach the OMS) | OMS shards and `pri-gateway`; every customer client (market maker, pressure client, scripts) |
| REST `POST /api/orders` body (decimal strings) and reply (`200` + order JSON, error bodies by reason name), WS JSON `place_order` amounts, `POST /api/trigger-orders` amounts | OMS | OMS and the customer clients |
| Transfer body `amount` (decimal string) and transfer lists' `amount` | `pri-gateway` parses the body and still sends `amount_atoms` to the OMS management port (that internal format is unchanged, so `pri-gateway` and the OMS need not go together for this); OMS and query service write the lists | each of `pri-gateway`, the OMS and the query service with the customer clients |
| `POST /api/withdrawals` `amount` (decimal string), withdrawal replies' `amount` / `fee`, `GET /api/trading-account` amounts (decimal strings, no `_atoms` suffix; the OMS management `/mgmt/v1/trading-account` view is built by the same function) | OMS | OMS and the customer clients (and any admin tool reading the management view) |
| Query service `GET /api/trading-account`, `/api/funding-account` (`/api/accounts`), `/api/positions` amounts (decimal strings, no `_atoms` fields; `decimals` dropped) | query service | query service and the customer clients |
| `CounterForwardOrderMeta` (OMS shard → OMS shard): same size, but the former 16-byte order type string now holds the order terms as model codes (`order_type`, `time_in_force`, `flags`, `source`) and `created_at_ms`; the client order id bytes are a validated id | OMS shards | all OMS shards together |

`pub-gateway` only builds market-data frames (`TRADE` side is a `Side` code since the trade
side change) and is not affected.

No-rollback points for this change: none of its own (no stored format changes). Rolling the
OMS back without rolling back `pri-gateway`, the query service and the customer clients breaks the
customer protocol in both directions, so roll these four back together: the OMS (all shards),
`pri-gateway`, the query service and the customer clients.

### Tiered order, trade, fill and event tables (migrations 060–061, `OrderFillV3`)

Orders live in `orders_active` (not finished) and `orders_recent` (finished less than 7 days
ago), both HASH-partitioned by `user_id` (16); older finished orders are in `orders_archive`
(monthly). Trades, fills and matching events have `*_recent` (HASH, 8 / 16 / 8) and monthly
`*_archive` tables. The old names `orders`, `trades`, `fills` and `matching_events` are
`UNION ALL` views with INSTEAD OF triggers for insert / update / delete (no `ON CONFLICT`
through a view); the `*_old` tables hold the pre-migration rows until dropped. pg-writer moves
finished orders active -> recent in the transaction that applies the status frame, and an archive
job (`PG_ARCHIVE_SECS` 60, `PG_ARCHIVE_KEEP_DAYS` 7, `PG_ARCHIVE_BATCH` 5000) moves old rows to
the archive. History queries must read the views (all tiers); only live-order readers use
`orders_active` / `orders_active_readable`.

Persist frame kind 20 `OrderFillV3` is `OrderFillV2` plus the order's `user_id`. Deploy order:
database migrations (the first pg-writer start applies them) -> pg-writer and redis-writer (they
read kinds 16 and 20) -> OMS (all shards, emits kind 20) -> everything else. An older pg-writer or
redis-writer does not know kind 20 and loses those status updates, so never start a new OMS
against old writers. Rollback: OMS first, then the writers. Migrations 060 and 061 are not
reversible in place: the old tables are kept as `*_old` (rows written after the cutover are only in
the tiers), so rolling back to a build without them needs a restore.

Earlier changes in this version that set the deploy order (all one wipe deploy):

- Persist frames V2 and migration 040 (order/side/status code columns): pg-writer, redis-writer,
  the OMS (all shards), the engine (its boot SQL), the query service upgrade together. No rollback once 040 is applied (old columns dropped; old binaries
  cannot read code columns or V2 frames).
- OMS order frames (kinds 15/16) and the forwarded order meta: the OMS (all shards), pg-writer and
  redis-writer together; the engine in the same release train. Roll forward only.
- Migration 041 (trigger orders in `orders`): carried by every process that runs migrations.
  Once applied, `trigger_orders` is gone and an older OMS silently loses trigger books; rolling
  back requires another wipe.
- Order and trade persist frames are never dropped (D12): with a full persist queue order flow
  stops until pg-writer drains it. They are lossless end to end only when the Aeron archive
  records the persist stream: set `EXCHANGE_ARCHIVE_CONTROL` on the OMS and pg-writer so that
  pg-writer replays what it missed after a restart; without it, frames in the Aeron term buffer
  are lost to a pg-writer that dies before reading them.

#### Engine trade ids

A trade's id is the matching engine's per-symbol trade sequence: from 1, +1 per fill, carried
by engine snapshots, journal replay and execution-log replay; a boot that seeds the books from
PostgreSQL (no journal, no execution log) continues after the symbol's highest `trade_id` in
`trades` or `fills`, and so does a journal-mode boot that finds nothing to replay for the symbol
(no snapshot, no prior recording, empty execution log). The engine sends it in `TradeNotification.sequence` and, on a taker execution
(OrderUpdate kind 6), in the 8 bytes that hold `remaining_qty` on the other kinds (always 0
there before). The frame keeps its template and size and no OMS reads that slot on kind 6, so
the engine and the OMS need not be upgraded together for it; an OMS reading an older engine
sees "no trade id".

- Upgrading the engine needs no execution-log wipe: replay accepts a recorded taker execution
  without an id where the new engine produces one with its id. This assumes the old log was
  only ever replayed from genesis (which execution-log mode always does): older engines
  published a per-boot trade counter from 0, equal to the engine's trade sequence only then.
  Otherwise the recorded trade notifications diverge on replay and the execution logs must be
  cleared.
- Rolling the engine back across this change in execution-log mode (`MATCHER_EXECUTION_DIR`)
  requires clearing the execution logs first: the older engine's replay sees the id bytes as a
  divergence and stops.
- No-rollback point: once the OMS writes trades by trade id, an engine older than this change
  restarts its published ids at 1 on every boot and reuses stored ids; pg-writer counts the
  collisions and the colliding trades are not stored.
- A PostgreSQL-seeded engine boot is best effort: trades the OMS or pg-writer had not yet
  written when the engine restarted are not in the stored maximum, so their ids are issued again.
  If only the engine restarted, the OMS may then skip a maker's settlement whose reused id is
  not above the maker order's last seen trade id (`settle_trades.rs`, `last_maker_trade_seq`).
  Journal and execution-log boots do not have this gap.

#### PostgreSQL-seeded engine boot

A boot that seeds the books from PostgreSQL (no journal, no execution log) loads the stored
live orders as they are and writes no order row: pg-writer stays the only writer, and the OMS
hears of every change.

- Open and partially filled rows that rest (limit GTC or post-only, on the symbol's grid) are
  seeded.
- Live rows of the engine's symbols that can never rest here (market, IOC, FOK or no price,
  whatever their status, pending included; and open or partially filled rows with an unknown
  side code or a price or quantity off the grid) are closed with the engine's normal CANCELED
  update, reason `admin_canceled` (carried in the update's `exact_reason` byte). The OMS
  releases their margin, pg-writer closes the rows and the customer gets an ORDER_UPDATE. The
  engine publishes each on every response stream (an OMS shard ignores users it does not own)
  when its symbol thread starts, and retries a publish Aeron refuses (a running OMS whose
  publication is not linked yet) for up to 5 s; what is still unpublished then is logged once
  at WARN with its count. Delivery to an OMS that starts later depends on the planned Redpanda
  copy of the engine's output. One log line per order names the reason. PostgreSQL may lag a
  running OMS, so a close can name an order the OMS already closed: the OMS releases nothing
  for it, but the customer gets a second ORDER_UPDATE (`admin_canceled`). A change of a
  symbol's tick or lot size closes, at the next such boot, every stored order off the new grid.
- Pending rows (status 1) that could rest (limit GTC or post-only with a price) are neither
  seeded nor closed nor sent again: they stay pending and the OMS keeps their margin until the
  user cancels them (the engine answers a cancel for an id it does not hold with CANCELED
  quantity 0). Logged per order and counted in `engine_boot_pending_orders_total`. This is
  interim: in the DR phase, once engine/OMS reconciliation can prove whether the engine
  received them, they are to be put back on the book.
- Rows of unlisted symbols are logged per order and left alone (no engine serves them; the OMS
  refuses to boot on them).
- A book that is crossed after the seed halts its symbol: no order is changed, a new order is
  rejected `instrument_not_trading`, a cancel is ignored, and no depth is published. The boot
  logs an ERROR with the symbol, best bid, best ask and crossing order ids and counts it in
  `engine_crossed_book_halts_total` (alert on > 0; refused inputs in
  `engine_halted_symbol_inputs_total`). The operator fixes the rows and restarts the engine.
- Upgrade: engine and OMS upgrade independently. An OMS older than this change ignores
  `exact_reason` on CANCELED and closes those rows `user_canceled`; an engine older than it
  writes the rows itself again, as before. Required order for the desk-server multi-desk
  deployment (several desks, each preloading every user's orders): upgrade the desks before the
  engine. An old desk applies every boot close it receives, not only its own users', so each
  desk would release the margin and push the update again; a new desk applies only its own.
  Split OMS mode filters by owning shard already and has no required order.

#### Fills and trade rows

The OMS publishes one `fills` row per side of every trade (persist kind 18: the side's fee and
realized PnL, keyed by `(symbol, trade_id, liquidity)`) and the `trades` row (kind 17, keyed by
`(symbol, trade_id)`), both under the engine's trade id. The maker's owner (OMS shard or desk)
publishes the maker fill and the trade row; the taker's owner publishes the taker fill and the
same trade row. So every trade row is published twice (by two shards when maker and taker
live on different ones), which doubles the kind-17 volume; pg-writer stores the first and
drops the other (same key and content, only the publisher's timestamp differs, not counted as
a collision). When the engine's taker execution details are missing (no maker order id on
that fill) the taker's path publishes no trade row, and the row then comes from the maker's
owner only. Fees are computed from rates in millionths (configured
bps × 100); the fills' fees are exactly what the insurance fund received. The retired kinds 4
(trade insert) and 12 (trade side PnL) are no longer produced; writers count them as unknown.

- Engine and OMS stay independently upgradeable: the engine↔OMS frames are unchanged by this.
  A new engine with an older OMS works fully. A new OMS with an older engine settles every
  fill correctly but writes no taker fill row (the older engine sends no trade id; each such
  fill is counted in `oms_fill_missing_trade_id_total`). Upgrade the engine before or with the
  OMS to get every fill row.
- The OMS needs `pg-writer` and `redis-writer` at the version that knows kinds 17/18 (the
  `fills` table and migration 042) running first; an older writer skips them as unknown.
- No-rollback point: migration 042 (it drops `trade_side_pnl` and the trade fee columns and
  re-keys `trades`). An OMS older than this change publishes only kinds 4/12, which the new
  writers skip, so no trades or fills rows are written; rolling back past 042 needs a wipe.
  The readers of `trades` / `fills` must be at this version too: `query-service` and
  `lightning-data` (an older `lightning-data` selects `trades.id`, which 042 removes, so its
  `/api/market-trades` fails).

#### Customer fills and trade ids (phase 2 of the data-model change)

Customer-visible changes of this task: `GET /api/trades` is now the fills shape (the old
`id` / `value` / float `price` / `side` fields are gone; the OMS `GET /api/trades` array and the
query service paged list carry the same items) and `GET /api/fills` serves the same data;
`pri-gateway` forwards `/api/fills`. The public and private `TRADE` frame (`msg_type` 20) grows from
41 to 49 bytes (`trade_id` appended); a decoder that reads the first 41 bytes keeps working.

- The OMS single-desk feed and the `market-data-gateway` take the id from
  `TradeNotification.sequence`; no process-to-process wire byte changes in this task, so no
  two processes have to be upgraded together for it. The `TradeNotification.sequence` the
  gateway reads is the trade id only from an engine at the version of "Engine trade ids" above;
  an older engine sends a per-symbol counter that restarts at 1 on every boot, so those ids
  repeat after restarts and do not match the `fills` rows.
- The OMS `GET /api/fills` and the query service read the `fills` table (migration 042), so they
  show rows only once the OMS writes them (see "Fills and trade rows").
- Deploy as one wipe deploy with phase 1 (D9), in the order of "Release rule and deploy order"
  above. Customer clients that decode `TRADE` or read `/api/trades` must be updated; there are
  no compatibility shims.

#### Accounts and wipe

- Before deploying it, wipe PostgreSQL, Redis, the Aeron archive, the matcher journal and the
  matcher execution logs (`MATCHER_EXECUTION_DIR`).
  Never deploy it onto existing data: legacy `risk_accounts` rows with no cash are restored
  at their old equity, which mirrored the wallet, so that money would exist twice; and an
  Aeron archive replayed into an empty database re-applies old absolute wallet overwrites.
  There is no balance migration.
- Never run a `pg-writer` older than this version with this OMS. An older one skips the
  `TransferApplied` frame (kind 14) as unknown and advances its checkpoint, yet applies the
  new `RiskAccountSet`: the transfer row stays Pending while the stored account already
  contains it, and the next boot applies it again. Upgrade `pg-writer` and `redis-writer`
  first. They refuse `AccountSet` and absolute `InsuranceFundSet` frames (logged, counted as
  `refused_absolute`); nothing at this version emits them.
- Start order: see "Release rule and deploy order" above. The engine cancels stale and crossed
  orders directly in PostgreSQL at startup, so the OMS must take its boot snapshot after that.

#### Migration 038

`038_orders_user_created_index` builds `idx_orders_user_created` with `CREATE INDEX
CONCURRENTLY`, so writes to `orders` continue during the build. If the build fails (or the
process stops mid-build) PostgreSQL leaves an INVALID index, and `IF NOT EXISTS` will skip it
on the next run while the migration may already be recorded. After a failed or interrupted
deploy check:

```sql
SELECT indisvalid FROM pg_index WHERE indexrelid = 'idx_orders_user_created'::regclass;
```

If it is `false`: `DROP INDEX CONCURRENTLY idx_orders_user_created;`, then
`DELETE FROM _schema_migrations WHERE version = '038_orders_user_created_index';`, and
restart so the migration runs again.

#### Migration 039

`039_trade_fees` added `trade_side_pnl.fee_atoms` and relaxed the `trades` CHECK so fees
could be negative; migration 042 drops `trade_side_pnl` and recreates `trades` without fee
columns (fees and realized PnL now live on `fills`). On the wiped database of this version 039 only runs on the way to 042. It sets
`lock_timeout = '5s'` so it fails instead of queueing behind a long read; a timeout applies
nothing (one transaction) and `pg-writer` exits at startup: rerun once the reads have finished.

#### Gateway–OMS frame version 3 (gateway and OMS together)

The frame header between the gateway and the OMS grew from 40 to 48 bytes (version 2 → 3): the last 8
bytes carry the latency-trace id. A version-2 peer refuses a version-3 frame, so **upgrade every gateway
and every OMS shard together**, and roll them back together; there is no mixed state. The OMS → engine
order frame is unchanged in size (the id sits in reserved pad bytes), so engines upgrade on their own.

### Per-order latency tracing

`TRACER_ENABLED=1` on the gateway, the OMS and the engine turns on 13 checkpoints per order, from the
gateway's WebSocket receive to the gateway's socket write:

1. gateway: WS frame received · command popped · sent to OMS
2. OMS: command received · sent to engine
3. engine: order received · matched · reply sent
4. OMS: reply received · reply sent to gateway
5. gateway: reply received · queued for the writer · written to the socket

Only 10% of orders are traced (`TRACE_SAMPLE_PERCENT` on the gateway, default 10, 0 to 100; the first N of every 100 orders). The beacon channel uses 128 MiB terms (`aeron:ipc?term-length=128m`, three terms of shared memory in the Aeron directory); a checkpoint the channel refuses is dropped and counted by `trace::publish_refused()`.

The gateway mints the trace id (wall-clock nanoseconds, the gateway id in the low 6 bits, so at most 64
gateways) and the frames carry it; the beacon tracing id is its decimal text. Each recording thread writes
into its own lock-free ring (about 20 ns per checkpoint); one drain thread per process publishes to
beacon over Aeron IPC (`aeron:ipc`, stream 1001). A full ring drops the checkpoint and counts it.

Beacon reports, per window (`aggregation.flush_interval_secs`), for each of the 12 neighbouring segments
and for the whole path: average, p99, p999, p9999 and the worst case with its trace id
(`worst_case_ref`, debug log `Latency report generated`). Completed chains are not kept, so the worst
case is found by that id in the window's report. Only the first reply to a placed order is traced;
cancels and later fills are not. Across machines the checkpoints use each host's wall clock; beacon
corrects clock offsets, but expect some error. The old beacon client of the OMS and the engine now needs
`LEGACY_TRACER_ENABLED=1`.

`scripts/run_gateway_oms_baseline.py` starts beacon with `OMS_BENCH_BEACON=<beacon binary>` (Mac only).

### Boot

Each trading account's order margin is rebuilt from its open orders. A boot fails (on
purpose; restart once `pg-writer` has caught up) when a transfer the previous process
applied turns Done in PostgreSQL after the boot read it Pending. An open order whose remaining
margin cannot be derived (its `filled_atoms` disagree with its `trades` rows, as after a
PG-seeded engine reused trade ids, or a value off the tick/lot grid) does not stop the boot, in
either mode: it is logged as an error (the log names the order), counted
(`ORDERS_RESTORED_WITH_FULL_MARGIN`) and restored with its full initial margin, which is never
below what it still holds (over-reserving only delays a transfer out until the order ends).

Boot loads order state as stored and never rewrites it on a guess. A trigger's child order that
is still pending with no engine answer (the OMS stopped between firing it and the engine's
reply) is never re-sent (it may already have executed) and never closed: it stays pending with
the margin the boot restored for it, its fills settle normally if it rests in the engine, and
otherwise the user cancels it (the engine answers the unknown id with a zero-quantity cancel,
which releases the margin and closes the row). Known gap: a single desk processes that
zero-quantity reply only while the user has a WebSocket session on the desk; otherwise the
child stays pending with its margin. The OMS counts and logs these children at boot.

A position or open order in a symbol this build does not list also refuses the boot, in
both modes; the log names the user, the order and the symbol. List the symbol or close the
row before restarting.

### Management channel

The OMS management port (`MGMT_ADDR`, bearer `OMS_MGMT_TOKEN`) is HTTP on its own `oms-mgmt`
thread; it never uses Aeron and is never reachable through a customer gateway. Every
management command goes the same way: the route validates it and puts a fixed-size command
on a bounded queue, one per order worker; the worker takes at most one command per loop and
applies it; a command that needs an answer (a transfer) puts its result on a result queue,
which the `oms-mgmt` thread drains every millisecond. Transfers go to the user's worker and
answer 503 when its queue is full.

### Mark prices

Split OMSes and liquidator independently pull marks with the unary gRPC
`riskfeed.v1.MarkFeed/GetMarkPrices` method. Set `RISK_FEED_GRPC_URL` on each
consumer. OMS applies marks on its mark-feed thread. Aeron carries account
snapshots to liquidator, which uses its own gRPC prices for risk decisions.
When a feed is unavailable or its quote expires, ordinary forced liquidation
continues using the last accepted price. Transfer out, admission for positions
with an unavailable mark, and new ADL checks require eligible quotes. The OMS
exposes read-only status at `GET /mgmt/v1/mark-prices` and `GET /mgmt/v1/health`.

The OMS and liquidator apply first-mark and ordinary jump bands to gRPC quotes. A disputed quote
keeps the last accepted price and blocks mark-dependent withdrawals. A large move
requires three agreeing updates across at least `MARK_CONFIRM_MIN_MS`. Per-source
sequence checks prevent replay from counting toward confirmation. The management
bearer token authorizes `DELETE /mgmt/v1/mark-prices/:symbol/reference` to release
the band for the next valid fresh quote of that symbol. For a move beyond the
confirmation limit, release the symbol on the live OMS consumers and on the
liquidator before publishing the next quote. Liquidator serves the same route on
its optional management port, on the existing feed thread.

OMS and liquidator resolve instrument IDs from the lightning-data catalog at
startup. Their feed threads publish accepted ticks and quote metadata to atomic
slots for those IDs. Liquidator polls changed slots and sees the latest accepted
price visible at that poll. Multiple quotes between polls can coalesce. Commands
that already entered the outbound queue continue through the ordinary OMS recheck.
OMS also uses the slots for force-order rechecks and mark diagnostics. A separate
OMS task consumes changes and updates existing holder PnL and equity caches.
Transfers and admission that depend on those caches require a current projection.

The included [test risk-feed](services/risk-feed/README.md) serves an ordered
fixture. Configure a real price source before using the direct feed for live trading.

---

## Environment Variables

Account- and transfer-related settings (not a complete list).

| Variable | Process | Meaning |
|---|---|---|
| `DESK_PUBLIC_MARKET_DATA` | `desk-server`, `oms` | `1` or `true`: subscribe to depth (a single desk consumes trades either way). Its mid is the single desk's mark-price feed; split OMS marks come from `RISK_FEED_GRPC_URL` |
| `RISK_FEED_GRPC_URL` | `oms`, `liquidator` | Direct gRPC mark feed endpoint |
| `CATALOG_CONFIG` | `oms`, `liquidator` | JSON file for the shared Catalog SDK. Required for gRPC marks and external liquidation. Pin the same trading version in both services. See [services/oms/README.md](services/oms/README.md) and [services/liquidator/README.md](services/liquidator/README.md). |
| `MARK_STALE_MS` | `oms`, `liquidator` | Maximum eligible mark age measured from the provider's observation. Default `30000` |
| `RISK_FEED_RPC_TIMEOUT_MS` | `oms`, `liquidator` | Feed connection and request timeout. Default `500` |
| `LIQUIDATOR_DB_URL` | `liquidator` | PostgreSQL URL the liquidator reads its start-up state from (cash, positions, margin mode, pg-writer checkpoints). After that it follows the OMS's persist events (stream 30) and applies whatever it receives |
| `LIQUIDATOR_START_TIMEOUT_S` | `liquidator` | How long start-up waits for pg-writer to catch up with the persist stream before reading the baseline. Default `60` |
| `LIQUIDATOR_OWNER_EPOCH` | `oms`, `liquidator` | The same value on both; the OMS checks it on every liquidation command |
| `MARK_MAX_JUMP_BPS` | `oms`, `liquidator` | Ordinary jump band and agreement band for confirmations. Default `1000` |
| `MARK_FIRST_JUMP_BPS` | `oms`, `liquidator` | Jump band against the last known anchor at startup or after a quote ages out. Default `1000` |
| `MARK_CONFIRM_MIN_MS` | `oms`, `liquidator` | Minimum elapsed time for a large-move confirmation. Default `10000` |
| `MARK_CONFIRM_MAX_BPS` | `oms`, `liquidator` | Largest move that confirmation can accept. Default `5000` |
| `LIQUIDATOR_MGMT_ADDR` | `liquidator` | Optional HTTP listen address for reference release |
| `LIQUIDATOR_MGMT_TOKEN` | `liquidator` | Bearer token for its management route, at least 32 bytes |
| `TEST_ENDPOINTS` | `desk-server`, `oms`, `gateway` | `1`: enable `POST /api/debug/mark-price` |
| `WITHDRAW_FEE_ATOMS` | `desk-server`, `oms` | Flat withdrawal fee added to the amount and frozen with it; default `100000000` (1 USDT) |
| `MGMT_ADDR` | `oms` | Management HTTP port (`/mgmt/v1/health`, `/mgmt/v1/transfers`, `/mgmt/v1/trading-account`, `/mgmt/v1/mark-prices`); unset = not served; set but unusable (short token, bind failure) = the OMS exits |
| `OMS_MGMT_TOKEN` | `oms`, `gateway` | Bearer token of the management port, at least 32 characters |
| `GATEWAY_OMS_MGMT_TARGETS` | `gateway` | Management `host:port` of each OMS shard, in shard order; unset = transfer routes answer 503 |
| `MM_TRANSFER_ATOMS` | `market-maker` | Amount moved into trading at start; default `1000000000000` (10,000 USDT) |

**Liquidator state source (wire change, upgrade together).** The liquidator no longer receives periodic full account snapshots from the OMS. It reads cash, positions and margin mode from PostgreSQL when it starts, then applies the OMS's persist events as it receives them (no gap, freshness or heartbeat check). For this the position persist frame gained the maintenance margin, bankruptcy price and liquidation remainder, and migration `055_position_liquidation_inputs` adds the columns. The position upsert, position delete and order upsert frames also name the instrument by its 2-byte `symbols.instrument_id` instead of the 16-byte symbol text, and lost their padding (upsert 78 bytes, delete 12, order 100). Every configured symbol therefore needs an `instrument_id` before the OMS starts (it refuses to start otherwise); pg-writer and redis-writer load the id table at start and reload it every 2 s, the liquidator reads it at start. Frames with an id the writers do not know are skipped and counted. Upgrade the OMS, pg-writer, redis-writer and liquidator together, and roll them back together: the old and new layouts are not readable by each other. `LIQUIDATOR_STATE_CHANNEL` and `LIQUIDATOR_OWNER_SWEEP_TTL_MS` no longer exist.

**Database stores instruments by id (wire and schema change, upgrade together, no rollback past it).** Migrations `057` (positions, orders, isolated_margin_markets) and `058` (trades, fills, matching_events, funding_history, funding_state) replace the `symbol` column by `instrument_id` (foreign key to `symbols.instrument_id`, allocated in creation order; BTC/ETH/SOL are 1, 2, 3). Each table has a `*_readable` view that adds `symbol` back for people and reports; code that wants the text reads the view, code that has only the text writes with `instrument_id_of('SYM')`. The trade, fill, matching-event and funding-settled persist frames also carry the 2-byte id instead of the symbol text (trade 51 bytes, fill 70, matching event 79, funding settled 42, no padding). Upgrade the OMS, gateway, pg-writer, redis-writer, liquidator and matching-engine tools together; once the migrations ran, the old binaries cannot read the tables.

---

## Order Types

| Type | Behaviour |
|---|---|
| `limit` (GTC) | Rests in the book until filled or cancelled |
| `market` | Fills against the best available price, IOC semantics |
| `ioc` | Fills immediately, cancels remaining |
| `fok` | Fill-or-kill: all-or-nothing |
| `post_only` | Rejected if it would immediately match (maker only) |

---

## Quick Start (local dev)

Prerequisites: Rust stable, PostgreSQL on `localhost:5432`, Aeron media driver running.

```bash
# Run database migrations and start desk-server
DATABASE_URL=postgres://user:password@localhost:5432/mydb \
cargo run --bin desk-server

# Public live market data WebSocket, default port 4010
cargo run --bin market-data-gateway

# Slow/cold REST data service, default port 4002
DATABASE_URL=postgres://user:password@localhost:5432/mydb \
cargo run --bin lightning-data

# In a separate terminal — start the matching engine
DATABASE_URL=postgres://user:password@localhost:5432/mydb \
SYMBOLS=BTC_USDT \
cargo run --bin exchange-engine
```

Frontend (separate repo — Vue 3 + Vite):

```bash
cd ../exchange-frontend
npm install
npm run dev          # http://localhost:5173
```

---

## WebSocket API

Connect to `wss://<host>/ws`.

For a web client, call `POST /api/auth/login` with the user's email and password to obtain a JWT. Send `{"type":"auth","token":"<jwt>"}` on the private WebSocket and wait for `AUTH_OK` before loading `GET /api/trading-account` and `GET /api/positions` with `Authorization: Bearer <jwt>`. In the gateway/OMS deployment, the authenticated user's sockets receive private updates automatically. Load both snapshots again after reconnecting. If an update arrives while a snapshot request is in flight, refresh the affected snapshot so an older response does not replace it.

**Production private order flow is SBE binary both ways.** Every binary WebSocket frame begins with a 1-byte `msg_type`, followed by a fixed-layout little-endian payload. Legacy JSON/text parsing may still exist for compatibility and non-hot-path local tools, but production clients should use the binary frames below.

Public market data is served by `market-data-gateway`, not by `desk-server`.

### Client → Server (SBE binary)

See `libs/transport/src/wire/ws_sbe.rs` for exact layouts and helpers.

| `msg_type` | Name | Size | Key fields |
|---|---|---:|---|
| 50 | `CLIENT_PLACE_ORDER` | 37 B | `client_order_id: u64`, `symbol: [u8;8]`, `side: u8`, `tif: u8`, `price_ticks: i64`, `quantity_lots: i64` |
| 51 | `CLIENT_CANCEL_ORDER` | 9 B | `order_id: i64` |
| 52 | `CLIENT_PING` | 1 B | none |

`side`: `1=Buy`, `2=Sell`. `tif`: `1=GTC`, `2=IOC`, `3=FOK`, `4=PostOnly` (the model codes;
`0` is refused with `invalid_side` / `invalid_order_type`). `price_ticks=0` means a market
order. A non-zero `client_order_id` is used as the decimal string of that number; 0 = none.

JSON `place_order` / `place_orders` (and REST `POST /api/orders`, `POST /api/trigger-orders`)
take prices and quantities as **decimal strings only** (`"price": "50000.5"`); a JSON number is
refused with `invalid_price` / `invalid_quantity`. A `client_order_id` is 1–32 characters of
`[0-9A-Za-z_-.:]`; anything else is refused whole (never truncated) with
`invalid_client_order_id`. In split mode (gateway + OMS) and on REST, the same id with the same
content returns the original order, and other content is refused with
`duplicate_client_order_id` (also for a second order with the same id inside one `place_orders`
batch). The single-desk WS path does not dedupe client order ids. Known gaps (by design, no lock around the
worker's map): REST sees an id first used on WS only once that order reaches Redis, and a REST
and a WS order with the same id sent at the same moment can both be placed. The dedupe window in split mode is
each order worker's in-memory map of the last 2^20 client order ids (`ADMISSION_CACHE_CAPACITY`,
oldest evicted first; the worker never reads PostgreSQL): an id evicted from it, or whose REST note
was lost to a full worker inbox (counted, logged), is accepted as a new order. At boot each map is
refilled with its users' newest ids from PostgreSQL. Memory: the map and its eviction queue are
allocated in full at boot, about 270 MB per worker; size hosts for `OMS_WORKER_COUNT` × 270 MB. System orders (triggers fired,
liquidations) carry no client order id; a fired trigger's child links to it by
`parent_order_id`. An order sent before `auth` succeeds gets `AUTH_ERROR`.

### Server → Client (SBE binary)

All frames: `[msg_type: u8][payload...]`. See `libs/transport/src/wire/ws_sbe.rs` for exact byte layouts.

**Private messages:**

| `msg_type` | Name | Key fields |
|---|---|---|
| 1 | `AUTH_OK` | `user_id: i64` |
| 2 | `AUTH_ERROR` | `reason: str` |
| 3 | `ORDER_ACCEPTED` | `order_id: u64`, `client_order_id: u64`, `price`, `qty`, `side: u8` (`Side` code) |
| 4 | `ORDER_REJECTED` | refused before it got an order id: `[reason: u8][coid_len: u8][coid]` |
| 5 | `ORDER_SUBMITTED` | `order_id: u64`, `client_order_id: u64`, `ts: u64` |
| 6 | `ORDER_UPDATE` | `[order_id: u64][status: u8][reason: u8][coid_len: u8][_pad: 5][filled_qty: f64][last_fill_price: f64][ts_ms: u64][trade_id: u64][coid]` (49 + coid_len B) |
| 14 | `ORDERS_PLACED` | per order in request order: `[client_order_id: u64][order_id: u64][status: u8][reason: u8][_pad: 6]` |
| 7 | `CANCEL_SUBMITTED` | `order_id: u64`, `ts: u64` |
| 8 | `BALANCE_UPDATE` | wallet (funding account) only: `asset: [u8;8]`, `available: f64`, `frozen: f64`; trading-account changes are sent as 16 |
| 9 | `POSITION_UPDATE` | `symbol: [u8;8]`, `qty: f64`, `avg_price: f64` |
| 13 | `ERROR_MSG` | `message: str` |
| 16 | `TRADING_ACCOUNT_UPDATE` | `equity`, `available`, `used_margin`, `order_margin`, `unrealized_pnl`, `transferable: i64` (atoms), `status: u8` |
| 17 | `PERP_POSITION_UPDATE` | `symbol: [u8;16]` (zero-padded), `side: u8` (0 long, 1 short), `quantity_lots: i64`, `entry_price_ticks: i64`, `used_margin_atoms: i64`, `account_version: u64` (50 B including type) |

After an ADL is committed and applied by the owning OMS, frame 16 refreshes the trading balance and frame 17 updates the named perpetual position. A zero `quantity_lots` removes that position. Convert lots and ticks with the instrument's quantity step and price tick. `account_version` is the committed version for the position update.

**Public market-data broadcast (`market-data-gateway`):**

| `msg_type` | Name | Key fields |
|---|---|---|
| 20 | `TRADE` | `[price: f64][qty: f64][side: u8][_pad: 7][ts: u64][symbol: u8×8][trade_id: u64]` (49 B; `trade_id` appended, the symbol stays at bytes 33..41) |
| 21 | `DEPTH` | `symbol: [u8;8]`, N bid/ask levels (`price: f64`, `qty: f64`) |
| 22 | `TICKER` | `symbol: [u8;8]`, `open/high/low/close/vol: f64`, `ts: u64` |
| 23 | `KLINE` | interval, OHLCV, `ts: u64` |
| 24 | `AGG_TRADE` | interval aggregate trade bucket |

`TRADE` `side` is the taker's `Side` code (`1=Buy`, `2=Sell`). `trade_id` is the engine's per-symbol
trade id, the same id that `fills` rows, `ORDER_UPDATE.trade_id` and `GET /api/fills` carry; 0 means
no single trade (the legacy standalone paths send one summed frame per order).

`ORDER_UPDATE` `status` is the order status code: `1=pending 2=open 3=partially_filled
4=filled 5=canceled 6=rejected 7=untriggered`. `reason` is `0` (none) or an order reason
code: `1–9` end an order canceled (e.g. `1=user_canceled`, `3=ioc_remainder`,
`4=fok_not_filled`), `20–42` end it rejected (e.g. `20=invalid_symbol`,
`21=instrument_not_trading`, `24=invalid_price`, `29=invalid_client_order_id`,
`30=duplicate_client_order_id`, `31=insufficient_margin`, `35=reduce_only_would_increase`,
`39=system_busy`); the full table is `OrderReason` in `libs/model`. An IOC that partly
fills ends `canceled` / `ioc_remainder`. `filled_qty` is cumulative, `ts_ms` Unix
milliseconds, `trade_id` the engine's id of the trade that the update's fill belongs to (the last one
it covers; 0 when the update has no fill or the engine sent no id). Once an order has an id, every refusal reaches the
customer as an `ORDER_UPDATE` (status `rejected` or `canceled` with its reason), never as
`ORDER_REJECTED`.

---

## REST API

| Method | Path | Auth | Description |
|---|---|---|---|
| POST | `/api/auth/register` | — | Create account |
| POST | `/api/auth/login` | — | Login, returns JWT |
| POST | `/api/auth/refresh` | JWT | Refresh auth token |
| GET/PATCH | `/api/user/profile` | JWT | Read or update user profile |
| PATCH | `/api/user/password` | JWT | Change password |
| POST | `/api/kyc` | JWT | Submit KYC-style profile data for the demo system |
| GET | `/api/accounts` | JWT | Funding wallet balances |
| GET | `/api/balances` | JWT | Alias for `/api/accounts` |
| GET/POST | `/api/transfers` | JWT or API key | List or create wallet ↔ trading-account transfers |
| GET | `/api/trading-account` | JWT or API key | Trading account: `equity`, `available`, `used_margin`, `order_margin`, `unrealized_pnl`, `transferable` (decimal strings), `status`, `mark_available` |
| GET | `/api/orders` | JWT | The caller's orders; filters `order_id`, `symbol`, `status` (`open`, `history` or a status name, e.g. `untriggered` for pending trigger orders), `limit` |
| POST | `/api/orders` | JWT | Place order. Body `symbol`, `side`, `order_type`, `price` / `quantity` (decimal strings), `client_order_id`, `reduce_only`. `200` with the order (as `GET /api/orders` shows it) once it has an id, whatever its status; refused before an id: `400` `{"error": reason, "reason": reason}` (`429` for `rate_limited`, `503` for `system_busy` / `engine_unavailable`) |
| DELETE | `/api/orders` | JWT | `?order_id=N` cancels one order (trigger orders too); without `order_id` cancels all open orders (optional `symbol`) |
| GET | `/api/fills` | JWT | The caller's fills, one per side of a trade, newest first; filters `symbol`, `order_id`, `limit` (default 50, at most 500). A JSON array of `{trade_id, symbol, order_id, client_order_id, side, liquidity, price, quantity, fee, fee_asset, realized_pnl, time}`: names for enums, decimal strings for price / quantity / fee / realized PnL (`fee` negative = rebate), `trade_id` / `order_id` as strings, `time` in Unix milliseconds. A self-trade lists both fills |
| GET | `/api/trades` | JWT | Same handler and answer as `/api/fills` |
| GET | `/api/positions` | JWT | Current perpetual-swap positions from memory: `symbol`, `side`, `leverage`, and `quantity`, `entry_price`, `mark_price`, `liquidation_price`, `unrealized_pnl`, `used_margin` as decimal strings |
| GET | `/api/funding` | — | Funding state for a symbol |
| POST | `/api/trigger-orders` | JWT | Create a trigger order (list: `GET /api/orders?status=untriggered`; cancel: `DELETE /api/orders?order_id=`) |
| GET/POST | `/api/withdrawals` | JWT | List or request withdrawals |
| POST | `/api/deposit/credit` | Service token | Idempotent deposit credit from a chain watcher |
| POST | `/api/withdrawals/:id/status` | Service token | Advance withdrawal status after chain-service actions |
| POST | `/api/admin/config` | Admin token | Halt/resume trading and update symbol config |
| GET | `/api/admin/config` | Admin token | Read symbol config |
| POST | `/api/admin/force-close` | Admin token | Force-close a user position |
| POST | `/api/admin/revoke` | Admin token | Revoke a user's outstanding tokens |
| POST | `/api/admin/unrevoke` | Admin token | Restore a user's login ability |
| GET | `/api/tickers` | — | 24h ticker stats |
| GET | `/api/klines` | — | Historical OHLCV candles |
| POST | `/api/test-funds` | JWT | Add sandbox USDT to the authenticated user's wallet |
| POST | `/api/robot-funds` | Robot JWT | Fund the market-maker service account |
| POST | `/api/debug/mark-price` | Test-only | Force mark price when `TEST_ENDPOINTS=1` |
| GET | `/metrics` | — | Process metrics |

See [`docs/api/README.md`](docs/api/README.md) and [`docs/api/openapi.yaml`](docs/api/openapi.yaml) for the testnet-oriented API guide and machine-readable schema.

### Query service

`query-service` (`QUERY_PORT`, default 4050) answers a customer's read-only queries from
PostgreSQL. The rows are written by pg-writer asynchronously, so an answer may trail the live
OMS by seconds; every answer says so with `"source": "postgres"`, a constant `lag_note`, and
`as_of` (server time of the answer). Mark-based values (mark price, unrealised PnL,
liquidation price, transferable) are not stored and come only from the OMS.

| Path | Answer |
|---|---|
| `GET /api/funding-account` | Funding wallet, one row per asset the user holds a row for (USDT and coins): `balance`, `frozen` (held by in-flight withdrawals), `available` = balance − frozen, as decimal strings |
| `GET /api/accounts` | Alias of `/api/funding-account`, same answer |
| `GET /api/trading-account` | Last stored snapshot of the trading account, which is margined in USDT only (`"margin_asset": "USDT"`): decimal strings named as in the OMS answer: `equity`, `cash`, `used_margin` (position margin; per position in `/api/positions`), `order_margin`, `available` (cash − used − order margin, as the OMS restores it), plus `status`. `equity` includes unrealised PnL as of the last snapshot, `available` does not (`snapshot_note` says so). A user with no stored row gets zeros, status `normal` and `"snapshot": false`: a default, not a stored fact |
| `GET /api/positions` | Perpetual positions, one per symbol, by symbol: `side`, `qty_lots`, `entry_price_ticks`, `leverage`, plus `quantity`, `entry_price`, `used_margin` as decimal strings (`quantity`/`entry_price` are null for a symbol this build does not list) |
| `GET /api/orders?status=&symbol=&order_id=` | Orders, each as the OMS `GET /api/orders` shows it (`order_id` / `parent_order_id` strings, enums by name, amounts as decimal strings, times in Unix ms). `status=open` (`pending`, `open`, `partially_filled`), `status=history` (`filled`, `canceled`, `rejected`), or one status name (e.g. `untriggered` for trigger orders); anything else is a 400. One order is `order_id=<order_id>` (a positive integer, else 400): the same list answer with 0 or 1 items; another user's id gives an empty page, like an id that does not exist |
| `GET /api/fills?symbol=&order_id=` | The caller's fills, one per side of a trade (a self-trade lists both), in the `fill_json` shape described under `GET /api/fills` above, with the usual paging envelope. `GET /api/trades` is the same handler |
| `GET /api/transfers` | Funding ↔ trading transfers: `direction` (`to_trading`/`to_funding`), `amount` (decimal string), `status` (`pending`/`done`/`rejected`), `reject_reason` (null unless rejected), `client_transfer_id`, `created_at`, `finished_at` |

- **Addressing**: fixed paths only, every selector is a query parameter; there are no path
  parameters (an unknown path is a 404).
- **Auth**: `Authorization: Bearer <JWT>` on every path but `/health`; each answer holds only the
  caller's own rows. A user in the Redis set `auth:revoked` gets 401, checked per request on one
  shared connection; if Redis cannot be read the answer is 503. `REDIS_URL` unset means
  `redis://127.0.0.1:6379/0` (as in the OMS and the account service); only an explicitly empty
  `REDIS_URL` turns the revocation check off (warned at startup).
- **Paging** (every list): `page` (from 1, default 1) and `page_size` (1–200, default 20;
  `limit` is accepted as an alias). Anything else is a 400, never clamped. Lists answer
  `{"items", "page", "page_size", "total", "total_capped", "total_pages", "as_of", "source",
  "lag_note"}`; `total` counts rows under the same filters, and a page past the last has empty
  `items`. Each list reads its total and its page in one snapshot.
- **Limits**: counts stop at 10,000 rows: `total` is at most 10,000 and `total_capped: true`
  says there are more. Rows past the first 10,000 are unreachable by design: no row past the
  10,000th is ever returned, and a page is empty when `(page - 1) * page_size >= 10000`.
  The pool is read-only. Each SQL statement is cut off after `QUERY_STATEMENT_TIMEOUT_MS`
  (default 2000) and answered 503 `query timed out`; waiting longer than
  `QUERY_ACQUIRE_TIMEOUT_MS` (default 1000) for a free connection, or an unreachable
  database, is 503 `database unavailable`; other database errors answer a generic 500
  `internal error`.
- **Fills cost**: `/api/fills` reads the caller's rows of `fills` through `idx_fills_user_created`
  (`user_id, created_at DESC, symbol, trade_id DESC`), joined to `orders` by order id only for the
  page's `client_order_id`, so a page costs the same however many fills the user has; deep offsets
  are cut at 10,000 rows like every list.
- **Order**: orders newest first by `created_at` then `id`; fills newest first by `created_at`, `symbol`, `trade_id` descending (`liquidity` last, for the two fills of a self-trade); transfers by `id`
  descending; positions by symbol; funding rows by asset. Paging is by offset, so rows written
  while a client pages can shift rows between pages.

---

## Performance

All benchmarks run on an Apple M4 MacBook Pro, single core, in-process (no network hop).

### Matching Engine Throughput

| Scenario | Throughput | Notes |
|---|---|---|
| Single GTC limit order | **5.6M orders/sec** | Realistic mix: ~50% match, ~50% insert |
| Batch (20 orders) | **8.6M orders/sec** | Primary path for high-frequency flow |
| Market order (IOC) | **6.1M orders/sec** | Eats all available levels, never rests |
| Deep book — single (400 levels) | **8.4M orders/sec** | O(log N) unaffected by book depth |
| Deep book — batch (400 levels) | **21M orders/sec** | Cache locality maximised in batch |

### Matching Engine Latency (per order, in-process)

| Metric | Single order | Batch (20 orders) |
|---|---|---|
| P50 | **84 ns** | **68 ns** |
| P99 | **1 042 ns** | **733 ns** |

Latency is measured from `place_order()` call to result return, including order book traversal,
price matching, and market data snapshot generation. No allocations on the hot path —
all buffers are pre-allocated (`SmallVec`, arena SkipList, rtrb ring buffers).

### Internal Processing Latency

Measured from the moment the server **receives** the client's WS frame to the moment the response WS frame **has been written to the socket** — the complete exchange-side processing, network transit excluded. Captured via beacon / HDR histogram tracing (`TRACER_ENABLED=1`) on an Apple M4 MacBook Pro at 40K concurrent WebSocket connections (4 desks × 10K, `DESK_SPIN=true`).

> Persistence scope: these latency numbers include the enqueue/publication work performed by the request and order-update paths, but do **not** wait for `pg-writer`, a PostgreSQL transaction/WAL flush, Redis, or an Aeron Archive/replica commit. PostgreSQL is an asynchronous projection in this measurement. Reliable local-recording and remote-quorum commit modes must be benchmarked separately before their latency is included in this table.

| Metric | P50 | P90 | P99 | P999 |
|---|---|---|---|---|
| **Apple M4 MacBook Pro (40K conns, 14-core)** | **20 µs** | **74 µs** | **709 µs** | — |
| **AMD Ryzen 9 7945HX Ubuntu (40K conns, isolated CPUs)** | **42 µs** | **68 µs** | **129 µs** | **239 µs** |

> Internet RTT (20–200 ms typical) is not included. User-perceived latency is dominated by network, not by exchange processing.
>
> AMD p50 is ~2× M4 due to Infinity Fabric overhead on Aeron IPC shared memory (~0.8 µs per hop × 2 hops). AMD p99/p999 is significantly better because dedicated isolated spin threads (`isolcpus`) eliminate OS scheduler jitter.

Stage-by-stage breakdown (steady-state):

| Stage | P50 | P90 |
|---|---|---|
| WS frame decode → Aeron publish | 2 µs | 4 µs |
| Aeron IPC transit (desk → engine) | < 1 µs | 1 µs |
| Engine matching | 1 µs | 3 µs |
| Result publish (engine → Aeron) | 1 µs | 3 µs |
| Aeron IPC transit (engine → desk) | < 1 µs | 1 µs |
| Desk recv → WS frame written to socket | 2 µs | 4 µs |

The matching step is ~1 µs; the remaining cost is the two Aeron IPC hops and WS frame handling at each end. Network transit (Internet RTT, typically 20–200 ms) is the exchange's boundary — once the frame leaves the NIC, latency is the client's network, not ours.

### Connection Scalability (Ubuntu Linux, AMD Ryzen 9 7945HX)

The table below is a **connection load test**, not a latency benchmark. Its purpose is to verify that the system handles N concurrent WebSocket connections with zero order failures. The internal processing latency (the metric that matters for exchange performance) is measured separately via beacon tracing — see the "Internal Processing Latency" section above.

Test machine: Ubuntu 26.04, AMD Ryzen 9 7945HX (16C/32T, 5.2 GHz boost, 55 W TDP), 64 GB DDR5. Loopback interface with 32 source IP aliases (`127.0.0.2`–`.33`). `isolcpus=0-11` reserved for aeronmd (CPU 0), exchange-engine (CPU 2), and desk spin threads (CPU 4, 6, 8, 10, 3, 1, 5, 7, 9, 11). 2 MB huge pages enabled (`vm.nr_hugepages=512`, 1 GB reserved) with `AERON_USE_HUGE_PAGES=1` to reduce TLB pressure on Aeron IPC shared-memory buffers.

| Connections | Desks | Conns/desk | Conn success | Order OK% | Client p50 | Client p90 | Client p99 |
|---|---|---:|---:|---:|---:|---:|---:|
| **40K**  | 4  | 10K | **100%** | **100%** | **93 µs**  | **154 µs** | **244 µs** |
| **100K** | 4  | 25K | **100%** | **100%** | **112 µs** | **205 µs** | **1.2 ms** |
| **200K** | 8  | 25K | **100%** | **100%** | **291 µs** | **947 µs** | **4.7 ms** |

Client latency = loopback RTT (place order → acknowledgement received by pressure client). Internal server-side latency is lower; see "Internal Processing Latency" above.

> **200K note:** 8 desk-servers exhaust the 10 isolated CPUs on this laptop (2 desks share SMT pairs with the engine and aeronmd cores). The higher p90/p99 reflects CPU contention on this constrained test machine, not a design ceiling. A production server with 64+ dedicated cores would scale linearly.

---

### What Makes It Fast

| Technique | Effect |
|---|---|
| **Lock-free SkipList** — O(log N) insert/cancel | No contention on the hot path; 27% faster than `BTreeMap` |
| **Arena allocation** — nodes owned by a `Vec<Box<Node>>`, linked via raw pointers | Zero heap allocation during order placement or cancellation |
| **SmallVec** everywhere — stack-allocated for ≤ N fills | Eliminates `Vec` heap churn in the matching loop |
| **rtrb ring buffer** — SPSC, cache-line aligned, zero-copy | Lock-free event fan-out to market data and order update channels |
| **SBE encoding** — fixed-size binary, 16–72 bytes/message | No serialisation overhead; direct `memcpy` into Aeron publication buffer |
| **Spin-loop matching thread** — one dedicated OS thread per symbol | No tokio scheduler jitter; sub-100 ns consistent latency |
| **Batch API** — up to 20 orders per call | Amortises function-call and cache-miss overhead across orders |
| **2 MB huge pages** — `vm.nr_hugepages=512`, `AERON_USE_HUGE_PAGES=1` | Reduces TLB misses on Aeron IPC shared-memory buffers; lowers IPC RTT on AMD |

---

## License

Non-commercial use is free under [AGPL-3.0](LICENSE) — derivative works must be open-sourced under the same terms.

Commercial use requires a separate license agreement. Contact **lightningx.global@gmail.com**.

---

## Disclaimer

> **This platform is for demonstration purposes only. Do NOT use it with real assets.**
