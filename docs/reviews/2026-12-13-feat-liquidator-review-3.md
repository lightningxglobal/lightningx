# feat/liquidator 第三次评审（ca6625e，对比上次 87a9004）

方式：读 `git archive feat/liquidator` 解出的副本（/private/tmp/claude-501/s/064410489096/scratchpad/liq3-src），实际编译并跑了不需要 PG/Aeron/docker 的单元测试。工作树里 codex 未提交的改动没有碰、没有评审。行号指 ca6625e 的内容。

## 结论

**修完指定项后可以合并。** 直接合并现状不行。

最大风险有三个：

1. **OMS 的标记价没有真正脱离 DashMap。** 辅助线程换成了「原子槽 + tokio 投影任务」，但投影任务（`mgmt/marks.rs:240-256`）仍调用 `apply_feed_projection → set_mark_price_at → apply_mark`。它对每个持有者做 `positions.get_mut`、`accounts.get_mut`，分配 `Vec<i64>`，写 `mark_prices`、`mark_updated_symbols`。工作线程下单和转出走的也是这些 DashMap。修改说明第三节「OMS 辅助线程不再直接调 `set_mark_price_at`，读标记价改读快照」只做了一半。按硬规则，这是需要用户裁定或改掉的阻塞项。88 上的对比只用了极少持有者，没有量到 O(持有者) 的代价。
2. **M3、M4 完全没动。** 提交说明和 `docs/reviews/2026-12-13-liquidator-fix-verification.md` 自己也写「仍阻塞生产自动 ADL」。代码里 `LIQUIDATOR_PREPARE_ADL` 等仍只是环境变量开关，没有护栏。合并只能是「ADL 保持关闭」，并要在代码里加护栏或在文档写明。
3. **risk-feed 仍是读文件的测试夹具**，没有加权价格，也没有来源异常处理。合并后生产环境没有标记价来源。

M1、M2、M5、I3 实质修好，质量比上次高很多。

---

## 一、逐项验收

