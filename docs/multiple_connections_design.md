# 多网关、多连接与用户私有数据流

2026-12-16 · 分拆部署的私有网关与 OMS。以下协议需要两端一起升级。

## 1. 目标

用户在任一私有网关下单后，都可以从其他网关查询、撤单。HTTP 请求与 WebSocket 连接可以交叉使用。Nginx 按连接或请求负载均衡，无需会话粘性。所有私有网关按认证得到的用户 ID 选择同一个 OMS 分片。委托、仓位和资金的权威状态仍在 OMS。

**一条用户事件，在每个有对应订阅的网关上只发一份。** 例如用户 10001 在 GW1 有两个订单订阅，在 GW3 有一个，GW2 只有其他用户。OMS 只发给 GW1、GW3。GW1 的两个连接都退出后，OMS 只发给 GW3。所有连接都退出后，该用户的私有事件发送量为零。成交、结算和持久化照常执行。

```mermaid
flowchart LR
    A[浏览器 WS] --> N[Nginx]
    B[机器人 WS] --> N
    C[手机 WS] --> N
    H[HTTP 查询或撤单] --> N
    N -->|浏览器和机器人| G1[GW1]
    N -->|HTTP| G2[GW2]
    N -->|手机| G3[GW3]
    G1 -->|用户 10001| O[用户所属 OMS]
    G2 -->|用户 10001| O
    G3 -->|用户 10001| O
    O -->|HTTP 响应| G2
    O -.->|一份订单事件| G1
    O -.->|一份订单事件| G3
    G1 -.->|本地分发| AB[浏览器和机器人]
    G3 -.->|本地分发| CC[手机]
```

图中虚线表示经已有 WebSocket 回写。GW2 即使处理了该用户的 HTTP 请求，也不会因此订阅他的私有事件。

## 2. 现有能力和改动边界

- [services/pri-gateway/src/state.rs](../services/pri-gateway/src/state.rs) 按用户路由命令，按网关、进程代次、连接和用户校验回包。HTTP 请求由本机 pending_rest 关联。
- [services/oms/src/gateway_link.rs](../services/oms/src/gateway_link.rs) 处理 SessionOpen、SessionClose 和 OrderCommand。旧实现按连接重复传输。现在发送线程按活跃网关和频道分发。
- [test-suite/tests/oms/oms_lifecycle.rs](../test-suite/tests/oms/oms_lifecycle.rs) 中的 `same_user_sessions_are_independent` 已覆盖同网关两个连接、另一网关一个连接、跨网关重试和撤单、其他用户撤单被拒绝。HTTP 与 WS 交叉操作、各频道实际收件人和发送份数由 `scripts/multi_gateway_scenario.py` 检查。

保留逐连接会话鉴权、现有用户分片、委托所有权检查和客户委托 ID 查重。只改变私有事件的路由粒度。无需网关互联、集中订阅服务或数据库订阅表。撮合不感知 WebSocket 连接。

## 3. 请求响应与私有事件

| 消息 | 接收者 | 关联方式 |
|---|---|---|
| HTTP 响应、查询结果、下单和撤单 ACK、请求错误 | 原请求所在连接 | 现有 RequestRoute，包含网关 ID、epoch、连接 ID、请求 ID、用户 ID |
| 订单状态变化，包括已受理订单的最终拒绝 | 所有订阅 orders 的该用户连接 | 用户 ID、订单 ID、客户委托 ID |
| 私有成交 | 所有订阅 trades 的该用户连接 | 用户 ID、合约 ID、成交 ID、订单 ID |
| 资金、交易账户、仓位变化 | 订阅对应频道的该用户连接 | 用户 ID 和资产或持仓标识 |

OMS 在单笔和批量撤单入队前检查归属、活动状态和合约，队列携带目录里的 `instrument_id`。批量应答 `BATCH_CANCEL_OK` 的前 5 字节为类型和受理数，后续每 2 字节为一个被拒绝的原请求下标，从 0 开始。发送线程只向指定合约发起 claim，不会因订单已从缓存消失而广播。入队后成交的委托由撮合拒绝撤单。

撤单受理后的拒绝通过私有订单频道发送 `CANCEL_REJECTED`，小端格式为 `[25:u8][order_id:u64][reason:u8]`。原因包括 43（订单已不在簿中）、41（撮合未连接或发布已关闭）、39（系统忙）和 20（无可用合约路由）。这条事件不改变原订单状态，不释放保证金。普通新单和撤单在 claim 遇到背压时返回系统忙，断连时返回撮合不可用，其他合约不等待。更新时需同步部署识别该事件的私有网关。

