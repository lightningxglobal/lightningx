# feat/liquidator 第二轮评审（337938e → 87a9004，单提交 "pull marks over gRPC"）

方式：只读，`git diff 337938e feat/liquidator` 加 `git archive` 解出的副本（/private/tmp/claude-501/s/064410489096/scratchpad/src）。**未编译、未运行任何测试**。行号指 87a9004 的内容。不涉及工作树里未提交的改动。

## 总体判断

- **热路径硬规则：比上一轮明显变好。** tokio 广播 `mark_notices`、`liq-mark` 线程、Aeron 标记价流（90_002）、OMS `MgmtCommand::MarkPrice` 全部删除（全仓库 grep `mark_notices` 无结果）。工作线程上没有发现新的 tokio 原语。仍有两处灰色地带（见「热路径检查」）。
- **已定结论 2（保护规则全部保留）：没有做到，是本轮最大问题。** POST 路径上的所有保护都随 `marks.rs`/`server.rs` 删掉了，gRPC 接收处一条都没迁。测试也一并删了。
- **能否合并：不能。** 阻塞项 B1（保护规则丢失）和 B2（断线语义与「强平沿用最后标记价」相反）必须先解决。另外 risk-feed 目前只有读文件的测试夹具，没有真正的标记价生产者。
- I4（全仓 ADL 用单仓位破产价）：本提交未改，仍未修。B1/B2（上轮）及 I1–I3、I5–I8：本提交未动，仍成立；I5 第 3 点见本轮 I-b，略有加重。

---

## 阻塞

### B1. POST 时代的全部标记价保护规则丢失，gRPC 来的价格直接生效

依据：
- 旧 `services/oms/src/mgmt/marks.rs`（414 行）里的 `check()`：`MARK_MAX_JUMP_BPS` 带宽、`MARK_FIRST_JUMP_BPS`（对照 `engine.mark_anchor_ticks`）、3 帖确认（`CONFIRM_POSTS`、同源 seq 递增 `run_seqs`、`MARK_CONFIRM_MIN_MS`、`MARK_CONFIRM_MAX_BPS`）、seq 防重放（`seqs`/`MAX_SEQ`）、运维 `released`（`DELETE /mgmt/v1/mark-prices/:symbol/reference`）。新 `marks.rs`（131 行）只剩 `mark_stale_ms`、`all_fresh`、`get_marks`、`start_mark_feed`。
- 全仓库 grep：`MARK_FIRST_JUMP_BPS`、`MARK_MAX_JUMP_BPS`、`MARK_CONFIRM_*` 只在文档里被删，代码里零引用；`mark_anchor_ticks` 只剩 `libs/domain/.../transfer_tests.rs` 在调用；`release_reference` 路由已删（`server.rs:271` 只剩 GET）。
- `server.rs` 的全部 POST 测试（约 9 个：anchor、follow、repeat、confirm_time、huge_move/release、drop_run、seq、stale）和 `queue.rs` 的 `a_posted_mark_revalues_holders_on_the_worker` 都被删，没有等价替换。`server.rs:40` 新增的 `mark_management_route_is_read_only` 只验证 POST 被拒。

逐项核对：

| 规则 | 现状 |
|---|---|
| 过期阈值 | 保留，且被收紧：`set_mark_stale_after_ms(min(MARK_STALE_MS, 500ms))`（`marks.rs:68`）。见 B2。 |
| 首帖/参照过期后跳变校验 | **丢失**。`start_mark_feed` 不读锚价。OMS 重启后 feed 第一帧给多少就用多少。 |
| 稳态跳变带 `MARK_MAX_JUMP_BPS` | **丢失**（任何 tick 的变动都直接 `set_mark_price_at`）。 |
| 3 帖确认 | **丢失**。 |
| 争议 `dispute_mark` | **形同虚设**。只在「RPC 失败/snapshot」时调用（`marks.rs:96,108`），随后同一回调内对每个价格 `epoch 取→set→clear`（`marks.rs:116-121`）立刻解除。「带当前 epoch 的标记价才解除」在字面上成立，但不再有价格偏离触发争议，也没有任何条件阻止解除。 |
| 运维重置参照 | **丢失**（路由和 `released` 都没了）。因为带宽本身没了，所以现在无需重置——但这恰恰说明保护没了。 |
| seq / source 防重放 | **丢失**。gRPC 里 `MarkPrice.sequence` 是服务端为每条更新编的游标（fixture 里 = 文件下标+1），**没有 source**。两个消费者（`lib.rs:poll_prices`、`marks.rs`、liquidator `main.rs`）都完全不读 `quote.sequence`，也不检测乱序/重复/跳号。 |

