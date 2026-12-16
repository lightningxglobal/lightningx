# OMS 与 pg-writer 的持久化通道

每个 OMS 和唯一的 pg-writer 实例使用同一份 JSON。环境变量 `PERSIST_CONFIG` 仅指定该文件的绝对路径。进程启动时读取一次。不设置时使用 Aeron。文件打不开、格式错误、出现未知字段时启动失败。没有命令行参数、双发或自动降级。

- `services/pg-writer/persist.aeron.example.json` 使用现有 Aeron stream 30。
- `services/pg-writer/persist.redpanda.example.json` 使用四个 topic、两个 OMS 分区。部署时修改 brokers、topics、partitions 和 group。
- **依赖 stream 30 的 redis-writer、liquidator 不能在此配置下获得实时增量。** 先确认部署是否依赖这些订阅。网关、撮合、OMS 间的资金费广播继续使用原有通道。

## Liquidator 启动与升级

依赖 liquidator 的部署使用 Aeron。先升级 writer 和所有 OMS，再启动新版 liquidator。确认 `OMS_SHARD_COUNT` 与实际分片数一致，并检查日志中出现 `liquidator loaded`。如果超出 `LIQUIDATOR_START_TIMEOUT_S`（默认 60 秒），核对各 OMS 的 stream 30 发布、分片编号及 pg-writer 的 `persist_checkpoints`。Redpanda 模式不提供这条流，不能依靠数据库快照单独启动实时强平。

OMS 在 stream 30 上发送 `LiquidatorRefresh`（类型 21，序号 0）。资金费结算后刷新账户，ADL 入账后先刷新仓位或删除已平仓位，再刷新账户。账本仍由原资金费结算事务和 ADL 事务负责。writer 不用这些刷新帧写库或推进检查点。

liquidator 先订阅再读库。每个分片都要看到首条带序号的事件，或收到 OMS 空闲时每秒尝试发送的最近发布序号。数据库必须覆盖订阅前的事件。新进程尚未发布业务帧时通报 0。旧版 OMS 不发空闲通知，安静的分片可能使新版 liquidator 启动超时。

## 出口选择建议

**建议继续默认使用 Aeron。** 如果 pg-writer 在流量高峰来不及写库，需要用持久化队列消化积压，且部署不依赖 stream 30 的实时增量，再考虑启用 Redpanda 批量模式。切换前用目标机器上的成交负载复测吞吐和回报 P99。

Linux 88 上，批量模式在每秒 100 万持久化帧的两轮测试中均未填满 OMS 队列，入队 P99 为 161–190 ns，与 Aeron 的 150–180 ns 接近。双 OMS、双 WebSocket 闭环实测中，即使将 rdkafka 后台线程另绑逻辑核，Redpanda 仍为每秒 3,105 笔成交，低于 Aeron 的 3,907 笔约 21%。从发送 IOC 到收到吃单方成交回报的 P99 分别为 358 µs 和 277 µs。绑核仅用于测试，部署时不会自动生效。

测试条件和完整结果见 [docs/perf/2026-12-15-oms-persistence.md](../perf/2026-12-15-oms-persistence.md)。

## 数据流

```mermaid
flowchart LR
  W[OMS 工作线程] -->|原有 ArrayQueue| P[OMS 持久化线程]
  P -->|mode = aeron| A[Aeron stream 30]
  A --> Q[pg-writer 接收队列]
  Q --> L[PgWriteLanes]
  P -->|mode = redpanda| K[librdkafka 本地队列]
  K -->|后台批量发送| R[Redpanda]
  R -->|poll| L
  L -->|各写入通道提交数据和检查点| DB[(PostgreSQL)]
  L -.->|全部写入成功后提交消费位置| R
```

Redpanda 模式下 pg-writer 不创建 Aeron 订阅或 PG_WRITER_QUEUE。OMS 仍然使用原有 PERSIST_QUEUE_CAP。单个 OMS 的所有 topic 共用一个异步 producer。每条 Redpanda 消息由一个或多个连续的 152 字节 PersistFrame 组成，帧来自同一发布者和数据组，序号连续。使用专用的非事务、非压缩清理（cleanup.policy=delete）topic，禁止其他格式的写入。

## 按数据组配置 topic

| JSON 字段 | 持久化事件 |
| --- | --- |
| topics.orders | OrderUpsertV2、OrderFillV2 |
| topics.trades | TradeInsertV2、FillInsert |
| topics.matching_events | MatchingEvent |
| topics.ledger | PositionUpsert、PositionDelete、RiskAccountSet、TransferApplied、InsuranceFundDelta、FundingSettled、AdlPrepare。旧的绝对余额写入仍会被拒绝 |

