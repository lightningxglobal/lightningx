# 未决事项（pending）

规则：以后碰到任何未决的事项（原因没查清、没测过、等用户决定、暂缓的改动），都追加到本文件。
每条写明：**时间**、**内容**、**背景**、**相关代码版本**、**下一步**。解决后不删除，把状态改成「已解决」并写日期和结论。
代码版本写 `git rev-parse --short HEAD` 或具体提交；未提交的改动要写明。

状态：`未决` / `等用户` / `已解决`

---

## P-001 soak_engine 偶发失败「timed out waiting for publish」
- **状态：** 未决
- **时间：** 2026-12-13（首次见于 2026-12-12 的完整测试）
- **内容：** `test-suite/tests/engine/soak_engine.rs` 在发单循环里 5 秒发不出单就失败。原因没找到。
- **背景：** 88 上完整测试（`tools/test-parallel.sh -j 8`）4 次里 1 次失败；单独连跑 6 次都过；失败那次引擎日志为空；之后又连跑 6 轮完整测试都没复现（其中第 4 轮挂的是另一个 WAL 竞态，见下，已修）。以前的记录里它在 main 上也偶发失败。
- **相关代码版本：** 失败发生在 75115e8；诊断加在 8eab629（发布等待时继续读回报；超时时打印最后一次发布错误和引擎各线程的状态）。
- **下一步：** 下次再失败时，看诊断输出判断引擎是卡住、被回压还是只是慢。

## P-002 固定约 3 ms 的停顿
- **状态：** 未决（已决定不再深查）
- **时间：** 2026-12-12
- **内容：** 压力下偶见最大延迟约 3 ms（最近一次演练仍是 3.0 ms）。
- **背景：** 证据是定序线程（非隔离核 12）和 WAL 线程（核 14）同时离开 CPU 约 3 ms，推测是后台任务抢占；对照实验不确定（核 4、10 被 driver 和探针占用）。运维文档已要求定序线程放隔离核。
- **相关代码版本：** 75115e8；文档 `docs/ops/matcher-queues-and-overload.md`、`docs/perf/2026-12-12-stalls-wal-decoupling-and-overload.md`。
- **下一步：** 有空时把定序线程放到真正空闲的隔离核再测。

## P-003 数据落后（RPO）：回环已测，跨网络没测
- **状态：** 部分解决（2026-12-13）；跨网络、多副本、最大值 328 ms 未决
- **时间：** 2026-12-13
- **内容：** 同机回环（88，单节点 Redpanda，`linger.ms=0`）：落盘到 Redpanda 可读，批内最老记录 30 万条/秒 p50 6.2 / p99 9.4 ms，100 万条/秒 p50 9.4 / p99 13.7 ms。最大值两次都是约 328 ms，原因没查（怀疑发生在启动时的第一批：建连或首次元数据；没有记录它出现的时刻）。跨网络、多副本没有数字。
- **背景：** 测法是演练脚本 `--redpanda --load 速率,条数 --measure-lag`。用 rpk 经 docker exec 尾随主题，自带一点延迟，数字是略偏大的上界。落盘位置按同步组（约 10 ms）前进。
- **相关代码版本：** b9158e4（含 `linger.ms=0`）。
- **下一步：** 让 `--measure-lag` 同时输出最大值出现的时刻；Redpanda 放 Mac 测跨网络（P-005）。

## P-005 没有真正跨机器的 Redpanda 演练
- **状态：** 未决
- **时间：** 2026-12-13
- **内容：** 所有 Redpanda 演练都在 88 一台机器上：主 a、同机备 b、Redpanda 容器、以及「机器 2」的备撮合（只是第二个 Aeron driver 加独立目录）。88 到 Mac 约 80～90 ms 的链路一次都没经过。
- **背景：** 备撮合整进程（需 aeronmd）没在 Mac 上跑过。发布线程的投递超时是 10 秒，高延迟下的表现没测。
- **相关代码版本：** 8eab629（演练脚本 `test-suite/matcher_upgrade.py`）。
- **下一步：** 第一档：Redpanda 容器放 Mac，88 的主和备机经链路连它（需要 88 能访问 Mac 的 Kafka 端口、Mac 的 IP，容器广播地址设成可达 IP）。第二档：备撮合也放 Mac。等用户确认网络。

## P-009 Redpanda 主题的配置值由我们定
- **状态：** 等用户确认
- **时间：** 2026-12-13（用户：「配置的话，我们配置」）
- **内容：** 建主题时的副本数、`min.insync.replicas`、保留期、清理策略由我们自己定，并写进运维文档和建主题命令。演练用的单节点开发容器不能证明多副本下的行为，但不需要为「多副本故障」另做应对方案（见 R-005）。
- **背景：** 发布者是 `acks=all`、幂等；`all` 的实际含义取决于 `min.insync.replicas`。主题必须 1 个分区，清理策略必须是 `delete`（不能压缩，否则会丢记录）。建议值写在 `docs/ops/matcher-redpanda-replication.md` 的「建主题」一节。
- **相关代码版本：** b76c34a。
- **已定（2026-12-13，用户）：** 保留期 7 天（`retention.ms=604800000`）。
- **下一步：** 用户确认副本数 3 和 `min.insync.replicas=2`。

## P-010 旧主复活（旧纪元）的整机演练没做
- **状态：** 未决
- **时间：** 2026-12-12（更早的待办）
- **内容：** 单元层面测过「主题里有更高纪元则发布线程永久停止」，整机上「旧主恢复后被挡住」没演练。另有「提升后 OMS 切换」。
- **相关代码版本：** 75115e8。
- **下一步：** 写演练。

## P-011 性能与回压的遗留项
- **状态：** 未决
- **时间：** 2026-12-12
- **内容：** (1) 相对 main，p50 约 +7～10%，原因未全部查清；(2) 吞吐上限没有重新测；(3) 正常模式下回报的 pending 队列没有上游停止；(4) 回报流的 Aeron IPC term 窗口用默认值。
- **相关代码版本：** 75115e8。
- **下一步：** 按 `docs/perf/2026-12-12-stalls-wal-decoupling-and-overload.md` 的「未解决」逐项处理。

## P-013 本地提交未推送；其他清理
- **状态：** 等用户
- **时间：** 2026-12-13
- **内容：** 本地 main 比远端多 6 个提交（08f825d、b57e94f、491b6e4、75115e8、47c1921、8eab629）和后续提交，用户尚未批准推送。88 上我留下的临时目录（`~/work/rs/matching-rp`、`~/work/rs/matching-soakdiag`、`~/rp-bin`、`~/rp-*.sh`、`~/rp-*.txt`、`~/soakloop.sh`、`~/lt-runs/soakdiag-*`）待清理。88 上两个 postgres 容器 `sleepy_edison`、`brave_elion` 来源不确定，没动。已合并分支和未合并工作树（liquidator、test-parallel 等）待清理。
- **相关代码版本：** 8eab629。