| 项 | 状态 | 证据 |
|---|---|---|
| M1 保护规则 | **已修好**（三处缺口见下） | 校验是 `libs/domain/src/risk/mark_policy.rs` 里的 `MarkGuard::observe`，状态机显式传入 `Instant`，不读引擎。OMS 在 gRPC 回调里调用（`services/oms/src/mgmt/marks.rs:328` 经 `FeedState::on_quote`），liquidator 在 `services/liquidator/src/mark_feed.rs:71`。被拒价格不写槽。proto（`services/risk-feed/proto/mark_feed.proto`）有 `source`、`source_sequence`、`as_of_unix_ms`、`instance_epoch`。重置路由 `DELETE /mgmt/v1/mark-prices/:symbol/reference` 已恢复（`mgmt/server.rs:272`，加 token）。liquidator 另有可选管理端口（`LIQUIDATOR_MGMT_ADDR`，`mark_feed.rs:203-258`）。 |
| M2 断线语义 | **已修好** | 过期阈值读 `MARK_STALE_MS`，默认 30 s，不再钳到 500 ms（`mark_policy.rs:30`）。强平读最后价：`last_posted_mark_ticks`（`liquidation.rs:369`）、liquidator `main.rs:168`。过期只管转出和准入（`usable_mark_state`、`update_external_admission`）。liquidator 的 500 ms 标记价租约和 `outbound.clear()` 已删除。租约改成 `LIQUIDATOR_OWNER_SWEEP_TTL_MS`，只用于账户扫描的新鲜度，不再管价格。新鲜度从价格的 `as_of` 换算（`risk_feed::observed_at`、`MarkClock`），上游挂了而 risk-feed 进程还在时旧价不会被刷新。 |
| M3 ADL 接生产调用方 | **没动** | `settle_prepared_adl`、`commit_ready_adl`、`apply_adl_leg`、`pending_adl_legs` 除 `libs/storage` 内部和测试外仍无调用方。`libs/storage` 只改了一行测试期望值（`adl_live.rs`）。 |
| M4 资金费与 ADL 顺序、abort 卡死、回执安装失败 | **没动** | `services/oms/src/gateway_link.rs`、`risk/adl_reservation.rs` 没有改动。`gateway_link.rs:554` 的无限重试原样。 |
| M5 / I4 全仓 ADL 账户级破产价 | **已修好（代码），测试不完整** | `calc.rs` 新增 `cross_bankruptcy_ticks`、`checked_notional_atoms`。`liquidator/src/adl.rs:172` 的 `adl_settlement_price_ticks`：全仓用「现金 − 逐仓抵押 ± 其他全仓腿盈亏」求目标腿的保本价，逐仓仍用 `bankruptcy_ticks`。OMS 复核同一个函数（`liquidator_link.rs:541`）。多头向上取整、空头向下取整，顺带修了 S4 的全仓部分。新测试：`cross_bankruptcy_tick_inverts_the_integer_notional`、`cross_price_uses_other_legs_without_spending_isolated_collateral`、`unplanned_isolated_adl_keeps_the_position_bankruptcy_price`。**没有新增资金守恒断言**（Σ(现金+MTM)+保险基金），仍只有旧测试 `adl_clears_bankrupt_position_and_conserves`。账本测试只改了期望数字。 |
| I1 快照整轮作废 | **没动** | `liquidator_link.rs` 的 `try_lock`、`complete=false` 逻辑未变。500 ms 现在可配置，但没有告警，没有「跳过名单」。 |
| I2 对手方有挂单活锁 | **没动** | |
| I3 孤立 pending 案子 | **已修好** | `cases.rs:61-93` 每 1 s 执行 `expire_unprepared`：`pending`、两侧都没有 `prepared_until`、创建超过 30 s、代次不新于本进程时置 `aborted`。一侧已准备的由 OMS 的 `expire_adl` 负责。记录线程遇到不可重试错误调用 `recorder_failed` → `process::exit(1)`。测试 `idle_recorder_expires_orphans_and_allows_a_new_ioc` 是 `#[ignore]`，需要 PG，我没跑。缺口：一侧已准备但该侧 OMS 宕机时，要等那个 OMS 回来才过期。 |
| I5 全量扫描 | **部分** | `refresh_adl_marks` 现在只在 ADL 资格变化时执行（`main.rs:117`，`adl_changed`）。但每个 Sweep 的 `complete_with_feed` 仍对全部 pending 账户重写 `mark_ticks`（`roster.rs:160-169`）。`liquidation_orders_drained` 全扫挂单、`delta` 同币对多次更新逐个重算、`update_external_admission` 每 10 ms 全扫 `positions`：都没动。 |
| I6 | 按设计 | 文档已写（`docs/ops/matcher-queues-and-overload.md`）。`overloaded_forced_ioc_keeps_its_place_across_handoff` 是 `#[ignore]`，需要独立 Aeron driver，我没跑。 |
| I7 传输格式 | **没动** | `libs/transport` 本次七个提交没改，分支仍带着 9a56d4d 等提交，没有拆成单独 PR。 |
| I8 快照覆盖、`trading_account_no` | **没动** | |
| 配置缺失（I-d） | **部分** | `RISK_FEED_GRPC_URL` 缺失时，OMS 在 `marks.rs:222` 只有 `tracing::warn!`，仍继续启动。只有配了外部强平传输才强制要求（`runtime/mod.rs:5512`）。 |
| risk-feed 不是生产服务 | **没动** | 仍是读文件夹具。每个 RPC 读盘、解析（`lib.rs:44-59`）。夹具服务端和生产客户端 `poll_prices` 仍在同一 crate。epoch 现在有（文件内容回退时 +1），属夹具级别。 |
| 次要：protoc | **没动** | `build.rs` 仍依赖系统 `protoc`。本机有，所以编过。 |
| 次要：保险基金流水、命令重发、`LiquidationSequences` 只增不减 | **没动** | |
| 次要：日志 | **部分** | `cases.rs` 换成 `tracing`。liquidator 主线程仍大量 `eprintln!`（`main.rs:147,157,191,201`）。 |
| 次要：文档 | **部分** | 验证文档有部署顺序和回退顺序（先回退消费者，再回退 risk-feed）。README 说明了保护规则和环境变量。移除 POST 和 Aeron 标记流（stream 90_002）后哪些进程必须一起升级，没有逐进程写清；不可回退点没写。 |
| 原子快照（第三节） | **部分** | 槽的结构和读写顺序正确（见热路径检查）。liquidator 侧已替换 `crossbeam_channel`。OMS 侧没有做到「不再争 DashMap」。有并发读写测试。基准在 88 上做了，但对比的是 `21aedbd` 与 `0ce7264`，不是 main 与分支。 |

