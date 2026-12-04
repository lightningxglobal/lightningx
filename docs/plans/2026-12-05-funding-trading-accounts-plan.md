# 资金账户与交易账户分离 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让同一笔钱只记在一边：钱包是资金账户，风控账户是交易账户，划转是钱进出交易账户的唯一途径。

**Architecture:** 资金账户以 PG 为准、只做增减；交易账户以 OMS 内存为准、经持久化事件流落库。划转是「PG 一步 + OMS 内存一步」，用划转号串联，状态变更都以 `status = Pending` 为条件。拆分形态下划转经 HTTP 进 OMS 管理端口，由委托线程的管理队列执行。

**Tech Stack:** Rust（tokio、axum、sqlx、DashMap、crossbeam `ArrayQueue`）、PostgreSQL、Aeron（仅持久化事件流）。

**Spec:** `docs/plans/2026-12-05-funding-trading-accounts-design.md`（修订 v2 一节和「用户的答复」优先于正文）。

## 修订 v2（独立评审后；与下文任务正文冲突时以本节为准）

### 任务顺序改为 1 → 2 → 3 → 4 → 5 → 8 → 9 → 6 → 7 → 10

私有网关只转发白名单里的路径，划转接口在任务 9 之前不可达；若按原顺序，任务 7 之后拆分形态在三个任务内无法给交易账户注资。先做管理端口和网关转发（8、9），再改测试和工具（6），最后断开耦合（7）。清扫也因此先于断开耦合就位。

### 任务 2 的修正

- **不引入依赖环**：`libs/domain` 不能使用 `lightning-transport` 的载荷类型（后者依赖前者）。在 `libs/domain/src/risk/types.rs` 定义 `pub struct AccountSnapshot { pub user_id: i64, pub equity: i64, pub used_margin: i64, pub order_margin: i64, pub cash: i64, pub version: u64, pub status: RiskStatus }`；到载荷的转换放在 `services/oms/src/risk/risk_persist.rs`。任务 3 的 `TransferOutcome` 里也用它。
- **`version` 是 `AtomicU64`**，在共享守卫下 `fetch_add`（取快照的函数现在用共享访问，回流线程在热路径上调用它，不能改成独占）。
- **恢复时还原 `version`**：hydrate 的查询加上 `version` 和 `cash_atoms`。否则重启后内存从 0 计数，所有快照都会被「版本更大才写」挡掉。新增集成测试（放在 `test-suite/tests/swap_positions/swap_position_hydrate.rs`）：恢复 → 改动 → 落库 → 断言 PG 行已变。
- **资金费结算也要改现金列**：`apply_funding_settlement`（`flush.rs`）的 `UPDATE risk_accounts` 加 `cash_atoms = cash_atoms + d.delta`（NULL 时不动），并 `version = version + 1`；内存侧结算后同样把版本加一。扩展 `swap_funding_settlement` 测试：结算后重启，断言资金费仍在。
- **载荷保持原有 40 字节前缀不动**：`{ user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status: u8, _pad: u8, trading_account_no: u16, _pad2: [u8; 4], cash_atoms: i64, version: u64 }`，共 56 字节。`version == 0` 表示旧格式：一律应用，`cash_atoms` 写 NULL。需要同步修改的结构体字面量另有 `test-suite` 里的 `swap_position_flush.rs` 与 `chaos_gate2_writers.rs`。已有的落库测试里同一用户以版本 0 写两次的用例按此规则仍然有效。
- **纯计算放在 `libs/domain`**：`pub fn hydrate_values(...)` 与 `pub fn restore_account(snapshot 各字段) -> AccountRiskState` 放在 `libs/domain/src/risk/engine/`，OMS 的 hydrate 调用它们；两个单元测试用它们构造恢复后的引擎。测试里恢复后要先用 `force_mark_price_for_test` 把标记价设为与重启前相同的值再断言（标记价是从开仓价起步的指数平均，恢复时不带过来）。
- **需要 PG 的断言不放在 `pg_store/tests.rs`**（那里没有数据库）：`stale_risk_snapshot_is_ignored` 放进 `test-suite/tests/persistence/pg_store_flush.rs`，带完成标记。任务 4 的三个 `transfer_applied_*` 测试同样放那里。

### 任务 3 的修正

- **快照在独占访问内发出**：签名改为
  `pub fn transfer_in(&self, user: i64, amount: i64, emit: impl FnOnce(AccountSnapshot)) -> Result<(), TransferRejectReason>`，`transfer_out` 同理；`emit` 在仍持有账户 `get_mut` 守卫时调用，调用方在其中把 `TransferApplied` 帧放入队列。这样任何更晚版本的快照都不可能排在划转帧之前，避免「余额已含划转、划转行仍是 Pending、重启后被再应用一次」。`emit` 内不得访问账户表。
- **标记价按合约判断**：`RiskEngine` 增加「本进程内收到过标记价更新的合约」集合（在 `update_mark_price` 里登记）；用户持有的任一合约不在集合里就返回 `NoMarkPrice`。新增单元测试 `transfer_out_needs_a_mark_for_every_held_symbol`（两个合约，只更新一个 → 被拒）。
- **并发测试之外加两个确定性的**：`reserve_all_then_transfer_out_fails`、`transfer_out_all_then_reserve_fails`。

