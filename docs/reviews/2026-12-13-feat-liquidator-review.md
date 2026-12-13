# feat/liquidator 评审报告（分支头 337938e，对比 main）

评审方式：只读。用 `git show feat/liquidator:<path>` 读取已提交版本；行号均指分支头提交内容。没有编译、没有运行测试，也没有碰工作树里未提交的改动。凡是只靠读代码推断、没有实测的地方都写了「未验证」。

## 总体判断

**不建议合并为「完整强平子系统」。** 可以只合并普通强平（全仓/逐仓触发、OMS 复核、撤单后发 IOC）和已有的账务计算库，前提是 ADL 保持关闭。

最大风险有三个：

1. **ADL 在生产里走不到「提交」这一步**，只完成了「准备」。提交、入账、落账的函数只有测试在调用。
2. **ADL 一旦接通提交，OMS 内存里的资金费和已入账 ADL 的先后顺序没处理好**，会导致 OMS 内存和 PG 账本不一致，并且会卡死整个资金费任务。
3. **liquidator 的触发依赖 OMS 完整快照轮**，而快照轮在用户锁竞争或分片较大时会整轮作废，结果是没有任何强平触发，也没有告警。

公式层面（`adl_close_amounts`、`preview_adl_close`、逐仓/全仓状态判定）整体写得认真，双方用同一价格同一数量，成本、保证金按比例整除分摊，两腿的已实现盈亏差额可以追溯到其他仓位的未实现盈亏，没有发现凭空造钱的路径。问题主要在协议是否闭环、边界活性、规模，以及一处结算价口径。

---

## 阻塞

### B1. ADL 的「提交/入账」没有任何生产调用方，准备过的案子 2 秒后一律作废

依据：

- `libs/storage/src/pg/adl/settle.rs:67` 的 `settle_prepared_adl`、`libs/storage/src/pg/adl.rs:36` 的 `commit_ready_adl`、`adl.rs:170` 的 `apply_adl_leg`、`adl.rs:98` 的 `pending_adl_legs`，全仓库除 `libs/storage/tests/*` 外没有调用方。
- liquidator（`services/liquidator/src/cases.rs`）只插入案子。
- OMS（`services/oms/src/runtime/liquidator_link.rs:703-895`）只做复核、预留、写 `prepared_until`、读回执。
- pg-writer（`libs/storage/src/pg/pg_store/write/batch/mod.rs:203`）只调 `record_preparations`。
- 计划文档 `docs/superpowers/plans/2026-12-09-liquidator.md` 里「ADL 持久提交」一节的最后一项「接入 pg-writer…把提交和重放接入 OMS…开启运行时提交」仍是未勾选。
- 冒烟脚本 `scripts/run_gateway_oms_smoke.py:601` 是用手写 SQL 把案子改成 `committed` 来冒充提交。

触发场景：开启 `LIQUIDATOR_RECORD_ADL`、`LIQUIDATOR_PLAN_ADL`、`LIQUIDATOR_VALIDATE_ADL`、`LIQUIDATOR_PREPARE_ADL` 后，破产方 IOC 有残量，liquidator 插案，两边 OMS 预留并写 `commit_safe`。之后没有任何进程提交。`expire_adl`（`liquidator_link.rs:671`）在租约到期后把案子置 `aborted`，OMS 释放预留。ADL 永远完不成，保险基金不会被动用，破产仓位残量一直留着。每 2 秒重来一轮，两个账户每轮被冻结（不能下单、划转被推迟）。

另一个后果（`services/oms/src/risk/adl_reservation.rs:11-39`）：启动时发现有 `status='committed'` 且腿未入账的案子，会对该账户重新预留，并且不是外置 ADL 模式就拒绝启动。`pending_adl_legs` 没有任何调用方，所以没有谁来「应用」这条腿，账户会一直被冻结。冒烟脚本用手写 SQL 制造这个状态，测的正是这个拒绝启动的行为。

