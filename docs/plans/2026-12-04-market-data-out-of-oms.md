# 行情 REST 接口移出 OMS 实现计划（第 2 版）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `/api/tickers` 和 `/api/klines` 由 `pub-gateway` 从内存提供，`lightning-data` 作为从 PG 读取的兜底服务；OMS 侧的删除推迟到旧服务去留确定之后。

**Architecture:** `pub-gateway` 启动后立刻订阅成交并对外服务，同时在后台向 `lightning-data` 请求历史 K 线。历史负责「开始接收之前」的时间段，实时成交负责「开始接收之后才开盘」的时间段，两者按时间拼接。内存里还没有历史的数据转发给 `lightning-data`。

**Tech Stack:** Rust 2024、axum 0.7、tokio、dashmap 6、reqwest 0.12（工作区已有，仅异步接口）、sqlx 0.8、PostgreSQL `klines` 表（由 `kline-service` 写入）。

**Spec:** 本文件的「设计」一节。来自 2026-12-04 与用户的对话；第 2 版按独立评审的意见修改，用户确认了修改方向。

## 第 2 版相对第 1 版的变化

独立评审指出第 1 版有三个会导致错误结果的问题，已按用户的决定修改：

| 问题 | 第 1 版 | 第 2 版 |
|---|---|---|
| 网关重启时正在进行中的那根 K 线只含重启后的成交，却被当成完整的 | 当成完整的，永不纠正 | 网关不提供这一根（用户：错过当前这根可以）；它收盘并落库后从 `lightning-data` 补回 |
| 预热期间到达的成交丢失 | 先拉历史再订阅 | 先订阅并开始接收，再拉历史，按时间拼接（用户的原话：先接收，缓存，再读取，拼出完整数据） |
| 新旧对比脚本在实现正确时也通不过 | 和 OMS 逐根比较 | 和 `lightning-data`（PG 的数据）按时间对齐比较，实时形成的 K 线留容差 |

其余修改：拉历史失败后在后台一直重试；`kline-service` 写进部署依赖；修正两个写错的测试；去掉私有网关的路径常量测试；任务 7 推迟。

## 设计

### 职责

| 服务 | 包 / 可执行文件 | 职责 |
|---|---|---|
| `services/pub-gateway` | `lightning-pub-gateway` / `market-data-gateway`，端口 `MARKET_DATA_PORT`（默认 4010） | 公共行情入口。从内存提供数据，不连 PG |
| `services/market-data` | `lightning-market-data` / `lightning-data`，端口 `DATA_PORT`（默认 4002） | 兜底的历史数据服务，从 PG 读取 |
| `services/market-data` | `kline-service` | 把成交聚合成 K 线写入 `klines` 表。**行情预热依赖它** |

### 接口约定

- `GET /api/tickers` → `200`，JSON 数组，按 `symbol` 升序，每项 `{"symbol","last","change","high","low","volume"}`。
- `GET /api/klines?symbol=<S>&interval=<I>&limit=<N>` → `200`，JSON 数组，按 `time` 升序的最近 N 根，每项 `{"time","open","high","low","close","volume"}`。`time` 是 Unix 秒，对齐到周期起点。
  - `interval` 缺省 `1m`。合法值 `1m`、`5m`、`15m`、`1h`。其他值返回 `[]`。
  - `limit` 缺省 200，夹到 `1..=1000`。

### 历史与实时的拼接规则

网关记下开始接收成交的时刻 `live_start`（Unix 秒）。对每个周期（长度 `iv` 秒）定义：

```
start_bucket = live_start - live_start % iv      # 开始接收时正在进行中的那一根
live_from    = start_bucket + iv                 # 网关完整观察到的第一根
```

- `time >= live_from` 的 K 线：只来自实时成交。
- `time <  live_from` 的 K 线：只来自 `lightning-data`。实时成交落在这个范围内的直接忽略。
- 所以 `start_bucket` 那一根在 `kline-service` 落库之前不存在于网关里（缺，但不会错）。
- 后台任务在每个周期的 `live_from + 10` 秒时再拉一次历史，把 `start_bucket` 那一根补回来。此时如果它还没落库（该合约之后没有成交），就继续缺着。

`kline-service` 只在下一根的第一笔成交到来时才把上一根写库（`kline_service.rs:101-117`），所以 `klines` 表里没有未收盘的 K 线。

### 24 小时行情统计

每笔成交都要推一帧 WebSocket 行情，所以统计必须增量维护，不能每次从 K 线缓存重算。