### 单柜台形态的成交与划转互斥（新增，归入任务 5）

`on_fill` 先移除持仓、稍后才扣账户；划转若恰在两者之间执行，会看不到持仓也看不到亏损。拆分形态下两边都持 `UserLock.state`，没有问题；单柜台形态没有这把锁。做法（我的决定）：单柜台形态也创建同样的 4096 条用户锁，成交与撤单回报的处理路径（`return_recv`、`market_recv` 的结算入口）和划转处理函数都持锁。下单路径不加锁（预留是原子的）。新增单元测试钉住「移除持仓后、扣账户前」这一时刻划转被锁挡住。

### 任务 4 的修正

- `TransferAppliedPayload` 内嵌 56 字节的账户载荷后为 88 字节，小于帧载荷上限 136。
- `pg-writer` 给钱包加钱用 upsert（钱包行可能不存在）。
- `fund_audit`：`begin_to_trading` 的扣款、`reject` 的退款、`pg-writer` 的入账都各写一行；`kind` 分别为 `transfer_out_w`、`transfer_refund`、`transfer_in_w`（列宽 16），`ref_id` 为划转号。
- `lanes.rs`、`push.rs` 各加一个分支；新的行集合计入 `len()` 并在提交后清空。
- 文件列表补上 `libs/storage/Cargo.toml`。

### 任务 5 的修正

- `apply_in_memory` 的签名改为不依赖 `AppState`：`pub fn apply_in_memory(engine: &RiskEngine, dedup: &Dedup, sink: &impl PersistSink, row_id: i64, user: i64, direction: TransferDirection, amount: i64) -> Outcome`，以便单测。
- 不新增 `push_blocking`：把 `StagedPersistFrames::flush` 里已有的自旋放入循环提成一个自由函数复用。
- 文件列表补上 `services/oms/Cargo.toml`。

### 任务 8 的修正

- **被拒结果的退款由「取结果」的任务执行**，不由 HTTP 处理函数执行：它对每个被拒的结果调用 `repository.reject`，然后唤醒等待者；答复一律按 PG 里的行生成。这样连接断开或 2 秒超时都不会留下「已扣钱包、无人退款」的行。
- `run_worker` 的改法写死为：

  ```rust
  let packet = commands.pop();
  let did_mgmt = drain_one_mgmt(/* ... */);
  let Some(packet) = packet else { idle.idle(did_mgmt); continue; };
  ```

  `drain_one_mgmt` 自己取 `UserLock.state`。空闲策略最多停 100 微秒，不需要唤醒。

### 任务 6 的修正

- 辅助函数轮询的是**划转的状态**（`GET /api/transfers` 中该 `client_transfer_id` 为 `done`），不是权益达到某值（过渡期内权益本来就够）。
- 拆分形态的三个脚本在此任务里一并更新（此时网关转发已就位）。
- 过渡期的「注资翻倍」只允许存在于任务 6 与任务 7 之间，不得合并到主干后停留。

### 任务 7 的修正

- 7a：生产代码里是**四个**调用点（`state.rs` 两处、`trigger_inject.rs`、`runtime/mod.rs` 启动循环）；启动循环整段删除而不是改写；两个加载函数里「没有钱包行就提前返回」要去掉；`runtime/mod.rs` 里两处测试用的初始化改为显式转入。
- 7b、7d 按入口拆成更小的提交：REST 下单、WS 单笔、WS 批量、回流线程与结算、跨柜台转发、`legacy/exchange-server`，每个提交后编译并跑单测。`AccountCache` 有 121 处引用、`vwap_cache` 38 处，只有在 7b、7c 清掉使用方之后才删类型本身。
- 7b 要一并修改断言钱包冻结的测试与脚本：`chaos_trigger_fire.rs`、`chaos_position_persist.rs`、`chaos_liquidation.rs`、`swap_mark_manipulation.rs`、`m1_margin_lifecycle.py`、两个网关脚本。
- 推送的触发点写明：划转在内存中应用时、成交结算后、资金费结算后，各推一次交易账户更新。
- 补一个任务项（7e）：`PositionUpsertPayload`、`PositionDeletePayload` 在现有填充字节里加 `trading_account_no: u16`（填 0），帧长不变。

### 任务 10 的修正

- 「重启后行情到达前转出被拒」那个测试关掉 `DESK_PUBLIC_MARKET_DATA`，用 `/api/debug/mark-price` 驱动标记价，避免与真实行情赛跑。
- 守恒与 Review Focus 1 的端到端断言：超时重试场景下同时核对钱包余额与交易账户现金之和不变。

### 全局约束的补充

- 每个任务的收尾检查加上 `cargo test --workspace --no-run`（集成测试也要能编译）。
- 凡改动依赖的任务都把 `Cargo.lock` 一并提交（测试用 `--locked` 构建服务）。
- 告警基线的绝对路径：`/private/tmp/claude-501/s/064410489096/scratchpad/w12.txt`；该目录可能被清理，开工时先重新生成一份并记下命令。

## Global Constraints

