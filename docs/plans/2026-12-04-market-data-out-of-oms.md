# 行情 REST 接口移出 OMS 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `/api/tickers` 和 `/api/klines` 由 `pub-gateway` 从内存提供，`lightning-data` 作为从 PG 读取的兜底服务，OMS 不再提供这两个接口。

**Architecture:** `pub-gateway` 订阅撮合的成交流，在内存中维护 24 小时行情统计和近期 K 线；启动时向 `lightning-data` 请求历史 K 线来重建这两份状态；内存中没有的数据转发给 `lightning-data`。`lightning-data` 只读 PG。OMS 的 REST 路由和私有网关的转发白名单删除这两个路径。

**Tech Stack:** Rust 2024、axum 0.7、tokio、dashmap 6、reqwest 0.12（工作区已有）、sqlx 0.8、PostgreSQL `klines` 表（由 `kline-service` 写入）。

**Spec:** 本文件的「设计」一节。设计来自 2026-12-04 与用户的对话，用户已确认其中三项选择。

## 设计

### 职责

| 服务 | 包 / 可执行文件 | 职责 |
|---|---|---|
| `services/pub-gateway` | `lightning-pub-gateway` / `market-data-gateway`，端口 `MARKET_DATA_PORT`（默认 4010） | 公共行情入口。只从内存提供数据，不连 PG |
| `services/market-data` | `lightning-market-data` / `lightning-data`，端口 `DATA_PORT`（默认 4002） | 兜底的历史数据服务，从 PG 读取 |
| `services/oms` | `oms`、`desk-server` | 删除 `/api/tickers`、`/api/klines` |

### 用户确认的三项选择

1. 行情预热用「按分钟聚合的 24 小时成交」。来源是 `klines` 表的 1 分钟线，最多 1,440 根。
2. `pub-gateway` 新增内存 K 线缓存，每个合约每个周期保留最近的 K 线；内存中没有的转发给 `lightning-data`。
3. `lightning-data` 的 `/api/klines` 改为读 `klines` 表（现在是每次从 `trades` 表现算）。

### 接口约定（两个服务相同）

- `GET /api/tickers` → `200`，JSON 数组，按 `symbol` 升序，每项 `{"symbol","last","change","high","low","volume"}`。
- `GET /api/klines?symbol=<S>&interval=<I>&limit=<N>` → `200`，JSON 数组，按 `time` 升序的最近 N 根，每项 `{"time","open","high","low","close","volume"}`。`time` 是 Unix 秒，对齐到周期起点。
  - `interval` 缺省 `1m`。合法值 `1m`、`5m`、`15m`、`1h`（与 `klines` 表和前端一致）。其他值返回 `[]`。
  - `limit` 缺省 200。面向用户的上限 1000。

### 本计划不做的

- OMS 的 WebSocket 行情订阅（`entry/ws/trading/commands.rs` 里用 `last_ticker` 发快照的那段）和 `last_trade_price`（持仓估值在用）保持不变。OMS 的行情接收线程因此也保留。
- 前端的 `/ws` 仍然连原来的后端。
- `lightning-data` 的 `/api/tickers` 实现不变（它已经是 PG 查询）。

## Global Constraints

- 回复、注释、提交信息只用英文或简体中文；代码标识符用英文。
- 提交格式 `type(scope): message`，小而聚焦，结尾加 `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`。
- 不用 `Vec` 作为热路径上的新集合类型时优先 `SmallVec`；K 线缓存用 `VecDeque`（环形、有上限）。
- 不引入新的第三方依赖；`reqwest`、`dashmap`、`serde` 用 `*.workspace = true`。
- 新文件放在所属服务的 `src/` 下；一层超过 6 个文件就分子文件夹。
- 工作目录：`/Users/alphawu/.codex/worktrees/cbd1/matching`，分支 `refactor/workspace-layout`。构建和测试命令都带 `CARGO_TARGET_DIR=/private/tmp/m1-matching-cargo-build`。
- 只提交到本地分支。推送、合并进 `main` 由用户决定。
- 已知与本计划无关的失败：`swap_zero_sum` 的 2 个测试。
- 每个任务结束时：`cargo check --workspace --all-targets` 无新增警告，`cargo test --lib --bins` 全部通过。

## Review Focus