### M1 的三个缺口

- **liquidator 首帧没有锚价。** `SymbolGuard` 的锚价只来自自己上一次接受的价（`mark_feed.rs:74`）。liquidator 重启后的第一帧（例如 BTC=1）无条件接受并触发 `liquidate_on_mark`。OMS 复核用自己受保护的价，会拒绝这些命令，所以不会真强平。但 liquidator 会产生 ADL 记录和命令噪音。建议用快照里仓位的入场价当首帧锚。
- **OMS 与 liquidator 各有一份争议状态机副本**（`FeedState` 和 `SymbolGuard`，约 60 行重复）。两边接受价格的时刻可能不同，只有 OMS 复核兜底。建议把「争议加最新 as_of」也收进 `libs/domain`。
- **首价没有锚时不设防，之后可能卡死。** 无持有者、无成交时，OMS 重启后的首价没有锚（`mark_anchor_ticks` 为 None），任何价格都被接受。若这是 BTC=1，之后真实价格超过 50% 上限，三帖确认也过不了，只能手动重置。这是旧 POST 路径的设计，我没有核对 main 上是否相同：**未验证**。

### 构造场景核对

结论来自读 `observe` 和 `on_quote`，由已跑通的单测支撑。

| 场景 | 结果 |
|---|---|
| 一帧 BTC=1（已有价） | `OutOfBand`，发布 `Dispute`：槽标为不合格，价格保留。强平沿用旧价，转出被拒。**不触发强平。** |
| 重放旧 seq | `StaleSequence`，返回 `None`，不改变状态。`reconnect` 快照重发同一价同一 as_of 例外，只重发原价和原时间。 |
| seq 大于 2^53，或比上次大 1e12 | `BadSequence`，忽略。 |
| 3 帖里一帖不同 | `confirm_move` 里 `within(.., first_ticks, max_jump_bps)` 不满足，计数重置为 1。测试 `split_runs_restart_after_disagreement_or_expiry`。 |
| 3 帖一致但不足 10 s | 不确认。测试 `run_needs_three_agreeing_updates_and_minimum_elapsed_time`。 |
| 超过 50% | 只有手动重置。测试 `confirmation_cap_requires_manual_release`。 |
| 争议期间收到合规价 | 在上一接受价的带内则 `Accepted`，清争议。投影侧只有槽合格时才 `clear_mark_dispute`（`liquidation.rs:397-402`）。不再有「同一回调里立即解除」。 |
| 争议期间收到带当前 epoch 的快照 | 同一 as_of 的快照被丢弃（`marks.rs:180-185`）。快照不计入三帖确认。 |
| as_of 为 0 或晚于本机时钟 | `observed_at` 返回 None，按 `BadPrice` 进入争议。 |

### 测试迁移

旧 POST 测试已转成：

- `mark_policy/tests.rs` 六个纯函数测试：锚价与跳变、source/seq 校验、三帖确认、拆分后重启、重放与不可用、上限、按源序号。
- `marks.rs` 一个 `FeedState` 测试。
- `mark_feed.rs` 两个测试：不可信价格不能替换、重置路由要 token。
- `server.rs` 一个路由测试。
- `grpc_marks.rs` 一个测试。

**缺口：** 断线、重连、过期的闭包行为（`start_mark_feed` 里的回调内联，无法单测）只由 `test-suite/tests/oms/oms_mark_prices.rs::grpc_marks_gate_transfers_out` 覆盖，该测试需要 PG 和二进制，我没跑。「乱序」只在 `FeedState` 里靠 `as_of` 回退间接覆盖。