## P-014 发布线程的状态没有对外暴露
- **状态：** 未决
- **时间：** 2026-12-13
- **内容：** `wal_publisher::Handle::report()`（running/sent/restarts/backlog_bytes/stale_epoch）没有任何调用，运维只能靠日志发现发布停滞、重启、纪元过期。
- **相关代码版本：** 8eab629（`wal_publisher.rs`）。
- **下一步：** 决定放进哪个状态接口（引擎控制面的 status）；再决定是否加 Prometheus 指标。

## P-016 feat/liquidator（codex）评审结论待处理
- **状态：** 等用户
- **时间：** 2026-12-13
- **内容：** 子代理评审了 codex 的分支 `feat/liquidator`（头 337938e，94 个文件、+9400 行）。结论：不建议合并成「完整强平子系统」；普通强平加账务库可合并，前提是 ADL 保持关闭。阻塞项：ADL 的提交和入账没有生产调用方（B1）；资金费与 ADL 先后顺序、abort 重试卡死分片资金费任务（B2）。另有 8 项重要问题，见报告。（I4「全仓账户 ADL 用单仓位破产价结算，不是账户级破产价」经用户 2026-12-13 确认确实有问题，要改，不再是待产品确认。）（其中 I6「过载时强平 IOC 留在撮合队首」经用户确认是设计，不是缺陷：强平紧急，拒绝后重发就晚了。合并时要把这个例外写进 `matcher-queues-and-overload.md`：过载期间该币对的其他命令是等待而不是立即拒绝。）
- **背景：** 报告 `docs/reviews/2026-12-13-feat-liquidator-review.md`。**全部结论来自读代码，没有编译、没有跑测试，我也还没有逐条复核。** 工作树里 codex 未提交的改动没有评审。
- **相关代码版本：** feat/liquidator 337938e；评审时 main 为 75115e8 起。
- **下一步：** 用户决定：是否按「拆分合并」处理；逐条复核阻塞项；把报告发给 codex 修。

## P-017 强平的标记价改为 OMS 和 liquidator 各自经 gRPC 从 risk-feed 拉取
- **状态：** 等 codex 修改
- **时间：** 2026-12-13（用户口头指示 codex）
- **内容：** 用户发现 codex 的分支在 OMS 里用 tokio 广播传标记价（费时），已要求改成 OMS 和 liquidator 各自通过 gRPC 从 risk-feed 拿 mark price。评审子代理的报告没有提到这一点（评审遗漏，广播位置见下）。
- **背景：** 用户 2026-12-13 裁决：**不要 `POST /mgmt/v1/mark-prices`，不允许外部 POST 标记价。** 标记价只能由 OMS 和 liquidator 各自通过 gRPC 从 risk-feed 拉取。main 上这套外部 POST 子系统还在（其中校验规则要保留，见下）：`services/oms/src/mgmt/marks.rs`（校验、seq、争议、参照 DELETE）、`mgmt/server.rs` 的路由和测试、引擎里的 `set_mark_price`/`MarkState`/过期判断（`libs/domain/src/risk/engine`）、README "Mark prices"。**用户同日裁决：过期阈值、首个标记价跳变校验、争议处理（`dispute_mark`）、3 帖确认这些保护规则全部保留**，由 OMS 对 gRPC 收到的标记价照样执行；要去掉的只是外部 POST 这条入口（路由、HTTP 处理、`DELETE` 参照的 HTTP 入口要换成什么运维入口没定）。**标记价由 risk-feed 产生：用各大交易所的价格加上我们自己的价格加权计算。**
- **未定：** 权重怎么定；某个来源价格过期或离群时怎么处理（在 risk-feed 一侧剔除还是由 OMS 校验）；gRPC 流里「一帖」和「同源序号」对应什么（原来每帖带 source 和 seq，3 帖确认和防重放依赖它）；运维手动重置参照（原来 `DELETE /mgmt/v1/mark-prices/:symbol/reference`）改走哪个入口（管理路线是 HTTP，管理端口，带 token）。tonic 基于 tokio，OMS 工作线程不能直接用 tokio 同步原语，需要辅助运行时加无锁队列交给工作线程。
- **已找到的 tokio 广播：** 分支里 `libs/domain/src/risk/engine/mod.rs:12` 的 `mark_notices`（`tokio::sync::broadcast::Sender`）、`liquidation.rs:334` 的 `subscribe_mark_notices`、`services/oms/src/runtime/liquidator_link.rs:164` 的接收端。评审子代理没提到，是评审遗漏。
- **相关代码版本：** feat/liquidator 337938e（改动之前）。
- **第二次评审（87a9004，2026-12-13，报告 `docs/reviews/2026-12-13-feat-liquidator-review-2.md`，未编译未运行，我未逐条复核）：** 热路径变干净（tokio 广播、`liq-mark` 线程、Aeron 标记流、POST 入口都已删）；但阻塞两项：B1 保护规则（跳变校验、3 帖确认、seq 防重放、争议、重置参照）整体丢失且没有迁到 gRPC 接收处，争议在同一回调里立刻解除形同虚设，一帧错价（如 BTC=1）直接触发强平；B2 过期阈值被钳到 500 ms，feed 断开 500 ms 后强平就停，与「强平沿用最后标记价」相反，协议也没有价格时间戳。risk-feed 目前只是读文件的夹具。liquidator 侧用 `crossbeam_channel::bounded(1024)` 加 `try_recv`，主线程上有 prost 的堆分配，需要用户裁定是否接受。OMS 侧辅助线程直接调 `set_mark_price_at`，与工作线程争 DashMap 分片锁，对下单 p99 的影响未测。
- **用户决定（2026-12-13）：** 标记价从辅助线程到工作线程，改成「辅助线程写原子快照、工作线程轮询读」（每合约两个原子变量：价格 `AtomicI64` 和打包了时间戳、epoch、标志位的 `AtomicU64`，预分配固定数组，按币对序号索引，不用 seqlock；liquidator 同样，替代 `crossbeam_channel` 加 `try_recv`；OMS 不再让辅助线程直接调 `set_mark_price_at` 去争 DashMap 分片锁）。给 codex 的修改说明：`docs/reviews/2026-12-13-liquidator-fix-brief.md`。
- **第三次评审（ca6625e，2026-12-13，报告 `docs/reviews/2026-12-13-feat-liquidator-review-3.md`，编译通过、单元测试通过，PG/Aeron/88 的测试未运行）：** 结论「修完指定项后可以合并」，直接合并不行。保护规则（M1）和断线语义（M2）、全仓 ADL 结算价（I4）、孤立案子过期（I3）已修好；M3、M4、I1、I2、I7、I8 没动。阻塞：N-B1 OMS 投影任务仍写工作线程用的 DashMap（`mgmt/marks.rs:240` 的 `apply_feed_projection → apply_mark`，每次对每个持有者写 positions、accounts，并分配 Vec，`update_external_admission` 每 10 ms 全表迭代），88 对比只用了极少持有者；N-B2 M3、M4 没做却没有护栏（`liquidator_link.rs:631-638`），应在 ADL 开关打开而没有提交方时拒绝启动。合并前必须做：处理 N-B1 并在 88 上用 1 万、10 万、100 万持有者三档量下单 p99；加 ADL 护栏；在 88 上对最终 HEAD 跑完整测试集和 main 对分支的 p99 对比；跑被忽略的 `overloaded_forced_ioc_keeps_its_place_across_handoff` 和 PG 相关测试；补全仓腿资金守恒测试；合并说明写明 risk-feed 仅夹具及未做的项。与 main 没有语义冲突；`matcher-redpanda-replication.md` 里「拒单 system_busy」要补强平 IOC 例外的交叉引用。
- **下一步：** codex 处理 N-B1、N-B2 后再评审；gRPC 拉取就位后，删除 main 上的外部 POST 入口（保留校验逻辑并迁到 gRPC 接收处，等用户确认时机）。