ACK 只说明请求处理结果。撤单受理后，以订单终态判断是否已撤销或已成交。原始连接断开不影响已受理订单的后续推送。发起请求的连接如果也订阅了该频道，收到一份事件，不能再通过原连接直发第二份。跨连接不承诺 ACK 和事件的到达先后。

| 私有频道 | 内容及触发条件 |
|---|---|
| `orders` | OrderUpdate，含挂单、部分成交、全部成交、撤销及终态原因 |
| `trades` | 每次实际成交的本人明细，含方向、价格、数量、手续费及费币。买卖双方分别产生自己的事件，不暴露对手账户 |
| `balances` | 资金账户按资产更新余额、可用和冻结 |
| `trading_account` | 交易账户权益、可用、占用保证金和委托预留等 |
| `positions` | 按合约和持仓方向更新数量、均价及保证金。数量为零表示移除仓位 |

普通成交、强平、划转、资金费结算、ADL 等由 OMS 在实际变更后产生对应事件。ADL 推送账户和仓位变化，不伪造撮合成交。公网成交流不能代替用户私有成交。账户推送和单体模式的可丢弃语义见 [services/oms/src/risk/account_push.rs](../services/oms/src/risk/account_push.rs)，不能只靠它恢复账本。

## 4. 两级订阅

### 4.1 网关按连接管理

WebSocket 地址为 `/api/pri/v1/ws`。网关从认证结果取得用户 ID，按凭据权限限制频道。订阅请求不得指定用户。HTTP 请求不创建 WS 订阅。

为保留现有机器人登录后直接收单的行为，未显式指定频道时，自动订阅现有客户端已接收且获授权的私有事件，包括 orders。新独立 trades 频道需显式订阅。新增可选认证字段 `channels` 指定初始集合，空数组表示只要请求响应。登录后可增减频道，重复操作幂等。下例为文本请求。

```json
{"type":"subscribe","request_id":"s1","channels":["orders","trades","positions"]}
```

```json
{"type":"unsubscribe","request_id":"s2","channels":["trades"]}
```

每条连接保存自己的频道集合。每个网关为本地每个用户维护各频道的订阅连接列表和汇总掩码。只在某频道人数由 0 变 1 或由 1 变 0 时更新 OMS 的汇总表。每次连接建立和关闭仍要分别发送 SessionOpen、SessionClose，供 OMS 验证命令身份。一次性清理正常退出、网络断开、慢连接被关闭及凭据失效的连接。

| GW1 上用户 10001 的操作 | 本地 orders / positions 订阅数 | 发给 OMS 的汇总集合 |
|---|---:|---|
| A 订阅 orders | 1 / 0 | orders |
| B 订阅 orders | 2 / 0 | 无变化 |
| B 增加 positions | 2 / 1 | orders、positions |
| A 退出 | 1 / 1 | 无变化 |
| B 取消 orders | 0 / 1 | positions |
| B 退出 | 0 / 0 | 空集合，移除 GW1 |

### 4.2 OMS 按用户、频道选择网关

OMS 回报发送线程维护本分片的订阅表。每个用户只保留有订阅的网关及其频道集合。使用 SmallVec 保存该用户的活跃网关和频道掩码，单网关内联存放。只遍历该用户订阅的网关，支持稀疏 ID，没有 64 个网关的限制。

| 用户 | orders | trades | positions |
|---|---|---|---|
| 10001 | GW1、GW3 | GW3 | GW1 |
| 10002 | GW2 | GW2 | 无 |

例如 10001 成交后，订单更新发两份，私有成交发一份，仓位更新发一份。若 GW1 有 100 个订单订阅，仍只收一份该订单更新。GW2 收到该用户的上述事件数量必须为零。

## 5. 控制消息和生效时点

复用现有 Gateway → OMS 命令流和 OMS → 各 Gateway 回报流。沿用 Aeron IPC 或 UDP、SBE、claim 写入。消息类型在 [libs/transport/src/gateway_link/oms_link.rs](../libs/transport/src/gateway_link/oms_link.rs) 中扩展，保留原有数值。以下是新增逻辑消息，新增类型如下。

| 消息 | 方向 | 关键字段 |
|---|---|---|
| SubscriptionSet | Gateway → 所属 OMS | gateway_id、gateway_epoch、user_id、revision、完整频道掩码 |
| SubscriptionApplied | OMS → 原 Gateway | 相同身份、已生效 revision、已生效掩码 |
| UserEvent | OMS → 单个目标 Gateway | gateway_id、gateway_epoch、user_id、频道、事件负载，必要时附原始追踪信息 |