1. **`pub-gateway` 启动时 `lightning-data` 不可达**：网关必须照常启动并提供实时数据，只是没有历史。→ 任务 4 的 `seed_unreachable_returns_error`，任务 5 的 `klines_miss_without_fallback_is_empty`。
2. **预热的最后一根 K 线与第一笔实时成交落在同一分钟**：必须并入那一根，不能出现两根相同 `time` 的 K 线，24 小时成交量不能重复计。→ 任务 2 的 `ingest_merges_into_seeded_bar`，任务 3 的 `seed_then_trade_in_same_minute_merges`。
3. **24 小时窗口滚动时最高或最低价所在的分钟被移出**：最高、最低必须从剩余分钟重算。→ 任务 3 的 `prune_recomputes_extremes`。
4. **`limit` 为 0、负数、超过上限，`interval` 为 `4h` 这类不支持的值**：`limit` 夹到 1..=上限，不支持的周期返回 `[]`，不能报 500。→ 任务 1 和任务 5 各自的参数测试。
5. **合约没有任何历史（新上线，`klines` 表为空）**：预热得到空数组，不能把空缓存登记为「有数据」而挡住之后的实时成交；第一笔成交后行情和 K 线正常出现。→ 任务 2 的 `seed_empty_then_ingest`。

---

## 文件结构

```text
services/market-data/src/bin/data_server/
  market.rs            # 修改：handle_klines 改读 klines 表
test-suite/tests/market_data/
  data_klines.rs       # 新建：lightning-data /api/klines 的集成测试
test-suite/Cargo.toml  # 修改：加一条 [[test]]

services/pub-gateway/src/
  main.rs              # 修改：AppState、router、启动顺序
  aeron_feed.rs        # 修改：成交写入 K 线缓存，接收预热数据
  live_market.rs       # 修改：24 小时窗口改为分钟桶，可预热
  kline_cache.rs       # 新建：内存 K 线缓存
  seed.rs              # 新建：从 lightning-data 拉取历史
  rest.rs              # 新建：/api/tickers、/api/klines 及转发
  conn.rs  subscribe.rs  # 不变
services/pub-gateway/Cargo.toml  # 修改：加 reqwest

services/oms/src/entry/rest/
  router.rs            # 修改：删两条路由
  market.rs            # 删除
  mod.rs               # 修改：去掉 mod market
services/pri-gateway/src/rest.rs  # 修改：白名单去掉两个路径
```

`services/pub-gateway/src/` 改完后是 8 个文件，超过 6 个：任务 5 的最后一步把 `kline_cache.rs`、`live_market.rs`、`seed.rs` 移进 `market/` 子文件夹。

---

### Task 1: `lightning-data` 的 `/api/klines` 改读 `klines` 表

**Files:**
- Modify: `services/market-data/src/bin/data_server/market.rs`（`handle_klines`）
- Create: `test-suite/tests/market_data/data_klines.rs`
- Modify: `test-suite/Cargo.toml`

**Interfaces:**
- Produces: `GET /api/klines`，行为按「接口约定」；`limit` 上限 **1500**（比面向用户的 1000 高，供任务 4 一次取满 24 小时的 1 分钟线）。

- [ ] **Step 1: 写失败的集成测试** `test-suite/tests/market_data/data_klines.rs`

  测试用 `common::pg_url()` 连库，向 `klines` 表插入合约 `KLT_USDT` 的数据，用 `service_bin::path("lightning-data")` 启动服务（环境变量 `DATABASE_URL`、`DATA_PORT` 取一个空闲端口），用 `reqwest::blocking` 或 tokio 运行时请求。公共辅助的引用方式照抄同目录其他测试（`#[path = "../common/mod.rs"] mod common;`）。测试结束删除插入的行。

  ```rust
  // 插入 1m 线 5 根：open_time = 600, 660, 720, 780, 840；close 依次为 1.0..=5.0
  // 插入 5m 线 1 根：open_time = 600
  #[test] fn klines_returns_most_recent_ascending() {
      // GET /api/klines?symbol=KLT_USDT&interval=1m&limit=3
      // => time == [720, 780, 840]，close == [3.0, 4.0, 5.0]
  }
  #[test] fn klines_default_interval_is_1m_and_limit_200() {
      // GET /api/klines?symbol=KLT_USDT => 5 根，time 升序
  }
  #[test] fn klines_unsupported_interval_is_empty() {
      // interval=4h => 200，body == []
  }
  #[test] fn klines_limit_is_clamped() {
      // limit=0 => 1 根（time == [840]）；limit=-5 => 1 根；limit=999999 => 5 根且不报错
  }
  #[test] fn klines_unknown_symbol_is_empty() {
      // symbol=NOPE_USDT => 200，body == []
  }
  ```

- [ ] **Step 2: 在 `test-suite/Cargo.toml` 的 `[[test]]` 列表里加**

  ```toml
  [[test]]
  name = "data_klines"
  path = "tests/market_data/data_klines.rs"
  ```

- [ ] **Step 3: 运行，确认失败**

  Run: `cargo test -p lightning-test-suite --test data_klines`
  Expected: `klines_returns_most_recent_ascending` 失败（现实现从 `trades` 现算，`klines` 表里的数据读不到）。