- 构建与测试：工作树 `/Users/alphawu/.codex/worktrees/cbd1/matching`，`CARGO_TARGET_DIR=/private/tmp/m1-matching-cargo-build`。
- 测试用自己起的 docker PG；需要 Aeron 的测试只能在 88（`ssh 10.0.0.88`）上跑，用临时 PG 容器，跑完删除。
- 无 PG / 无 Aeron 时测试会静默跳过并算通过：每个新测试结尾打印一行完成标记，验收以标记出现为准。
- 提交：小而专一，`type(scope): message`，英文，结尾带署名行。每个任务至少一个提交，功能完成即提交。
- 代码注释、提交说明只用英文或简体中文。说 beacon，不说 sidecar。
- 热路径不用 `Vec`（用 `SmallVec` 或定长数组加计数）；专用线程上不做数据库操作、不做系统调用式的唤醒。
- 非热路径不走 Aeron：划转一律 HTTP。
- `libs/model` 只放数据，不依赖任何内部库；枚举的数值代码不改号、不复用。
- 每个任务结束时：工作区告警与基线 `scratchpad/w12.txt` 逐条相同；`cargo test --workspace --lib --bins` 全过。
- 不做余额迁移：环境清空重建。
- 没有现货；没有组合保证金。

## Review Focus

1. 同一划转号的指令被投递两次（超时重试），且第一次被拒、第二次条件已变：只能有一个最终结果，钱不增不减。
2. OMS 在「内存已应用、事件未落库」时重启后同一划转被重投：钱包不得被加两次。
3. 用户有持仓但标记价从未更新（拆分部署默认如此、重启后首个行情之前）：转出必须被拒。
4. 重启前有浮盈：重启后可转金额不得包含它。
5. 同一用户同时「转出全部可转」和「下一笔用尽可用的订单」：两者不能都成功。

---

## 文件结构

| 路径 | 职责 |
|---|---|
| `libs/model/`（新） | `TradingAccountNo`、`TransferDirection`、`TransferStatus`、`TransferRejectReason` |
| `libs/domain/src/risk/engine/transfer.rs`（新） | `ensure_account`、`transferable`、`transfer_in`、`transfer_out` |
| `libs/domain/src/risk/types.rs` | `AccountRiskState` 加 `version` |
| `migrations/034_transfers.sql`（新） | `transfers` 表；`risk_accounts` 加 `cash_atoms`、`version` |
| `libs/transport/src/wire/persist_event.rs` | `RiskAccountSetPayload` 加 `cash_atoms`、`version`、`trading_account_no`；新帧 `TransferApplied` |
| `libs/storage/src/pg/transfer_repository.rs`（新） | `transfers` 的受条件保护的状态变更 |
| `libs/storage/src/pg/pg_store/` | 应用 `TransferApplied`；`risk_accounts` 按版本写入 |
| `services/oms/src/transfer/`（新目录：`mod.rs`、`service.rs`、`dedup.rs`、`sweep.rs`） | 划转编排、去重、滞留清扫 |
| `services/oms/src/entry/rest/user/transfers.rs`（新） | 对客接口（单柜台形态） |
| `services/oms/src/mgmt/`（新目录：`mod.rs`、`server.rs`、`queue.rs`） | 管理端口、管理队列、结果队列 |
| `services/pri-gateway/src/rest.rs` 及新的 `mgmt_client.rs` | 划转用 HTTP 转给所属分片 |

---

### Task 1: `libs/model`

**Files:** Create `libs/model/Cargo.toml`、`libs/model/src/lib.rs`、`libs/model/src/account.rs`、`libs/model/src/transfer.rs`；Modify 根 `Cargo.toml`（members、default-members、`[workspace.dependencies] lightning-model`）。

**Interfaces — Produces:**

```rust
pub struct TradingAccountNo(pub u16);            // DEFAULT = TradingAccountNo(0)
#[repr(u8)] pub enum TransferDirection { ToTrading = 1, ToFunding = 2 }
#[repr(u8)] pub enum TransferStatus { Pending = 1, Done = 2, Rejected = 3 }
#[repr(u8)] pub enum TransferRejectReason {
    InsufficientFunding = 1, InsufficientTransferable = 2, AccountRestricted = 3,
    InvalidAmount = 4, UnknownAccount = 5, NoMarkPrice = 6,
}
// 每个枚举：fn code(self) -> u8; fn from_code(u8) -> Option<Self>; fn name(self) -> &'static str
// name 为小写下划线，如 "to_trading"、"insufficient_transferable"
```

依赖只有 `serde`（derive）。

- [ ] 写测试 `codes_are_stable`：断言每个枚举值的 `code()` 等于上表数字、`from_code(code)` 往返、`from_code(0)` 和 `from_code(200)` 为 `None`、`name()` 为上述字符串。
- [ ] 运行，确认因类型未定义而失败。
- [ ] 实现。
- [ ] `cargo test -p lightning-model`：通过。
- [ ] 提交 `feat(model): add the shared data model crate with transfer types`。

### Task 2: 交易账户落库改用现金值并带版本号

**Files:** Create `migrations/034_transfers.sql`；Modify `libs/domain/src/risk/types.rs`、`libs/transport/src/wire/persist_event.rs`、`services/oms/src/risk/risk_persist.rs`、`libs/storage/src/pg/pg_store/write/flush.rs`（`risk_accounts` 的 upsert）、`libs/storage/src/pg/pg_store/write/rows.rs`。