内部帧沿用原有头部。SessionOpen 和 SessionClose 携带汇总掩码。连接单独调整频道且汇总变化时，发送 SubscriptionSet（8）。三种控制均用 request_id 表示 revision。SubscriptionApplied（9）携带掩码和 8 字节 OMS 输出代次。UserEvent（10）的频道由负载首字节决定。Heartbeat（11）每秒一次，每个分片独立返回输出代次。网关超过 4 秒未收到确认或观察到代次变化时关闭受影响连接，OMS 超过 5 秒未收到心跳清除该网关的订阅。控制重试间隔为 250 ms，关闭时也重试。没有逐单检查。

客户端收到的二进制帧按小端解码。

- 频道掩码中 orders、trades、balances、trading_account、positions 依次占 1、2、4、8、16。默认 29，全部 31。
- 类型 19 后是 UTF-8 JSON，包含字符串 request_id 和生效后的本连接 mask。登录仍返回 AUTH_OK。
- 类型 18 共 70 字节。依次是类型 u8、合约 ID u16、成交 ID u64、订单 ID i64、方向 u8、流动性角色 u8、价格、数量、手续费、已实现盈亏和毫秒时间戳（五个 i64），接着是 8 字节补零费币，偏移 69 是保证金模式（1 全仓、2 逐仓）。金额、价格及数量沿用 fills 的 1e-8 单位，负手续费为返佣。费币沿用当前交易账户的结算资产。
- 类型 17 为仓位快照。平仓数量为零，反向开仓先清除旧方向。ADL 不产生成交。偏移 50 必带保证金模式（1 全仓、2 逐仓），数量归零只删除对应模式的仓位。普通帧共 51 字节。显式订阅 positions 的连接在 ADL 仓位帧偏移 51 处多收一个原因字节 1。旧帧的原因字节与新模式字段位置重合，升级时需同步切换 OMS、私有网关及解码客户端，并重新建立订阅。
- 资金钱包在数据库变更后推送，异步划转按用户合并观察。交易账户从内存状态产生快照。

例如 GW1 只剩订单订阅，随后最后一个连接关闭。下表是同一用户两次控制消息的字段示例，实际传输使用 SBE。

| 消息 | gateway_id | gateway_epoch | user_id | revision | 频道集合 |
|---|---:|---:|---:|---:|---|
| SubscriptionSet | 1 | 42 | 10001 | 17 | orders |
| SubscriptionSet | 1 | 42 | 10001 | 18 | 空，掩码为 0 |

这两条指令仅影响 GW1 的记录。GW3 的订阅独立保留。

1. 网关在本地登记连接后发送会话和订阅变化。对同一网关进程的同一用户，revision 单调增加，清空后重订也不复用旧值。可直接取该进程递增的控制序号。
2. OMS 校验来源网关、当前 epoch、用户分片和有效会话。空集合即使在最后一个 SessionClose 之后到达也必须能清理。保留已处理版本以拒绝迟到的旧登记，旧代次失效后释放。
3. OMS 发送线程串行应用订阅变化与事件分发。更新整份掩码后异步回送生效通知。重复版本返回已应用结果，旧版本不覆盖新状态。网关保留未确认的最新集合，入队失败或未确认时由后台重试，包括空集合。SessionClose 同样不能静默丢弃。
4. 初始自动订阅随认证完成，沿用现有 AUTH_OK。显式新增订阅在 OMS 应用后向客户端报告成功。若本地已有已生效的同频道订阅，直接完成本地登记。这个确认只发生在订阅变化时。每笔下单、撤单、回报均无需查询对端就绪情况。
5. 本地取消订阅立即停止向该连接分发。OMS 应用移除后不再向该网关发布该用户的对应事件，尚未发布的积压事件在发送前重新检查目标。已经写入 Aeron 的在途帧无法撤回，到达时网关再次按当前用户、频道及连接状态过滤。已写给客户端的数据无法撤回。

## 6. 正常数据路径