## P-018 移除 OMS crate 里旧的 desk-server（单进程柜台）模式
- **状态：** 未决（用户 2026-12-13 要求记录，没排期）
- **时间：** 2026-12-13
- **内容：** `services/oms` 有两个可执行文件，都调用 `runtime::run`：`oms`（传网关配置，拆分模式，只经 `gateway_link` 和网关通信，不开 WebSocket、不推行情）和 `desk-server`（不传配置，旧的单进程柜台，带 REST/WebSocket 入口和行情推送）。拆分之后 `desk-server` 模式及其代码该不该删，没有定。
- **背景：** 只属于旧模式的代码：`conn/`（`read_actor.rs`、`write_actor.rs`）、`entry/ws`、`entry/rest/market.rs`、`MarketFanout`、`market_data_broadcaster`（拆分模式下 `MARKET_DATA_BROADCASTER` 默认关，`run` 在启动网关链路后直接返回，走不到这些）。两种模式共用 `runtime/mod.rs` 里的一个很长的 `run`（5000+ 行的文件），删除时要小心分开。我之前把这些代码误说成「OMS 给 WebSocket 客户端推行情」，是错的，已更正。
- **相关代码版本：** main 75115e8（`services/oms/src/bin/desk_server.rs`、`runtime/mod.rs`）。
- **下一步：** 用户决定是否删除；删除前先确认测试里（如 `test-suite` 中的旧柜台测试）还有多少依赖它。

## P-020 带 liquidator 时下单 p50 多约 25 µs，原因未查清（2026-12-14）
- 状态：未决。
- 内容：100 万持仓者、i30、88：只种数据 p50 约 101–104 µs；加上 risk-feed + liquidator 后约 127 µs（两次独立运行都是）。每 50 ms 行情变动的额外代价（第一次测到 +36 µs）第二次复测没出现（130 µs），判定为噪声。夹具 CPU 很小，绑核无变化。
- 背景：嫌疑（未验证）：挂了 liquidator 后 OMS 在下单路径上经 Aeron IPC 向它发布订单/持仓状态。n=3。
- 相关代码版本：分支 fix/liquidator-blockers，报告 docs/perf/2026-12-13-liquidator-lazy-valuation-end-to-end.md。
- 2026-12-14 实测：关掉 liq-state 扫描（实验构建）后 p50 122→113 µs，扫描只占约 9 µs；剩余约 12–16 µs（113 对只种数据的约 100）未解释，嫌疑：liquidator 进程、命令通道、每单懒估值读 feed 槽位。纠正之前「状态在下单路径上发布」的说法：它是独立线程，不在下单路径上。
- 下一步：拆剩余部分（liquidator 进程/命令通道/每单读槽位各自开关）。
- 此前的说法「行情变动让 p50 多 36 µs」已更正。

- 2026-12-14 更新（修正）：去掉 liq-state 后（fix/liquidator-blockers 96edb0f，88，100 万持仓者，seed/still 各 3 轮，等 liquidator 读库完成后再测）：still−seed 中位 **+5 µs**（之前 +26 µs），p99 持平。剩下约 5 µs 不再追。中途两次无效数据（启动时读库不收帧造成回压；current-thread 运行时导致 liquidator 没起来）已修，详见 docs/perf/2026-12-13-liquidator-lazy-valuation-end-to-end.md 末节。

## P-021 liq-state 线程全量扫描持仓再发给 liquidator，设计不合理（2026-12-14）——已按「库基线 + 持久化事件」改完并验证（fix/liquidator-blockers 96edb0f：88 全集 1192/0，冒烟 9 场景，百万持仓者 still−seed +5 µs），待最终评审与用户决定合并
- 状态：未决（等用户决定是否让 codex 改；对照实验结果见 P-020）。
- 内容：`services/oms/src/runtime/liquidator_link.rs` 的 `start_shadow` 起常驻线程 `liq-state`：每轮遍历全部持仓者（取 key、排序、逐个加用户锁取快照、经 Aeron 发出），一轮结束后歇 100 ms。100 万持仓者时一轮要几秒，数据对强平判断来说太旧，且与下单线程抢表、缓存、内存带宽。
- 背景：用户 2026-12-14 的意见：与其周期全量发布，不如 liquidator 启动时读库，之后监听 OMS 的增量。注意点：库由 PG 写入进程异步写、落后于 OMS 内存，增量要带序号从库里对应序号接上，序号断档就重新拉快照。
- 相关代码版本：分支 fix/liquidator-blockers（来自 codex 的 feat/liquidator）。
- 下一步：用户决定；若改，设计增量事件格式、序号与补快照流程，再与现有 shadow 比对期的用法合并考虑。