- [ ] **Step 4: 改 `handle_klines`**

  签名不变。SQL 用 OMS 现在的那条（`services/oms/src/entry/rest/market.rs` 的 `handle_klines`）：子查询 `ORDER BY open_time DESC LIMIT $3`，外层 `ORDER BY time ASC`。`limit` 用 `.clamp(1, 1500)`。删掉 `date_bin` 的周期映射。

- [ ] **Step 5: 运行，确认通过**

  Run: `cargo test -p lightning-test-suite --test data_klines`
  Expected: 5 passed

- [ ] **Step 6: Commit**

  ```bash
  git add services/market-data test-suite
  git commit -m "feat(market-data): serve klines from the klines table"
  ```

---

### Task 2: `pub-gateway` 内存 K 线缓存

**Files:**
- Create: `services/pub-gateway/src/kline_cache.rs`
- Modify: `services/pub-gateway/src/main.rs`（加 `mod kline_cache; use kline_cache::*;`）

**Interfaces:**
- Produces:

  ```rust
  pub(crate) const KLINE_INTERVALS: [(&str, i64); 4] = [("1m", 60), ("5m", 300), ("15m", 900), ("1h", 3600)];
  pub(crate) const KLINE_CAPACITY: usize = 1500;

  #[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
  pub(crate) struct Bar { pub time: i64, pub open: f64, pub high: f64, pub low: f64, pub close: f64, pub volume: f64 }

  /// "1m" | "5m" | "15m" | "1h" -> 对应的 'static 键；其他 -> None
  pub(crate) fn interval_key(s: &str) -> Option<&'static str>;

  #[derive(Default)]
  pub(crate) struct KlineCache { /* DashMap<(String, &'static str), VecDeque<Bar>> */ }
  impl KlineCache {
      /// bars 按 time 升序；只保留最后 KLINE_CAPACITY 根；空数组不登记任何键
      pub(crate) fn seed(&self, symbol: &str, interval: &'static str, bars: Vec<Bar>);
      /// 一笔成交更新四个周期；同一 time 的并入，新的追加，超出容量丢最旧的
      pub(crate) fn ingest(&self, symbol: &str, ts_secs: i64, price: f64, qty: f64);
      /// 最近 limit 根，升序；该 (symbol, interval) 没有登记过 -> None
      pub(crate) fn recent(&self, symbol: &str, interval: &str, limit: usize) -> Option<Vec<Bar>>;
  }
  ```

- [ ] **Step 1: 写失败的单元测试**（放在 `kline_cache.rs` 末尾的 `#[cfg(test)] mod tests`）

  ```rust
  #[test] fn ingest_builds_bars_for_all_intervals() {
      let c = KlineCache::default();
      c.ingest("BTC_USDT", 3_600 + 61, 10.0, 2.0);
      c.ingest("BTC_USDT", 3_600 + 62, 12.0, 1.0);
      assert_eq!(c.recent("BTC_USDT", "1m", 10).unwrap(),
          vec![Bar { time: 3_660, open: 10.0, high: 12.0, low: 10.0, close: 12.0, volume: 3.0 }]);
      assert_eq!(c.recent("BTC_USDT", "5m", 10).unwrap()[0].time, 3_600);
      assert_eq!(c.recent("BTC_USDT", "15m", 10).unwrap()[0].time, 3_600);
      assert_eq!(c.recent("BTC_USDT", "1h", 10).unwrap()[0].time, 3_600);
  }
  #[test] fn ingest_merges_into_seeded_bar() {
      let c = KlineCache::default();
      c.seed("BTC_USDT", "1m", vec![Bar { time: 60, open: 5.0, high: 6.0, low: 4.0, close: 5.5, volume: 10.0 }]);
      c.ingest("BTC_USDT", 75, 7.0, 1.0);
      assert_eq!(c.recent("BTC_USDT", "1m", 10).unwrap(),
          vec![Bar { time: 60, open: 5.0, high: 7.0, low: 4.0, close: 7.0, volume: 11.0 }]);
  }
  #[test] fn recent_returns_last_n_ascending() {
      // seed 5 根 time = 0,60,120,180,240；recent(.., 2) 的 time == [180, 240]
  }
  #[test] fn capacity_is_bounded() {
      // 连续 ingest KLINE_CAPACITY + 10 个不同分钟；recent(.., usize::MAX).len() == KLINE_CAPACITY，
      // 且第一根的 time 是第 11 个分钟
  }
  #[test] fn seed_keeps_only_last_capacity() {
      // seed KLINE_CAPACITY + 3 根；len == KLINE_CAPACITY，第一根是输入的第 4 根
  }
  #[test] fn seed_empty_then_ingest() {
      let c = KlineCache::default();
      c.seed("NEW_USDT", "1m", vec![]);
      assert!(c.recent("NEW_USDT", "1m", 10).is_none());
      c.ingest("NEW_USDT", 60, 1.0, 1.0);
      assert_eq!(c.recent("NEW_USDT", "1m", 10).unwrap().len(), 1);
  }
  #[test] fn unknown_key_is_none() {
      let c = KlineCache::default();
      assert!(c.recent("BTC_USDT", "1m", 10).is_none());
      assert!(c.recent("BTC_USDT", "4h", 10).is_none());
      assert_eq!(interval_key("4h"), None);
      assert_eq!(interval_key("15m"), Some("15m"));
  }
  #[test] fn out_of_order_trade_older_than_last_bar_is_ignored() {
      // seed 一根 time = 120；ingest ts_secs = 70；recent 仍只有 time = 120 那一根且数值不变
  }
  ```