```mermaid
sequenceDiagram
    participant H as HTTP 客户端
    participant G1 as GW1
    participant O as 用户所属 OMS
    participant M as 撮合
    participant G3 as GW3
    participant W as 手机 WS
    W->>G3: 认证并订阅 orders
    G3->>O: SessionOpen 和 SubscriptionSet
    O-->>G3: 认证及订阅生效
    G3-->>W: AUTH_OK
    H->>G1: POST /api/pri/v1/orders
    G1->>O: 已认证下单请求
    par 原请求响应
        O-->>G1: 原请求 ACK
        G1-->>H: HTTP 响应
    and 订单状态
        O->>M: NewOrder
        M-->>O: OPEN
        O-->>G3: UserEvent orders
        G3-->>W: OrderUpdate OPEN
    end
    W->>G3: 按订单 ID 撤单
    G3->>O: CancelOrder
    O-->>G3: 撤单请求 ACK
    G3-->>W: 仅原连接接收
    O->>M: CancelOrder
    M-->>O: CANCELED
    O-->>G3: UserEvent orders
    G3-->>W: OrderUpdate CANCELED
```

本例 GW1 只有 HTTP 请求。跨网关按订单 ID 查询用 `GET /api/pri/v1/orders?order_id=...`，撤单用 `DELETE /api/pri/v1/orders?order_id=...`。OMS 根据认证身份检查归属。单笔 HTTP 撤单通过鉴权、限流和分片检查后，优先查 OMS 的 pending_meta 和活跃订单归属。确认属于当前用户就直接向撮合提交，未命中时保留原有数据库及触发单处理。批量撤单路径不变。

### 6.1 ACK 后立即跨网关查询

[services/oms/src/entry/rest/trading/orders.rs](../services/oms/src/entry/rest/trading/orders.rs) 按 ID 查询时先读 Redis 活跃订单，未命中再读 PostgreSQL。两份投影都可能落后于 OMS。即使 GW1 已返回 ACK，GW2 立即查询仍可能得到空列表或旧状态。历史订单与成交查询走 query-service，也存在落库延迟。

第一阶段沿用现有查询路径。客户端保留 ACK 返回的订单 ID，等待私有 OrderUpdate，同时按原订单 ID 退避补查。若超过客户端等待期限仍未查到，显示“状态待确认”，保留该订单继续核对。不能以空列表判定委托不存在，不能用旧投影覆盖已收到的终态，也不能生成新的客户委托 ID 重复下单。请求超时需要重试时复用原客户委托 ID。订阅登记不承担订单查询职责，不延迟 ACK 等待落库。

## 7. 热路径与慢消费者

- OMS 业务线程按用户生成一次事件，交给现有发送队列。新单 ACK 不等待私有事件分发。只在账户状态实际变化时生成相应负载。无目标时跳过网络发送，不影响业务记账。
- OMS 回报发送线程负责查表和发布，按目标网关独立排队、轮转发送。最后一个目标直接接管原负载，其他目标复制一次，向每个目标 claim 后写一份。网关接收后按本地订阅列表分发，多个 WS 写任务共享负载。热路径不访问 Redis、数据库或配置 RPC，不引入 Tokio broadcast。
- 一个网关背压时，保留该网关自己的有序待发消息，继续服务其他网关。不能在共享循环中等待某个网关腾出空间。持续积压至无法继续保存时，隔离该网关的回报通道并使受影响会话断开重连。通过独立的连接健康检查触发恢复，不能指望在已堵满的队列尾部发送故障通知。单条 WS 队列满只关闭该连接。
- 订单和私有成交不得静默跳过后继续宣称数据完整。余额和仓位的完整快照允许按同一业务键合并为最新值，增量不可合并。报表分别统计 ACK 与首条 OrderUpdate。原始请求的追踪 ID 只计入原连接，其他订阅副本不重复计时。

## 8. 断线与恢复

| 情况 | 处理 |
|---|---|
| 单条 WS 关闭 | 网关立即从本地列表移除，必要时提交新集合。最后一个订阅退出时提交空集合 |
| 网关进程退出或链路失效 | OMS 按网关及 epoch 使路由失效，发送线程按网关清理。即使没有待发事件也要检测断链。新代次登记后，拒绝旧代次的事件、注销和订阅更新 |
| OMS 重启或切主 | 网关关闭受影响分片的连接，由客户端重新认证、恢复订阅并补查 |
| 用户重连 | 先订阅并暂存推送，再查询活跃委托、余额、持仓和断线期间成交。按订单身份及成交身份去重。无法判断先后时重新查询最新状态，避免旧快照覆盖已收到的新状态 |