## P-022 liquidator 读不到逐仓/全仓模式的变更（2026-12-14）
- 状态：未决（设计取舍，等用户定）。
- 内容：liquidator 启动时从库读 `isolated_margin_markets`，之后模式切换不是持久化事件，不会更新；运行中切换要重启 liquidator 才生效。
- 背景：旧的全量扫描会带上模式；改成「库基线 + 持久化事件」后事件里没有模式字段。
- 代码版本：fix/liquidator-blockers 307c835。
- 下一步：要么模式切换也发持久化事件（OMS+pg-writer 都要改），要么写进运维文档「切模式后重启 liquidator」。

## P-023 冒烟场景 adl-loss 超时：risk-feed 标记价没到 OMS 1（2026-12-14）
- 状态：未决，旧问题。
- 内容：`OMS_SMOKE_LIQUIDATOR=adl-loss` 在 `wait_for(mark_applied…)` 超时；改动前的构建（lbr7）同样失败，所以与去掉 liq-state 无关。其余场景（1、isolated、no-liquidity、partial、cancel-first、burst、adl-stale-owner、adl-price、adl-prepare）在 88 上通过。
- 背景：该场景首个标记价是 90（其余 100/110），OMS 1 日志无任何标记价相关输出。
- 代码版本：307c835（旧构建 621dccad 也失败）。
- 下一步：查 OMS 1 为何不接受 90 的首个标记价（怀疑首跳带宽或 risk-feed 对 OMS 1 的推送）。

## 已解决

### P-024 liquidator 看不到的 OMS 状态变化（最终评审发现，2026-12-14）
- 状态：已解决（2026-12-15，基于 954191b 的 fix/p024-liquidator）。
- 内容：(1) 资金费率结算（gateway_link apply_delta_in_memory）改了 OMS 内存里的现金，不发持久化帧，闲置持仓者的现金在 liquidator 里滞后，直到该账户下次变动或重启读库（库里 pg-writer 会写）。(2) ADL 结算（liquidator_link install_receipt）改了现金/数量/版本并清掉余量，不发帧；liquidator 里这两个账户版本过期，OMS 要求版本精确匹配，之后对它们的命令会被拒，直到账户下次变动。库里 apply_adl_leg 也没更新 maintenance/bankruptcy/remainder 列。(3) OMS 重启后 risk_persist 恢复不读 remainder_* 列，库和 liquidator 仍保留旧余量，会继续对已不存在的订单提 ADL/IOC 重试。(4) 启动时只发一次静默发布者的检查（baseline_covers 只看订阅后见到过的发布者）。
- 背景：旧的全量扫描每 100 ms 重发全部账户，掩盖了这些缺口。用户裁决「liquidator 收到什么用什么」，所以没加补偿；但这几处是 OMS 根本不发。
- 代码版本：fix/liquidator-blockers（最终评审时 090289a 之后，见分支末端）。
- 原修复计划：给资金费率和 ADL 结算路径补发 risk_account/position 帧（需把持久化发布句柄传进 ADL 任务和 funding 路径，要遵守「热路径无 tokio 同步原语」规则）；apply_adl_leg 同步写新列；OMS 恢复读 remainder 列。
- 结论：资金费和 ADL 通过 Aeron stream 30 的 LiquidatorRefresh 传递当前账户状态。ADL 先发仓位变更再发账户。刷新不递增账户版本，不写账，不推进检查点。ADL 部分减仓按剩余数量重算维持保证金和破产价、清除强平余量，OMS 重启恢复仍未处理的余量。启动时逐分片核对持久化进度，空闲分片定期通报最近序号。
- 范围：仅支持 Aeron 持久化模式。升级顺序和启动检查见 [docs/ops/pg-writer-redpanda.md](ops/pg-writer-redpanda.md)。本次未改变 ADL 的生产开关或资金费结算规则。

### R-006 不做：`.published` 按确认数推算位置（原 P-004）
- **裁决：** 2026-12-13，用户：不做。
- **理由：** 收益只是主机磁盘少留几 GiB（实测 100 万条/秒下最坏多留约 3 GiB；修剪本来就只在备机存快照时按整段进行）；而 `.published` 是 WAL 修剪的安全闸门，写超前会导致备机读不到数据，风险大于收益。
- **保留的事实：** 30 万条/秒约每 10 秒更新一次，100 万条/秒下 64 秒内更新 4 次、最长间隔 41.7 s，没有卡死；持续更久是否会一直不更新没测，但正常不会持续这么高的速率。运维文档已写明 WAL 目录要多留几个段。

### R-005 不做的事：运维触发的错误不做代码防护（原 P-006、P-007、P-008）
- **裁决：** 2026-12-13，用户。Redpanda 主题保留期、主题被清空或重建、磁盘空间不足、内存不足，这类由 devops 配置或运维触发的错误，**研发不做应对方案，不做演练**。花大量精力解决它们是走错路。
- **保留的只有事实：** 运维文档里写明行为和容量估算（每条约 76 字节、Redpanda 中断时 WAL 增长速率、保留期要大于备机最长离线时间），供 devops 配置时参考。不再有「没测/待演练」的待办。

### R-004 发布者没设 `linger.ms`（原 P-015）
- **解决：** 2026-12-13。设为 0（b9158e4）。30 万条/秒下落盘到可读 p50 11.8 → 6.2 ms，p99 15.5 → 9.4 ms。

### R-003 运维文档「Redpanda 复制与故障」
- **解决：** 2026-12-13。写成 `docs/ops/matcher-redpanda-replication.md`（代码 8eab629），逐条标注【实测】/【代码】/【未验证】。

### R-001 `--redpanda --promote` 演练偶发失败
- **解决：** 2026-12-13。根因是演练里的 Redpanda 测试容器内存太小（每核 128 MiB，低于推荐的 1 GiB，压力下 OOM 崩溃），不是引擎问题。演练脚本改为每核 1 GiB（75115e8），连续 40 次通过。

### R-002 WAL 修复漏掉在途批次的竞态
- **解决：** 2026-12-13。写线程放锁后才把批次交给同步线程，fsync 失败时修复可能漏掉这一批。改为持锁时交接（47c1921）；放大窗口的测试可稳定复现并通过。

