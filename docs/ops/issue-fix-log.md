# Rust 交易所问题与修复记录

更新于 2026-12-03。可按症状、提交号或代码入口搜索。详细实验、环境和复测方式保存在文末列出的仓库文档中。

## 交易、资金与风险

|症状|根因|修复与代码入口|复测证据|
|---|---|---|---|
|2026-12-13 · 合并撮合过载策略后，外部强平 IOC 可能被拒绝并在同价行情下停留在待强平|撮合把强平 IOC 当普通单返回 `SystemBusy`，而外部风险索引不会为同一条价格边界重新发单|OMS 用现有强平元数据标记内部 IOC。撮合过载时保留原委托在输入队首，容量恢复后再定序。以后变更准入策略时同时检查强平、切换与停机|Linux 88 原生 Aeron 回归先复现强平 IOC 进入拒绝分支，修复后核对同一订单号跨取消交接及主备交接保留顺序。普通减仓 IOC 仍可返回过载拒绝|
|2026-12-10 · ADL 部分减仓后，结算状态可能阻止后续补款解除交易限制|结算投影直接保存经济上的 `Bankruptcy`，而 OMS 外部强平模式不会复核该准入状态|`services/oms/src/runtime/liquidator_link.rs` 沿用外部强平准入状态，将仍资不抵债的账户投影为待强平。以后新增结算状态时，覆盖补款后重新准入|Linux 88 回归先复现投影为 `bankruptcy`，修复后验证部分减仓、仍为负权益和补款后恢复正常|
|REST 撤单已返回 202，挂单仍占用冻结资金|订单受理后请求等待器已清理，旧的回流过滤丢掉后续撮合撤单确认|按活动订单和归属用户识别撮合回流，确认撤销量大于零后再释放冻结。 `a5f3cc4` · `src/bin/desk_server.rs`|原生 IPC 下，未建立私有 WS 的 REST 撤单使原 50 USDT 冻结归零，PG 同步归零|
|启动时 PG 余额聚合无法按整数解码|PostgreSQL 的 `SUM(bigint)` 返回 `NUMERIC`，SQLx 查询以 `i64` 解码|显式将余额和冻结总额转换成 `bigint`，超范围由 PG 报错。 `a5f3cc4` · `src/desk/account_repository.rs`|柜台启动日志成功输出两个聚合结果|
|Maker 买单成交后累计成交量仍为 0，关公共行情后逐笔成交缺失|成交订阅跟公共行情开关绑定，maker 订单投影又依赖可能已被清理的 taker 元数据|柜台常驻订阅逐笔成交。Maker 按自己的活动委托元数据累计，并在当前撮合发布序列内去重。 `c46b37c` · `src/bin/desk_server.rs`|关公共行情、`taker_uid=0` 时买单先显示成交 2、再显示 3，撤余 2 后冻结归零。序号 10、11、10、12 的回归覆盖重复序号和满量终态|
|在线充值已到账，马上重试仍报保证金不足|钱包更新后，已加载的风控账户未收到权益增量|PG 确认新充值后同步更新风控权益和可用保证金，保留现有预留，同一充值键重试不重复增加权益。 `be7032e` · `src/desk/api.rs`、`src/desk/risk/engine.rs`|卖方零 USDT 时拒单，在线充值 100 USDT 后成功成交 2，重复充值只有一条 PG 记录|
|成交或撤余后，钱包 API 与 PG 的冻结值不一致|成交释放更新了钱包缓存，释放后的冻结余额未投影给 PG writer|Maker、taker 和终态余量释放后发布钱包 `AccountSet`。 `be7032e` · `src/bin/desk_server.rs`、`src/desk/risk_persist.rs`|买单 5 成交 2、撤余 3 后，两侧钱包 API 和 PG 的 USDT 冻结均为 0|
|终态委托从历史查询消失，仓位查询缺爆仓价和未实现盈亏|活动单终态没有保留正确的历史投影，旧仓位接口从现货余额和 VWAP 推导仓位|保留终态历史并移出活动单列表，仓位接口使用风险引擎的实时仓位。 `702fcb0` · `src/bin/desk_server.rs`、`src/desk/api.rs`、`src/desk/redis_store.rs`|原生 IPC 验证了活动单、历史订单和仓位字段。独立的全撤和部分成交后撤单回归分别通过 126 和 133 项断言，测试提交 `726d55e`|
|逐笔成交缺已实现盈亏，同一 taker 跨价成交后 PG 剩余风险预留 0.1 USDT|缺少逐笔 taker 成交明细和成交侧 PnL 关联。释放终态剩余保证金后，PG 风险账户快照仍旧|Matcher 发逐笔 taker 明细。柜台逐侧计算并写入 PG `trade_side_pnl`，释放终态剩余预留后再发风险快照。 `fda88fe` · Matcher、Desk 和 PG writer 同步部署|单笔平仓 143 项通过。跨价成交 145 项通过，每笔分别返回 −5/+5、−4/+4 USDT，终态 PG 风险预留归零|