设计文档的口径也不一致。文档后半（「准备、提交、撤销都经 Aeron 批量发送…协调者重启补发」）描述的是 Aeron 批量协议。代码实际是 PG 轮询：OMS 每 100ms 读 `adl_cases`，没有 ADL 的 Aeron 准备/提交/撤销消息，也没有协调者。文档开头一句「下文…描述目标流程」只是一笔带过。

建议：

- 要么把提交接上。提交方应当是唯一的，例如 liquidator 或 pg-writer 在两边 `commit_safe` 且租约有效时调用 `settle_prepared_adl`；OMS 凭回执安装，崩溃后凭 `completed` 加 `ledger_receipt` 恢复。
- 要么在合并说明里明确「ADL 仅到准备阶段，不可开启」，并把 `LIQUIDATOR_PREPARE_ADL` 在代码里加护栏，默认拒绝启用。
- 设计文档分成「已实现」和「未实现」两张表，避免读者误以为 Aeron 批量协议已经存在。

### B2. 资金费与 ADL 的先后顺序没处理好，会造成 OMS 与 PG 不一致，并卡死资金费任务

依据：`services/oms/src/gateway_link.rs:516-566`（`apply_funding`）。

- 第 527-539 行一次性按当前仓位算出本期所有账户的 `settlement.deltas`。
- 第 541-562 行逐个账户循环：账户被 ADL 预留时调用 `adl_reservation::abort`。`abort`（`adl_reservation.rs:43-55`）只对 `pending`/`aborted` 的案子返回 `Ok(true)`，案子已是 `committed`/`completed` 时返回 `Ok(false)`，于是睡 100ms 无限重试。
- 设计文档最后一段承认「须…接通 OMS 内存资金费与已入账 ADL 的结算顺序」，计划里也未勾选。

触发场景 1（卡死）：案子已入账（`completed`），OMS 还没把回执装进内存，或装失败。`install_receipt` 失败时（版本对不上，`liquidator_link.rs:746-754`）只记一次日志，预留永远不释放，该账户上的资金费循环永远出不来。**资金费是单任务串行处理所有账户和所有币对，会让整个分片的资金费全部停住。**

触发场景 2（内存与 PG 不一致）：账户 U 持有 10 手，ADL 平掉 6 手并先在 PG 落账。OMS 的资金费循环等到预留释放后，用的是循环前算好的 10 手的金额。PG 侧（`libs/storage/src/pg/pg_store/write/flush.rs:333`，`apply_funding_settlement`）是在自己的事务里按落账后的 4 手重算。同一账户的资金费在 OMS 内存和 PG 账本里不一样，资金费各账户之和为零的性质也被破坏。**未验证**：需要构造「ADL 先落账、资金费帧后到」的双进程测试；`gateway_link.rs:767` 的测试只覆盖「DB 已 abort」这一条路径。

建议：

- 预留期间不要继续等待，而是把该用户的资金费延后，记录待处理增量，等预留释放后按最新仓位重算。
- 不能卡住其他账户。
- `install_receipt` 失败要有告警和恢复手段（例如重载账户）。

### （附）以下两项在 B1 修好之前不会发作，但属于同一条链路上的缺口

- 回执安装只在「内存账户版本恰好等于准备版本」时成功（`libs/domain/src/risk/engine/restore.rs:install_adl_receipt` 的 `version+1 != receipt.version`）。`record_liquidation_remainder`（`liquidation.rs`）会递增账户版本，如果在预留之后到达，版本就对不上，账户冻结。建议版本比较和预留的先后在文档里写明，并加测试。
- 提交时 PG 用 `clock_timestamp()` 判断租约，OMS 释放预留依赖「PG 说 aborted」，这一点设计上是对的（行锁串行化提交和中止）。未发现时钟错配问题。

---

## 重要

### I1. 触发依赖「完整快照轮」，任何一个用户锁拿不到，整轮作废，强平静默停摆

依据：`services/oms/src/runtime/liquidator_link.rs:96-128`。