## P-019 N-B1 标记价投影随持仓者数线性变慢（2026-12-13，分支 fix/liquidator-blockers）
- 状态：2026-12-13 已修（分支 fix/liquidator-blockers，读取时现算；一轮投影约 115 ns，与持仓者数无关；88 全集 1185/0）。遗留：main 对分支的端到端 p99 对比未做（微基准在 main 上无效），见 docs/reviews/2026-12-13-liquidator-fixes-merge-note.md。原状态：已量化，未修。基准 `libs/domain/tests/mark_projection_contention.rs`（88，4 个工作线程每 10 µs 一单，投影线程每价变更重估所有持仓者）。
- 结果：一轮投影耗时 1 万持仓者 ≈1 ms、10 万 ≈76 ms、100 万 ≈1.5 s；无投影时下单 p99.9 ≈0.5 µs，有投影在 ≥10 万持仓者时 p99.9 升到 ≈5–6 ms（p99 230–494 ns 基本不变，p99.99 ≈13 ms）。
- 异常：约 1/3 的运行里工作线程和投影线程几乎停摆（ops 仅数千），原因未查清；88 当时负载 ≈3.5（桌面进程 localsearch）。需在安静机器上重测。
- 下一步：等用户定方案——(a) 工作线程读取时按原子价格槽位现算（深改风险引擎）；(b) 记作批准的例外，配上限与监控。
- 相关：ADL 护栏已修（e0ef038），资金守恒测试已加（4a735fe）。

## P-025 持久化帧用 instrument_id 之后的遗留（2026-12-14，分支 fix/liquidator-blockers）
- 状态：持仓 upsert/delete 和订单 upsert 三种帧已改用 2 字节 instrument_id（代码版本 d5fbdc4，88 全集 1196/0，被忽略的 PG/Redis/Aeron 测试、indexed_trigger 端到端、冒烟 9/9 均过）。以下未做：
  1. 成交、成交明细、撮合事件、资金费结算等其他帧仍带 16 字节 symbol 文本，没有改。
  2. 没有任何程序自动分配 `symbols.instrument_id`（迁移 050 只加列和保护触发器）；新币种要人工写入，OMS 在 SYMBOLS 里有币种没 id 时拒绝启动。需要决定谁来分配（admin 服务或迁移）。
  3. pg-writer/redis-writer 每 2 秒重载 id 表；新币种上线到重载之间到达的帧会被跳过并计数（skip 计数 payload_decode_failed / upsert_empty_string）。OMS 要求启动时已有 id，通常不会撞上，但没有专门测。
  4. 本次改动后没有重跑 100 万持仓者的性能对比（帧变小、OMS 发帧多一次小表查找，预期不增加延迟，未量化）。
- 下一步：等用户决定是否把其余帧也改成 id、以及谁来分配 id。

## P-025 补充（2026-12-14）：数据库改存 instrument_id，分三批
- 第 1 批（持仓、订单、逐仓市场）已做并在 88 验证，代码版本 fix/liquidator-blockers 的 0a219b3 之后的提交（迁移 057；全集 1197/0，冒烟 9/9）。第 2 批（trades、fills、matching_events、funding_*）、第 3 批（klines、adl_cases、engine_snapshots、exchange_config、symbols 及读取方）在做/未做。
- 更正（2026-12-14，第 2 批验证时查到根因）：第 1 批验证里「OMS 起不来」那组（fills_rows、oms_mgmt_transfer、oms_mark_prices、order_lifecycle_rows、engine_boot_as_is、chaos_gate2）在全新库上全部通过。原因是共享库里别的测试留下了没上市币种的持仓/订单，OMS 启动时拒绝（hydrate 不认未列出币种），不是代码问题。跑集成测试要用全新库（每个文件或每批一个），不要复用共享库。仍是环境问题的只有：`oms_route` 两个缺 `OMS_TEST_AERON_DIR/OMS_TEST_WS_PROBE`，`security_auth` 的 Redis 要密码。
- 第 2 批（trades、fills、matching_events、funding_*，迁移 058，帧改 id）已完成，代码版本 fix/liquidator-blockers 的 lm-state-db20 对应提交；88 冒烟 9/9，全量在全新库上通过。
- 第 3 批（klines、adl_cases、engine_snapshots、exchange_config，迁移 059，内部读写按 id，`*_readable` 视图只留给人看）已完成：88 全集 1197/0/38，忽略的 PG/混沌测试全新库逐个通过，冒烟 9/9（分支 fix/liquidator-blockers 的 1db2922）。没改的：`AdlPreparePayload` 帧里 symbol 仍是 16 字节（它决定了持久化帧 MAX_PAYLOAD 大小，改要动帧总长，放进下面的清单一起评估）；`symbols` 表本身是字典不改。
- 下一步：第 3 批做完后，另列「内部 symbol 全部换成 instrument_id」清单（引擎消息、内存 map、内部 gRPC/HTTP），按用户优先级分批。


## P-026（2026-12-14）：委托、成交、matching_events 按时间分区
- 状态：设计稿第 3 版（docs/p026-partitioning-design.md，2026-12-15），用户已逐项定：orders 分活跃/近期(<7天)/归档三层，trades/fills/matching_events 分近期/归档两层；近期与活跃表按 user_id（orders、fills，16 个）或 instrument_id（trades、matching_events，8 个）哈希，归档表按月；状态帧新增 OrderFillV3 带 user_id；挪表与状态更新同事务同 writer 分道，插入前查近期表防复活；多连接多 writer。只剩设计稿 §8 的 5 个默认值待确认，然后动代码。
- 范围：`orders`、`trades`、`fills`、`matching_events` 改成按时间范围分区。主键和唯一约束必须带分区键（如 trades 的 (instrument_id, trade_id) 要加 created_at），要先理清，不能直接加；订单要按状态更新，建议按 created_at 分区并核对热点读写。
- 背景：现在这些表都没分区；第 1–2 批已改 instrument_id，分区在其之上做。需要迁移（现有数据搬入分区表）、自动建新分区的办法（运维文档写事实，不做运维出错应对）、各写入/读取 SQL 的 ON CONFLICT 与外键核对。
- 代码版本：main 合并 fix/liquidator-blockers 之后（`git rev-parse --short HEAD`）。
- 下一步：先出设计（分区键、粒度、唯一约束怎么保持、外键与 ON CONFLICT 影响、迁移步骤），给用户确认后再做。

## P-027（2026-12-14）：内部 symbol 全部换成 instrument_id，顺序由我安排（用户已授权）
- 状态：已排序，未开始。规则：内部一律 instrument_id，symbol 只在对外出口换。
- 顺序（风险从低到高，每步单独分支/提交，各步跑 88 全集+冒烟再进下一步）：
  1. 纯内存键与内部函数签名（`(user,symbol)` map、SymbolRules 查表、风控/标记价缓存等）。不改任何线上格式，可独立升级。
  2. 进程内/同机内部 HTTP、gRPC（risk-feed 标记价、管理指令）里的 symbol 字段：改前先查是否对外，对外的保留 symbol。需写明哪些进程一起升级。
  3. liquidator↔OMS、OMS↔引擎的 Aeron 帧（AdlPreparePayload 的 16 字节 symbol、强平/ADL 命令）。改帧长度，所有进程一起升级，不可回退，README 写清。
  4. 引擎订单回报/行情帧里的 symbol：热路径，先做性能对比（同机同脚本交错）再定。
  5. 工具与测试客户端（tools/clients 等）最后跟进。