- 窗口是分钟桶的队列，最多 1,440 个。
- 实时成交总是并入窗口（最新价必须是当前的），包括落在 `start_bucket` 里的成交。
- 历史到达时：对 `time < live_from(1m)` 的分钟，历史里有的用历史的，历史里没有的保留实时的那个桶。

### 本计划不做的

- OMS 的 WebSocket 行情订阅和 `last_trade_price`（持仓估值在用）不变，OMS 的行情接收线程保留。
- 前端的 `/ws` 仍然连原来的后端。
- `lightning-data` 的 `/api/tickers` 实现不变。
- 启动之后才出现在 `symbols` 表里的新合约不会被预热：它的 K 线请求一直转发给 `lightning-data`，结果正确，只是不走内存。

## Global Constraints

- 回复、注释、提交信息只用英文或简体中文；代码标识符用英文。
- 提交格式 `type(scope): message`，结尾加 `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`。
- 不引入新的第三方依赖。
- K 线缓存、历史数据属于冷路径和有上限的环形结构，用 `VecDeque` / `Vec`；成交接收线程里每笔成交的处理不得分配堆内存（`String` 键的查找用 `&str`）。
- 一层超过 6 个文件就分子文件夹。
- 工作目录 `/Users/alphawu/.codex/worktrees/cbd1/matching`，分支 `refactor/workspace-layout`，命令带 `CARGO_TARGET_DIR=/private/tmp/m1-matching-cargo-build`。
- 只提交到本地分支；推送、合并由用户决定。
- 与本计划无关的已知失败：`swap_zero_sum` 的 2 个测试。
- 任务 2 到 4 新增的模块在任务 5 接线之前没有调用方：`mod` 声明上加 `#[allow(dead_code)]`，任务 5 去掉。除此之外不得有新增警告。

## Review Focus

1. **`lightning-data` 在网关启动时不可达，之后恢复**：网关照常启动；恢复后历史被补上。→ 任务 5 `seeder_retries_until_fallback_is_up`。
2. **历史到达时网关已经收了一段实时成交**：拼接后没有重复的 `time`，实时的 K 线不被历史覆盖，历史不被实时覆盖。→ 任务 2 `history_and_live_are_disjoint`。
3. **24 小时窗口滚动时极值所在的分钟被移出**：最高、最低从剩余分钟重算。→ 任务 3 `prune_recomputes_extremes`。
4. **`limit` 为 0、负数、超上限；`interval` 为 `4h`**：夹取或返回 `[]`，不报 500。→ 任务 1、任务 5 的参数测试。
5. **合约没有任何历史**：历史为空也算「已预热」，之后的实时 K 线正常提供；行情列表在第一笔成交后出现。→ 任务 2 `empty_history_marks_seeded`。

---

## 文件结构

```text
services/market-data/src/bin/data_server/market.rs   # 改：handle_klines 读 klines 表
test-suite/tests/market_data/data_klines.rs          # 新：集成测试
test-suite/Cargo.toml                                # 改：加 [[test]]

services/pub-gateway/
  Cargo.toml             # 改：加 reqwest
  src/main.rs            # 改：AppState、router、启动顺序
  src/aeron_feed.rs      # 改：写 K 线缓存，接收历史
  src/rest.rs            # 新：两个接口
  src/conn.rs  src/subscribe.rs   # 不变
  src/market/            # 任务 5 建立
    mod.rs
    live_market.rs       # 从 src/ 移入；24 小时窗口改分钟桶
    kline_cache.rs       # 新：内存 K 线缓存
    fallback.rs          # 新：访问 lightning-data
    seeder.rs            # 新：后台拉历史

scripts/compare_market_rest.sh   # 新：对比脚本
scripts/dev.sh                   # 改：启动三个行情服务
```

任务 2 到 4 先把新文件放在 `src/` 下，任务 5 接线后一起移进 `src/market/`。

---

### Task 1: `lightning-data` 的 `/api/klines` 改读 `klines` 表

**Files:**
- Modify: `services/market-data/src/bin/data_server/market.rs`（`handle_klines`）
- Create: `test-suite/tests/market_data/data_klines.rs`
- Modify: `test-suite/Cargo.toml`

**Interfaces:**
- Produces: `GET /api/klines`，按「接口约定」，但 `limit` 上限是 **1500**（供网关一次取满 24 小时的 1 分钟线）。