触发场景：
1. risk-feed 上游出一帧错价（交易所闪崩/聚合 bug，或配置了错误 fixture），一帧 `BTC=1 美元`：OMS 在同一次回调里 `set_mark_price_at`（`marks.rs:116`）→ 所有 BTC 持有者浮亏重算 → 10ms 风险 tick 与 liquidator（`main.rs:215` 直接 `liquidate_on_mark`）立刻对满仓位强平。旧规则下这一帧是 `out_of_band`，会进入争议并要 3 帖确认。
2. OMS 重启后第一帧（无前值）：旧规则对照 `mark_anchor_ticks`，新规则不校验。
3. 服务端回退/乱序（见 I-c）：客户端按到达顺序应用，无法拒绝旧价格。

建议：把校验迁到 OMS 消费处与 liquidator 共同依赖的一个纯函数（放 `libs/domain`，带原有的状态机和原有测试一起搬），OMS 在 `start_mark_feed` 里调用它再 `set_mark_price_at`；`MarkPrice` 加 `source`（或服务端实例 epoch）和单调 `seq`，客户端据此做防重放和确认计数；恢复 `DELETE /mgmt/v1/mark-prices/{symbol}/reference`（HTTP 管理口加 token）。liquidator 侧也要有等价的跳变保护（它现在完全无保护，且自己直接触发强平）。**迁移原有 server.rs 的测试到纯函数单测**，不要靠集成测试补。

### B2. 断线/过期语义与已定结论「强平沿用最后标记价」相反，且 500ms 租约过紧

依据：
- `marks.rs:68`：engine 过期阈值被钳到 ≤500ms。`liquidation_mark_ticks`（`liquidation.rs:347`）对 `Posted` 且过期的标记返回 `None`。`liquidator_link.rs:33` 的快照用它填 `mark_ticks`，所以 feed 断 500ms 后，所有 OMS 发往 liquidator 的仓位都是 `mark_ticks=None`。`runtime/mod.rs:5609` 的日志和注释（「liquidation keeps using the last mark」）因此失真。
- liquidator 自己：`DirectMarks::fresh`（`main.rs:265`）要求 `received` 距现在 <500ms；否则 `main.rs:228-244` 清空价格、`outbound.clear()`、`output.clear_pending()`，停止发强平命令。
- OMS 触发单与资金费：`runtime/mod.rs:5016, 5934` 改用 `liquidation_mark_ticks`（含过期与争议判定），断线即停。
- README（根）自己写「An unavailable quote blocks liquidator decisions and the OMS recheck」，与已定结论相反。

触发场景：
1. risk-feed 重启或一次 RPC 超时（`poll_prices` 的 `timeout(500ms)`）：OMS 对该次 `None` 回调把所有 symbol 置争议（`marks.rs:94-100`）；争议期间转出被拒，强平快照 `mark_ticks=None`。行情剧烈波动时恰好是最需要强平的时候。
2. liquidator 主循环被一次 O(N) `Sweep` 处理占住 >500ms（I1/I5 已指出可能）：`received.elapsed() >= QUOTE_LEASE`（`main.rs:181`）会把刚收到的合法响应当作过期丢弃，`snapshot_needed=true`，并清掉已排队的强平命令（强平不能丢，这些命令要等下一轮完整 sweep ≥100ms 才会重新生成）。**租约是用「消费者处理」时间戳衡量的，不是服务端的价格时间**。
3. 反方向：risk-feed 的上游（交易所聚合）挂了但 risk-feed 进程活着继续返回旧价格：`refresh_mark_observation`（`liquidation.rs:~331`）每 10ms 把 `at` 刷成「收到响应的时刻」，旧价被永远当作新鲜。协议里没有价格 as-of 时间戳，也没有「该价已过期」标志（只有零价）。

建议：
- 过期只影响转出/下单准入，强平沿用最后标记价，与已定结论一致：`liquidation_mark_ticks` 不要对强平路径施加 posted 过期判定，或给强平单独一个宽阈值；liquidator 断线时保留最后价并报警，不要清命令队列。
- 协议加 `as_of_unix_ms`（由 risk-feed 给出，来自它自己的上游）和服务端 `epoch`/实例 id；新鲜度用它判定，消费者只负责「连得上」。
- 租约用可配置值，且不要用消费者处理耗时去推翻刚到的响应。

---

## 重要

### I-a. risk-feed 不是生产服务：只有读文件的测试夹具，没有标记价计算，也不是流