- 每步开始前先出该步的文件清单和涉及进程，再动手。
- 代码版本：main ed698d1 之后。
- P-027 第 1 步清单（2026-12-14 扫描，分支 refactor/internal-instrument-id，工作区 .worktrees/internal-ids，基于 main ed698d1/8c200ae 之后）：
  - 涉及 `[u8;16]`/pack_str/unpack_str 的文件共 88 个（libs、services、tools、test-suite）。
  - 1a RiskEngine 内存键（libs/domain/src/risk/engine/mod.rs）：`positions: (i64,[u8;16])`（26 个文件用）、`mark_prices`（7）、`symbol_position_index`（8）、`symbol_oi_lots`（5）、`mark_updated_symbols`（4）、`mark_disputes`（1）、mark_snapshot.rs 的 `by_symbol`。改为 u16 instrument_id；AdlReservation.symbol 同改（进程内）。
  - 1b OMS 内存表：exchange_config `DashMap<String,_>`、last_depth/last_ticker/last_trade_price/funding_view/trigger_books、live_market `by_symbol`、order_send publishers、market_recv last_mark_update_pub。其中对外 WS/REST 输出处再换回 symbol。
  - 1c 撮合引擎 `engines: HashMap<String,MatchingEngine>`、uid_maps、boot closes（services/matching-engine main.rs/boot.rs）。
  - 1d liquidator 内存键与 libs/storage 批处理去重键 `(i64,String)`。
  - risk-feed 当前从 `SymbolRules::try_for_symbol` 查目标合约的价格档位。P-027 第 1 步把配置解析后的内部键和规则查询切到 instrument_id，保留配置和交易所订阅的 symbol。第 2 步另行评审 `riskfeed.v1` 内部接口。
  - 1 之外保持不动：redis_store 的 hash 字段、metrics 标签、速率限制桶（本就是字符串键）。
  - 做法：先 1a（编译器带路，不改线格式），每个子步 Mac 目标测试 → 88 全集+冒烟。

## P-028 网关→OMS→撮合 分段时延打点（beacon 方案）
- 状态：已实现于分支 feat/trace-beacon（worktree .worktrees/trace-beacon），Mac 端到端已验证；88 完整测试进行中，未合并。（原状态：设计中）
- 时间：2026-12-14
- 内容：现在只有客户端量的端到端总时延；中间各段没有统计。用户裁决（2026-12-14）：不用进程内计数直方图（平均值看不出尖刺），改用 beacon 客户端+服务端，按单记检查点，能看到尖刺。
- 背景：`libs/transport/src/tracer.rs` 已有 beacon 线格式和里程碑编号，但是旧 desk-server 设计：默认关（TRACER_ENABLED），OMS 只剩 `MS_WS_ORDER_RECV` 一个调用点，其余被注释；引擎三个检查点被注释；pri-gateway 没有。旧注释记录：开启后撮合线程批耗时约 4µs→276ms（原因是 SystemTime + 无界 mpsc 发送 + 缓存行失效）。
- 2026-12-14 用户裁决：链路必须是「进入网关 → 网关写完」完整一条，不能只量 OMS↔撮合。检查点 13 点：网关 WS 收到/命令出队/Aeron 发完；OMS 收到命令/风控通过发引擎；引擎收到/撮合完成/回报发出；OMS 收回报/回复发网关完；网关收回复/交写线程/socket 写完；总段 1→13。关联方式（2026-12-14 改定）：网关收单取 REALTIME 纳秒作 trace_id（网关内 max(上一个+1,当前)），随帧带到各进程：网关↔OMS 帧头 +8 字节（VERSION 2→3，网关和 OMS 须一起升级，不可回退）；OMS→引擎放 NewOrderRequest._pad（8 字节 id + 1 字节 gateway_id，大小不变，引擎可单独升级）；引擎回报不带，OMS 内存按 order_id 取。beacon tracing_id=`网关号-id`。撤单第二阶段（CancelOrderRequest 只剩 4 字节空位）。beacon 不保留完成的链路，只给每窗口每段的分位数/max（flush_interval_secs 可调），查具体慢单需第二阶段本地原始记录。88 beacon 在 /home/alpha/work/rs/beacon，未编译未运行。
- 设计要点（待确认）：热路径只做「读单调时钟 + 写每线程 rtrb 环」（不用 mpsc、不用锁/分配）；独立线程排空后经 Aeron IPC 发 beacon；检查点按现在的拆分重画：网关收单/发出、OMS 收到/风控完成/发引擎、引擎收到/撮合完成/发回报、OMS 收回报/推网关、网关发客户端。跨机段需注明时钟误差。
- 相关代码版本：3def3c4（无未提交改动）
- 下一步：确认 beacon 服务端/客户端在本机和 88 能起；查 Aeron 帧是否有空位带 order_id 关联；出设计给用户确认后再实现；实现后在 88 对比开/关的撮合批耗时，确认不再出现 276ms 级退化。
- 进展（2026-12-14，分支 feat/trace-beacon，HEAD 90e4dfd）：13 点全部接通（网关 3、OMS 5、引擎 3 + 网关回路 3，见 README「Per-order latency tracing」）；帧头 v3 +8 字节 trace_id（网关与 OMS 须一起升级，不可回退）；NewOrderRequest._pad[1..9] 带 id；`libs/transport/src/trace.rs` 每线程 rtrb 环 + 排空线程，每点约 22 ns（Mac release）；旧 beacon 客户端改用 LEGACY_TRACER_ENABLED。Mac 用 baseline 脚本 closed-1-spin + beacon 实测：12 段+总段都有分位数和 worst_case_ref，无负时差/丢段。
- 遗留：①撤单与后续成交推送未追踪（CancelOrderRequest 只剩 4 字节空位）；②旧 `tracer.rs` 与 state.tracer 仍在（只供 liquidator 的 MS_LIQ_* 与旧 desk 路径），确认没人用后再删；③88 上未做开/关追踪器的撮合批耗时对比（旧坑 276ms）；基线脚本只能在 Mac 跑，需用 tools/perf/oms-order-path 的脚本接 beacon；④多网关时 TRACER_INSTANCE_ID 须各不相同；⑤`scripts/run_gateway_oms_baseline.py` 原本写死 instrument_id=65535（迁移已禁），已改为沿用迁移给的 1；⑥Mac 磁盘曾写满（cargo incremental 8.4G + docker build cache 20G，已清）。
- 88 开关对比（2026-12-15，pre/troff/tron 交错 4 轮，beacon 绑 31 核）：追踪关与改动前延迟、吞吐差在 ±2% 内（p50）；追踪开 p50 +6%（低负载 38.7→41.0µs）到 +24%（c8-i30），吞吐 −2%~−6%；尾部噪声大（他租户占用，36 格重跑）。c8-i12 已过载不可比。未量引擎内撮合批耗时；追踪开额外成本多半来自排空线程+Aeron 发往 beacon（推断，未单独验证）。结论：默认关，开启用于抽样/排查。
- 下一步（可选）：找吞吐拐点（c8-i16 与 c8-i12 之间加档）；量引擎撮合批耗时；压低排空线程开销。