**Interfaces — Produces:**

- `AccountRiskState.version: u64`（每次产生快照帧时加一，在取快照的同一独占访问内）。
- `fn AccountRiskState::cash(&self) -> i64` = `equity - unrealized_pnl`。
- `RiskAccountSetPayload { user_id, equity_atoms, used_margin_atoms, order_margin_atoms, cash_atoms: i64, version: u64, status: u8, trading_account_no: u16, _pad: [u8; 5] }`（56 字节；更新尺寸断言）。
- `risk_accounts` 新列 `cash_atoms BIGINT NULL`、`version BIGINT NOT NULL DEFAULT 0`。
- `pg-writer` 的 upsert 加 `WHERE EXCLUDED.version > risk_accounts.version`。
- 恢复（`risk_persist.rs` 的 hydrate）：`available = cash_atoms - used - order`；`cash_atoms` 为 NULL 的旧行沿用原公式。`unrealized_pnl = 0`，`equity = cash`，等首个标记价更新后重算。

- [ ] 单元测试（`libs/domain/src/risk/engine/tests.rs`）`hydrated_available_excludes_unrealized_profit`：建账户权益 1000，开多仓占用保证金 100，标记价上涨使浮盈 50；取快照；按快照恢复出新引擎；断言新引擎 `available_margin == 900`、再次标记价更新后 `equity == 1050`、`available_margin` 仍为 900。
- [ ] 同文件 `hydrated_available_counts_unrealized_loss_once`：浮亏 50 的同样流程，断言恢复并更新标记价后 `equity == 950`、`available_margin == 900`。
- [ ] 运行，确认两个测试失败（现状会得到 950 和 850）。
- [ ] 实现上述接口与恢复逻辑；把恢复函数的纯计算部分抽成 `fn hydrate_values(cash: Option<i64>, equity: i64, used: i64, order: i64) -> (i64 /*equity*/, i64 /*available*/)` 以便单测。
- [ ] 存储层测试（`libs/storage/src/pg/pg_store/tests.rs`）`stale_risk_snapshot_is_ignored`：先写版本 5、权益 100 的帧，再写版本 4、权益 999 的帧；断言 PG 里权益为 100。
- [ ] 运行全部单元测试与 `pg_store_flush` 集成测试：通过。
- [ ] 提交 `fix(risk): persist cash and a version for margin accounts`。

### Task 3: `RiskEngine` 的划转函数

**Files:** Create `libs/domain/src/risk/engine/transfer.rs`；Modify `libs/domain/src/risk/engine/mod.rs`（`mod transfer;`，`initialize_account` 保留但仅测试使用）、`libs/domain/Cargo.toml`（依赖 `lightning-model`）。

**Interfaces — Produces:**

```rust
pub struct AccountView { pub equity: i64, pub available: i64, pub used_margin: i64,
    pub order_margin: i64, pub unrealized_pnl: i64, pub transferable: i64, pub status: RiskStatus }
pub struct TransferOutcome { pub snapshot: RiskAccountSetPayload }   // 在同一独占访问内取得

impl RiskEngine {
    /// 不存在才创建，权益 0。绝不覆盖。
    pub fn ensure_account(&self, user_id: i64);
    pub fn account_view(&self, user_id: i64) -> Option<AccountView>;
    pub fn transfer_in(&self, user_id: i64, amount: i64) -> Result<TransferOutcome, TransferRejectReason>;
    pub fn transfer_out(&self, user_id: i64, amount: i64) -> Result<TransferOutcome, TransferRejectReason>;
}
```

规则：
- 未实现盈亏按该用户的持仓现算（遍历 `positions` 中该用户的项，用当前标记价），不用 `AccountRiskState.unrealized_pnl`。持仓在取账户独占访问**之前**读出并求和（避免在账户守卫内访问其他表导致的锁顺序问题），随后在账户的 `get_mut` 内检查并扣减。
- `transferable = max(0, available_margin + min(0, upnl))`。
- `transfer_out` 拒绝条件依次：`amount <= 0` → `InvalidAmount`；账户不存在 → `UnknownAccount`；`status != Normal` → `AccountRestricted`；有持仓且 `mark_price_ever_updated == false` → `NoMarkPrice`；`amount > transferable` → `InsufficientTransferable`。
- `transfer_in`：`amount <= 0` → `InvalidAmount`；账户不存在则先 `ensure_account`；任何状态都允许。
- 两者成功时：`equity` 与 `available_margin` 同增或同减 `amount`，`version += 1`，返回快照。

- [ ] 写单元测试（新文件 `libs/domain/src/risk/engine/transfer_tests.rs`，在 `mod.rs` 里 `#[cfg(test)] mod transfer_tests;`），每个一个 `#[test]`：
  - `ensure_account_never_overwrites`：`transfer_in(1, 500)` 后再 `ensure_account(1)`，权益仍 500。
  - `transferable_excludes_order_and_position_margin`：转入 1000，预留挂单保证金 200，成交占用持仓保证金 100（剩余挂单 100）→ `transferable == 800`。
  - `transferable_excludes_unrealized_profit`：有浮盈 50 → `transferable` 不变。
  - `transferable_subtracts_unrealized_loss`：有浮亏 50 → 减 50。
  - `transferable_is_zero_when_available_is_negative`。
  - `transfer_out_rejects_more_than_transferable`：返回 `InsufficientTransferable`，状态不变。
  - `transfer_out_rejects_without_mark_price`：有持仓、未更新过标记价 → `NoMarkPrice`。
  - `transfer_out_rejects_restricted_account`：状态设为 `MarginCall` → `AccountRestricted`；同状态下 `transfer_in` 成功。
  - `transfer_out_and_reserve_cannot_both_take_the_last_margin`：两个线程各循环 10,000 次，一个 `transfer_out(全部可转)` 后 `transfer_in` 还回，另一个 `check_and_reserve_margin(全部)` 后 `release`；每轮断言 `available_margin >= 0`。
  - `transfer_bumps_version`。
