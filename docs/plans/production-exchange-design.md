# LightningX 生产交易架构评审与设计

当前实施从[单实例架构与实施顺序](single-instance-exchange-design.md)开始。网关与风控独立部署，普通与组合风控按账户模式持有写权，先验证本地持久提交和业务闭环。本文的多副本拓扑、跨域恢复与相关目标用于后续阶段。

评审基线为 Rust 仓库 main 的 `146d68e`。本文是工程提案。业务定义中 **ADL 指自动减仓**。Aeron 仅承载在线业务消息。HA 使用独立的 Raft 复制协议，DR 使用跨地域传输的业务日志、快照和数据库备份。风险与执行团队使用[组合保证金、爆仓与自动减仓设计](production-risk-execution.md)，值班团队使用[切换与恢复手册](../ops/production-recovery-design.md)，交付负责人使用[产物与验收矩阵](production-release-gates.md)。

## 1. 现状和上线阻断项

|级别|当前代码或记录|生产影响与处理|
|---|---|---|
|P0|[撮合主循环](../../src/bin/exchange_engine.rs) 从 live/replay subscriber 取消息，按 replay 状态及可选 PG lease 决定是否发布。它没有对每条命令等待多数派持久化。[旧选主](../../src/desk/leader.rs) 使用进程级 engine 角色|已发出的订单回报缺少新主必包含该命令的证明。每个权威组只通过 committed apply 对外产生事实。|
|P0|同一撮合文件先读 `recorded_position(rec_id)`，再做 `snapshot_resting()` 并以 `block_on` 保存到 PG。[序列化](../../src/matching/engine_snapshot.rs) 保存挂单、下一订单号及成交序列，而关联的 `uid_map` 含用户和响应通道|录制线程可能比撮合快，恢复可能跳过未应用输入。即使深度一致，撤单归属、STP 和回报也可能不同。改为绑定 applied index 的完整分片切面，在后台写盘。|
|P0|[Desk](../../src/bin/desk_server.rs) persist 队列满可丢帧，[PG writer](../../src/bin/pg_writer.rs) live bridge 满也可丢。[PgWriteBatch::admit_seq](../../src/desk/pg_store.rs) 记录跳号后可推进 pending 最大值|晚到的缺口帧可能被当成重复。资金和成交需要可重放的已提交源、连续游标及事务性 inbox。出现缺口停止推进。|
|P0|[Desk API](../../src/desk/api.rs) 的充值、提现会调用数据库仓储，撮合后部分资金变更走内存缓存和异步投影。[现有 ADL](../../src/desk/risk/engine.rs) 对破产方和反向持仓方先后调用 on_fill，候选来自本地 symbol index，之后允许基金吸收负权益|资金有多个写入入口。迁移须逐项交接写权。先建双分录和跨账户清算，再开 PM、强平及跨账户 ADL 配对减仓。|
|P1|[柜台路由](../../src/desk/counter_shard.rs) 固定四个账户 owner，[通道映射](../../src/transport/aeron_channels.rs) 依赖各进程的 SYMBOLS 集合和排序，私有回报按 desk lane 分发|滚动配置差异可能把请求发往错误的分片。给合约、风险组、流和部署代际分配稳定 ID，旧路由显式重定向。|
|P1|[40K 历史报告 §10](../perf/baseline.md#历史-4-万连接与归属柜台转发) 为 M4 Pro 单机、四 desk、BTC GTC 下撤单。各 lane 直连 place p50 174–179 µs、p99 8.56–9.14 ms，转发 p99 21.57–27.54 ms。[旧故障测试](../../tests/chaos_gate5_failover.rs) 用同机两个进程与 180 s 上限，缺少 PG/JAR 时正常返回|连接数、内核微基准、同机 ACK 和三 AZ 可靠业务 ACK 需要分别测量。CI 记录实际断言次数、前置条件和故障时间线。|

[九月 HA 提案](high-availability-system-design.md)和[旧目标手册](../ops/ha-v2-runbook.md)选择了 Aeron Cluster/Archive，与本次约束冲突。本提案接替其 HA/DR 技术选型。[WAL 与 OrderRef 设计](matching-wal-order-id-design.md)的按合约发号、确定性事件 ID 可以沿用。本次生产首发统一启用严格风险预留，原提案中普通账户异步预留的 LATENCY_FIRST 模式须另行证明故障后的资金安全。现有[组合保证金提案](portfolio-margin-system-design.md)第 14 节定义了保险基金与 ADL 的处置顺序，配套风险设计将其细化为可恢复的双侧配对协议。

## 2. 目标拓扑与权威状态

```mermaid
flowchart LR
  C[REST / 私有 WS] --> G[接入与会话]
  G --> R[风险组单写者]
  F[因子与配置版本] --> R
  L -->|基金覆盖不足且有剩余仓位| A[ADL 配对协调器]
  A -->|锁定双方可平量| R
  R -->|已预留指令| M[按合约撮合]
  R --> Q[强平计划与执行]
  Q -->|有上限的子单| M
  M -->|已提交成交| L[清算账本]
  L -->|资金及结算游标| R
  M -->|订单事件| R
  M --> P[私有回报与公开行情]
  L --> D[PG / Redis 投影]
  L --> W[出入金适配器]
  M -.业务日志与快照.-> B[异地恢复库]
  R -.业务日志与快照.-> B
  L -.业务日志与快照.-> B
```

图中每个权威组在同地域三个独立故障域各部署一个完整副本。按合约顺序、按风险组顺序及清算批次顺序分别保证一致性。跨组依赖通过事件引用、水位和幂等消息连接。

|子系统及代码落点|持有的状态与功能|接口、扩容与故障行为|
|---|---|---|
|接入与私有推送，演进 desk-server|鉴权、同账户限额、解码、重连、查询、回报订阅。缓存路由|无状态接入跨 AZ 多活，账户定向回报。慢连接断开后按账户游标补齐。写超时返回 UNKNOWN。旧 exchange-server 单机路径从生产写入口摘除。|
|控制面，新增独立组|instrument、RiskGroup、逻辑分片与物理 placement、交易日历、权限、风险参数、版本激活点、地域代际|3 副本 Raft，签名配置和变更审计。数据面缓存已激活版本；过期授权/新 placement 无法确认时冻结受影响写入。|
|指数与因子，演进 index_price、funding|指数来源、剔除陈旧/离群源、标记价、汇率、基差、资金费率、质量标记|按因子键和版本记录实际估值输入。新因子先持久化再引用，发布增量和全量快照。风控不依赖公开 WS 最后一笔成交。|
|风险所有者，演进 desk/risk|RiskGroup 包含授权合并保证金的账户和资产，串行处理额度、预留、持仓事实、强平计划、风险限制、跨组合转移|risk_group_id → 稳定虚拟分片 → 当前 leader。一个用户跨 ingress/合约共享同一预留序列。大户可迁到独立核和组。|
|撮合，演进 exchange-engine、matching|一个 instrument 同时一个写者。ticks/lots 定点、价格时间优先，市价保护、GTC/IOC/FOK/PostOnly、撤单、STP、reduce-only 授权上限|热合约独享线程和分片，冷合约共享组但各自保序。跨合约引用 (instrument_id,order_id)。改单按明确规则增量检查，改价/增量失去队列优先级。|
|强平执行与 ADL 自动减仓|Risk 发起分批强平。清算确认基金覆盖不足后，ADL 协调器为剩余仓位选择能安全减仓的反向持仓方|两侧 Risk 锁定可平量，Matcher 记录配对决议，Ledger 原子结算双方。恢复按 case_id/pair_id 核实是否已减仓。|
|清算与账本，新增权威组|确定性双分录、已实现损益、手续费、资金费、抵押授权、保险基金、出入金及待结算负债|首发一个逻辑清算组，批量提交；同一笔成交两侧及费用在一次状态转移中入账。每资产借贷相等。扩容先垂直批处理或按完全隔离的清算域拆分；共享抵押的跨域划转使用在途账户和持久化步骤。|
|外部资金适配|链观察、交易广播、确认、重组补偿，外部交易与内部流水映射|充值键 (chain,tx_hash,log_index)，达到确认深度方可授信。提现由账本先冻结、持久化签名请求 ID 与交易身份，再广播；重试先查同一交易，新广播需要证明旧交易的最终状态。|
|数据与运维|market-data-gateway 扇出深度/逐笔，kline-service 聚合；lightning-data 查历史；pg-writer、redis-writer 分别建查询投影|公开盘口快照 + 连续增量，断号丢弃本地盘口并重建。成交历史可回补。私有订单、资金通知以稳定游标补发。观测面独立采样，各方通过 trace_id 和业务 ID 关联。|

**资金写权。** 账本按币种给 RiskGroup 划入专用交易额度，划入后同一资金无法被钱包提现。Risk 在额度内独占可用、预留和在途占用。出金先由 Risk 提交收回额度，等待未决订单/清算完成并持久化返还意图；Ledger 以同一 transfer_id 将额度转回钱包，方可冻结提现。划入反向操作亦遵循先扣源、再增目标。账本落后时 Risk 可立即认列不利成交，迟到的正向收益经清算确认后方可再次授权，按 source event 冲销在途量。只要依赖水位无法闭合就限制增险，避免撮合和账本各自花掉同一笔钱。

## 3. 通信、提交和客户端契约

|路径|协议与顺序|超时、重试、背压|
|---|---|---|
|客户端 → Gateway|TLS REST/WS，认证后生成或复用命令键。按操作区分 place、cancel、replace|按账户与 IP 令牌桶；未接纳时返回具体限流码/重试窗口。提交结果不明时同键查状态。|
|Gateway → Risk → Matcher|本机 Aeron IPC + SBE，跨机在受控内网用受保护的业务通道及预建会话。消息投递允许重复；risk_seq 和 matcher_seq 各有作用域|有界发送 ring 和在途窗口。授权前满则拒绝，授权后交给持久化 dispatch intent 续发。不得因 offer 超时释放已送达的预留。|
|组内副本|独立长连接 TCP/mTLS，Raft AppendEntries/Vote、快照安装分通道，流控按组和 follower|副本使用本地可靠盘持久化后返回协议确认。慢副本限速追赶；多数派延迟升高时入口降载。|
|Matcher/Ledger → 下游|实时 SBE 通知 + 从权威日志导出的按组拉取接口 ReadEvents(after_cursor,limit)。游标绑定组、历史分支、index 与 ordinal，并含连续输出序列|至少一次投递。事务中更新业务行、唯一 event_id、连续 checkpoint。检测缺口优先回补；历史已压缩则从有水位的已验快照重建。|
|DR 数据通道|加密 TCP 的 committed-tail 复制与 HTTPS 对象存储，独立身份与带宽预算|目标端验连续段、散列、依赖和解密后回传 durable watermark。详见恢复手册。|

**最小线协议。** CommandHeader 包含 schema、length、command_id、account/risk_group、instrument、route_generation、逻辑时间、config/factor_version、payload_hash；New/Cancel/Replace 携带 OrderRef 或 client_order_id、数量、限价、side、TIF、permit_id。风险授权再绑定操作、账户、方向、最大量价、已预留额度、有效序列区间及签发代际。Matcher 验证来源与授权边界并原子消费 permit，撤单核对订单所有者。SBE 新字段追加、有版本协商，跨主版本用显式模板，未知关键版本拒绝并报警。WAL 信封独立版本和 CRC，快照另有格式版本。

**成功边界。** (account_id, operation, client_request_id) 唯一，同键同规范化内容返回第一次决定，同键不同内容报冲突。Risk 先把预留、请求摘要及派发意图在本组提交。Matcher 把完整命令在本组提交并应用后才能发 ACCEPTED 或已提交的业务拒绝。RECEIVED 仅为接入回执。FILL 表示撮合已成，SETTLED 在账本原子记账后发出。执行超时使用 UNKNOWN 和按键强一致查询；已知未受理可返回 BUSY。匹配前拒绝、订单最终撤销或到期的事实确认后释放对应余量，其他未决预留继续占用。撤单先到时以目标命令键串行决议并生成终态/tombstone，迟到原单不得再创建挂单。热键去重保留时间必须覆盖客户端重试、正常复制中断与 DR 对账窗口；淘汰后用持久幂等索引或返回 KEY_EXPIRED。

**发布与恢复。** 单个 committed entry 可以确定性派生多个事件。event_id=(history_id,group_id,log_index,ordinal)，同一历史领导权变化保持该 ID，DR 新分支为新输入分配新的 history_id，保留祖先事件 ID。发布标记另含 region_generation、group_id、leader_term(u64)、route_generation。接收方先安装有效写代际，再接受该代际发布的已提交事实和重发。发现断档按源游标拉取，回放旧 term 已提交历史时校验其历史身份。私有会话每账户有独立通知序列。外部副作用由具幂等键的 outbox worker 执行，签名/提现端在执行点校验写权；客户端超时与 WebSocket 断连均不能回滚成交。

**跨地域 ID 连续性。** 异步 DR 可能回到已对客户公开的订单号之前。控制面预先给每个地域代际分配不重叠的合约内序号区间，把分配证据同时存入独立恢复平面；切站后从新范围开始。允许跳号，禁止重用遗失尾部的 OrderRef、MatchRef 和资金凭证号。幂等查询若落在事故窗口且没有权威历史，返回 INCIDENT_PENDING，等外部见证和账本对清再决定补记、撤销或重送。等待中的客户端不得被自动创建第二笔经济操作。

## 4. 高吞吐与尾时延预算

建议以三 AZ Linux、独立负载机、真实 NVMe 刷盘的标准档先验收。第一轮设计负载为 40K 在线连接、100K **命令**/s 持续 30 分钟，一次下单和一次撤单各计一条。三轮重复，另做 24 小时稳态。按客户端预定发起到收到业务结果测量，建议 p99 ≤ 10 ms、p99.9 ≤ 25 ms；同配置也测 100K 连接、200K 命令/s 的 10 s 突发。以上是待测门槛。热点单合约占 60%、有成交和永续 PM 的负载须单列，最高可持续速率由压测决定。

示例 p99 预算为接入与路由 1 ms、两次串行 quorum 各 2.5 ms、风险和撮合计算合计 1 ms、回包 1 ms、排队与抖动预留 2 ms。各段分位数用于定位，端到端以同笔请求直测。实测 AZ RTT、持久盘刷写和 PM 复杂度超出预算时先调整布局、批量与热点放置，再调整对外 SLO；保持 ACK 耐久等级。

- 撮合线程只读已提交输入并输出定长结果，保留 SkipList、预分配池、SmallVec 和 SPSC；WAL、TLS、压缩、快照、SQL、WS 编解码分核。NUMA 本地内存及 NIC IRQ 分配写入部署清单，避免与热核争用。
- 日志 IO 线程批刷并流水线复制，初始实验矩阵为 1/16/64/256 条、最大等候 0/25/100 µs。对空闲负载、小突发和慢盘分别计时；按最大时间和字节数双阈值封批。
- 有界队列按等待预算计算。60K 条/s 的热分片，0.5 ms 排队预算约 30 条；以实际最小服务率校正阈值。单独保留撤单、减险、回补容量，按轮次限制强平/ADL份额，保护普通撤单。高水位返回 BUSY，已接纳命令靠日志排空。
- 初始容量例：100K 命令/s × 每命令两个域各 256 B = 51.2 MB/s 逻辑日志、约 4.42 TB/日；三副本合计约 13.27 TB/日。另算账本、成交放大、协议头、快照、双份重写和备份。7 天异地未压缩至少 30.97 TB，仅覆盖上述两域。链路按 1.5 倍起配并测压缩后带宽。各组保留至少失去一 AZ 后仍支撑目标流量的 CPU、盘和 NIC 余量。
- 独立监控 ingress rate/accepted/rejected/unknown、逐段直方图、队列年龄、磁盘 fsync、各组 commit−apply、最旧预留、私有回报/结算滞后、快照年龄及异地可恢复水位年龄。连续两窗超尾延迟先定位队列和刷盘，再限流。出现未配平分录、检测到双写或确定性 hash 分歧，立即关闭相应风险域新增写入并保留日志。连接空闲不能用“无订单”推断无主。

## 5. 技术取舍

推荐在 Rust 权威进程内集成 raft-rs，由项目实现存储、网络、恢复和监控适配，业务状态机只接收已提交批次。这样单合约维持一个顺序，不增加本地业务 RPC；代价是必须验证持久化回调、断电、成员变更和日志压缩。对低频控制配置也可采用独立成熟共识服务，首发优先复用同一适配层。若团队只具备数据库 HA 运维能力，可先用同步 PG 事务表达风险和账本命令，逐个故障域验证 failover 和 ACK 持久性，并按同一负载实测；串行事务和热点行竞争使它不宜未经验证直接承接撮合。Raft 库提供协议状态机，IO 顺序仍由调用方负责。[raft-rs](https://github.com/tikv/raft-rs) · [Ready API](https://docs.rs/raft/latest/raft/raw_node/struct.Ready.html)