- P-027 第 1a 步（2026-12-15，分支 refactor/internal-instrument-id，工作区 .worktrees/internal-ids，提交 19a36bf、811e25a、5d38b73）：RiskEngine 的 positions/mark_prices/symbol_position_index/symbol_oi_lots/mark_updated_symbols/mark_disputes 全改 u16 instrument_id；AdlReservation、PositionRiskState、LiquidationEvent 字段改名 instrument_id；FeedMarks 只存 id 集合；OMS 在引擎边界用 `instruments::id_of`（改为二分查找）、需要符号时用 `symbol_bytes/symbol_string`；mgmt/marks.rs 启动时核对 catalog id 与 instrument 表一致，不一致拒绝启动。Mac：domain 187 测试、OMS lib 231 测试通过，整个工作区含测试/示例编译通过。**未做**：88 全集+冒烟（88 正在跑拐点测试，不能同时跑）；1b OMS 内存表、1c 引擎、1d liquidator 未开始。已知：OMS 里很多地方仍是 symbol 字节再转 id，1b 会把转换继续往外推。


## P-028 追加（2026-12-15）：成交场景压测未得到干净数据
- 状态：未决
- 现象：88 上 CROSS=1（成交）扫 20/14/10µs，追踪关/开各 3 轮，18 格全部 passed=False；20µs 档已拒单 5%（约 4 万/80 万），14µs 档 22%，10µs 档约 35%；14µs 起 ack p50 达 50–90ms（饱和）。
- 未查清：拒单原因（疑过载或保证金/排队，未看日志）；passed=False 是否只因 pg-writer 未排空（脚本需 CROSS_DRAIN，未设）；追踪全量时 beacon 过载（Trace evicted 15.9 万）。
- 背景：构建 = 追踪全量（抽样 10% 和 128M term 的 aa6004e 之前），head=关、headon=开。
- 代码版本：main aa6004e（压测用的是此前的构建）。
- 下一步：成交场景改用更低压力档（40/30/25µs）+ 设 CROSS_DRAIN，用 aa6004e 构建重测追踪开/关；先看拒单日志。

## P-029（2026-12-15）：成交场景下 PG 写入跟不上、14µs 起 OMS 过载（暂缓优化）
- 状态：暂缓（用户裁决：目前真实数据流不会这么大，先做功能性/正确性，以后再优化）
- 现象（88，单币对、1 网关、1 OMS 分片、1 引擎、8 连接、成交单开环定速、追踪关；绑核同 P-028）：
  - 20µs 档（约 22 万单/秒）：默认持久化队列（100 万帧）下被拒 5%（OMS 准入闸门回 system_busy），first update p99 100–120ms；队列开到 800 万帧后 0 拒单、p99 约 20ms，p50 不变（约 1ms）。
  - 14µs、10µs 档：队列开到 8 倍仍拒 16%–27%，ack p50 固定约 65ms，峰值在途约 3 万单。拒单来自 AeronCmd 发单环（65536 槽）推入失败，不是持久化闸门。
  - 引擎每批平均 1–3µs，不是瓶颈。
  - PG 排空用时固定约 26 秒（与队列大小无关），持续写入速率远低于落库帧产生速率。
- 未验证的推断：14µs 档瓶颈是 OMS return 工作线程的成交结算，其中 12、14 号核不是隔离核；return-recv 在任一 return 队列（4096）满时空转，反压到引擎和发单环。PG 慢的原因（索引、UPDATE、行锁、PG 容器未绑核）也未测。
- 已纠正的误会：run_v2 的 `passed` 按挂单场景写死（成交数须为 0），成交场景永远 False；FINAL_SQL 里有过时的 `f.symbol`；成交压测要设 CROSS_DRAIN，否则 pg-writer 被提前停。
- 相关代码版本：main aa6004e（压测用的是追踪全量的旧构建 head/headon，aa6004e 之前）。
- 下一步（以后）：给压测 PG 开 pg_stat_statements 找最贵语句；pg-writer 加每批条数/耗时日志；对比 PG_WRITER_BATCH 1000/5000/10000、PG_WRITER_PARALLEL 4/8/16；return 线程放隔离核/逐线程 CPU 采样；评估是否加大 PERSIST_QUEUE_CAP（需权衡 OMS 崩溃丢未落库帧）；COPY+暂存表、synchronous_commit=off 仅作诊断（生产不用，持久化帧不能丢）。

## P-027 追加（2026-12-15）：步骤 1a 在 88 上验证通过，等用户决定合并
- 状态：等用户决定是否合并 refactor/internal-instrument-id（4 个提交，基于 main 53d7223）。
- 验证：88 全集（并行 runner -j 8，分支最终 HEAD 5cb7f37）1237 通过 / 0 失败 / 34 忽略 / 0 跳过，97 个程序，277 s。
- 过程：第一次全集因 88 根盘写满（global-target 堆到 71G）作废；第二次 4 个失败，根因：oms_mark_prices 的伪造标记价目录把 BTC_USDT 写成 65535（与库里的 1 不一致，被新加的启动检查拒绝）、redis_hydrate 的种子 SQL 仍写币对名（早于本分支就坏）、chaos_gate2_writers 的 W3CHAOS 编号与库里的 symbols 表对不上。均为测试夹具问题，已在 5cb7f37 修复。
- 教训见 docs/mistakes.md M-012、M-015（磁盘、共用 cargo 输出目录的对照无效）。
- 下一步：用户批准后合并到 main（本地，不推送）；之后做步骤 1b（OMS 内存表）。