---

## 二、热路径检查

规则：工作线程、撮合线程、liquidator 触发循环里，不得有 tokio 同步原语、锁（含 DashMap 争用）、堆分配、无界队列、同步 IO。

### 标记价每一跳

| 跳 | 线程 | 原语 | 分配或加锁 |
|---|---|---|---|
| gRPC 解码、`MarkGuard` | `oms-mark-feed`（OMS）、`liquidator-mark-feed`（liquidator），`current_thread` tokio 运行时 | tonic、prost | 分配 `String`、`Vec`、`HashMap<String>`。在辅助线程上，合规。 |
| 写槽 | 同上 | `MarkSnapshots::publish`：价格 `Relaxed` 写，再 `meta.store(Release)`，再 `pending.fetch_or`、`changed.store(Release)` | 无分配、无锁。单写者。 |
| **(a) → OMS 工作线程** | `oms-mark-feed` 之外还有 `tokio::spawn` 的投影任务（`marks.rs:240`），1 ms 轮询 `drain_changes` | 原子；然后 `apply_feed_projection` | **有锁、有分配。** `set_mark_price_at → apply_mark` 对每个持有者 `positions.get_mut`、`accounts.get_mut`，分配 `Vec<i64>`，写 `mark_prices`、`mark_updated_symbols`（DashMap 分片写锁），与工作线程的下单、成交路径争用。 |
| (a) 工作线程读 | OMS 工作线程（转出、准入、资金费）经管理队列 | `usable_mark_state` 读 `mark_disputes`、`mark_updated_symbols`（DashMap 读锁）加槽 | 无分配，有 DashMap 读锁，与投影写争用。 |
| **(b) OMS 风险 10 ms tick** | tokio 任务（`runtime/mod.rs` 的 10 ms tick）；准入部分移到投影任务（`admission_in_projection`） | `liquidation_mark_ticks`：DashMap 读加槽；`update_external_admission` | `update_external_admission`（`liquidation.rs:71-`）每 10 ms 迭代全部 `positions`（DashMap 读锁，持有时写者被挡）、构造 `HashSet` 和 `Vec`、排序、再逐用户 `get_mut`。O(持仓数)。 |
| **(c) liquidator 触发循环** | 主线程 | `marks.drain_changes`、`marks.read(id)`：原子，无锁无分配。写进预分配的 `visible_marks`（`RefCell<Vec>`） | 取价合规。其后：`roster.feed_frame`、`liquidate_on_mark → evaluate_mark`（`owner.marks.insert`、`cross.affected()` 返回 `Vec`、`.collect()`）、`retry_ioc: BTreeSet`、`terminal_iocs: BTreeMap`、`PendingCommands { VecDeque, HashSet }`（无界）、`outbound: Vec`、`eprintln!`。**主线程上仍有分配和释放**，修改说明要求的「主线程不再接触 `String`、`Vec`、`BTreeMap`」没有做到。 |

### 逐项核对