- [ ] **Step 2: 运行，确认失败**

  Run: `cargo test -p lightning-pub-gateway kline_cache`
  Expected: 编译失败，`KlineCache` 未定义。

- [ ] **Step 3: 实现 `kline_cache.rs`**

  按 Interfaces 的签名实现。`ingest` 里的桶起点是 `ts_secs - ts_secs.rem_euclid(interval_secs)`。

- [ ] **Step 4: 运行，确认通过**

  Run: `cargo test -p lightning-pub-gateway kline_cache`
  Expected: 8 passed

- [ ] **Step 5: Commit**

  ```bash
  git add services/pub-gateway
  git commit -m "feat(pub-gateway): add an in-memory kline cache"
  ```

---

### Task 3: 24 小时窗口改为分钟桶并支持预热

现状：`LiveSymbolMarketData.trades_24h` 是逐笔成交的 `VecDeque<LiveTradePoint>`，高吞吐下 24 小时内存无上限，也无法用分钟数据重建。

**Files:**
- Modify: `services/pub-gateway/src/live_market.rs`

**Interfaces:**
- Consumes: `Bar`（任务 2）
- Produces:

  ```rust
  // LiveSymbolMarketData：字段 trades_24h 换成
  pub(super) window_24h: VecDeque<LiveBucket>,   // 分钟桶，按 start 升序，最多 1,440 个
  // LiveTradePoint 删除

  impl LiveMarketData {
      /// 用 1 分钟线重建某合约的 24 小时窗口（只取 time > now_secs - 86_400 的）。
      /// 返回编码好的 ticker 帧（与 ingest 返回的第 0 项同格式）；bars 为空或全部过期 -> None
      pub(super) fn seed(&mut self, symbol: &str, now_secs: i64, bars_1m: &[Bar]) -> Option<Vec<u8>>;
  }
  ```
- `LiveMarketData::ingest` 的签名和返回值不变。语义变化只有一处：`open_24h` 取窗口内最旧分钟桶的 `open`（原来是最旧一笔成交的价格），窗口按分钟而不是按秒移出。

- [ ] **Step 1: 写失败的单元测试**（`live_market.rs` 末尾新增 `#[cfg(test)] mod tests`）

  用 `lightning_transport::wire::ws_sbe::decode_ticker_for_rest` 把返回的 ticker 帧解成 JSON 来断言。

  ```rust
  fn ticker(frame: &[u8]) -> serde_json::Value { ws_sbe::decode_ticker_for_rest(frame).unwrap() }
  const T0: i64 = 1_000_000 * 60; // 某个整分钟（秒）

  #[test] fn ingest_reports_24h_stats() {
      let mut m = LiveMarketData::default();
      m.ingest("BTC_USDT", (T0 as u64) * 1_000_000, 100.0, 1.0);
      let t = ticker(&m.ingest("BTC_USDT", (T0 as u64 + 90) * 1_000_000, 110.0, 2.0)[0]);
      assert_eq!(t["last"], 110.0); assert_eq!(t["high"], 110.0); assert_eq!(t["low"], 100.0);
      assert_eq!(t["volume"], 3.0); assert_eq!(t["change"], 10.0);
  }
  #[test] fn seed_restores_24h_stats() {
      let mut m = LiveMarketData::default();
      let bars = [Bar { time: T0 - 120, open: 50.0, high: 60.0, low: 40.0, close: 55.0, volume: 7.0 },
                  Bar { time: T0 - 60,  open: 55.0, high: 58.0, low: 54.0, close: 57.0, volume: 3.0 }];
      let t = ticker(&m.seed("BTC_USDT", T0, &bars).unwrap());
      assert_eq!(t["last"], 57.0); assert_eq!(t["high"], 60.0); assert_eq!(t["low"], 40.0);
      assert_eq!(t["volume"], 10.0); assert_eq!(t["change"], 14.0); // (57-50)/50*100
  }
  #[test] fn seed_then_trade_in_same_minute_merges() {
      // seed 一根 time = T0（volume 5，high 10）；ingest ts = T0+30, price 12, qty 1
      // => volume == 6.0，high == 12.0，window_24h.len() == 1
  }
  #[test] fn seed_drops_bars_older_than_24h() {
      // bars: time = T0 - 86_400 - 60（high 999）和 time = T0 - 60（high 10）
      // => high == 10.0，volume 只含第二根
  }
  #[test] fn seed_empty_is_none() {
      assert!(LiveMarketData::default().seed("BTC_USDT", T0, &[]).is_none());
  }
  #[test] fn prune_recomputes_extremes() {
      // ingest ts = T0, price 500, qty 1；ingest ts = T0 + 86_400 + 60, price 100, qty 1
      // 第二次返回的 ticker：high == 100.0，low == 100.0，volume == 1.0，change == 0.0
  }
  #[test] fn window_is_bounded_to_1440_minutes() {
      // 连续 1,500 个分钟各 ingest 一笔；by_symbol["BTC_USDT"].window_24h.len() <= 1_440
  }
  ```