- [ ] 运行，确认失败；实现；运行，通过。
- [ ] 提交 `feat(risk): add transfer in/out with a transferable limit`。

### Task 4: `transfers` 表、仓库、`TransferApplied` 帧

**Files:** Modify `migrations/034_transfers.sql`、`libs/transport/src/wire/persist_event.rs`、`libs/storage/src/pg/mod.rs`、`libs/storage/src/pg/pg_store/lanes.rs`、`.../write/batch/push.rs`、`.../write/batch/mod.rs`、`.../write/flush.rs`、`libs/storage/src/redis_store.rs`（忽略该帧但推进游标）；Create `libs/storage/src/pg/transfer_repository.rs`。

**Interfaces — Produces:**

```sql
CREATE TABLE transfers (
  id BIGSERIAL PRIMARY KEY, user_id BIGINT NOT NULL REFERENCES users(id),
  trading_account_no SMALLINT NOT NULL DEFAULT 0, asset VARCHAR(20) NOT NULL,
  direction SMALLINT NOT NULL, amount_atoms BIGINT NOT NULL CHECK (amount_atoms > 0),
  status SMALLINT NOT NULL, reject_reason SMALLINT,
  client_transfer_id TEXT NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), finished_at TIMESTAMPTZ,
  UNIQUE (user_id, client_transfer_id));
CREATE INDEX transfers_pending ON transfers (id) WHERE status = 1;
```

```rust
pub struct TransferRow { pub id: i64, pub user_id: i64, pub trading_account_no: i16, pub asset: String,
    pub direction: i16, pub amount_atoms: i64, pub status: i16, pub reject_reason: Option<i16>,
    pub client_transfer_id: String, /* 时间 */ }
pub enum Begin { Created(TransferRow), Existing(TransferRow) }

impl TransferRepository<'_> {
    /// 转入：一个事务内插入 Pending 行并从钱包扣款；钱包不够则插入 Rejected/InsufficientFunding 行、不扣款。
    /// client_transfer_id 已存在则返回 Existing（参数与原行不同时返回错误）。
    pub async fn begin_to_trading(&self, user: i64, amount: i64, client_id: &str) -> Result<Begin>;
    /// 转出：插入 Pending 行（或返回 Existing）。
    pub async fn begin_to_funding(&self, user: i64, amount: i64, client_id: &str) -> Result<Begin>;
    /// Pending → Rejected；direction 为 ToTrading 时同一事务内把钱加回钱包。只有恰好更新一行才动钱。返回是否更新。
    pub async fn reject(&self, id: i64, reason: TransferRejectReason) -> Result<bool>;
    pub async fn get(&self, id: i64) -> Result<Option<TransferRow>>;
    pub async fn list_for_user(&self, user: i64, limit: i64) -> Result<Vec<TransferRow>>;
    pub async fn pending_for_shard(&self, shard: u32, shard_count: u32, older_than_secs: i64) -> Result<Vec<TransferRow>>;
}
```

- `PersistKind::TransferApplied = <下一个未用的编号>`；载荷 `TransferAppliedPayload { transfer_id: i64, user_id: i64, amount_atoms: i64, direction: u8, trading_account_no: u16, _pad, account: RiskAccountSetPayload }`。按 `user_id` 分通道（`lanes.rs`）。
- `pg-writer` 应用该帧：把 `account` 并入本批的 `risk_accounts` 行集合（同用户保留版本最大的）；在同一事务内执行 `UPDATE transfers SET status = 2, finished_at = NOW() WHERE id = $1 AND status = 1`，**仅当更新一行且 direction = ToFunding 时** `UPDATE accounts SET balance_atoms = balance_atoms + amount`；并写一行 `fund_audit`。

- [ ] 集成测试 `test-suite/tests/accounts/transfer_repository.rs`（加 `[[test]]`；自己起的 PG；结尾打印 `TRANSFER-REPO-TEST-RAN`）：
  - 转入扣钱包：钱包 1000，`begin_to_trading(600)` → `Created`、行为 Pending、钱包 400。
  - 钱包不足：`begin_to_trading(500)` → 行为 Rejected/InsufficientFunding、钱包仍 400。
  - 同一 `client_id` 再次调用返回 `Existing`、钱包不再变化；金额不同则报错。
  - `reject` 两次：第一次返回 true 且钱包加回 600，第二次返回 false 且钱包不变。
  - 钱包有冻结（提现在途）时可用 = 余额 − 冻结。