- [ ] **Step 1: 写失败的集成测试**

  文件头照 `test-suite/tests/oms/admin_ops_console.rs:6-10` 引入 `service_bin` 和 `common`。**一个** `#[tokio::test]` 函数，内部顺序跑各个场景（避免并行测试共用同一批行）：

  ```rust
  const SYMBOL: &str = "KLT_USDT";
  const PORT: u16 = 14902;

  #[tokio::test]
  async fn data_klines_reads_the_klines_table() {
      // 无 PG 则跳过：照 chaos_gate2.rs:89-93 的写法；然后 db::run_migrations(&pg)
      // DELETE FROM klines WHERE symbol = 'KLT_USDT'
      // 插入 1m 线 5 根：open_time = 600,660,720,780,840；close = 1.0..=5.0；close_time = open_time + 59
      // 插入 5m 线 1 根：open_time = 600
      // 启动 service_bin::path("lightning-data")，环境 DATABASE_URL = pg_url()，DATA_PORT = PORT
      // 轮询 GET /api/symbols 直到 200（最多 40 秒）

      // (a) interval=1m&limit=3   => time == [720, 780, 840]，close == [3.0, 4.0, 5.0]
      // (b) 只带 symbol            => 5 根，time 升序
      // (c) interval=5m            => 1 根，time == [600]
      // (d) interval=4h            => 200，[]
      // (e) limit=0 => time == [840]；limit=-5 => time == [840]；limit=999999 => 5 根
      // (f) symbol=NOPE_USDT       => 200，[]

      // 结束：DELETE FROM klines WHERE symbol = 'KLT_USDT'
  }
  ```

- [ ] **Step 2: `test-suite/Cargo.toml` 加**

  ```toml
  [[test]]
  name = "data_klines"
  path = "tests/market_data/data_klines.rs"
  ```

- [ ] **Step 3: 运行，确认失败**

  Run: `cargo test -p lightning-test-suite --test data_klines`
  Expected: 场景 (a) 失败（现实现从 `trades` 现算，读不到 `klines` 表）。

- [ ] **Step 4: 改 `handle_klines`**

  SQL 用 `services/oms/src/entry/rest/market.rs` 里 `handle_klines` 的那条。`limit` 用 `.clamp(1, 1500)`。`interval` 不在四个合法值里直接返回 `[]`。删掉 `date_bin` 映射。

- [ ] **Step 5: 运行，确认通过**；**Step 6: Commit** `feat(market-data): serve klines from the klines table`

---

### Task 2: 内存 K 线缓存

**Files:**
- Create: `services/pub-gateway/src/kline_cache.rs`
- Modify: `services/pub-gateway/src/main.rs`（`#[allow(dead_code)] mod kline_cache; use kline_cache::*;`）

**Interfaces:**

```rust
pub(crate) const KLINE_INTERVALS: [(&str, i64); 4] = [("1m", 60), ("5m", 300), ("15m", 900), ("1h", 3600)];
pub(crate) const KLINE_CAPACITY: usize = 1500;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bar { pub time: i64, pub open: f64, pub high: f64, pub low: f64, pub close: f64, pub volume: f64 }

/// "1m"|"5m"|"15m"|"1h" -> KLINE_INTERVALS 的下标
pub(crate) fn interval_index(s: &str) -> Option<usize>;

pub(crate) struct KlineCache { /* live_from: [i64; 4]; DashMap<String, 每个周期一份 { bars: VecDeque<Bar>, seeded: bool }> */ }
impl KlineCache {
    pub(crate) fn new(live_start_secs: i64) -> Self;
    /// 第 idx 个周期里网关完整观察到的第一根的 time
    pub(crate) fn live_from(&self, idx: usize) -> i64;
    /// 实时成交。桶的 time < live_from 的周期被跳过。合约已存在时不分配内存。
    pub(crate) fn ingest(&self, symbol: &str, ts_secs: i64, price: f64, qty: f64);
    /// 用历史替换该 (symbol, 周期) 里 time < live_from 的部分；历史里 time >= live_from 的丢弃。
    /// 可重复调用。调用后该键标记为已预热（bars 为空也算）。总数超出 KLINE_CAPACITY 丢最旧的。
    pub(crate) fn apply_history(&self, symbol: &str, idx: usize, bars: &[Bar]);
    /// 最近 limit 根，升序。该键尚未预热 -> None
    pub(crate) fn recent(&self, symbol: &str, idx: usize, limit: usize) -> Option<Vec<Bar>>;
}
```

