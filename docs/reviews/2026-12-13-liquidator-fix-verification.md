# Liquidator 评审整改验证

本次验证在 Linux 88 完成，分支为 `feat/liquidator`。双 OMS 集成使用真实 PostgreSQL、原生 Aeron Media Driver、Lightning Data 和 gRPC risk-feed 夹具。

## 已提交

| 整改项 | 提交 | 主要验证 |
| --- | --- | --- |
| M1 标记价保护 | `7a6d322` | `only_a_valid_quote_clears_dispute_or_consumes_a_release`、`grpc_marks_gate_transfers_out`。覆盖首价锚点、跳变与三帖确认、序号重放、授权重置和无效报价。 |
| M2 报价时间及断线 | `1baa2fb` | `grpc_marks_gate_transfers_out`、`expired_feed_quote_survives_cancel_first_but_does_not_restore_admission`。覆盖空增量下自然过期、重连、原价继续强平和准入限制。 |
| Liquidator 标记价原子快照 | `21aedbd` | `concurrent_reader_sees_an_accepted_price_no_older_than_acquired_metadata`、`a_mark_move_sends_real_oms_batches_without_another_account_sweep`。用真实 IPC 验证标记价下发后无需等待另一轮账户扫取。 |
| OMS 标记价原子快照与估值投影 | `0ce7264` | `grpc_marks_gate_transfers_out`。普通 WebSocket 下单、撤单及紧凑协议的跨合约撤单优先强平链路通过。 |
| M5 全仓 ADL 账户级破产价 | `de3f172` | `cross_bankruptcy_tick_inverts_the_integer_notional`、`cross_price_uses_other_legs_without_spending_isolated_collateral`、`post_prepared_smoke_case`。双 OMS 准备后由测试入口执行账本提交，核对资金、仓位、双方私有 WebSocket、重启恢复及保险基金。四项真实 PostgreSQL 账本测试覆盖非零基金赔付、事务回滚、重试和资金费顺序。 |
| I3 孤立待处理 ADL | `429db5f` | `idle_recorder_expires_orphans_and_allows_a_new_ioc`。保留有效准备、已完成案子和更新代次。真实进程遇到永久数据库错误以状态 1 退出。录入进程重启后仍只保留一条案子。 |

M5 完整受影响测试范围 448 项通过，7 项沿用原有忽略设置。I3 另跑 44 项单元测试，3 项真实 PostgreSQL 录入测试及真实进程重启测试。普通强平先完成跨合约撤单及预留释放，再提交 IOC。IOC 遇到撮合背压时沿用队首等待行为。

## 标记价交接

| 路径 | 线程与原语 | 分配和锁 |
| --- | --- | --- |
| risk-feed → OMS、liquidator | 各进程辅助线程主动调用 gRPC，执行价格保护和合约 ID 转换。 | 解码和保护状态留在辅助线程。 |
| 辅助线程 → 原子槽 | 按目录预分配，每个合约一个价格原子和一个元数据原子。写价格后发布元数据和变更位。 | 每次发布无队列、分配或锁。 |
| 原子槽 → liquidator 触发循环 | 轮询变更位，按合约 ID 读取并覆盖本地预分配槽。可合并两轮之间的报价更新。 | 取价和交接无锁、无分配。账户及 ADL 索引的现有评估逻辑另计。 |
| 原子槽 → OMS 强平重检 | 通过既定 ID 查表后读取已接受的最后价格。 | 原子读不引入队列、分配或锁。 |
| 原子槽 → OMS 账务投影 → 准入、划转 | Tokio 辅助任务轮询变更位，完成相关估值。依赖估值的准入与划转校验原子槽中的报价新鲜度及投影进度。 | 新增价源读取无锁、无分配。既有账户估值和同步仍在辅助任务内执行。 |

## Linux 88 下单时延

沿用 `scripts/run_gateway_oms_baseline.py` 和 release 版 `ws_ack_latency`。单 Gateway、单 OMS、单 BTC_USDT 撮合。4 条 WebSocket，各连接发单目标间隔 400 µs。每轮热身 10,000 笔、正式 20,000 笔，risk-feed 每 25 ms 交替更新标记价。驱动使用 64 MiB IPC term，开启驱动预分配和客户端预触页。热点线程独占逻辑 CPU，部分共享 SMT 物理核。固定其他二进制、CPU 布局和参数，只替换 OMS，按旧、新、新、旧运行。

旧版为 `21aedbd` 上的 OMS，新版包含 `0ce7264` 的原子交接及 `de3f172` 的 ADL 取价。两版使用隔离的 Cargo 输出目录，并核对二进制哈希和新版特征。共享构建目录生成同一二进制的首轮已作废。表中时延单位为 µs。

| 轮次 | OPEN/s | ACK P50 / P99 | OPEN P50 / P99 |
| --- | ---: | ---: | ---: |
| 旧 1 | 8,827 | 41.49 / 314.27 | 42.17 / 322.20 |
| 新 1 | 8,800 | 41.80 / 324.79 | 42.51 / 334.45 |
| 新 2 | 8,823 | 42.39 / 324.76 | 43.08 / 336.68 |
| 旧 2 | 8,814 | 42.44 / 314.54 | 43.08 / 322.90 |

OPEN 两轮中位数 P50 为 42.63 → 42.80 µs，P99 为 322.55 → 335.57 µs（约 +4.0%）。四轮收齐全部 ACK 和 OPEN，与 PostgreSQL 逐笔核对 120,000 笔含热身订单。该结果对应这一档负载。另一个绑定 CPU 24 的三合约交接微基准只测 liquidator 的报价搬运，旧队列与稀疏原子槽的 P99 分别为 81 ns 和 60 ns。

## 部署顺序

1. 先部署支持报价观察时间、源序号及实例代次的 risk-feed，确认 Lightning Data 目录可用。
2. 逐个更新 OMS 和 liquidator，配置 `RISK_FEED_GRPC_URL` 和 `MARK_INSTRUMENT_CATALOG_URL`。用现有紧凑强平目录时可复用其配置。回退时先回退消费者，再回退 risk-feed。原子交接没有新增持久格式。
3. 启用新版 ADL 计划前，先部署 ADL 数据库迁移并更新所有参与计划、复核的 OMS 和 liquidator。滚动期间保持计划关闭，避免不同版本用不同价格复核。准备和账本实现需要迁移 053 和 054。此轮新增的清理无需新迁移，已转为 aborted 的案子保留原结果。

## 待完成

- M3、M4 仍阻塞生产自动 ADL。生产资金费消费者需要采用账本已提交的精确金额和顺序，防止后到的账户快照覆盖资金费。已提交 ADL 的回执必须可恢复安装，避免资金费等在已无法撤销的预留上。
- 生产 risk-feed 仍需接入多来源加权价格。当前端到端验证使用 gRPC 文件夹具。
- 全量扫描、对手方挂单、账户快照覆盖和传输格式等剩余项沿用原评审清单。当前验证没有覆盖千万持仓规模或该规模下的 ADL 出指令时限。