- **`mark_notices`、`crossbeam_channel`：** 全仓库 grep 没有 `mark_notices`、`subscribe_mark`。`crossbeam-channel` 已从 liquidator 的依赖里删掉。OMS 里仍有的 `crossbeam_channel::unbounded`（`runtime/mod.rs:1372,1455,1735`、`return_path.rs`、`market_recv.rs`）是原有代码，与标记价无关，我没有评审。
- **DashMap：** 仍在 OMS 标记价路径上（见 (a)(b)）。liquidator 触发循环里没有 DashMap。
- **读写顺序：** `publish` 先 `price_ticks.store(Relaxed)`，再 `meta.store(Release)`。`read` 先 `meta.load(Acquire)`，再 `price_ticks.load(Relaxed)`。顺序正确：读到某个 meta 时，价格至少和它一样新，可能更新。`MarkSnapshot` 的注释已写明。争议只改 meta 标志位，价格不动。`drain_changes` 的 `changed` 与 `pending` 顺序我推过一遍：发布方在 `fetch_or` 之后才 `store(true)`，不会漏位，最坏多一次空 drain。测试 `concurrent_reader_sees_an_accepted_price_no_older_than_acquired_metadata`、`a_publication_during_drain_remains_visible` 通过。
- **「每合约两个原子变量」：** 实现是 `Slot { price_ticks, meta }` 加按 64 位分组的 `DirtyWord`、全局 `changed`、`online`。比用户定的方案多了变更位图，`drain_changes` 只有一个消费者的约束写在注释里，未强制。
- **epoch：** 只占 8 位（`epoch & 255`），只做诊断，读者不据此判断。合格性由辅助线程上的 `MarkGuard` 决定，这符合设计。
- **币对序号表：** 启动时固定。OMS 按 `SYMBOLS` 与目录求交集，目录缺少某个已配置币对则启动失败（`marks.rs:72`）。liquidator 用整个目录。未知币对：`publish` 对 id 为 0、越界、不在 `known` 位图里的情况直接 `return`；回调里 `instruments.get_mut` / `catalog.id` 查不到也静默 `continue`。**没有日志，没有计数。** 新上市币对需要重启。
- **I5：** 价格变动后每个 Sweep 的全量重建已去掉，改为按需（`adl_dirty`、`expired`）。`complete_with_feed` 的 O(N) 重写还在。
- **liquidator 主线程上的 `String`：** 标记价路径上没有。`SymbolRules::try_for_symbol(&mark.symbol)` 的 `String` 只在辅助线程上。

### 其他

- 撮合侧：`poll_active` 里新增的 `is_liquidation_ioc()` 只在 `overloaded` 时才执行，是字节判断，无分配。`deferred_liquidation: Option<Command>` 是单个槽，没有新增队列。合规。
- 88 基准：OPEN P99 322.55 → 335.57 µs（+4.0%，约 13 µs），ACK P99 约 +3%。对比对象是 `21aedbd` 与 `0ce7264`，持有者极少。对「持有者很多时的投影代价」没有数据。

---

## 三、新问题

### 阻塞

**N-B1. OMS 标记价投影仍写工作线程用的 DashMap。**
- 位置：`services/oms/src/mgmt/marks.rs:240-256`、`libs/domain/src/risk/engine/liquidation.rs:384-403`（`apply_feed_projection`）、`:480-530`（`apply_mark`）。
- 触发：任何一次价格变动，每个持有者一次 `positions.get_mut` 和一次 `accounts.get_mut`，同时下单线程的 `can_place_order` 和成交在同一批分片上读写。热门币对有数万持有者时，p99 会按持有者数增长。
- 另外 `update_external_admission` 每 10 ms 全表迭代 `positions`。
- 建议：
  - 按修改说明，让账户估值在读取时用槽里的价算（未实现盈亏不再靠写入），投影任务只写槽。
  - 或者由用户明确批准「投影任务」作为例外，并要求在 88 上用持有者数 1 万、10 万、100 万三档量下单 p99 后再决定。

**N-B2. ADL 没有护栏，但 M3、M4 没做。**
- 位置：`services/oms/src/runtime/liquidator_link.rs:631-638`（环境变量开关）。
- 触发：运维设置 `LIQUIDATOR_PREPARE_ADL=1`，案子被准备、预留、冻结账户，2 秒后作废（上次 B1 原样）。
- 建议：没做 M3、M4 就不能合并「可开启」的 ADL。启动时若这三个开关打开而没有提交方，直接拒绝启动（或打 `error!` 并强制关闭），并在文档里写明。

### 重要

**N-I1. risk-feed 夹具仍是唯一标记价来源。** `services/risk-feed/src/lib.rs:44-59`。合并后生产没有标记价，转出被拒，强平没有价格。要么在合并说明里写清「仅测试夹具」，要么先做生产版（加权、来源过期或离群处理、去掉每请求读盘）。夹具服务端应拆出 crate，避免链接进 OMS 和 liquidator。

**N-I2. 全仓 ADL 结算价依赖其他腿的标记价，可能反复 Abort。** `liquidator_link.rs:541-543`。价格是现场按账户快照算的，两边 OMS 复核时若任一其他腿的价格在提议与复核之间变了一个 tick，`settlement_price_ticks != price` 就 `Abort`。多币对全仓账户在行情活跃时可能一直对不上。**未验证**，需要双 OMS 加移动标记价的测试。建议复核允许在窗口内按「结算价不优于约定价」放行，或由一方定价后冻结。