- [ ] **Step 1: 写失败的单元测试**

  记 `LS = 10_000`（`live_start`），于是 `live_from` 依次是 `10_020`、`10_200`、`10_800`、`10_800`。

  ```rust
  fn bar(time: i64, p: f64, v: f64) -> Bar { Bar { time, open: p, high: p, low: p, close: p, volume: v } }

  #[test] fn live_from_is_the_bucket_after_start() {
      let c = KlineCache::new(10_000);
      assert_eq!([c.live_from(0), c.live_from(1), c.live_from(2), c.live_from(3)], [10_020, 10_200, 10_800, 10_800]);
  }
  #[test] fn ingest_ignores_the_bucket_open_at_start() {
      let c = KlineCache::new(10_000);
      c.ingest("BTC_USDT", 10_010, 5.0, 1.0);          // 落在 1m 的 start_bucket（9_960）
      c.apply_history("BTC_USDT", 0, &[]);
      assert_eq!(c.recent("BTC_USDT", 0, 10).unwrap(), vec![]);
  }
  #[test] fn ingest_builds_live_bars() {
      let c = KlineCache::new(10_000);
      c.ingest("BTC_USDT", 10_025, 10.0, 2.0);
      c.ingest("BTC_USDT", 10_030, 12.0, 1.0);
      c.apply_history("BTC_USDT", 0, &[]);
      assert_eq!(c.recent("BTC_USDT", 0, 10).unwrap(),
          vec![Bar { time: 10_020, open: 10.0, high: 12.0, low: 10.0, close: 12.0, volume: 3.0 }]);
  }
  #[test] fn history_and_live_are_disjoint() {
      let c = KlineCache::new(10_000);
      c.ingest("BTC_USDT", 10_025, 10.0, 2.0);                               // 实时：10_020
      c.apply_history("BTC_USDT", 0, &[bar(9_900, 1.0, 1.0), bar(9_960, 2.0, 1.0), bar(10_020, 99.0, 99.0)]);
      let got = c.recent("BTC_USDT", 0, 10).unwrap();
      assert_eq!(got.iter().map(|b| b.time).collect::<Vec<_>>(), vec![9_900, 9_960, 10_020]);
      assert_eq!(got[2].close, 10.0);                                        // 历史里的 10_020 被丢弃
      c.apply_history("BTC_USDT", 0, &[bar(9_960, 7.0, 1.0)]);               // 第二次：整段历史被替换
      let got = c.recent("BTC_USDT", 0, 10).unwrap();
      assert_eq!(got.iter().map(|b| b.time).collect::<Vec<_>>(), vec![9_960, 10_020]);
      assert_eq!(got[0].close, 7.0);
  }
  #[test] fn unseeded_is_none_even_with_live_bars() {
      let c = KlineCache::new(10_000);
      c.ingest("BTC_USDT", 10_025, 10.0, 2.0);
      assert!(c.recent("BTC_USDT", 0, 10).is_none());
      assert!(c.recent("ETH_USDT", 0, 10).is_none());
  }
  #[test] fn empty_history_marks_seeded() {
      let c = KlineCache::new(10_000);
      c.apply_history("NEW_USDT", 0, &[]);
      assert_eq!(c.recent("NEW_USDT", 0, 10).unwrap(), vec![]);
      c.ingest("NEW_USDT", 10_025, 1.0, 1.0);
      assert_eq!(c.recent("NEW_USDT", 0, 10).unwrap().len(), 1);
      assert!(c.recent("NEW_USDT", 1, 10).is_none());                        // 5m 没预热过
  }
  #[test] fn recent_returns_last_n_ascending() { /* 历史 5 根；recent(.., 2) 是最后两根 */ }
  #[test] fn capacity_is_bounded() { /* 历史 1_000 根 + 实时 600 个不同分钟 => len == KLINE_CAPACITY，最旧的被丢 */ }
  #[test] fn older_live_trade_than_last_bar_is_ignored() { /* ingest 10_100 再 ingest 10_030 => 只有 10_080 那一根，数值不变 */ }
  #[test] fn interval_index_rejects_unknown() {
      assert_eq!(interval_index("15m"), Some(2)); assert_eq!(interval_index("4h"), None);
  }
  ```

- [ ] **Step 2: 运行确认失败** → **Step 3: 实现** → **Step 4: 运行确认通过**（`cargo test -p lightning-pub-gateway kline_cache`，10 passed）
- [ ] **Step 5: Commit** `feat(pub-gateway): add an in-memory kline cache`

---

### Task 3: 24 小时窗口改为分钟桶并可接收历史

现状：`LiveSymbolMarketData.trades_24h` 按逐笔成交保存，内存无上限，也无法用分钟数据重建。