- 快照线程对每个账户用 `try_lock`，失败就置 `complete=false` 并跳过。
- 一轮里只要有一个失败，就不发 `Sweep` 结束标记，下一轮 100ms 后重来。
- liquidator 侧（`services/liquidator/src/roster.rs` 的 `complete()`、`fresh()`，`main.rs:81` 的 500ms 硬编码）只有收到 `Sweep` 标记才把这一轮当作「完整」，并且要求在 500ms 内。没有完整轮，交叉盘索引不授权价格边界，`evaluate_mark` 的 `ready` 为假，`ready()`（ADL 候选）返回 `None`。

触发场景：一个高频账户（做市商）的用户锁在每轮扫描期间有一定概率被占用；账户数大时，只要有一个锁冲突整轮就废。分片内账户多到一轮发布耗时超过 500ms（硬编码，不可配置）时，每一轮都因「过期」被丢弃授权。结果是该分片的强平触发整体停摆。没有指标，也没有告警，只有 `complete()` 里的静默分支。

**未验证**：冲突概率和每账户发布耗时需要实测；但「没有告警」「500ms 硬编码」「一个失败整轮作废」是读代码就能确定的。

建议：

- 被跳过的账户立即重试（短时阻塞获取或有限次重试），或者允许 `Sweep` 带「跳过名单」，由 liquidator 对这些账户沿用旧状态但标记陈旧。
- 把 500ms 做成可配置，并在完整轮连续缺失时报警。

### I2. 反对手方有挂单时，ADL 对这个对手方永远准备不成，形成活锁

依据：

- `liquidator_link.rs:822-839`：只有该用户没有 `pending_orders`/`open_orders`，才会 `try_reserve_adl_account`；否则静默 `continue`，该案子对这条腿不留任何痕迹。
- `libs/domain/src/risk/engine/liquidation.rs:try_reserve_adl_account` 另要求 `order_margin == 0`。
- liquidator 选对手方（`services/liquidator/src/adl.rs:256-264` 的 `eligible_account`）不看挂单。

触发场景：排名第一的盈利账户是有挂单的做市商。破产方腿被预留并写租约，对手方腿一直不被预留，2 秒后整案作废，liquidator 下一轮又选同一个对手方。排名规则决定了盈利最多的账户最容易被选中，也最容易有挂单。ADL 反复失败。

建议：对手方有挂单时，由 OMS 主动撤单（和强平一样用 `liquidation_orders_drained` 的撤单流程），或回传「拒绝」让 liquidator 排除该候选若干轮。

### I3. 孤立的 pending 案子永远不会过期，并占用唯一索引

依据：

- `liquidator_link.rs:671-685`：`expire_adl` 只处理 `bankrupt_prepared_until IS NOT NULL`（或对手方）的案子。
- 迁移 `047_adl_cases.sql` 和 `052_adl_commit.sql` 的唯一索引 `adl_cases_open_position(symbol, bankrupt_user_id) WHERE status IN ('pending','committed')`。
- `services/liquidator/src/cases.rs:148` 的 `ON CONFLICT DO NOTHING` 会静默丢弃同一破产方的新提议。

触发场景：对手方所在 OMS 宕机，或 OMS 没开 `LIQUIDATOR_VALIDATE_ADL`。两条腿都没有 `prepared_until`，案子永远是 `pending`。这个破产用户在这个币对上不能再提新案，ADL 对这笔缺口永久失效。也没有 liquidator 侧超时。

另外 `cases.rs:76-79`：遇到非「可重试」的错误，记录线程 `break` 退出，之后 `publish` 仍然往邮箱里写但没人消费，进程不退出、不告警（只有一行 `eprintln!`）。

建议：给 `pending` 案子加创建时间超时（liquidator 或 OMS 任一侧清理）；记录线程退出时让进程退出或暴露健康状态。

### I4. 跨 OMS ADL 对「全仓」账户用的是单仓位破产价，不是账户级破产价

依据：

- `liquidator_link.rs:621-626`：结算价取 `positions.bankruptcy_price_ticks`。
- `libs/domain/src/risk/calc.rs` 的 `calc_bankruptcy_price_ticks`：只看这个仓位的入场价和杠杆。
- `services/liquidator/src/adl.rs:195-254`：全仓破产时，同一账户所有全仓腿都会被标记为 Liquidate（`assess`）。