## 持久化与 WebSocket 回报

|症状|根因|修复与代码入口|复测证据|
|---|---|---|---|
|2026-12-10 · Gateway 与 OMS 的大帧绕过单次 claim 容量|发布封装在超过 MTU 载荷时回退到 Aeron fragmented offer|`libs/transport/src/gateway_link/oms_aeron.rs` 按实际 claim 载荷分段。接收按 Aeron session 和消息编号重组，image 移除后释放残片。发送方仅在真实背压时续传未提交段|Linux 88 原生 IPC 旧版在 MTU 1,408 时出现 1,377 字节的单条逻辑消息。新版的每个 claim 最多 1,376 字节。在 64 KiB 发送窗口下，1 MiB REST 帧触发背压且只完整交付一次。两个 Gateway 与两个 OMS 双向传输通过|
|2026-12-10 · 外部强平在 OMS 拥塞时丢失重试机会|固定 1,024 槽优先环在分号后才检查入队结果，旧单条协议在入环前就推进去重序号，持久化准入也会丢掉已取出的命令|`services/oms/src/runtime/liquidator_link.rs` 和 `services/oms/src/runtime/priority_orders.rs` 按命令 term 配置容量，分号前保留队首并重新校验，确认入环后才推进去重。`services/oms/src/runtime/threads/order_send.rs` 按原 IOC 重试 claim|Linux 88 在 128 MiB 命令 term 和 64 KiB 撮合发送窗口下暂停撮合，观察实际背压。恢复后 1,050 个账户各成交一笔，拥塞时保留的原订单号仅成交一次，全部仓位关平|
|2026-12-10 · 资金费写入失败后可能按平仓后的持仓重试|pg-writer 遇到批次落库失败仍接收后续帧，批内仓位更新先于资金费结算|`services/pg-writer/src/main.rs` 保留切组时遇到失败的队首。`libs/storage/src/pg/pg_store/lanes.rs` 将资金费单独落库，上一批成功后才接收下一组|Linux 88 PostgreSQL 16 注入检查点失败，核对回滚后按平仓前持仓各收付 1 atom、结算只发生一次，后续 ADL 准备读到结算后的账户余额|
|客户端回报全收齐，PG 仍缺订单或撮合事件|Aeron 持久化订阅每取一帧就再拉取最多 10,000 个分片，溢出 16,384 项回调环|先消费回调环积压，之后按环容量限制下一次轮询。 `c8e04d8` · `src/transport/aeron_transport.rs`|独立原生 IPC 回归旧代码丢 3,615 帧，修复后 20,000 帧按序收齐|
|PG writer 桥接环满后订单缺失|订阅线程仍从 Aeron 取新帧，桥接环塞不下时丢弃|桥接环满时暂停拉取，继续服务 Aeron 客户端。 `09a8d8a` · `src/bin/pg_writer.rs`|64 项桥接环同负载复测，落库由 2,643 笔恢复到 30,000 笔，30,000 条受理事件连续|
|桥接环自己没丢帧，PG 事件仍出现序号缺口|桥接环的反压传回 Aeron 发布端，失败的发布帧未保留|柜台重试同一帧及其原序号，成功后再出队下一帧。 `09a8d8a` · `src/bin/desk_server.rs`|131,072 项桥接环下，8 和 12 条连接两档均观测到发布反压，每档含预热 110,000 笔订单和 220,000 条事件完整|
|WebSocket 直接命令回包在压力下消失|直接回包路径忽略个人队列的 `try_send` 失败|当前连接等待自己的队列容量，写端关闭时退出。 `09a8d8a` · `src/desk/ws_handler.rs`|1 项容量的队列上，20,000 个应用 Ping 的 Pong 从 6,125 恢复到 20,000。覆盖等待、FIFO 和写端关闭|
|柜台仍有缓存回报时，每消费一条仍触发一次 Aeron 原生轮询|订单入站、柜台私有回报、柜台转发及逐笔成交通知的一些订阅环先 poll，再 pop|沿用持久化订阅的做法，先排空当前环，再向 Aeron 拉下一批。 `src/transport/aeron_transport.rs`|原生 IPC 回归先缓冲两笔再发布第三笔。旧代码第一次消费后环内仍留两笔，修复后只留一笔，最终按序收齐三笔|
|普通委托收到 ACK 后无终态，余额持续冻结|本地柜台发送循环未处理 Aeron 发布失败。REST 发送前还会写入临时委托及冻结快照|已确认无法发布时清理待处理状态、释放该单预占、发送关联拒绝回报。REST 通过订单元数据识别临时持久化并撤销，晚于等待超时也可执行。 `src/bin/desk_server.rs`、`src/transport/mod.rs`|88 拒绝测试在撮合缺席时旧版 WS 只收到 ACK、冻结 1 USDT。旧版 REST 超时，PG 留 1 笔临时委托和 10 USDT 冻结。修复版 WS 收到匹配 ACK ID 的拒绝，REST 返回 `REJECTED`，钱包和 PG 冻结、临时委托均归零|
|已落库的 WebSocket 委托缺首条 OPEN|私有队列满时，柜台异步撮合回报的 `try_send` 失败后丢弃该帧|本地单笔 WebSocket 接单前预留该连接的首条撮合回报位置。发布失败时该位置用于关联拒绝。 `src/desk/ws_handler.rs`、`src/bin/desk_server.rs`|四槽旧版只收到 7,390/24,000 条 OPEN；修复版收到 24,000/24,000。默认队列压力组收到 480,000/480,000，多柜台 PG 逐笔对账通过|
|柜台写出排队限制 OPEN 完成率|就绪的私有数据帧逐条写 socket，过载时在写出前排队|柜台原有写池支持 `WS_WRITE_BATCH` 合并已就绪的二进制帧。单帧仍为默认，批写保留控制帧优先、帧顺序和字节上限。 `src/desk/write_actor.rs`|88 同一正式二进制、140 µs 档从单帧 246,823 OPEN/秒、p50 322 ms 改为批写 16 的 413,004 OPEN/秒、p50 5.77 ms。两轮实际发单率分别为 433,851 与 413,525 笔/秒；回包及 PG 对账完整|
|撮合前同一批末端委托等待毫秒级|实时 Aeron 订阅可在一次 poll 中读取最多 10,000 个分片，应用层要等本轮回调返回后才能消费已解码的委托|实时撮合改用单次 256 个分片。回放保留原上限。 `src/transport/aeron_transport.rs`、`src/bin/exchange_engine.rs`|88 逐笔对照的回调至取单 p50/p99 从 1.469/16.403 ms 降至 88/376 µs。480,000 条 ACK 与 OPEN 齐全，490,000 笔（含预热）PG 对账通过|