**Files:**
- Modify: `services/pub-gateway/src/live_market.rs`

**Interfaces:**
- Consumes: `Bar`
- Produces:

  ```rust
  // LiveSymbolMarketData：trades_24h 换成
  pub(super) window_24h: VecDeque<LiveBucket>,   // 分钟桶，按 start 升序，最多 1_440 个
  // LiveTradePoint 删除

  impl LiveMarketData {
      /// 把历史的 1 分钟线并入某合约的 24 小时窗口。
      /// 只处理 time < live_from_1m 且 time > now_secs - 86_400 的；同一分钟历史覆盖实时。
      /// 返回该合约当前的 ticker 帧；窗口为空 -> None
      pub(super) fn apply_history(&mut self, symbol: &str, now_secs: i64, live_from_1m: i64, bars_1m: &[Bar]) -> Option<Vec<u8>>;
  }
  ```
- `LiveMarketData::ingest` 签名和返回值不变。语义变化：`open_24h` 取窗口内最旧分钟桶的 `open`；窗口按分钟移出。

- [ ] **Step 1: 写失败的单元测试**

  用 `ws_sbe::decode_ticker_for_rest` 解帧。所有期望值选成二进制浮点能精确表示的（例如涨跌幅 50.0、-50.0、0.0）。记 `T0 = 60_000_000`（整分钟，秒）。

  ```rust
  #[test] fn ingest_reports_24h_stats() {
      // ingest T0 价 100 量 1；ingest T0+90 价 150 量 2
      // => last 150, high 150, low 100, volume 3, change 50.0
  }
  #[test] fn history_restores_24h_stats() {
      // apply_history(now = T0, live_from_1m = T0, bars = [time T0-120: o50 h60 l40 c55 v7, time T0-60: o55 h58 l54 c75 v3])
      // => last 75, high 60, low 40, volume 10, change 50.0
  }
  #[test] fn history_overrides_live_for_the_same_minute() {
      // ingest ts = T0-30 价 10 量 1（分钟 T0-60，早于 live_from_1m = T0）
      // apply_history(.., bars = [time T0-60: o8 h12 l8 c10 v5]) => volume 5，high 12，window_24h.len() == 1
  }
  #[test] fn history_keeps_live_minute_missing_from_history() {
      // ingest ts = T0-30 价 10 量 1；apply_history(.., bars = []) => Some，volume 1
  }
  #[test] fn history_ignores_bars_at_or_after_live_from() {
      // ingest ts = T0+5 价 20 量 1；apply_history(.., bars = [time T0: h999 v999]) => high 20，volume 1
  }
  #[test] fn history_drops_bars_older_than_24h() {
      // bars = [time T0-86_400-60: h999 v9, time T0-60: h10 v1] => high 10，volume 1
  }
  #[test] fn empty_window_is_none() { /* apply_history(.., &[]) 且从未 ingest => None */ }
  #[test] fn prune_recomputes_extremes() {
      // ingest T0 价 500 量 1；ingest T0+86_400+60 价 100 量 1 => high 100, low 100, volume 1, change 0.0
  }
  #[test] fn window_is_bounded_to_1440_minutes() { /* 连续 1_500 个分钟各一笔 => len <= 1_440 */ }
  ```

- [ ] **Step 2: 运行确认失败** → **Step 3: 实现** → **Step 4: `cargo test -p lightning-pub-gateway` 全部通过**
- [ ] **Step 5: Commit** `refactor(pub-gateway): keep the 24h window as minute buckets and accept history`

---

### Task 4: 访问 `lightning-data`

**Files:**
- Create: `services/pub-gateway/src/fallback.rs`
- Modify: `services/pub-gateway/Cargo.toml`（`reqwest.workspace = true`）、`src/main.rs`（`#[allow(dead_code)] mod fallback; use fallback::*;`）

**Interfaces:**

```rust
pub(crate) struct Fallback { base_url: String, client: reqwest::Client }
impl Fallback {
    /// 请求超时 3 秒
    pub(crate) fn new(base_url: &str) -> Self;
    /// MARKET_DATA_FALLBACK_URL：未设置 -> "http://127.0.0.1:4002"；空串 -> None
    pub(crate) fn from_env() -> Option<Self>;
    /// GET /api/symbols
    pub(crate) async fn symbols(&self) -> anyhow::Result<Vec<String>>;
    /// GET /api/klines?symbol=..&interval=..&limit=..；非 2xx -> Err
    pub(crate) async fn klines(&self, symbol: &str, interval: &str, limit: usize) -> anyhow::Result<Vec<Bar>>;
    /// GET /api/tickers；非 2xx -> Err
    pub(crate) async fn tickers(&self) -> anyhow::Result<serde_json::Value>;
}
/// from_env 的纯函数部分，便于测试
pub(crate) fn fallback_url(var: Option<&str>) -> Option<String>;
```