触发场景（示意，数字为举例，**未验证**）：全仓账户有仓位 A（多头，入场 100，10 倍，破产价 90，当前标记价 130，浮盈）和仓位 B（深度亏损）。账户整体破产，A 也进入处置，A 的残量被 ADL，结算价是 90 而不是 130。对手方空头 C 在 90 平仓比在 130 平仓多赚 40/手，这部分是从破产账户 A 的应得浮盈里划给 C 的，而保险基金需要对账户整体亏空多赔。双方之和仍为零，没有凭空造钱，但对手方得到的收益和保险基金的赔付量都与「账户级破产」不一致。

**用户 2026-12-13 确认：这确实有问题，要改。**（原先标注为「是否这样设计要产品确认」。）如果要保持逐仓式口径，应在文档里写明；否则全仓腿的结算价应来自账户级破产点或直接用标记价加固定折价。

相关舍入（次要，见 S4）：多头破产价向下取整，会让亏损略大于保证金，多出的部分由保险基金承担。

### I5. 全量扫描和 O(N) 工作还在热路径或持锁路径上

1. `libs/.../order_cache.rs` 的 `liquidation_orders_drained`（`services/oms/src/runtime/orders/order_cache.rs` 新增段，约第 92-128 行）：每次对一个被强平的账户，遍历整个 `pending_meta` 和整个 `open_orders`（`pending.iter().any`、`orders.iter().filter`），并且发撤单后每 50ms 重试一次，调用点 `services/oms/src/runtime/mod.rs:5683` 在用户状态锁内。`liquidator_link.rs:826-827` 对每个 ADL 候选案子每 100ms 也各扫两遍。open_orders 有百万级时每次扫描是毫秒级，批量强平是 账户数 × 挂单数 的乘积，并且 DashMap 分片读锁会和撮合回报、下单的写入互相等待。建议加「用户 → 订单」二级索引。
2. 快照线程（`liquidator_link.rs:86-130`）每 100ms 遍历 `engine.positions` 全表，收集、排序、去重全部用户 id（第 91-93 行分配 Vec），再对每个账户在用户锁内分配 `Vec<Position>`；`adl_inputs` 开启时还对每个账户扫描全部币对的持仓集合（第 47-48 行）。设计文档承诺「稳态避免周期性全量仓位发布」，实际仍是全量轮询。
3. liquidator 是单线程循环（`main.rs:177-193`）：每个 `Sweep` 到来时，`Roster::complete` 对整个分片做 O(N) 的账户比较和索引重建（`roster.rs`），期间行情标记价帧排队等待，触发延迟随账户数线性增长。`propose` 每个破产仓位每轮只产生一对（`adl.rs:195-254`），加上唯一索引，大破产仓位的 ADL 被串行化成多轮「2 秒租约」。
4. 全局咨询锁（`libs/storage/src/pg/adl.rs:13-17`、`flush.rs:333`）：资金费原来按币对加锁（`'funding:'||symbol`），现在改成全局一把锁，所有币对的资金费结算和每一对 ADL 结算串行化。

设计文档把 100 万仓 500µs 作为目标，同时在计划里把「集中触发压测」列为未勾选项；当前实现没有任何测量。**这些不是合并阻塞，但合并说明里不应暗示规模目标已达成。**

### I6. 撮合引擎在过载时把强平 IOC 留在输入队首 —— **按设计，不是缺陷（用户 2026-12-13 确认）**

依据：`services/matching-engine/src/matching/pair_input.rs`（`poll_active` 新增的 `deferred_liquidation` 逻辑）、`pair_control.rs`、`docs/ops/matcher-queues-and-overload.md`。

评审子代理原先把它当成与「过载立即拒绝」冲突的问题。**用户确认这是有意的例外：** 强平单非常紧急，如果被拒绝再重新进入，就晚了，所以宁愿等着。留在队首的好处是容量恢复后它第一个被定序；拒绝后重发则排在更新的命令之后。