## 性能问题与排查结论

|症状|已验证原因和修复|复测证据|
|---|---|---|
|四柜台全自旋后，低负载 OPEN 时延反而升高|本机多组线程争抢 CPU，柜台委托入队、Aeron 轮询与撮合接收环的等待同时增加。对照使用 `DESK_SPIN=false`、`PERSIST_SPIN=0`，撮合与 C Media Driver 保持自旋。 `b1f3925`|四条发单连接的 20 µs 档，实发从 64,212 升至 103,807 笔/秒，OPEN p50 从 7.406 ms 降至 262 µs。回报和 PG 对账均通过|
|接近 25 万笔/秒时，OPEN p50 升到数百毫秒|逐笔埋点和该轮 TCP 队列采样定位到双向小包发送积压。放大 PG 桥接环和 IPC term、调整 Tokio worker 或 I/O 检查间隔，均未稳定消除该现象。两端允许 TCP 合并小包后积压消退。柜台用 `DESK_TCP_NODELAY=0`，W0 客户端用 `WS_PROBE_TCP_NODELAY=0`。 `5a80d15`、`25545f5`、`df2acf1`|四柜台、24 条 WS、54 µs、48 万笔正式样本，OPEN 完成率 259,822 笔/秒，p50 463 µs、p99 2.49 ms。ACK 和 OPEN 各收齐 480,000 条，含预热 490,000 笔 PG 对账通过|
|共享委托日志入站等待数十毫秒|发布者推进共享尾位置后，写帧头时的首次访问缺页会挡住其他柜台已提交的委托。仅在柜台开启 `AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY=true` 的普通页对照消除了所采集的 Aeron 写帧头缺页。 `src/transport/aeron_transport.rs`|88 关闭预触时记录到该指令 38,459 次缺页及 130 个阻塞队首位置。开启后为 0 次缺页和 2 个单快照。ACK 与 OPEN 仍高于时延门槛。见 `docs/plans/ws-throughput-scale.md`|