依据：`services/risk-feed/src/lib.rs:23-75`、`main.rs:7`（`RISK_FEED_TEST_MARKS_FILE` 必填）、README 第一行 "Test risk-feed"。
- 已定结论 1 说标记价由 risk-feed 用各大交易所价格加自家价格加权算出，本提交没有实现，也没有对应设计占位（权重、数据源、来源异常处理）。
- 服务端每个 RPC（OMS 每分片、liquidator 各 100 次/秒）都 `tokio::fs::read` + JSON 解析整个文件。
- 是 unary 轮询（间隔 `sleep(10ms)`）而不是流式订阅：没有背压问题（服务端不缓冲、不会被慢消费者拖住），代价是最坏 ≈10ms+RTT 的延迟和固定 100 qps/消费者。请确认这是有意选择。
- `sequence` 是「fixture 数组长度」，不是持久序列；没有实例 epoch。若文件被替换为更长的不同内容，客户端的游标会静默漏掉前一段（README 自己承认「start clients at cursor zero」）；若变短则触发 snapshot。没有「重启/回退」的检测，也没有跳号检测。
- 建议：在合并说明里明确「risk-feed 当前仅测试夹具」；生产版需要 as_of、实例 epoch、per-mark source/seq、去除每请求读盘。

### I-b. 标记价到达处新增了 O(N) 工作，加重 I5

- liquidator `main.rs:87-92`：任何价格变动置 `adl_dirty`，下一个 Sweep 完成时调用 `refresh_adl_marks`（`roster.rs` 新增），对整个 `complete` 里的**每个账户**做 `index.remove` + 改 mark + `index.insert`。价格持续变动时（10ms 一轮）等于每次 sweep 都全量重建 ADL 索引，在 liquidator 单线程循环里。`complete_with_feed` 还对所有 `pending` 账户的所有仓位重写 `mark_ticks`。设计上本应是 O(受影响档位)，这里 ADL 路径回到全量。（强平触发路径本身仍是 `liquidate_on_mark`→交叉索引，未见回退，但**未验证**其常数，需用集中触发压测。）
- OMS `apply_mark`（`liquidation.rs:~432`）对每个更新仍 O(持有者)，且堆分配 `Vec<i64>`；现在跑在 `oms-mark-feed` 辅助线程里（以前在 worker 0）。好处：不再占 worker 0；代价：与所有工作线程并发争用 DashMap 分片写锁，且与订单处理不再串行。一个 snapshot 回包带 N 个 symbol，或一次 delta 里同 symbol 多次更新（见 `grpc_marks.rs` 的 0/85/100 序列）会重复做 O(持有者) 全量重算，中间状态（0 价）未检查就先 `valid.remove`，但对非零中间价会逐个 apply。建议同一回包内对同 symbol 只取最后值。

### I-c. 断线重连与时序细节

- `poll_prices`（`lib.rs:97-129`）：失败后 `sequence=0`、下一次请求 snapshot；这点正确。但 `connect_lazy`+`timeout(500ms)` 意味着 risk-feed 未启动时 OMS/liquidator 均能启动（好），转出被拒（`no_mark_price`），liquidator 不发强平。这是预期行为之一，但与 B2 一并需要显式决定。
- 回调内部做 O(holders) 阻塞工作（`block_on` 里的 `FnMut` 同步回调），工作期间 gRPC 连接保活/下一次轮询推迟，计入租约。
- `received` 在响应到达后立刻取值，但 liquidator 的处理在另一线程经 `crossbeam_channel::bounded(1024)` 过来；`send` 在满时会**阻塞辅助线程**（只阻塞辅助线程，不影响工作线程，可以接受），但此时积压的是陈旧价，消费者逐个重放历史响应而不是只取最新（`while let Ok(..) = feed.try_recv()`），回放期间会逐个触发 `liquidate_on_mark`。建议满时丢旧只留最新，并且注意 snapshot 语义。

### I-d. 未配置 URL 时 OMS 静默没有标记价

`marks.rs:66-68`：`RISK_FEED_GRPC_URL` 缺失即 `return Ok(())`。同时 `market_recv.rs` 在 OMS 模式不再用深度算标记价。结果：OMS 模式下漏配环境变量 = 永远没有标记价（转出全拒、触发单/资金费不跑），启动无任何警告。`runtime/mod.rs:5490` 只在存在外部强平传输时才强制要求。另外 `oms_shard == None` 的 OMS（`4224`）完全不会启动 feed（调用在 `if let Some((shard,count)) = oms_shard` 内）。建议：OMS 模式下缺 URL 直接启动失败或至少 `error!`；feed 启动移出 shard 分支。