- [ ] 存储层测试（`pg_store/tests.rs`）：`transfer_applied_to_funding_credits_wallet_once`：同一 `transfer_id` 的帧以两个不同序号送入两次 → 钱包只加一次、行为 Done。`transfer_applied_to_trading_marks_done_without_touching_wallet`。`transfer_applied_for_rejected_row_does_nothing`。
- [ ] 运行确认失败；实现；运行通过。
- [ ] 提交两次：`feat(storage): add the transfers table and repository`、`feat(pg-writer): apply transfer frames exactly once`。

### Task 5: OMS 里的划转服务与对客接口（单柜台形态可用）

**Files:** Create `services/oms/src/transfer/{mod.rs,service.rs,dedup.rs}`、`services/oms/src/entry/rest/user/transfers.rs`；Modify `services/oms/src/lib.rs`、`services/oms/src/entry/rest/router.rs`、`services/oms/src/entry/rest/state.rs`（`AppState` 加 `transfers: Arc<TransferService>`）、`services/oms/src/entry/rest/user/auth.rs`（API 密钥鉴权）、`services/oms/src/runtime/persistence/persist.rs`（阻塞放入）。

**Interfaces — Produces:**

```rust
pub enum Outcome { Applied, Rejected(TransferRejectReason) }
pub struct Dedup { /* DashMap<i64 /*transfer_id*/, Outcome> */ }
impl Dedup { pub fn get(&self, id: i64) -> Option<Outcome>; pub fn record(&self, id: i64, o: Outcome); }

/// 在内存里应用一笔划转并发出事件。由委托线程（拆分形态）或处理函数（单柜台）调用。
/// 先查 Dedup；未记录才调用 RiskEngine，并把结果记入 Dedup；成功时阻塞放入 TransferApplied 帧。
pub fn apply_in_memory(state: &AppState, row_id: i64, user: i64, direction: TransferDirection, amount: i64) -> Outcome;

pub struct TransferReply { pub transfer_id: i64, pub status: &'static str /* "pending"|"done"|"rejected" */,
    pub reject_reason: Option<&'static str> }
impl TransferService {
    /// 完整流程：begin_* → 执行（直接调用或投递到管理队列）→ 被拒时 repository.reject。
    pub async fn submit(&self, state: &AppState, user: i64, direction: TransferDirection,
        amount: i64, client_id: &str) -> Result<TransferReply, (StatusCode, String)>;
}
```

- `PersistSink` 增加 `fn push_blocking(&self, frame: &PersistFrame)`：队列满时自旋等待，不丢帧。只用于 `TransferApplied`。
- 接口：`POST /api/transfers` `{direction: "to_trading"|"to_funding", amount_atoms, client_transfer_id}`；`GET /api/transfers?limit=`；`GET /api/trading-account` 返回 `AccountView` 各字段（atoms）。
- 鉴权函数 `auth_user_or_api_key(headers, db) -> Result<i64, Response>`：有 `Authorization: Bearer` 走令牌；否则读 `X-API-KEY`，可选 `X-API-TIMESTAMP` 与 `X-API-SIGNATURE`，调用 `user_service::verify_api_key_signed` / `verify_api_key`（与 WebSocket 的规则一致）。
- 回复语义：转入成功且 OMS 已应用 → `status: "done"` 以 PG 行为准，若 `pg-writer` 尚未写到则为 `"pending"`；转出 OMS 已应用 → `"pending"`（钱包到账后才是 done）；被拒 → `"rejected"` 加原因。HTTP 一律 200，除非鉴权或参数错误。
- 单柜台形态：`submit` 里直接调用 `apply_in_memory`。

- [ ] 单元测试（`services/oms/src/transfer/dedup.rs`）：`second_delivery_returns_first_outcome`（先记 Rejected，再查仍是 Rejected）。
- [ ] 单元测试（`service.rs`，用内存里的 `RiskEngine` 和假的 `PersistSink`）：`apply_twice_changes_memory_once`；`rejected_then_redelivered_stays_rejected_even_if_now_affordable`（Review Focus 1）。
- [ ] 运行确认失败；实现；通过。
- [ ] 提交 `feat(oms): add funding/trading transfers and the trading account view`。

### Task 6: 断开耦合之前，先让测试和工具改用划转

**Files:** Modify `test-suite/tests/common/mod.rs`（新增辅助）、`test-suite/tests/chaos/chaos_liquidation.rs`、`chaos_position_persist.rs`、`chaos_trigger_fire.rs`、`test-suite/tests/oms/admin_ops_console.rs`、`tools/clients/src/bin/trade_bot.rs`、`tools/clients/src/bin/pressure_client/users.rs`、`tools/clients/src/bin/market_maker/main.rs`、`scripts/m1_margin_lifecycle.py`、`scripts/run_gateway_oms_smoke.py`、`scripts/run_gateway_oms_baseline.py`、`scripts/check_ws_login_after_account_register.py`。

**Interfaces — Produces:** `pub async fn transfer_to_trading(http: &reqwest::Client, base: &str, token: &str, amount_atoms: i64)`（生成唯一 `client_transfer_id`，轮询 `GET /api/trading-account` 直到 `equity` 达到金额，超时 10 秒 panic）。