## 仍需验收的边界

- 旧现货入口仍用报价币保证金，零报价币卖方的真实现货换手用例仍待通过。已通过的是保证金生命周期回归。
- Maker 成交去重依赖当前发布序列。持久游标、流代际和重启重放仍需独立验证。
- 默认 WebSocket 配置在部分过载档仍观察到异步 OPEN 缺回报。直接命令回包的满队列回归已通过，两端允许 TCP 合并的 25 万笔/秒目标档也已收齐。macOS 内核触发发送积压的具体机制仍待定位。
- 259,822 笔/秒是约 1.85 秒内的交易回报完成率。目标档 PG 在探针结束后约 6.51 秒追平，持续落库能力仍需单独验证。OPEN p50 超过 500 µs 标 🚩，功能结果以 ACK、OPEN 完整性和 PG 对账为准。

## 复测入口

- `docs/plans/m1-local-baseline.md` 和 `docs/plans/m1-regression-suite.md` 保存交易和资金证据。按回归文档准备独立本机测试库，运行 `python3 scripts/m1_margin_lifecycle.py`，再分别追加 `--multi-fill`、`--cancel-scenario resting`、`--cancel-scenario partial`。
- `docs/plans/ws-throughput-scale.md` 和 `docs/plans/ws-ack-latency-baseline.md` 保存性能基线、各阶段测量口径、压测版本、参数和实验结果。W0 使用 `examples/ws_ack_latency.rs`。
- 独立 C Media Driver 启动后，设定 `AERON_DIR` 并运行 `cargo test --release --lib persist_subscriber_drains_burst_without_dropping -- --ignored`。桥接和直接回包的快速回归分别为 `cargo test --bin pg-writer full_bridge_leaves_next_frame_in_the_source` 和 `cargo test --lib inline_reply_waits_for_a_full_connection_queue`。

后续新增记录沿用「症状、根因、修复入口、提交、复测证据」五项，保留尚未验证的边界和原始报告位置。