---

## 次要

- `liquidator main.rs:273`：`RISK_FEED_GRPC_URL` 对所有 liquidator 启动模式都是必填（`env::var(..)?`），包括仅记录/影子模式，会让已有部署脚本启动失败。是否有意，请确认。
- OMS `get_marks` 的 `source` 写死 `"risk-feed"`，不再有 `seq`（运维排错少了一个字段）。
- 新增 `services/risk-feed` 进 `default-members`，OMS 与 liquidator 依赖它。`build.rs` 调 `tonic_build::compile_protos`，**依赖系统 `protoc`**；`Cargo.toml` 没有 `protoc-bin-vendored`，没有 `PROTOC` 设定，仓库内没有 CI/Dockerfile 声明它，只在 `services/risk-feed/README.md` 一句「Build prerequisites include `protoc`」。干净环境（以及按 `EC2 Deployment Rules` 用 zigbuild 的交叉编译环境）会在 build.rs 处失败。本机 `/opt/homebrew/bin/protoc` 存在所以我没法在此验证。只依赖 libs 的服务（网关、撮合、pg-writer）不受影响，但 `cargo build`（默认成员）受影响。Cargo.lock +264 行（tonic/prost/hyper/h2/tower 等），OMS 与 liquidator 二进制体积和编译时间增加（**未测量**）。
- `risk-feed` 库里混了测试夹具（`serde_json`、`tokio::fs`）和生产客户端 `poll_prices`/`QUOTE_LEASE`，OMS 与 liquidator 依赖整个 crate，生产二进制会把夹具服务端一起链接进去。建议拆 `risk-feed-proto`（proto+客户端）与服务端。
- 文档：`tools/mark_poster/mark_poster.py` 已删，全仓库 grep `mark_poster` 无残留引用（核对过）。根 README 的「Mark prices」一节已改，但已不再描述任何保护规则，也没写 gRPC 流里 source/seq 的语义；`MARK_FIRST_JUMP_BPS` 等环境变量行已从表中删除（与实现一致，但与已定结论 2 不一致）。risk-feed README 没写重连/过期/断线行为。**没有看到「回退/不可回退点」说明**：移除 POST 管理端口和 Aeron 标记流（stream 90_002）要求 OMS 与 liquidator 同步升级，回退到旧版 OMS 需要重新有人 POST，文档未写。
- `Cargo.toml` 的 liquidator 依赖 `crossbeam-channel`：见热路径检查。

---

## 热路径检查

标记价从 gRPC 到消费者的每一条路径：

**(a) gRPC → OMS 工作线程/订单路径**
1. `oms-mark-feed` 线程（`std::thread` + `current_thread` tokio，`marks.rs:77-84`）：tonic 收 gRPC，prost 解码（堆分配 `Vec<MarkPrice>`、`String`）。合规：辅助运行时。
2. 同一线程内的回调直接调用 `engine.set_mark_price_at`（`marks.rs:116`）：`DashMap` 分片写锁（positions、accounts、mark_prices、mark_updated_symbols），`Vec<i64>` 分配。**没有经过任何队列**，工作线程不再收到标记价命令。无 tokio 原语、无 oneshot；与工作线程只有 DashMap 分片锁的互斥（旧设计里 worker 0 也有同样的锁，只是串行化在 worker 0）。**合规，但**：工作线程读 `mark_prices`/`positions` 时可能被辅助线程持有的分片写锁短暂阻塞（O(持有者)×分片）；需压测确认对下单 p99 的影响（**未验证**）。更新对多个账户不是原子的（逐持有者 get_mut），保证金检查可能看到部分更新，与旧行为相同。
3. 丢数据：无队列所以不丢；但 delta 内同 symbol 多次更新会逐个 apply，没有合并。
4. 之前的 `MgmtCommand::MarkPrice`、`MgmtQueues` 中的标记价路径已删除。

**(b) OMS 风险引擎 10ms tick**
- tick 是 tokio 任务（原有，`runtime/mod.rs:~5590`，不在本提交范围）读 `liquidation_mark_ticks`（原子/DashMap 读）。标记价广播 `mark_notices` 已删除，`subscribe_mark_notices`/`notify_mark`/`liq-mark` 线程均不在了。**上轮发现的 tokio broadcast 违规已消除。**
- 注意新增读取：`liquidation_mark_ticks` 在 `runtime/mod.rs:5016/5934` 取代了 `mark_price_ticks`，含过期/争议判定，见 B2（语义问题，不是热路径原语问题）。