订阅是临时状态，无需写进撮合 WAL。第一阶段不承诺断线期间逐条重放所有中间状态。网关无法确认连续性时应明确通知重新同步或关闭连接。当前仅按连接路由的旧协议无法处理 UserEvent，上线时须协调升级 OMS 和全部私有网关，再启用新路由，避免同时发送两套事件。

## 9. 实施与验收

先扩展现有双网关测试，记录改造前的行为和性能。再实现订阅汇总、定向分发和断线清理，最后补齐独立私有成交及余额、仓位事件。使用三个私有网关、两个 OMS 分片和两套不同合约的撮合。每个用例同时检查 OMS 实际发布记录和客户端收到的消息，不能仅凭客户端没显示数据判断 OMS 已停发。

| 场景 | 通过条件 |
|---|---|
| HTTP、WS 跨网关下单、查询和撤单 | GW1 下单后 GW2 可查可撤。反向及混合协议同样通过。跨网关重试不产生第二笔订单，其他用户无法查询或撤销 |
| 投影滞后 | 在隔离环境暂停两个 writer，GW1 收到 ACK 后从 GW2 立即查询。即使查到空列表或旧值，仍能按原 ID 撤单并接收终态。恢复 writer 后补查结果收敛，无重复下单或重复冻结 |
| 两个网关、三个连接 | GW1 两个同用户连接、GW3 一个，GW2 只有其他用户。每条 orders 事件的 OMS 发布份数分别为 1、0、1，三个订阅者各收一次。ACK 只有原请求收到 |
| 按频道退订和最后连接退出 | 逐行执行第 4 节登记表。仅在 GW1 取消 orders 时仍可收到 positions。最后一条连接退出且 OMS 应用后，GW1 不再收到该用户任何私有事件 |
| 全部离线仍成交 | 原挂单成交，OMS 对该用户发布零份私有事件。重新登录可查到成交、资金和持仓结果 |
| 成交与资金变化 | 部分成交后撤单、全部成交、强平、ADL、划转和资金费结算分别核对适用频道，校验双方数据、平仓归零和无重复 |
| 故障 | 模拟控制队列满、注销重试、旧 epoch 消息、网关崩溃、OMS 重启、慢网关及慢 WS。健康网关继续收发，恢复后无错误订阅或跨用户推送 |
| 性能 | 在相同机器、绑核、Aeron 预分配及预触页设置下，对比单连接、同网关多连接和跨网关多连接。记录吞吐量、ACK 和首条 OrderUpdate 的 P50、P99、P99.9、每网关发布份数、排队深度和断连次数 |

验收重点是单连接交易时延保持同一档位，OMS 的发送次数只随实际订阅网关数增长。第一阶段不改 Nginx 的业务路由，不引入新的常驻服务。

## 10. 本次验证与复测方法

在独立 Linux 主机准备 Aeron Media Driver、Python websockets、Docker 的 PostgreSQL 16 和 Redpanda v24.3.7 镜像。使用独立工作目录，按以下命令验证。测试脚本会启动临时数据库，故障步骤只针对该脚本启动的子进程。

```bash
cargo test --locked -p lightning-gateway -p lightning-oms -p lightning-transport --lib
cargo build --locked --workspace --release --bin gateway --bin oms --bin pg-writer \
  --bin exchange-engine --bin risk-feed --bin lightning-data --bin liquidator --example ws_ack_latency
export OMS_SMOKE_BIN_DIR="${CARGO_TARGET_DIR:-target}/release"
export OMS_SMOKE_AERONMD="$(command -v aeronmd)"
export AERON_TERM_BUFFER_SPARSE_FILE=false AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY=true
OMS_SMOKE_MULTI=1 python3 scripts/run_gateway_oms_smoke.py
OMS_SMOKE_SESSION_TEST=1 python3 scripts/run_gateway_oms_smoke.py
OMS_SMOKE_LIQUIDATOR=cancel-first python3 scripts/run_gateway_oms_smoke.py
cargo test --locked --no-run -p lightning-storage --test adl_live
# 使用上一条命令输出的 adl_live 测试可执行文件路径
OMS_SMOKE_LIQUIDATOR=adl-prepare OMS_SMOKE_PLAN_ADL=1 \
  OMS_SMOKE_ADL_COMMIT_TEST="$ADL_LIVE_BIN" python3 scripts/run_gateway_oms_smoke.py
```

`OMS_SMOKE_MULTI=1` 启用三个网关、两个 OMS 分片和一个运行 BTC_USDT、ETH_USDT 两条撮合线程的引擎进程。测试订单使用 BTC_USDT。测试用的 `OMS_AUDIT_PRIVATE_DELIVERY=1` 在 OMS 实际发布成功后打印用户、网关和频道，仅用于隔离环境验收，生产和性能测试保持关闭。