- [ ] **Step 2: 运行，确认失败**

  Run: `cargo test -p lightning-pub-gateway live_market`
  Expected: 编译失败，`seed`、`window_24h` 未定义。

- [ ] **Step 3: 改实现**

  `prune_24h` 移出 `start <= ts_secs - 86_400` 的桶；移出的桶的 `high` 或 `low` 等于当前极值时从剩余桶重算（沿用现有做法，只是比较对象从成交变成桶）。`push_24h` 变成「并入最后一个桶或追加新桶」。`seed` 复用同一套入窗逻辑，最后用 `ws_sbe::encode_ticker` 生成帧。`kline_1m`、`agg_1s`、`agg_5s` 不动。

- [ ] **Step 4: 运行，确认通过**

  Run: `cargo test -p lightning-pub-gateway`
  Expected: 全部通过（含原有 3 个和任务 2 的 8 个）。

- [ ] **Step 5: Commit**

  ```bash
  git add services/pub-gateway
  git commit -m "refactor(pub-gateway): keep the 24h window as minute buckets and make it seedable"
  ```

---

### Task 4: 启动时从 `lightning-data` 拉取历史

**Files:**
- Create: `services/pub-gateway/src/seed.rs`
- Modify: `services/pub-gateway/Cargo.toml`（`reqwest.workspace = true`）
- Modify: `services/pub-gateway/src/main.rs`（`mod seed; use seed::*;`）

**Interfaces:**
- Consumes: `Bar`、`KLINE_INTERVALS`、`KLINE_CAPACITY`（任务 2）；`lightning-data` 的 `GET /api/symbols`（返回字符串数组）和 `GET /api/klines`（任务 1）。
- Produces:

  ```rust
  pub(crate) struct Fallback { pub base_url: String, pub client: reqwest::Client }
  impl Fallback {
      /// 环境变量 MARKET_DATA_FALLBACK_URL；未设置 -> "http://127.0.0.1:4002"；设为空串 -> None。
      /// client 的请求超时 3 秒。
      pub(crate) fn from_env() -> Option<Self>;
  }

  /// 每项 (symbol, interval, bars 升序)。只含 bars 非空的项。
  pub(crate) type SeedData = Vec<(String, &'static str, Vec<Bar>)>;

  /// GET {base}/api/symbols，再对每个 symbol × KLINE_INTERVALS 请求
  /// GET {base}/api/klines?symbol=..&interval=..&limit=1500。任何一次请求失败 -> Err。
  pub(crate) async fn fetch_seed(fb: &Fallback) -> anyhow::Result<SeedData>;

  /// 最多尝试 5 次，间隔 1 秒；全部失败返回空 SeedData 并打一条 warn 日志。
  pub(crate) async fn fetch_seed_with_retry(fb: &Fallback) -> SeedData;
  ```

- [ ] **Step 1: 写失败的单元测试**（`seed.rs` 末尾）

  测试里起一个本地 axum 服务（`tokio::net::TcpListener::bind("127.0.0.1:0")`）充当 `lightning-data`。

  ```rust
  #[tokio::test] async fn fetch_seed_collects_every_symbol_and_interval() {
      // mock: /api/symbols -> ["BTC_USDT","NEW_USDT"]
      //       /api/klines: BTC_USDT 且 interval=1m -> 2 根；BTC_USDT 且 interval=1h -> 1 根；其余 -> []
      // 断言：结果恰好 2 项：("BTC_USDT","1m",2 根) 和 ("BTC_USDT","1h",1 根)
      // 断言：mock 收到的每个 klines 请求都带 limit=1500
  }
  #[tokio::test] async fn seed_unreachable_returns_error() {
      // base_url 指向一个已关闭的端口 -> fetch_seed 返回 Err
  }
  #[tokio::test] async fn fetch_seed_http_500_is_error() {
      // mock 的 /api/symbols 返回 500 -> Err
  }
  #[test] fn fallback_from_env_empty_disables() {
      // MARKET_DATA_FALLBACK_URL="" -> None；未设置 -> base_url == "http://127.0.0.1:4002"
      // 两种情况放在同一个测试里顺序执行，避免并行测试互相改环境变量
  }
  ```