**(c) liquidator 触发评估循环**
1. `liquidator-mark-feed` 线程（`main.rs:272-284`，`current_thread` tokio）→ `crossbeam_channel::bounded(1024)`（数组型有界通道）→ 主线程每轮 `try_recv`（`main.rs:177`）。无锁但**不是你列出的白名单**（rtrb/ArrayQueue/原子/seqlock）。`send` 在满时阻塞辅助线程（可接受）；`try_recv` 在工作线程上不阻塞、不分配。建议改 `ArrayQueue` 或 rtrb 以与规则字面一致，**需要你裁定**是否接受 crossbeam-channel。
2. 主线程处理：`GetMarkPricesResponse` 的 `Vec`/`String` 在工作线程上被 drop（释放堆内存）；`SymbolRules::try_for_symbol(&quote.symbol)`（字符串查表）、`pack_str16`、`BTreeMap::insert`（`quotes.prices`）、`roster` 的 `BTreeMap`/`BTreeSet`、每个 owner 一次 `feed_frame`。**有堆分配/释放**，违反「热路径不分配」的字面规则（新引入，上轮是 Aeron 帧解码无分配）。
3. `for owner in 0..count`：每条报价对每个 owner 做 `liquidate_on_mark`（交叉索引，O(受影响档位)，**未验证**常数）。
4. 每个 Sweep：`complete_with_feed`（全部 pending 账户重写 mark）+ `refresh_adl_marks`（全量重建 ADL 索引），见 I-b：O(N)，在 liquidator 主线程。
5. 快照回调里每个账户帧按 `BTreeMap` 查价（O(log n)），可接受。
6. 无同步 IO、无 tokio 同步原语（辅助线程里的 tokio 只在 `poll_prices`）。丢数据：通道满时辅助线程阻塞而非丢；过期租约会丢弃响应并清命令队列（B2）。

**其他相邻代码检查**：`liquidator_link.rs` 删掉 `liq-mark` 后 `liq-state` 线程仍有 `Vec`/`try_lock`（上轮 I5 已报，未变）。本提交范围内未发现新的 `tokio::sync`、`std::sync::Mutex`、`block_on`（辅助线程内的 `block_on` 合规）出现在工作线程；`libs/domain` 中 `tokio::sync::broadcast` 已完全移除。

结论：原语层面合规（除 crossbeam-channel 需裁定、liquidator 主线程新增的分配/释放、以及 ADL 全量重建）；语义层面见 B1/B2。

---

## 测试覆盖

- `services/risk-feed/tests/grpc_marks.rs`：只测服务端 fixture 协议——snapshot/delta、两个读者独立、0 价序列、`poll_prices` 的 `snapshot_needed`、坏 JSON 返回 Unavailable、文件缩短触发 snapshot。**未覆盖**：消费者（OMS/liquidator）侧的断线、重连、乱序、重复、过期、跳变、争议；服务端被替换为更长的不同文件（游标静默漏项）。
- `test-suite/tests/oms/oms_mark_prices.rs`：喂 1% 价差后标记生效，feed 掉线后 `marks_fresh=false`、转出被拒（`no_mark_price`）。覆盖了「过期」一项，且需要数据库/二进制（本轮未运行）。跳变、争议、3 帖确认、重复/重放、重置参照全部**无测试**。
- `services/liquidator/tests/indexed_trigger.rs`：`#[ignore]`（需要独立 Aeron driver），只测一次价格下穿触发；无断线/过期场景。
- 删除：`libs/domain` 的 `mark_notices_keep_...`（对应功能已删，合理）；`queue.rs`、`server.rs` 的标记价测试（对应功能被删，**覆盖丢失**，见 B1）。
- 保留：`transfer_tests.rs:457-494` 对 `dispute_mark`/`mark_anchor_ticks` 的引擎单测仍在，但生产代码已不依赖 anchor。

---

## 我没能评审的部分

- 全部**未编译、未运行**（未验证 protoc 在干净环境的行为、二进制大小、编译时间、集成测试结果）。
- 未读 `liquidator/src/roster.rs` 的 `liquidate_on_mark`/`evaluate_mark`/`cross_index.rs` 全文，所以「O(受影响档位)」只依据调用点和 I5 的上一轮结论，未逐行核实。
- 未验证 OMS 在 `apply_mark` 并发于工作线程时对下单 p99 的实际影响（需 88 上压测，按规则本轮不碰 88）。
- 没有评审工作树里 codex 未提交的改动。
- ADL 链路（B1/B2 上轮、I1–I8）本提交基本未改，没有重新验证。