这个例外的代价（设计如此，需要在运维文档里写明，不是要改的缺陷）：
- 过载期间，被留下的强平 IOC 之后的所有命令既不处理，也不拒绝（`poll_active` 返回 `None`），只在 Aeron 里堆积，由 OMS 一侧看到背压。普通命令因此在这个币对上是「等待」而不是「立即 `system_busy`」。
- 如果过载原因是 WAL 卡死，这个状态不会自行结束。
- 子代理建议的「超过 N ms 放弃」与用户的设计相反，不采纳。
- 撮合引擎改动评审者只看了 diff，没读 `pair_input.rs` 全文；留存的 IOC 在计划交接和停机时的处理（先为其定序）按提交说明应已覆盖，测试 `overloaded_forced_ioc_keeps_its_place_across_handoff` 是 `#[ignore]`（需要独立 Aeron driver），没有人在本评审中运行。

### I7. 网关与 OMS 之间的传输格式被改动，范围超出强平

依据：`libs/transport/src/gateway_link/oms_aeron.rs`（+380 行）和提交 `9a56d4d`、`97e6b63`。

- 所有网关↔OMS 帧从 `offer`（Aeron 透明分片）改成 `claim_and_write`，超过 MTU 的帧由应用层分段（`SEGMENT_TAG=0xA3`）。
- 旧版接收端无法解码分段帧，只有大帧受影响（REST 回包最大 1 MiB）。
- `AGENTS.md` 只写了「首次部署要先升级两个服务」，没有写不可回退点；设计文档和 README 也没有。项目规则要求写明一起升级的进程和不可回退点，并且回退要安全。
- 这改的是与强平无关的共享路径，建议拆成单独的 PR，并附回退说明。

### I8. 快照只包含配置币对的仓位，缺失项没有补偿，属于失败放行

依据：`liquidator_link.rs:21-51`（`snapshot` 只遍历 `symbols` 参数，也就是 `SYMBOLS` 配置）。

如果账户有未配置币对（下架但有存量仓位、配置漂移）的仓位，帧里就没有这条仓位，权益和维持保证金少算，账户可能显示安全。`complete_for_adl` 的完整性检查只在 ADL 路径用（第 47-48 行），普通强平评估不检查。建议在快照里发现遗漏仓位时直接标记该账户快照不可用，或者发布时遍历账户的全部持仓而不是配置列表。

同类硬编码：`trading_account_no` 恒为 0，`roster.rs` 的 `account()` 会丢弃非 0 的帧。当前代码里一个用户一个交易账户所以没问题，但账户模型是「一个资金账户 + 多个交易账户」，未来上线后会静默漏账户。

---

## 次要

- **S1 保险基金没有流水。** 计划里的「保险基金结算」一节（可恢复的收支流水、按处置和成交编号幂等记账）没有实现。`apply_adl_leg`（`libs/storage/src/pg/adl.rs:249-254`）直接 `balance_atoms+delta`，没有任何流水行，也没有「基金余额不足」的告警（用户已确认基金可记负，只是没有观测手段）。事后追溯只能靠 `adl_cases.settlement_plan`。
- **S2 命令重复发送和无界容器。**
  - `services/liquidator/src/main.rs:150-156`：每个快照帧都会再次产生同一版本的强平命令，靠 `PendingCommands` 在未发出时合并，发出后下一轮又发；v3 编码里 `sequence==0`，OMS 的 `LiquidationSequences::accept` 对 0 一律接受（`liquidator_link.rs:434`），去重只靠 `canceling`/`forced` 两个 map。
  - `LiquidationSequences::Batch` 的 HashMap 只增不减（`liquidator_link.rs:451`）。
  - `PendingCommands.order` 无上限（强平不能丢，这点合理，但应有指标）。