**N-I3. liquidator 主线程仍有分配、无界容器、`eprintln!`。** `services/liquidator/src/main.rs:75-92,120,147,157,191`；`roster.rs` 的 `affected()` 与 `collect()`；`PendingCommands.order: VecDeque`、`pending: HashSet`。用户的硬规则明确禁止。建议至少把标记价事件触发路径（`liquidate_on_mark`）改成预分配、有上限的结构，并在满时报警而不是增长。

**N-I4. `RISK_FEED_GRPC_URL` 缺失仍只警告。** `marks.rs:222`。OMS 拆分模式下没有标记价，启动无任何错误。

### 次要

- **N-S1. 每次价格更新都先 `dispute_mark` 再清除。** `liquidation.rs:391`：`current` 为假时先调 `dispute_mark`，再 `set_mark_price_at`，成功后才清。在 O(持有者) 的应用期间，工作线程会看到该币对「争议」，转出被拒、`usable_mark_state` 返回 None。这是有意的（避免读到部分更新），窗口随持有者数增长。
- **N-S2. 静默丢弃。**
  - `as_of` 回退（风险源时钟被调回、换机器时钟偏慢）时，所有行情被 `marks.rs:180-185`、`publish` 里的 `observed_ms < as_of` 悄悄丢弃，没有日志也没有指标，价格慢慢过期，强平一直用旧价。
  - 未知币对同样静默丢弃（见上）。
- **N-S3. 基准口径。** 验证文档对比的是同一分支内两个提交，不是 main 对分支。按项目的性能对比方法需要 main 对分支，同脚本、绑核、交错，并给出 +4% 的原因。
- **N-S4. 重置路由用路径参数**（`/mgmt/v1/mark-prices/:symbol/reference`）。这是原 POST 时代的路由，用户在修改说明里写明沿用，所以我不当缺陷报，仅提示与「固定路径加查询参数」的约定不一致。
- **N-S5. 文档：** 移除 POST 和 Aeron 标记流后，哪些进程必须一起升级、不可回退点没有逐项写。

---

## 四、合并判断

### (1) 语义冲突

没有发现。

- 分支改 `wal.rs` 的两处：`OrderBody::is_liquidation_ioc`（约 465 行）、`ring_full` 注释（约 883 行）。
- main 改 `wal.rs` 的一处：`drive_pipeline_limited`（约 1043 行），先 `written.send(batch)` 再放闸门。
- 区域不相交，逻辑无交互。分支只加了一个字节判断，没改 WAL 管线。
- `pair_input.rs`、`pair_control.rs`、`pair_thread.rs`、`symbol_thread.rs`：main 没改。
- `libs/redpandalink/src/publisher.rs` 的 `linger.ms=0`：分支没改。
- `docs/ops/matcher-queues-and-overload.md`：main 没改。main 新增的 `docs/ops/matcher-redpanda-replication.md` 里有两处「定序线程拒单 `system_busy`」的说法（第 64、118 行）。它们描述的是 WAL 积压到上限时的行为，现在对「强平 IOC」例外了，合并后应补一句交叉引用。
- 迁移：分支的 046–054 九项按名字登记（上次已核对）。main 上无新迁移。

### (2) 合并前必须先做

**阻塞：**
1. 对 N-B1 做决定：改成「槽即真相、工作线程读时估值」，或用户明确批准投影任务例外。无论哪种，都要在 88 上用大持有者数量测下单 p99。
2. 对 N-B2 加护栏：ADL 开关打开而没有提交方时拒绝启动。文档写「ADL 仅到准备阶段，未接提交」。
3. 在 88 上对合并后的最终 HEAD 跑完整测试集（约 30–40 分钟）。需要覆盖我没跑的项：
   - `test-suite/tests/oms/oms_mark_prices.rs::grpc_marks_gate_transfers_out`
   - `services/liquidator/tests/indexed_trigger.rs`
   - `services/liquidator/src/cases.rs` 里的三个 PG 测试
   - `libs/storage` 的 PG 账本测试