- [ ] 加辅助函数；四个测试文件在注册登录后各调一次，金额 `1_000_000_000_000`。
- [ ] 工具：做市商用 API 密钥头调 `POST /api/transfers`（启动时一次，`client_transfer_id` 取 `mm-<启动时间戳>`，金额由环境变量 `MM_TRANSFER_ATOMS` 给出，默认 `1_000_000_000_000`）；交易机器人和压测客户端在登录后同样处理。
- [ ] 此时旧的「用钱包余额初始化」还在，转入会让交易账户变成 20,000。这是过渡状态；在 88 上跑四个测试文件确认仍通过。
- [ ] 提交 `test: fund trading accounts through the transfer API`、`chore(clients): transfer to the trading account at startup`。

### Task 7: 断开耦合

**Files:** Modify `services/oms/src/entry/rest/state.rs`（`warm_account_cache_for`、`load_account_if_absent`）、`services/oms/src/runtime/orders/trigger_inject.rs`、`services/oms/src/runtime/mod.rs`（启动时的 seed）、`services/oms/src/entry/rest/user/funds.rs`、`libs/domain/src/risk/engine/mod.rs`（删 `credit_deposit`）、`libs/domain/src/user/user_service.rs`（注册只送 USDT）；以及设计文档修订节第 10 条列出的全部冻结与释放点。

分四个提交，每个之后跑单元测试：

- [ ] **7a** 交易账户零初始化：六个调用点改为 `ensure_account`；没有钱包行的用户也创建；删除入金里的 `credit_deposit` 及其 `RiskAccountSet` 帧。更新 `load_account_if_absent` 现有的单元测试。提交 `fix(oms): start trading accounts at zero instead of copying the wallet`。
- [ ] **7b** 删除钱包镜像冻结：四个冻结点、全部释放点、三份 `try_freeze_cache` / `release_cache_frozen` 辅助函数、`release_and_publish_frozen`、`db_release_reservation` 与 `db_batch_cancel_confirmed` 里对钱包的部分、临时订单的 `AccountSet`。拒单原因里去掉 `"Insufficient balance"`（保证金不足时的文案沿用风控的）。提交 `refactor(oms): reserve order margin in the trading account only`。
- [ ] **7c** 删除现货路径：`TradeWallet` 枚举及其三个使用点、`apply_oms_wallet_fill`、`VwapCache`、`/api/positions` 里由钱包推算的行；注册不再送 BTC；`handle_test_funds` 与 `handle_robot_funds` 只发 USDT 到钱包。提交 `refactor(oms): remove spot-style wallet settlement`。
- [ ] **7d** 钱包只做增减：入金、提现申请、提现确认与失败不再发布 `AccountSet`、不再改或清除 OMS 内存缓存；`handle_accounts` 改为每次读 PG；删除 `AccountCache` 及其启动加载（若仍有引用则逐个移除）；`legacy/exchange-server` 按需最小改动使其编译通过。提交 `refactor(oms): make the funding account PostgreSQL-only`。
- [ ] 对账：`libs/storage/src/pg/reconcile.rs` 的检查 1 改为「钱包冻结额 = 该用户在途提现合计」；PG 与 Redis 的余额比对去掉 USDT 钱包（Redis 不再有该数据）。更新 `account_reconcile`、`cross_store_reconcile`、`settle_conservation` 三个测试的期望。提交 `fix(reconcile): redefine wallet checks for the funding account`。
- [ ] 余额推送：划转完成和交易账户变动时向该用户推送一条交易账户更新（WebSocket，沿用 `encode_balance_update` 的通道，新增 `encode_trading_account_update`）。提交 `feat(oms): push trading account updates`。

### Task 8: OMS 管理端口、管理队列、滞留清扫（拆分形态）

**Files:** Create `services/oms/src/mgmt/{mod.rs,server.rs,queue.rs}`、`services/oms/src/transfer/sweep.rs`；Modify `services/oms/src/gateway_link.rs`（`run_worker`）、`services/oms/src/runtime/mod.rs`（启动管理线程）。

**Interfaces — Produces:**

```rust
#[derive(Clone, Copy)]
pub struct MgmtCommand { pub transfer_id: i64, pub user_id: i64, pub amount: i64, pub direction: u8 }
#[derive(Clone, Copy)]
pub struct MgmtResult { pub transfer_id: i64, pub outcome: u8 /* 0 = applied, 否则 TransferRejectReason 的代码 */ }
pub struct MgmtQueues { pub commands: Box<[Arc<ArrayQueue<MgmtCommand>>]> /* 每个委托线程一条，容量 1024 */,
                        pub results: Arc<ArrayQueue<MgmtResult>> /* 容量 4096 */ }
```