- **S3 Vec 的使用。** 项目规则要求热路径用 SmallVec。liquidator 行情帧路径（`cross_index.rs:affected` 每帧返回 `Vec`，`assess` 返回 `Vec<Decision>`）和 OMS 的 `snapshot`（用户锁内分配）都在敏感路径上。是否算「热路径」取决于你们怎么定义，建议至少把行情帧路径改掉。
- **S4 舍入方向。** `calc_bankruptcy_price_ticks`（`libs/domain/src/risk/calc.rs`）多头向下取整，破产价偏低，亏损略大于保证金，缺口由保险基金承担。以前只用于展示，现在是 ADL 结算价，建议多头向上取整，空头向下取整。
- **S5 逐仓模式只在启动时一次性加载**（`libs/domain/src/risk/engine/mod.rs` 的 `OnceLock`，`runtime/mod.rs:4775`），没有运行时变更入口，也没有写 `isolated_margin_markets` 表的接口。仓位已存在时改表会在重启后改变口径。
- **S6 交易对编号没有分配入口。** 迁移 050 只加了列和触发器，设计文档说由 admin-web 调 lightning-data 创建。目前没有分配代码，目录接口返回空，v3 编码实际上用不了。
- **S7 日志。** liquidator 里大量使用 `eprintln!` 而不是 `tracing`，没有指标。
- **S8 资金划转。** 预留期间新划转被 `Deferred`（`transfer/service.rs:167`）。划转 sweep 的重投依赖外部定时，没有看到上限，文档里也没写最长延迟。
- **S9 迁移。** 迁移已按名字登记（`libs/infra/src/db.rs:412-465`，046~054 九项），没有往已应用的迁移追加 SQL，这点符合规则。`052` 里 `DROP CONSTRAINT adl_cases_status_check` 依赖 047 的内联约束自动命名，目前成立。
- **S10 订单不被删除：** 本分支没有 `DELETE FROM orders`；`apply_adl_leg` 删除的是 `positions` 行，不是订单行，符合规则。
- **S11 命名：** 没有出现 "sidecar"。

---

## 逐项核对（做了、没发现问题）

- **整数与舍入。** `adl_close_amounts`（`calc.rs`）全程用 i128 并带 `try_from`；两腿用同一 `notional`、成本和保证金同样按手数比例向下取整，守恒不被舍入打破。零数量、零价格、`close_lots > position_lots` 都返回 `None`。
- **资金守恒的真正不变量**：Σ(账户现金 + 在标记价下的仓位盈亏) + 保险基金 在 ADL 前后不变。破产方多出的现金恰好等于基金的减少量，对手方的盈利恰好等于破产方的实际亏损与两边成本基差之差。这一点我按公式推过，成立，但没有任何测试直接断言它（见「建议补的测试」）。
- **原子性。** `settle_in_transaction` 在同一事务里先拿全局咨询锁、案子行锁、两个用户的 positions 再 risk_accounts（按 user_id 排序）；`apply_adl_leg` 用保存点；已落账再次调用返回已有回执。本身写得对，只是没人调用（B1）。
- **租约。** OMS 先内存预留再写 PG `prepared_until`，且用 `clock_timestamp() < deadline` 作条件；提交方同样用 PG 时钟加行锁，两者串行化，所以不会出现「OMS 以为过期释放了，PG 却已提交」。
- **幂等。** 案子主键是 (symbol, bankrupt_user_id, bankrupt_epoch, ioc_order_id)；`ON CONFLICT DO NOTHING` 重试安全；`record_preparations` 的 `COALESCE` 保证首次账本基线不被覆盖。
- **逐仓触发边界** `trigger_tick`（`isolated_index.rs`）的向上/向下取整与 `floor(mark*qty*1e6/scale)` 的风险公式一致，并有逐点对照测试。**全仓累计边界**（`cross_index.rs`）用「余量按腿数均分」，各腿允许变动之和不超过余量，并有 240 步随机对照全量重估的测试。
- **热路径改动。** `can_place_order` 只增加两个字段判断；`on_fill` 的新增路径只在平仓时多做一次 `is_isolated` 查找。OMS 发送线程对强平 IOC 背压时保留原单并重试，没有阻塞。优先队列用预留槽位，满了立即返回失败，不排队。
- **兼容性。** 新增 `PersistKind::AdlPrepare=19`（旧 pg-writer 视作未知类型，文档要求先升级 pg-writer）；`NewOrderRequest._pad[0]` 标记强平 IOC，旧撮合忽略该字节（文档要求先升撮合）；强平指令 v1/v2/v3 并存，OMS 先升级；账户快照 v1~v4 解码器全部保留。这几项都有升级顺序说明。回退安全性只有 I7 一处缺说明。