- [ ] **Step 2: 运行，确认失败**

  Run: `cargo test -p lightning-pub-gateway seed`
  Expected: 编译失败，`fetch_seed` 未定义。

- [ ] **Step 3: 实现 `seed.rs`**

- [ ] **Step 4: 运行，确认通过**

  Run: `cargo test -p lightning-pub-gateway seed`
  Expected: 4 passed

- [ ] **Step 5: Commit**

  ```bash
  git add services/pub-gateway Cargo.lock
  git commit -m "feat(pub-gateway): fetch kline history from the data service at startup"
  ```

---

### Task 5: `pub-gateway` 提供 `/api/tickers` 和 `/api/klines`

**Files:**
- Create: `services/pub-gateway/src/rest.rs`
- Modify: `services/pub-gateway/src/main.rs`（`AppState`、`router`、`main` 的启动顺序）
- Modify: `services/pub-gateway/src/aeron_feed.rs`

**Interfaces:**
- Consumes: `KlineCache`、`interval_key`（任务 2）；`LiveMarketData::seed`（任务 3）；`Fallback`、`SeedData`、`fetch_seed_with_retry`（任务 4）。
- Produces:

  ```rust
  // AppState 新增两个字段
  klines: Arc<KlineCache>,
  fallback: Option<Arc<Fallback>>,

  pub(super) async fn handle_tickers(State(s): State<AppState>) -> Response;
  pub(super) async fn handle_klines(State(s): State<AppState>, Query(q): Query<KlinesQuery>) -> Response;
  // KlinesQuery { symbol: String, interval: Option<String>, limit: Option<i64> }

  // aeron_feed.rs：签名加一个参数
  pub(super) fn spawn_aeron_public_loop(state: AppState, seed: SeedData) -> anyhow::Result<()>;
  ```

**行为：**

| 请求 | 内存里有 | 内存里没有，配置了兜底 | 内存里没有，没配置兜底 |
|---|---|---|---|
| `/api/tickers` | `last_ticker` 逐项 `decode_ticker_for_rest`，按 `symbol` 升序 | 把请求原样转给兜底，状态码和响应体原样返回 | `200 []` |
| `/api/klines` | `klines.recent(symbol, interval, limit.clamp(1, 1000))` | 同上，转发时保留原查询串 | `200 []` |

- 「内存里有」对行情指 `last_ticker` 非空，对 K 线指 `recent` 返回 `Some`。
- `interval` 不是四个合法值之一：直接 `200 []`，不转发。
- 兜底请求失败（连接失败或超时）：`502`，响应体 `{"error":"market data fallback unavailable"}`。

**启动顺序（`main`）：** 建 `AppState` → `Fallback::from_env()` → 有兜底则 `fetch_seed_with_retry` → `spawn_aeron_public_loop(state.clone(), seed)` → 开始监听。接收线程在进入循环前消费 `seed`：每项调 `state.klines.seed(..)`；其中 `interval == "1m"` 的再调 `live_market_data.seed(symbol, now_secs, &bars)`，返回 `Some(frame)` 就写入 `state.last_ticker`。之后每笔成交在现有处理之外多调一次 `state.klines.ingest(symbol, ts_secs, price, qty)`。

- [ ] **Step 1: 写失败的单元测试**（`rest.rs` 末尾）

  直接调用处理函数，不经过路由。写一个辅助 `fn state(fallback: Option<Fallback>) -> AppState`，以及把 `Response` 读成 `(StatusCode, serde_json::Value)` 的辅助。兜底用任务 4 测试里同样的本地 mock。

  ```rust
  #[tokio::test] async fn tickers_from_memory_sorted_by_symbol() {
      // last_ticker 放入 ETH_USDT 和 BTC_USDT 两个 encode_ticker 帧
      // => 200，数组长度 2，[0]["symbol"] == "BTC_USDT"，[0]["last"] 等于写入的值
  }
  #[tokio::test] async fn tickers_empty_without_fallback_is_empty_array() { /* => 200, [] */ }
  #[tokio::test] async fn tickers_empty_proxies_to_fallback() {
      // mock /api/tickers -> [{"symbol":"X_USDT","last":1.0,...}] => 响应体与 mock 返回的相同
  }
  #[tokio::test] async fn klines_from_memory() {
      // klines.seed("BTC_USDT","1m", 3 根) ；请求 limit=2 => 200，2 根，time 升序且是最后两根
      // JSON 键恰好是 time/open/high/low/close/volume
  }
  #[tokio::test] async fn klines_defaults() {
      // 不带 interval 和 limit：seed 250 根 1m => 返回 200 根
  }
  #[tokio::test] async fn klines_limit_is_clamped() {
      // limit=0 => 1 根；limit=-1 => 1 根；limit=5000（seed 了 1,200 根）=> 1,000 根
  }
  #[tokio::test] async fn klines_unsupported_interval_is_empty_and_not_proxied() {
      // interval=4h，mock 记录收到的请求数 => 200 []，mock 收到 0 个请求
  }
  #[tokio::test] async fn klines_miss_proxies_with_query() {
      // 内存无 BTC_USDT；mock /api/klines 回显收到的查询串
      // => mock 收到 symbol=BTC_USDT&interval=5m&limit=7
  }
  #[tokio::test] async fn klines_miss_without_fallback_is_empty() { /* => 200, [] */ }
  #[tokio::test] async fn fallback_down_is_502() {
      // 兜底指向已关闭端口，内存无数据 => 502，body["error"] == "market data fallback unavailable"
  }
  ```