- `run_worker`：每轮先 `commands.pop()` 订单；随后（无论是否取到订单）至多取一条 `MgmtCommand`，持 `UserLock.state` 调 `apply_in_memory`，把结果 `push` 进 `results`（满则自旋）。位置在现有的「队列空则 `continue`」之前。
- 管理线程：线程名 `oms-mgmt`，`current_thread` 运行时，自带一个大小为 2 的 PG 连接池。一个任务每 1 毫秒清空 `results`，按 `transfer_id` 唤醒等待者（`HashMap<i64, oneshot::Sender>`，都在管理线程内，不跨线程）。
- 路由：`GET /mgmt/v1/health` → `{"status":"ok","service":"oms","shard":N}`；`POST /mgmt/v1/transfers` `{user_id, direction, amount_atoms, client_transfer_id}`；`GET /mgmt/v1/transfers?user_id=&limit=`；`GET /mgmt/v1/trading-account?user_id=`。鉴权 `Authorization: Bearer <OMS_MGMT_TOKEN>`（至少 32 字符，否则拒绝启动监听）。用户不属于本分片返回 421。
- 环境变量 `MGMT_ADDR`（未设置不监听）、`OMS_MGMT_TOKEN`。
- 等待结果超时 2 秒：回复 `status: "pending"`。
- 清扫：启动时和每 30 秒，取本分片 `Pending` 超过 5 秒的行重新投递；转入被拒的由 `reject` 退款。
- 单柜台形态（`desk-server`）不启动管理队列，仍走 Task 5 的直接调用；清扫同样运行（直接调用 `apply_in_memory`）。

- [ ] 单元测试（`mgmt/queue.rs`）：`one_management_command_per_loop`（放入 3 条管理指令和 3 个订单，驱动循环 3 轮，断言每轮各处理一个）。把循环体里「取并执行一条管理指令」抽成函数 `fn drain_one_mgmt(...) -> bool` 以便测试。
- [ ] 集成测试（88，`test-suite/tests/oms/oms_mgmt_transfer.rs`，加 `[[test]]`，结尾打印 `OMS-MGMT-TRANSFER-TEST-RAN`）：起撮合、`pg-writer`、一个 `oms` 分片；直接调管理端口：转入 → 交易账户到账；无令牌 401；错误分片的用户 421；同一 `client_transfer_id` 两次只生效一次；在 `pg-writer` 被 SIGSTOP 时转出，随后 SIGKILL 并重启 `oms`，再 SIGCONT，等待清扫，断言钱包只加了一次（Review Focus 2）。
- [ ] 实现；本机编译与单测；88 上跑集成测试。
- [ ] 提交 `feat(oms): add the management port and per-worker management queue`、`feat(oms): sweep transfers left pending`。

### Task 9: 私有网关转发

**Files:** Create `services/pri-gateway/src/mgmt_client.rs`；Modify `services/pri-gateway/src/rest.rs`、`services/pri-gateway/src/lib.rs`、`services/pri-gateway/Cargo.toml`（`reqwest`）。

- 环境变量 `GATEWAY_OMS_MGMT_TARGETS`（逗号分隔，第 i 个是分片 i，数量必须等于分片数，否则拒绝启动）、`OMS_MGMT_TOKEN`。
- `/api/transfers`（GET、POST）与 `/api/trading-account`：网关校验客户令牌或 API 密钥（复用 `websocket.rs` 里已有的密钥校验），算出分片，用 HTTP 调该分片的管理端口，把响应原样返回。不经过 Aeron。HTTP 客户端用 `.no_proxy()`，超时 5 秒；管理端口不可达返回 502。
- `/api/accounts` 仍按现有方式转发（Task 7d 之后它在 OMS 侧读 PG）。

- [ ] 单元测试（`mgmt_client.rs`，对一个测试进程内的 axum 假管理端口）：`routes_to_the_owning_shard`；`passes_user_id_from_the_token_not_from_the_body`（请求体里伪造别人的 `user_id` 无效）；`unreachable_target_is_502`。
- [ ] 实现；提交 `feat(gateway): forward transfers to the OMS management port over HTTP`。
- [ ] 更新 `scripts/run_gateway_oms_smoke.py`：注册后经网关划转再下单；在 88 上跑通。

### Task 10: 验收

- [ ] 把分支 `tmp/deposit-lag` 上的测试改写为 `test-suite/tests/accounts/loss_is_not_withdrawable.rs`（加 `[[test]]`，结尾打印 `LOSS-WITHDRAW-TEST-RAN`）：注册（钱包 10,000）→ 未划转时下单被拒 → 转入 10,000 → 50,000 买入 0.01、40,000 卖出 → `GET /api/trading-account` 的 `transferable` 等于 `equity` 且小于 10,000 → 转出 `transferable + 1` 被拒 → 转出 `transferable` → 轮询钱包余额等于该数 → 提现「该数 − 手续费 + 1」被拒、「该数 − 手续费」被接受。
- [ ] 同文件第二个测试 `unrealized_profit_is_not_transferable_after_restart`（Review Focus 3、4）：开多仓，标记价上涨产生浮盈；SIGKILL 并重启柜台；重启后、行情到达前转出被拒且原因为 `no_mark_price`；行情到达后 `transferable` 不含浮盈。
- [ ] 守恒测试更新：全体用户的钱包余额 + 交易账户现金 + 保险基金 + `Pending` 转入金额 = 注资总额。
- [ ] 88 上清空数据库后跑完整集成测试（`cargo test --no-fail-fast --tests`），与上次结果（608 通过、2 个已知失败）逐项比较；新增失败逐个查明。
- [ ] 请独立评审者审查整条分支的改动。
- [ ] 更新 `README.md` 的账户说明与环境变量表；项目记忆里补充已实现的事实。

## 部署注意

- 先升级 `pg-writer` 和 `redis-writer`，再升级 OMS 与网关。
- 升级前清空数据库（不做余额迁移）。