4. 在 88 上跑被忽略的 `overloaded_forced_ioc_keeps_its_place_across_handoff`（`pair_input.rs:289`，需要独立 Aeron driver，`AERON_DIR` 指向独立目录），以及 `shutdown_waits_for_a_retained_liquidation_before_taking_the_cut`（这个不是 `#[ignore]`，下面说明我没单独跑）。
5. 下单 p99 前后对比，main 对合并后的分支：同脚本、绑核、交错、看他租户负载，每项变化给原因。

**重要：**
6. 在合并说明里写清 risk-feed 仅夹具（N-I1），以及 M3、M4、I1、I2、I7、I8 未做。
7. 补一个资金守恒测试，覆盖全仓腿（M5 之后没有新增断言）。
8. 补 liquidator 首帧锚价或写明依赖 OMS 复核（M1 缺口）。
9. `RISK_FEED_GRPC_URL` 缺失时启动失败（N-I4）。
10. 在 `matcher-redpanda-replication.md` 两处加交叉引用。

**可后续：** N-S1 到 N-S5，以及 I5、I1、I2。

### (3) 结论

**修完指定项后可以合并**：前提是 ADL 保持关闭并有护栏，N-B1 有明确处理，88 上完整测试和 p99 对比通过。

---

## 五、我没能评审的部分

- 未读 `roster.rs` 的 `complete`、`cross_index.rs` 全文，所以「O(受影响档位)」只依据调用点。
- 未读 OMS `runtime/mod.rs` 其余部分，只看了 diff。
- 未验证 N-I2（全仓 ADL 反复 Abort）、N-B1 在大持有者数下对 p99 的实际影响，以及 M1 第三个缺口是否与 main 的旧 POST 行为一致。
- 没有在 88 上做任何事。
- 迁移文件 046–054 没有重新核对。
- `libs/transport` 的分段改动（I7）本轮没有再看。
- 没有评审工作树里 codex 未提交的改动。

## 六、编译与测试实际运行情况

环境：Mac，`/opt/homebrew/bin/protoc` 存在；没有设置 `DATABASE_URL`、`AERON_DIR`。`aeron-wrapper` 路径依赖：我在 scratchpad 里做了指向 `/Users/alphawu/work/rs/aeron-wrapper` 的符号链接，没有改动被指向的目录。构建输出在 `liq3-target`。

| 命令 | 结果 |
|---|---|
| `cargo check --workspace --tests` | **通过**，只有 warning（约 55 条）。 |
| `cargo test -p lightning-domain --lib risk` | **通过**：134 通过，0 失败，0 忽略。包括 `mark_policy::tests` 六个、`mark_snapshot::tests` 四个、`transfer_tests` 里的争议、过期、`atomic_mark_is_available_for_force_before_projection_without_reopening_admission`。 |
| `cargo test -p risk-feed` | **通过**：`grpc_marks` 1 个。 |
| `cargo test -p liquidator` | **通过**：lib 38 个；bin 6 通过、4 忽略；`indexed_trigger` 1 个忽略。 |
| `cargo test -p lightning-oms --lib` | **通过**：227 通过，3 忽略（均需 PG 或 liquidator IPC 环境）。其中 mark 相关 14 个。 |

**未运行：**
- 所有需要 PG 的测试：`libs/storage/tests/*`、`cases.rs` 的 `#[ignore]` 测试、`test-suite` 整个目录。
- 所有需要 Aeron driver 的测试：`overloaded_forced_ioc_keeps_its_place_across_handoff`、`indexed_trigger`、`publish_insolvent_owner_over_ipc`。
- `matching-engine` 单元测试（含 `shutdown_waits_for_a_retained_liquidation_before_taking_the_cut`）：我没有单独跑。
- 88 上的所有验证。

上面通过的单元测试都不依赖 PG 或 Aeron，没有「静默跳过并算通过」的情况；`#[ignore]` 的测试在输出里明确显示为 ignored。