- [ ] **Step 2: 运行，确认失败**

  Run: `cargo test -p lightning-pub-gateway rest`
  Expected: 编译失败，`handle_tickers` 未定义。

- [ ] **Step 3: 实现 `rest.rs`，改 `main.rs` 和 `aeron_feed.rs`**

  `router` 增加 `.route("/api/tickers", get(handle_tickers)).route("/api/klines", get(handle_klines))`。`main.rs` 现有测试里构造 `AppState` 的地方补上两个新字段。

- [ ] **Step 4: 运行，确认通过**

  Run: `cargo test -p lightning-pub-gateway`
  Expected: 全部通过。

- [ ] **Step 5: 分子文件夹**

  `services/pub-gateway/src/` 现在 8 个文件。把 `kline_cache.rs`、`live_market.rs`、`seed.rs` 移进 `market/`（新建 `market/mod.rs`，内容是 `use super::*;`、三个 `mod`、三个 `pub(crate) use x::*;`），`main.rs` 里三组 `mod`/`use` 换成 `mod market; use market::*;`。移入的文件里 `pub(super)` 改成 `pub(crate)`。只移动，不改函数体。

  Run: `cargo test -p lightning-pub-gateway && cargo check --workspace --all-targets`
  Expected: 全部通过，无新增警告。

- [ ] **Step 6: 手工冒烟**

  本机启动 PG、`aeronmd`、`lightning-data`、`market-data-gateway`，然后：

  ```bash
  curl -s localhost:4010/api/tickers | head -c 300
  curl -s 'localhost:4010/api/klines?symbol=BTC_USDT&interval=1m&limit=3'
  ```
  Expected: 两个都是 `200` 和 JSON 数组；`klines` 的结果与 `curl -s 'localhost:4002/api/klines?symbol=BTC_USDT&interval=1m&limit=3'` 相同。

- [ ] **Step 7: Commit**（两个提交：功能一个，移动文件一个）

  ```bash
  git commit -m "feat(pub-gateway): serve tickers and klines from memory with data-service fallback"
  git commit -m "refactor(pub-gateway): group market state files into market/"
  ```

---

### Task 6: 对比新旧接口，切换转发 —— **需要用户确认后再执行**

这一步之后前端的行情请求不再到 OMS。它还改动另一个仓库 `/Users/alphawu/work/rs/exchange-frontend`。

**Files:**
- Create: `scripts/compare_market_rest.sh`
- Modify（另一个仓库）: `exchange-frontend/vite.config.ts`、`exchange-frontend/nginx.conf`

- [ ] **Step 1: 写对比脚本 `scripts/compare_market_rest.sh`**

  参数：`OLD`（默认 `http://localhost:4003`）、`NEW`（默认 `http://localhost:4010`）、`SYMBOLS`（默认 `BTC_USDT ETH_USDT SOL_USDT`）。对每个合约、每个周期（`1m 5m 15m 1h`）请求两边的 `/api/klines?...&limit=200`，用 `jq` 去掉最后一根（当前未收盘的一根两边可能差一笔成交）后比较；对 `/api/tickers` 比较两边的 `symbol` 集合，以及每个合约的 `high`、`low` 是否相等、`volume` 相对误差是否小于 1%。全部一致打印 `MARKET-REST-SAME` 并退出 0，否则打印差异并退出 1。

- [ ] **Step 2: 在有成交的环境里运行**（本机起全套服务加 `market-maker`，或在 88 上）

  Run: `scripts/compare_market_rest.sh`
  Expected: `MARKET-REST-SAME`

- [ ] **Step 3: 把结果报给用户，等待确认** —— 不要自行继续。

- [ ] **Step 4（确认后）: 改前端转发**

  `vite.config.ts` 的 `proxy` 里，在 `'/api'` 之前加两条指向 `http://localhost:4010` 的规则：`'/api/tickers'`、`'/api/klines'`。`nginx.conf` 里在 `location /api/` 之前加 `location = /api/tickers` 和 `location = /api/klines`，`proxy_pass` 指向公共网关的服务名和端口（部署里的名字向用户确认）。