四个名称都必填，可以相同。订单更新跟随订单，仓位和资金费等有顺序依赖的事件放在同一组。每组独立定序，publisher_id 高两位依次标识 ledger、orders、trades、matching_events，低 14 位为原 OMS 分片号。跨组不保证同时可见。

提前创建全部 topic，包含配置中列出的分区。所有 topic 使用相同的分区列表。`[0]` 表示所有 OMS 共享分区 0。`[2, 4]` 表示两台 OMS 分别用分区 2 和 4，按分片号索引。多分区时条目数必须等于 OMS 分片数。配置一个专用且稳定的消费组名。pg-writer 手动分配全部配置分区，**只运行一个实例**，组状态 Empty 是可能的，检查各分区 offset 和 lag。

多分区时 OMS 0 发布资金费决策，其余 OMS 在应用同一广播前向各自的 ledger 分区插入结算标记。pg-writer 暂停已到达边界的分区，等齐后按之前已入库的仓位结算一次。共用 ledger topic 的其他组也会受该暂停影响。若某个 OMS 离线错过广播，检查日志中的 missing 和 boundary，恢复缺失记录并核对资金费后再继续，不能跳过边界。

## OMS 批量发送

JSON 顶层的 `batch_frames` 控制一次最多从 OMS 队列合并多少帧，默认 128，可设 1 到 4096。设为 1 时逐帧发。持久化线程按数据组复用四个缓冲区，合计达到上限或当前队列读空就发送所有非空组，不等下一帧。资金费和 ADL 先清空已有批次，再单独发送。配置很小的 `producer_max_kbytes` 时，实际帧数上限还会按缓冲字节容量自动缩小。

先使用不含 `batch_frames` 的旧配置升级 pg-writer，再升级 OMS。旧版会拒绝未知配置字段，启动旧版前须从它读取的 JSON 中移除 `batch_frames`。新 pg-writer 可以重放旧单帧。旧 pg-writer 不能读多帧记录，回退前先把 OMS 设为逐帧并用新 pg-writer 消化完多帧记录。消费位置按 Redpanda 记录提交，只有整条记录的帧写入成功后才能推进。PG 的批次大小是刷库触发值，遇到多帧记录时会处理到该记录末尾。监控中的客户端消息数和 lag 按记录计，无法直接换算出订单数。

## 客户端缓冲

`buffers` 及其各字段均可省略。省略时沿用锁定版本的 librdkafka 默认值。以下大小以 KiB 为单位。

| JSON 字段 | librdkafka 参数 | 示例值 | 默认值 |
| --- | --- | ---: | ---: |
| producer_max_messages | queue.buffering.max.messages | 1000000 | 100000 |
| producer_max_kbytes | queue.buffering.max.kbytes | 262144 | 1048576 |
| consumer_max_kbytes | queued.max.messages.kbytes | 131072 | 65536 |

生产端两个上限先到者生效。消息数设为 0 仅取消条数限制。大小必须为正，消费端是预取目标，单次拉取可能使其临时超出。消息元数据和进程内其他队列还会占用额外内存。所有生产端限制按 OMS 进程计，消费端预取由 pg-writer 各分区共享。

OMS 每 30 秒记录 queue_depth 和 redpanda_in_flight。发送成功只表示客户端接收。队列满时持久化线程保留当前帧重试，最终投递失败会停止进程。Redpanda 持续不可写最终可能填满 OMS 队列，触发现有等待或非关键事件丢弃策略。未确认的内存数据不能抵御 OMS 进程或机器丢失。

## 切换和恢复

1. 在 Redpanda 侧配置保留期，例如 7 天对应 retention.ms=604800000。核对 retention.bytes、磁盘余量、副本数和峰值写入能力。按实际帧数估算容量，不能按订单数估算。监测最老未消费消息的年龄和各分区 lag，低峰应能追平。
2. 切换前停止新业务，排空原通道，核对 PG 入库。Redpanda 模式须检查 OMS 发送队列、客户端未确认数量和消费组积压都持续为零。直接终止 OMS 可能丢失尚未送达的尾部。PG 滞后时不要从旧 PG 状态冷启动 OMS。
3. 使用新的空 topic 和对应消费组做首次切换，同步部署同一份配置。先启动 pg-writer，再启动所有非零 OMS 分片，逐个确认日志出现 `OMS ready on Aeron`，最后启动负责资金费广播的 OMS 0。计划停机时顺序相反，先停 OMS 0。验证每个分片的下单、撤单和成交，核对 orders、matching_events、成交和仓位，检查各分区进度。回退或重排分区前同样先排空旧通道。
4. 同一配置重启 pg-writer 时沿用消费组和 PG_WRITER_PARALLEL。每个 topic 分区从已提交的下一条开始。新组从 0 开始，超出保留范围、序号之外的传输 offset 跳跃或坏帧会报错停止。核对原始数据并恢复缺口，不自动跳到最新。
5. PG 写入失败保留当前批次重试。SQL 成功但消费位置未提交时，重启可重复消费，PG 检查点过滤已写入的业务帧。常规重启无需更换消费组或清理检查点。