- [ ] **Step 1: 写失败的单元测试**（测试里用 `tokio::net::TcpListener::bind("127.0.0.1:0")` 起一个 axum 服务充当 `lightning-data`）

  ```rust
  #[tokio::test] async fn klines_sends_query_and_parses_bars() {
      // mock /api/klines 回 [{"time":60,"open":1.0,"high":2.0,"low":0.5,"close":1.5,"volume":3.0}] 并记录查询串
      // => 返回 1 根且各字段相等；mock 收到 symbol=BTC_USDT、interval=5m、limit=7
  }
  #[tokio::test] async fn symbols_parses_string_array() { /* mock 回 ["BTC_USDT","ETH_USDT"] */ }
  #[tokio::test] async fn http_500_is_error() { /* mock 的三个路径都回 500 => 三个方法都 Err */ }
  #[tokio::test] async fn unreachable_is_error() { /* 指向已关闭端口 => Err */ }
  #[test] fn fallback_url_rules() {
      assert_eq!(fallback_url(None).as_deref(), Some("http://127.0.0.1:4002"));
      assert_eq!(fallback_url(Some("")), None);
      assert_eq!(fallback_url(Some("http://d:9/")).as_deref(), Some("http://d:9"));   // 去掉末尾的 /
  }
  ```

- [ ] **Step 2: 运行确认失败** → **Step 3: 实现** → **Step 4: 运行确认通过**（5 passed）
- [ ] **Step 5: Commit** `feat(pub-gateway): add a client for the data service`

---

### Task 5: 后台预热、两个接口、接线

**Files:**
- Create: `services/pub-gateway/src/seeder.rs`、`services/pub-gateway/src/rest.rs`
- Modify: `services/pub-gateway/src/main.rs`、`src/aeron_feed.rs`
- 最后一步：建立 `src/market/`

**Interfaces:**

```rust
// main.rs —— AppState 新增
klines: Arc<KlineCache>,
fallback: Option<Arc<Fallback>>,

// seeder.rs
/// 发给接收线程的历史 1 分钟线
pub(crate) type HistoryMsg = (String, Vec<Bar>);

/// 拉一遍：symbols × 四个周期，各取 KLINE_CAPACITY 根，写入 cache.apply_history；
/// 1m 的再经 tx 发给接收线程。任何一次请求失败 -> Err（已成功的部分保留）。
pub(crate) async fn seed_once(fb: &Fallback, cache: &KlineCache, tx: &std::sync::mpsc::Sender<HistoryMsg>) -> anyhow::Result<()>;

/// 后台任务：反复调用 seed_once 直到成功（失败后等待 1 秒起、每次翻倍、上限 30 秒）。
/// 成功后，对每个周期在 live_from + 10 秒时再调用一次 seed_once（补回 start_bucket 那一根），然后结束。
pub(crate) fn spawn_seeder(fb: Arc<Fallback>, cache: Arc<KlineCache>, tx: std::sync::mpsc::Sender<HistoryMsg>);

// aeron_feed.rs —— 签名变化
pub(super) fn spawn_aeron_public_loop(state: AppState, history_rx: std::sync::mpsc::Receiver<HistoryMsg>) -> anyhow::Result<()>;

// rest.rs
pub(super) struct KlinesQuery { symbol: String, interval: Option<String>, limit: Option<i64> }
pub(super) async fn handle_tickers(State(s): State<AppState>) -> Response;
pub(super) async fn handle_klines(State(s): State<AppState>, Query(q): Query<KlinesQuery>) -> Response;
```

**启动顺序（`main`）：** `live_start = 当前 Unix 秒` → 建 `AppState`（`klines = KlineCache::new(live_start)`，`fallback = Fallback::from_env()`）→ 建 `mpsc::channel` → `spawn_aeron_public_loop(state, rx)` → 有兜底则 `spawn_seeder` → 监听端口。不等预热完成。

**接收线程：** 每笔成交在现有处理之外调 `state.klines.ingest(symbol, ts_secs, price, qty)`。每轮循环 `history_rx.try_recv()`，收到 `(symbol, bars)` 就调 `live_market_data.apply_history(&symbol, now_secs, state.klines.live_from(0), &bars)`，返回 `Some(frame)` 则写入 `state.last_ticker`。