- [ ] **Step 5: Commit**（两个仓库各一个）

  ```bash
  git commit -m "chore(scripts): add a parity check for market REST endpoints"
  # exchange-frontend 仓库
  git commit -m "chore(proxy): route tickers and klines to the public gateway"
  ```

---

### Task 7: 从 OMS 和私有网关删除 —— **在任务 6 完成并经用户确认后执行**

**Files:**
- Modify: `services/oms/src/entry/rest/router.rs`（删 `/api/tickers`、`/api/klines` 两条路由）
- Delete: `services/oms/src/entry/rest/market.rs`
- Modify: `services/oms/src/entry/rest/mod.rs`（删 `mod market;`、`use market::*;`）
- Modify: `services/pri-gateway/src/rest.rs`（公开路径列表去掉 `"/api/tickers"`、`"/api/klines"`）

**Interfaces:**
- Produces（`services/pri-gateway/src/rest.rs`）:

  ```rust
  /// 不需要登录、固定转给 0 号分片的路径
  const PUBLIC_PATHS: [&str; 3] = ["/api/auth/login", "/api/auth/register", "/api/funding"];
  ```
  `forward_request` 里原来的 `"/api/auth/login" | "/api/auth/register" | "/api/tickers" | "/api/klines" | "/api/funding" => ...` 这一支改成 `p if PUBLIC_PATHS.contains(&p) => ...`，分支体不变。不在任何分支里的路径本来就走末尾的 `_ => return Err(StatusCode::NOT_FOUND)`。

- [ ] **Step 1: 找出依赖这两个接口的测试和脚本**

  Run: `grep -rn "api/tickers\|api/klines" services libs tools test-suite scripts --include='*.rs' --include='*.sh' --include='*.py'`
  把结果列出来。指向 OMS 或私有网关端口的调用改为指向公共网关，或者删掉只为验证旧接口而存在的断言。

- [ ] **Step 2: 写失败的测试**

  `forward_request` 需要一个连着 Aeron 的 `Gateway`，没法单元测试，所以测路径列表。在 `services/pri-gateway/src/rest.rs` 末尾新增测试模块：

  ```rust
  #[cfg(test)]
  mod tests {
      use super::*;
      #[test] fn market_paths_are_not_public_gateway_paths() {
          assert!(!PUBLIC_PATHS.contains(&"/api/tickers"));
          assert!(!PUBLIC_PATHS.contains(&"/api/klines"));
          assert!(PUBLIC_PATHS.contains(&"/api/auth/login"));
          assert!(PUBLIC_PATHS.contains(&"/api/funding"));
      }
  }
  ```

  先只引入常量并保持原有五个路径（`[&str; 5]`），让测试能编译。

  Run: `cargo test -p lightning-gateway market_paths_are_not_public_gateway_paths`
  Expected: 失败（列表里还有两个行情路径）。

- [ ] **Step 3: 删除**

  `AppState` 里的 `last_ticker`、`last_trade_price` 等字段保留（WebSocket 快照和持仓估值在用）。删除后 `cargo check` 报出的、只被 `market.rs` 用到的导入一并删掉。

- [ ] **Step 4: 运行全部测试**

  Run: `cargo test -p lightning-gateway && cargo test --lib --bins && cargo test --no-fail-fast --tests`
  Expected: 除 `swap_zero_sum` 的 2 个以外全部通过。

  再手工确认：全套服务起来后 `curl -s -o /dev/null -w '%{http_code}' localhost:<私有网关端口>/api/tickers` 返回 `404`，对 OMS 的 REST 端口同样返回 `404`。

- [ ] **Step 5: Commit**

  ```bash
  git commit -m "refactor(oms): drop the tickers and klines endpoints"
  git commit -m "refactor(pri-gateway): stop forwarding market data paths"
  ```

---

## 上线顺序和回退

1. 任务 1 到 5 只新增能力，OMS 的行为不变，可以随时合并。
2. 任务 6 切换转发；出问题时把前端的两条转发规则删掉即可回到 OMS。
3. 任务 7 删除旧接口；此后回退需要还原提交。

部署变化：任务 6 之后，开发环境和生产环境都必须运行 `market-data-gateway` 和 `lightning-data`，否则前端的行情列表和 K 线没有数据。

## 已知局限

- 预热数据来自 `klines` 表，`kline-service` 尚未落库的最近一小段成交不在其中；这部分成交量会在 24 小时统计里少计，随时间自然滚出。
- `pub-gateway` 用收到成交的本机时间归桶（现有行为），与 `kline-service` 落库的桶边界可能相差一笔成交。
- 预热期间（最多约 5 秒）到达的成交会在预热完成后才开始被接收线程处理，不会丢，但这段时间网关还没开始监听。