启动 pg-writer 前确认 Redpanda 的 topic 和消费组协调器均已就绪。新建集群初始化期间若返回 NotCoordinator，pg-writer 会启动失败。确认协调器可用后再启动，不要重置消费位置。

## Aeron 输入时单独控制撮合事件

适用于 OMS、liquidator 继续使用 Aeron stream 30 的环境。仅在 pg-writer 上设置 `PG_WRITER_EVENTS_CONFIG` 指向 [services/pg-writer/events.example.json](../../services/pg-writer/events.example.json) 的部署副本。它与上面的 `PERSIST_CONFIG` 分开，不能和 Redpanda 输入一起启用。

| 启动配置 | 后续 MatchingEvent 去向 |
| --- | --- |
| 未设置 PG_WRITER_EVENTS_CONFIG | 保持原有 PostgreSQL 事件表写入，不开放此管理接口 |
| 已设置，enabled 为 false | 跳过事件历史，不向 Redpanda 发送 |
| 已设置，enabled 为 true | 只向指定 Redpanda topic 发送事件历史 |

三种模式都保留委托、成交、资金、仓位写库和去重检查点。旧事件历史不会删除。新模式下 pg-writer 按订单号分批给仍处于 pending 的触发子单设置 `orders_active.trigger_match_seen`，随该批检查点提交。OMS 冷启动同时检查此标记和旧事件，防止把已有撮合响应的子单当作中断的触发单。

### 上线顺序

1. 先在维护窗口运行迁移 [migrations/067_trigger_match_seen.sql](../../migrations/067_trigger_match_seen.sql)，新版本启动时也会自动执行。先升级所有可能恢复账户的 OMS，再启用 pg-writer 分流。已有新标记的活跃触发单仍在时，不能回退到忽略标记的旧 OMS。
2. 提前创建独立的审计 topic，按容量选择分区和副本。建议设置 `cleanup.policy=delete`、`retention.ms=604800000`，保留期由 broker 管理。不要复用 OMS 持久化输入 topic。每条 Kafka 消息保留一个原始 PersistFrame，分区为 `partitions[publisher_id % partitions.len()]`，由 librdkafka 在后台批量发出。
3. 在部署副本中填写 brokers、topic、partitions、事件队列容量（帧）、客户端缓冲上限（KiB 和消息数）。首次启动建议 enabled 为 false。listen 可省略，省略时只有静态配置。配置 listen 时只允许回环地址，必须用环境变量 `PG_WRITER_EVENTS_TOKEN` 注入独立随机密钥。不要经公网网关暴露此接口。
4. 按现有维护流程切换唯一的 pg-writer。首次加载配置需要重启，后续开关无需重启。关闭后仍会发送已入队的事件，跳过期间的数据不会补发。开关以 pg-writer 处理帧时为准，重启恢复 JSON 初值。若要恢复写 PG，移除环境变量并重启 pg-writer。

在 pg-writer 所在主机执行，以下示例使用示例端口。

```sh
url=http://127.0.0.1:9816/mgmt/v1/matching-events
curl -fsS -H "Authorization: Bearer $PG_WRITER_EVENTS_TOKEN" "$url"
curl -fsS -X PUT -H "Authorization: Bearer $PG_WRITER_EVENTS_TOKEN" \
  -H 'Content-Type: application/json' -d '{"enabled":true}' "$url"
curl -fsS -X PUT -H "Authorization: Bearer $PG_WRITER_EVENTS_TOKEN" \
  -H 'Content-Type: application/json' -d '{"enabled":false}' "$url"
```

检查 GET 返回的进程累计值。enabled 只表示开关。queued 是成功进入发送队列的帧数，delivered 是 broker 已确认数，skipped 是主动跳过数，dropped 是队列溢出、客户端拒收或最终投递失败数。检查 delivered 在有新事件时持续增长，并比对 topic 各分区末尾位置。每 30 秒检查丢弃增量、记录告警并更新 pgw_events_delivered_total、pgw_events_skipped_total 和 pgw_events_dropped_total。

该通道用于排障。队列满即丢弃审计帧，broker 断开由客户端重连。投递和 PG 提交相互独立，进程退出可能丢失在途事件，检查点提交前重启重放可能重复投递。不得用作唯一财务凭据或恢复日志。