### Linux 88 上的定频测试

以 `532546f2` 为原版，使用 `scripts/run_gateway_oms_baseline.py` 和 `tools/perf/oms-order-path/run_v2.py` 的 split 模式。每轮 8 条下单连接，每个用户一条，每连接间隔 400 µs，预热 1 万笔后统计 10 万笔。单 OMS、单合约、IPC、驱动预分配、客户端预触页，交易热线程分绑不同逻辑核。双连接场景为每位用户再增加一条只接收的连接。延迟从客户端发出委托算起，单位 µs。三轮取各项中位数，同网关双连接只有一轮。此负载是定频挂单，不能据此推断饱和吞吐或成交时延。

| 场景 | 版本 | OPEN 完成笔/秒 | ACK P50 / P99 / P99.9 | 首条 OrderUpdate P50 / P99 / P99.9 |
|---|---|---:|---|---|
| 每用户单连接 | 原版 | 19557 | 52.08 / 83.94 / 148.81 | 53.75 / 86.67 / 502.18 |
| 每用户单连接 | 新版 | 19540 | 53.58 / 86.83 / 142.06 | 55.47 / 89.65 / 325.99 |
| 同网关双连接 | 原版 | 19550 | 62.96 / 109.89 / 214.69 | 64.10 / 113.18 / 596.51 |
| 同网关双连接 | 新版 | 19539 | 64.33 / 111.04 / 203.50 | 65.44 / 113.77 / 417.55 |
| 跨网关双连接 | 原版 | 19531 | 45.80 / 91.38 / 1772.07 | 47.86 / 116.78 / 1941.90 |
| 跨网关双连接 | 新版 | 19541 | 46.71 / 102.55 / 2227.68 | 48.97 / 138.13 / 2279.36 |
| 跨网关双连接，仅 orders | 原版 | 19284 | 47.42 / 289.83 / 2719.56 | 49.64 / 361.67 / 2725.42 |
| 跨网关双连接，仅 orders | 新版 | 19385 | 46.74 / 284.55 / 2535.27 | 49.41 / 327.55 / 2551.64 |

各轮无拒单、孤立 OPEN 或 ACK 缺失。额外订阅连接合计每轮收到 110000 条订单事件，包含预热。默认订阅新增的委托预留变更会产生交易账户快照。跨网关默认订阅的 OPEN P99 增加约 21 µs，P99.9 也有上升。仅 orders 组在测试机上另用相同探针加入 `channels: ["orders"]`，旧版忽略该字段。该组新旧版本均出现发单调度抖动，不能用不同组的绝对值推断额外推送的开销。第二个网关的线程使用独立逻辑 CPU 16–19，位于系统隔离核 0–11 之外。数据不代表生产环境时延承诺。

性能轮次在 HTTP 撤单修复和 ADL 原因扩展前执行，使用 WS 挂单，不经过 HTTP 撤单或 ADL 结算。额外订阅连接由测试机临时扩展的探针启动，常规 smoke 只验证功能。

### 功能结果与边界

- 同一用户在 GW7 有两个订单订阅、GW9 有一个、GW8 只有其他用户。OPEN 实际发布份数为 1、0、1，GW7 最后一个订单订阅取消后，后续撤单只发给 GW9。断开所有订阅后，成交继续落库。
- 测试环境禁用 Redis 投影并暂停独立 pg-writer，复现新单暂时查不到。WS 和 HTTP 均可跨网关按 ID 撤单，其他用户的撤单被拒绝。恢复 writer 后两笔订单均落为撤销终态。
- 验证了两次反向划转、买卖双方真实成交、一次吃两笔、部分成交后撤销、平仓数量归零。ADL 测试由隔离数据库测试入口提交已准备的两条腿，校验双方交易账户及仓位、显式订阅的原因字节和默认订阅的原有长度。没有开启生产 ADL 自动提交。
- 杀掉一个网关后，其订阅在无订单流量时过期。重启 OMS 分片后，受影响连接重新认证并撤销重启前的订单，另一分片原有连接继续收到新订单及其撤单终态。
- 控制队列满、旧确认、单条慢 WS 由单测覆盖。未实测耗尽整个网关 65536 条待发队列，未覆盖异机 UDP、真实 Nginx 或生产流量。切换时需要同时升级私有网关和 OMS。