**接口行为：**

| 请求 | 条件 | 响应 |
|---|---|---|
| `/api/tickers` | `last_ticker` 非空 | 逐项 `decode_ticker_for_rest`，按 `symbol` 升序 |
| | 为空，有兜底 | `fallback.tickers()` 的结果原样返回 |
| | 为空，无兜底 | `200 []` |
| `/api/klines` | `interval` 不合法 | `200 []`，不访问兜底 |
| | `klines.recent(..)` 是 `Some` | 该结果，`limit` 夹到 `1..=1000` |
| | 是 `None`，有兜底 | `fallback.klines(symbol, interval, 夹取后的 limit)` |
| | 是 `None`，无兜底 | `200 []` |
| 任一 | 兜底返回 `Err` | `502 {"error":"market data fallback unavailable"}`，不透传兜底的错误文本 |

- [ ] **Step 1: 写失败的单元测试**

  `rest.rs`：直接调处理函数。辅助 `async fn state(fallback: Option<Fallback>) -> AppState`（需要在 `#[tokio::test]` 里，读写连接池的构造函数会 `tokio::spawn`）。

  ```rust
  #[tokio::test] async fn tickers_from_memory_sorted_by_symbol() { /* 放入 ETH_USDT、BTC_USDT 两帧 => [0].symbol == "BTC_USDT" */ }
  #[tokio::test] async fn tickers_empty_without_fallback_is_empty_array() {}
  #[tokio::test] async fn tickers_empty_uses_fallback() { /* mock 回一个数组 => 响应体相同 */ }
  #[tokio::test] async fn klines_from_memory() { /* apply_history 3 根；limit=2 => 最后两根；键恰好是 time/open/high/low/close/volume */ }
  #[tokio::test] async fn klines_defaults() { /* 历史 250 根；不带 interval、limit => 200 根 */ }
  #[tokio::test] async fn klines_limit_is_clamped() { /* 历史 1_200 根；limit=0 => 1；limit=-1 => 1；limit=5000 => 1_000 */ }
  #[tokio::test] async fn klines_unsupported_interval_is_empty_and_skips_fallback() { /* interval=4h；mock 收到 0 个请求 */ }
  #[tokio::test] async fn klines_unseeded_uses_fallback_with_clamped_limit() { /* limit=5000 => mock 收到 limit=1000 */ }
  #[tokio::test] async fn klines_unseeded_without_fallback_is_empty() {}
  #[tokio::test] async fn fallback_down_is_502() { /* body.error == "market data fallback unavailable" */ }
  #[tokio::test] async fn fallback_error_text_is_not_leaked() { /* mock 回 500 和 "secret sql" => 502 且响应体不含 "secret" */ }
  ```

  `seeder.rs`：

  ```rust
  #[tokio::test] async fn seed_once_fills_cache_and_sends_1m() {
      // mock：symbols = ["BTC_USDT"]；klines 对 1m 回 2 根、其余周期回 []
      // => cache.recent("BTC_USDT", 0, 10) 有 2 根；1、2、3 三个周期是 Some(空)；rx 收到 1 条 ("BTC_USDT", 2 根)
      // mock 收到的每个 klines 请求 limit == 1500
  }
  #[tokio::test] async fn seed_once_error_when_symbols_fail() {}
  #[tokio::test(start_paused = true)] async fn seeder_retries_until_fallback_is_up() {
      // mock 的 /api/symbols 前 3 次回 500，之后正常
      // spawn_seeder 后推进时间 => 最终 cache.recent("BTC_USDT", 0, 10).is_some()
  }
  ```

- [ ] **Step 2: 运行确认失败** → **Step 3: 实现并接线**（`router` 加两条路由；去掉任务 2 到 4 加的 `#[allow(dead_code)]`）
- [ ] **Step 4: `cargo test -p lightning-pub-gateway && cargo check --workspace --all-targets`**，全部通过、无新增警告
- [ ] **Step 5: Commit** `feat(pub-gateway): serve tickers and klines from memory with data-service fallback`
- [ ] **Step 6: 分子文件夹**

  把 `live_market.rs`、`kline_cache.rs`、`fallback.rs`、`seeder.rs` 移进 `src/market/`，新建 `market/mod.rs`（`use super::*;`、四个 `mod`、四个 `pub(crate) use x::*;`），`main.rs` 换成 `mod market; use market::*;`。移入文件里的 `pub(super)` 改 `pub(crate)`。只移动。重跑 Step 4 的命令。

  Commit `refactor(pub-gateway): group market state files into market/`