- 2026-12-15 用户批准，步骤 1a 已快进合并到 main（HEAD 1988eef，未推送）；工作树和分支已删除。下一步：步骤 1b（OMS 内存表）。

- 2026-12-15 P-026：设计稿 §8 的 5 个默认值（归档表按月、挪表每分钟每批几千行、活跃表也 16 个哈希分区、closed_at 取 pg-writer 应用终态时的 NOW()、成交类 7 天按 created_at）用户已确认。设计全部定稿，未动代码；下一步：用户说开工后开分支实施（迁移 059、写入、读取约 54 处、OrderFillV3）。

- 2026-12-15 P-026 实施（分支 feat/p026-tiered-tables，代码版本 d33c00d，未合并）：已完成——删除 OMS 独立引擎/直写 PG 路径（8d7e33c，同时删 legacy/exchange-server 与 Dockerfile）；迁移 060 建分层表、061 搬数据+旧名改视图+INSTEAD OF 触发器（919c4de、1bf9d4d）；OrderFillV3（d2ebedd、a17fd14）；pg-writer 写分层表+挪表+防复活+停放（1bf9d4d）；归档任务 PG_ARCHIVE_*（704c8a7）；读取侧活跃订单读 orders_active_readable；OMS 发 V3（d33c00d）；README 写了升级/回退顺序。验证：Mac 自起 PG 容器上 OMS lib 228 过、相关集成测试过；88 全集运行中（见下条）。
  - 待办/未验证：①88 全集结果；②88 写入压测（PG_WRITER_PARALLEL 4/8/16，分层前后对比）**尚未做**，不能声称性能无回退；③`*_old` 旧表保留未删，何时删由运维定；④归档表不在防复活检查范围（假设重放窗口≪7 天，见设计稿 §4）；⑤orders 视图上的 INSTEAD OF 触发器只覆盖 insert/update/delete 的常见用法，视图不支持 `ON CONFLICT`（query_service 夹具已改）；⑥admissions 启动加载去重 client_order_id 读全部三层（`orders_readable`），历史多时偏慢，未测。

- 2026-12-15 P-026 88 全集（TPAR -j 8，分支 252586c）：第一次 d33c00d 1243 过/1 败（query-service 的执行计划断言写死旧索引名，已修）；第二次 252586c 1243 过/1 败（soak_engine：发布端 BackPressured 超时，0 跳过）。soak_engine 单独连跑 4 次全过，只在整套 -j 8 负载下出现一次；第一次整套里它是过的。**根因未查清**（记忆里它在 main 上整套下也出现过同类失败），不能说已解决。下一步：①查 soak_engine 在并行负载下发布端被反压的原因；②88 写入压测（分层前后）未做。

- 2026-12-15 P-026 soak_engine 并行下 BackPressured 排查（代码版本 85efead，88，测试加了仅 88 副本的 futex/syscall 取证）：失败那次现场——引擎只有主线程（ep_poll）和撮合线程（futex_do_wait，状态 S，CPU 累计 ~2 s），发布端在第 ~174k 单、测试开始后约 3.6 s 起连续 5 s 被反压；引擎日志为空。已排除：①快照 block_on 写 PG（间隔 10 s，时间对不上）；②CPU 争抢（28 个空转进程，6 轮全过）；③根盘 fsync 压力（16 个 dsync 写盘进程，5 轮全过）；④分层表改动（soak 不经过订单表，且 d33c00d 整套里它是过的）。整套 -j 8 带取证再跑 4 次全绿 1244/0/0 跳过——**没能复现，根因仍未查清**。仅有的线索：测试用 Java ArchivingMediaDriver，file.sync.level=2，归档目录在根盘；怀疑是归档录制落后使 IPC 发布限流（引擎空闲睡眠与此相符），未证实。下一步：失败时抓归档录制位置与发布位置、驱动进程状态；或在测试里把 5 s 超时失败时多打这两项再等下一次自然失败。

- 2026-12-15 用户裁决：P-026 的 88 写入压测（PG_WRITER_PARALLEL 4/8/16、分层前后对比）**不做了**。原因：OMS 将改为支持写 Redpanda（另一个 agent 在做），届时测试那条通道，预期吞吐大得多。P-026 分层表的写入性能因此没有实测数据，不得声称无回退或有提升。下一步：Redpanda 通道落地后，由我按完整环境说明（M-001~003）做压测。

- 2026-12-15 P-026 合并 main（含 OMS/pg-writer Redpanda 通道）后验证（分支 614b6c2）：①合并后编译缺口：PersistKind::group() 未含 OrderFillV3，已补并加测试（6f157a9）；②88 整套 -j 8：1248 过/0 败/0 跳过（此次 soak_engine 未失败）；③88 成交冒烟（scripts/run_gateway_oms_smoke.py，WS_PROBE_TRADES=1，预热 100+计量 1000，双网关双 OMS 单撮合，release 二进制，同机 PG/引擎/pg-writer）分别用 Aeron 和 Redpanda（88 上自起单节点单副本 v24.3.7，4 topic×2 分区，batch_frames 128）各跑一次：都通过——1100 笔成交、2200 笔已成交订单双边、资金与仓位核对，新增断言「已完成订单全在 orders_recent、orders_active 无终态订单」也通过；Redpanda 组 lag 全 0。**这是功能验证，不是性能测试**：未绑核、样本小、单副本，时延不可比较。未测：OMS 被杀后的尾部丢失、pg-writer 积压追赶吞吐（分层表写入）、3 副本、Mac 上用户自己的 3 节点集群（19092/29092/39092，未动）。下一步：积压追赶吞吐 + 杀进程故障测试。

- 2026-12-15 P-026 / Redpanda 通道：88 上 3 副本集群的积压追赶与 kill -9 pg-writer 测试已做（614b6c2，详见 docs/perf/2026-12-15-p026-redpanda-catchup.md）：10 万笔成交积压（约 109 万条记录）追平 13–19 s（5.2k–7.6k 笔/秒），瓶颈是绑了 2 个线程的 PG；kill -9 pg-writer 后精确无丢无重。**未测**：杀 OMS（尾部丢失）、杀 broker、与分层前对比、长稳。

- 2026-12-15 P-026 已快进合并到 main 并推送（43eba7d）；工作树和分支已删除。**部署**：先升级 pg-writer 和 redis-writer，最后升级 OMS（OrderFillV3，kind 20）；迁移 060/061 不可原地回退，旧表留作 `*_old`。**仍未决**：分层表写入性能无实测对比；soak_engine 整套并行偶发反压根因未查清；Redpanda 通道杀 OMS/杀 broker 未测。