---

## 我没能评审的部分

- **没有编译、没有运行任何测试。** 所有行为结论来自读代码。PG 相关测试都是 `#[ignore]` 且需要一次性数据库，我没有起 docker。
- `services/oms/src/runtime/mod.rs`（+302 行）里除强平主循环（5600-5900）以外的部分只粗读；`services/oms/src/entry/*`、`mgmt/*` 的小改动没细看。
- `services/liquidator/src/command.rs`、`snapshot_claims.rs`、`channel.rs`、`catalog.rs` 的编解码和分段逻辑只看了接口，没有逐字节核对。
- `libs/domain/src/risk/engine/tests.rs` 里新增的约 250 行测试、`libs/storage/tests/adl_decision.rs` 的完整断言，只抽读了几处。
- ADL 事务与 pg-writer 常规批写在锁顺序上是否会死锁（`settle.rs:123-131` 与 `PgWriteBatch::flush` 的行锁顺序）：**未验证**，需要并发压测或读 `flush.rs` 全部 UPDATE 顺序。
- 撮合引擎改动只看了 diff，没有读 `pair_input.rs` 全文；I6 已由用户确认为设计。
- 工作树里未提交的改动（`libs/domain/src/risk/engine/*` 等）按要求没有评审，其中可能已经修了上面的某些问题。

---

## 建议补的测试

1. **资金守恒属性测试（domain，不需要 PG）。** 随机生成两个账户（全仓/逐仓、多空、部分/全平、有无亏空），用 `adl_close_amounts` 的结果更新模型，断言 `Σ(cash + MTM) + fund` 前后相等，且基金变动 ≤0。再用 `preview_adl_close` 对照同一输入，覆盖 `i64::MAX` 边界、1 手与大整数手数、除不尽的成本。
2. **ADL 端到端（双 OMS + PG + liquidator）。** 破产方与对手方分在两个分片；断言完整链路到 `completed`，两侧内存、PG、保险基金三处余额一致。依赖 B1 修好。
3. **故障注入（ADL）。** 在这些点各杀一次进程并重启，再断言最终一致：准备后、提交事务提交前后、回执安装前、`install_receipt` 失败；提交与租约到期竞争；重复/乱序的准备帧；pg-writer 暂停超过租约。
4. **资金费 × ADL 的两种先后顺序**（B2 场景 2），以及案子为 `completed` 时资金费任务不被卡住。
5. **对手方有挂单**（I2）：期望 ADL 最终完成或明确放弃，不允许无限重试。
6. **孤儿 pending 案子**（I3）：对手方 OMS 离线，验证案子能超时、新案子能插入。
7. **快照完整轮**（I1）：用户锁被长时间占用、分片账户数大、发布耗时超过 500ms 三种情形下，liquidator 是否仍能触发强平，是否有告警。
8. **挂单很多时的强平耗时**（I5-1）：100 万挂单、1 万个同时被强平的账户，量 `liquidation_orders_drained` 总耗时和对撮合回报的影响。
9. **全仓破产结算价**（I4）：构造盈利腿与亏损腿同时在账户里的情形，明确断言期望的结算价和基金赔付量。
10. **兼容性。** 旧版 pg-writer / 撮合 / liquidator 接收新帧的行为（丢弃或拒绝，不崩溃），以及回退到旧版 OMS 后新写入的 `adl_cases` 行是否安全。
11. **启动恢复。** OMS 在 `committed` 未入账腿存在时的行为（B1 的附带问题）：给出明确结论（应用、拒绝启动还是报警）。