---

### Task 6: 对比、开发脚本、前端转发

**Files:**
- Create: `scripts/compare_market_rest.sh`
- Modify: `scripts/dev.sh`
- Modify（另一个仓库，**改之前先向用户确认**）: `exchange-frontend/vite.config.ts`、`exchange-frontend/nginx.conf`

- [ ] **Step 1: `scripts/compare_market_rest.sh`**

  比较网关（`NEW`，默认 `http://localhost:4010`）和 `lightning-data`（`TRUTH`，默认 `http://localhost:4002`）。`SYMBOLS` 默认 `BTC_USDT ETH_USDT SOL_USDT`。对每个合约、每个周期各取 `limit=200`：
  - 按 `time` 取两边的交集，并去掉两边各自最新的 2 根（正在形成或刚收盘、两个服务各用本机时间归桶）。
  - 交集里每一根的 `open/high/low/close` 必须相等，`volume` 相对误差小于 1%。
  - 交集少于 10 根时报「数据不足」并失败。

  全部通过打印 `MARKET-REST-SAME` 并退出 0，否则打印第一处差异并退出 1。行情列表不做逐值比较（两边口径不同：一个是 24 小时滚动内存窗口，一个是 PG 聚合），只检查网关返回的每个合约都在 `TRUTH` 的 `/api/symbols` 里。

- [ ] **Step 2: `scripts/dev.sh` 增加三个窗口**：`kline-service`、`lightning-data`（`DATA_PORT=4002`）、`market-data-gateway`（`MARKET_DATA_PORT=4010`），写法照现有窗口。顺带核对脚本里 `cargo watch -w src` 的路径在新目录结构下是否还有效，无效的话一并报告给用户，不擅自改。

- [ ] **Step 3: 在有成交的环境里运行对比脚本**（本机全套服务加 `market-maker`，或 88），预期 `MARKET-REST-SAME`。把结果报给用户。

- [ ] **Step 4（用户确认后）: 前端转发**

  `vite.config.ts` 的 `proxy` 里，在 `'/api'` 之前加 `'/api/tickers'`、`'/api/klines'` 两条，指向 `http://localhost:4010`。`nginx.conf` 的改法取决于旧服务的去留（见「推迟的任务」），这次不动。

- [ ] **Step 5: Commit**（两个仓库分别提交）

---

## 推迟的任务：从 OMS 和私有网关删除这两个接口

**现在不做。** `legacy/exchange-server` 直接挂载 OMS 的路由（`legacy/exchange-server/src/main.rs:396`），`Dockerfile` 和 `docker-compose.yml` 跑的是它，前端的 `nginx.conf` 指向它，而那套 compose 里没有网关、`lightning-data`、`kline-service`。旧服务的去留定了之后再做。届时要做的事：

1. `services/oms/src/entry/rest/router.rs` 删两条路由，删 `market.rs`，`mod.rs` 去掉对应的 `mod`/`use`。
2. `services/pri-gateway/src/rest.rs:138` 的公开路径列表去掉 `"/api/tickers"`、`"/api/klines"`。
3. 四个集成测试用 OMS 的 `/api/tickers` 探测就绪，要先改成 `/metrics`：
   - `test-suite/tests/oms/admin_ops_console.rs:78`
   - `test-suite/tests/chaos/chaos_trigger_fire.rs:113`
   - `test-suite/tests/chaos/chaos_liquidation.rs:83`
   - `test-suite/tests/chaos/chaos_position_persist.rs:108`
4. `docker-compose.yml`、`README.md` 里的服务清单和端口说明。

## 部署依赖

任务 6 的前端转发生效后，行情列表和 K 线需要这三个服务都在运行：`market-data-gateway`、`lightning-data`、`kline-service`。

## 已知局限

- 网关开始接收时正在进行中的那根 K 线（每个周期一根）暂时缺失，收盘落库后约 10 秒补回；该合约之后一直没有成交则一直缺。
- 网关用收到成交的本机时间归桶（现有行为），与 `kline-service` 的桶边界可能相差一笔成交。
- 一个合约停止成交后，它的 24 小时统计不再刷新（现有行为，OMS 也是如此）。
- `lightning-data` 的 K 线不再支持 `4h`、`1d`（返回 `[]`）；前端只用 `1m/5m/15m/1h`。
- 对 5m、15m、1h，接口返回的最后一根是进行中的，前端取到后不会随成交更新（WebSocket 只推 1 分钟线）；OMS 现在完全不返回进行中的那一根。
