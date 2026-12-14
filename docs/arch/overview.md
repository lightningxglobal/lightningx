# LightningX 服务关系总览

本文按 `services/` 下的分离部署绘制。先从客户端看登录、交易、查询和历史行情，再展开交易、机器人、风控、存储与撮合主备。节点使用可执行文件名，同名节点在不同图中代表同一服务。

**读图约定**　箭头沿业务数据流向。实线表示常规路径，虚线表示按配置启用、启动恢复或管理路径。标有「拉取」的边从数据提供方指向消费方，连接由消费方发起。圆柱表示存储，菱形表示消息流。

## 从客户端看服务入口

沿箭头区分请求和返回数据。客户端取得 JWT 后，分别向私有网关和查询服务出示令牌。登录服务不转发委托，查询服务也不参与撮合。

```mermaid
flowchart TB
    U["Web / App / 交易客户端"]
    U -->|"注册、登录、刷新令牌"| A["services/account<br/>account-service"]
    A -->|"JWT"| U
    U -->|"JWT · 下单和撤单"| G["services/pri-gateway<br/>gateway"]
    G -->|"私有 WebSocket 回报"| U
    U -->|"JWT · 查询本人订单和成交"| Q["services/query<br/>query-service"]
    Q -->|"REST 查询结果"| U
    A <-->|"身份与资料"| DB[("PostgreSQL")]
    G <-->|"指令与回报"| O["oms"]
    O <-->|"订单与执行结果"| E["exchange-engine"]
    O -->|"持久化事件"| W["pg-writer"]
    W -->|"委托、成交、账户、仓位"| DB
    DB -->|"只读"| Q
    subgraph data["services/market-data · 两个独立进程"]
        K["kline-service"]
        D["lightning-data"]
    end
    E -->|"Aeron 成交流"| K
    K -->|"写入已收盘 K 线"| DB
    DB -->|"读取历史行情"| D
    D -->|"GET /api/klines"| V["行情客户端"]
    subgraph placeholders["仅有占位入口 · 未接入业务"]
        AD["services/admin"]
        AN["services/analytics"]
    end
    classDef placeholder fill:#f1f5f9,stroke:#64748b,color:#334155,stroke-dasharray:4 3
    class AD,AN placeholder
```

| 入口文件 | 当前职责 |
|---|---|
| [services/account/src/main.rs](../../services/account/src/main.rs) | `account-service` 默认端口 4030。处理注册、登录、JWT 刷新、个人资料、密码和 KYC。交易保证金与仓位由 OMS 管理。 |
| [services/query/src/main.rs](../../services/query/src/main.rs) | `query-service` 默认端口 4050。按登录身份只读查询资金账户、交易账户、仓位、订单、成交和划转。写库前，客户端可能先从私有 WebSocket 收到更新。 |
| [services/admin/src/main.rs](../../services/admin/src/main.rs) | 目前仅打印启动示例。现有管理路由可查 [services/oms/src/entry/rest/router.rs](../../services/oms/src/entry/rest/router.rs) 和 [services/oms/src/mgmt/server.rs](../../services/oms/src/mgmt/server.rs)，不经过 `admin` 进程。 |
| [services/analytics/src/main.rs](../../services/analytics/src/main.rs) | 目前仅打印启动示例，没有订阅成交、查询数据库或提供分析接口。 |

**为什么没有 `services/kline-service/`？** [services/market-data/Cargo.toml](../../services/market-data/Cargo.toml) 在同一个 Cargo 包 `lightning-market-data` 中声明了两个 `[[bin]]`，可分别启动。

- [services/market-data/src/bin/kline_service.rs](../../services/market-data/src/bin/kline_service.rs) 编译为 `kline-service`，订阅撮合成交流，聚合 1 分钟、5 分钟、15 分钟和 1 小时的 K 线，收盘后写入 PostgreSQL 的 `klines` 表。
- [services/market-data/src/bin/data_server/main.rs](../../services/market-data/src/bin/data_server/main.rs) 编译为 `lightning-data`，通过 HTTP 提供历史 K 线等公开查询。实时 K 线推送则由 `services/pub-gateway` 下的 `market-data-gateway` 负责。

## 1. 交易与行情

```mermaid
flowchart TB
    C["交易客户端"] -->|"REST / 私有 WebSocket"| G["gateway × N<br/>认证与路由"]
    G -->|"Aeron · 按用户路由"| O["oms × M<br/>资金、仓位、风控"]
    O -->|"Aeron · 按合约下单和撤单"| E["exchange-engine × L<br/>定序与撮合"]
    E -->|"OrderUpdate · 目标 OMS"| O
    O -->|"ACK 与私有事件"| G
    G -->|"订单、余额、仓位"| C

    E --> T{"成交流<br/>TradeNotification"}
    T -->|"Maker 成交处理"| O
    E -->|"深度快照"| P["market-data-gateway<br/>公开行情"]
    T --> P
    P -->|"公开 WebSocket"| V["行情订阅者"]
    T --> K["kline-service<br/>聚合已收盘 K 线"]
    O -->|"PersistEvent"| S{"持久化事件流"}
    S --> W["pg-writer"]
    S --> R["redis-writer"]
    S --> LQ["liquidator"]

    classDef core fill:#dbeafe,stroke:#2563eb,color:#172554
    classDef stream fill:#fef3c7,stroke:#b45309,color:#451a03
    class G,O,E core
    class T,S stream
```

- **路由是 N × M × L。** 网关按用户定位 OMS，OMS 按合约选择撮合输入流。多个 OMS 可以同时向同一个合约下单，主撮合负责定序。每个账户由其归属 OMS 更新。
- **ACK 与订单终态分开。** 网关收到的受理回报不能代替订单流。成交双方分属不同 OMS 时，Taker 所在 OMS 处理定向执行明细和订单更新，Maker 所在 OMS 从成交流处理自己的挂单成交。两侧分别推送私有回报。
- **公开成交与私有回报分开。** 行情网关订阅成交和深度，向客户端发布盘口、成交、Ticker 和实时 K 线。公开成交不能代替账户回报。订单响应不等待数据库写入。

| Aeron 消息 | 发布方 | 消费方 | 流标识 |
|---|---|---|---|
| 下单、撤单 | OMS | 对应合约的主撮合 | `orders_stream_for_symbol` |
| 私有订单更新及执行明细 | 主撮合 | 目标 OMS | `200 + desk_id` |
| 成交 | 主撮合 | OMS、行情网关、K 线服务 | `3` |
| 深度 | 主撮合 | 行情网关 | `4`（每侧最多 20 档），`5` 和 `6` 已定义，当前撮合未发布 |
| 持久化事件 | OMS | 两个 writer、liquidator | `30`，固定 `aeron:ipc` |

Aeron Media Driver 提供传输。表中 IPC 流的发布者与订阅者需共享驱动，不能靠切换全局 UDP 配置跨机。流定义见 [libs/transport/src/aeron/aeron_channels.rs](../../libs/transport/src/aeron/aeron_channels.rs)。

## 2. 两个机器人如何产生测试成交

```mermaid
flowchart TB
    X["外部交易所"] -->|"WebSocket 最优买卖价"| D["external-data"]
    D -->|"gRPC 拉取 GetBbos"| M["market-maker-bot"]
    M -->|"PostOnly 报价与撤单"| G["gateway"]
    G -->|"私有订单流"| M
    G <-->|"下单与私有回报"| E["oms ↔ exchange-engine"]
    E -->|"撮合深度"| P["market-data-gateway"]
    P -->|"WebSocket depth.symbol"| I["ioc-bot"]
    I -->|"限价 IOC"| G
    G -->|"私有订单流"| I
```

两个程序来自同一个包，使用不同测试账户。Maker 把外部交易对映射到内部合约，启动时清理自己遗留的活跃报价。更新时保留重叠档位，撤掉过期档位并补齐缺口。

IOC 机器人只连本机测试网关，按本地卖一买入、买一卖出。仅当前委托的私有 `Filled` 或 `Canceled` 允许下一笔，包含部分成交后撤余量、零成交撤销。盘口会在发送与撮合之间变化，一笔 IOC 可能跨多档成交。配置见 [services/market-maker-bot/README.md](../../services/market-maker-bot/README.md)。

## 3. 标记价、强平与 ADL

```mermaid
flowchart TB
    X["external-data"] -->|"gRPC 拉取外部 BBO"| F["risk-feed<br/>计算标记价"]
    P["market-data-gateway"] -.->|"内部 WebSocket /ws/bbo"| F
    F -->|"gRPC 拉取 GetMarkPrices"| O["oms"]
    F -->|"gRPC 拉取 GetMarkPrices"| L["liquidator"]
    D["lightning-data"] -->|"HTTP 合约目录"| L
    DB[("PostgreSQL")] -.->|"启动时加载账户与仓位基线"| L
    O -->|"Aeron IPC · PersistEvent 增量"| L
    L -.->|"Aeron 强平指令 · 按账户归属分发"| O
    O -->|"撤单、强平 IOC"| E["exchange-engine"]
    E -->|"执行结果"| O
    L -.->|"可选记录 ADL 配对与计划"| DB
```

OMS 和 liquidator 各自向 risk-feed 拉取标记价。内部 BBO 需要单独启用 `MARKET_BBO_ADDR`，与公开深度订阅端口分开。

liquidator 用数据库基线和 OMS 增量维护风险视图。未配置 `LIQUIDATOR_COMMAND_CHANNEL` 时只观察。启用指令输出后，由 OMS 校验账户状态、处理撤单和强平，撮合只接收交易指令。ADL 不进订单簿，可选的 `adl_cases` 记录与实际入账是不同步骤，资金和仓位由归属 OMS 更新。

## 4. 账户、持久化与查询

```mermaid
flowchart TB
    U["用户"] -->|"注册、登录、刷新 JWT"| A["account-service"]
    U -->|"交易和划转"| G["gateway"]
    G -->|"常规交易请求 · Aeron"| O["oms"]
    G -.->|"划转 · HTTP 管理端口"| O
    A <-->|"用户档案与认证数据"| DB[("PostgreSQL")]
    O <-->|"钱包划转、启动恢复"| DB
    O --> S{"PersistEvent"}
    S --> W["pg-writer"]
    S --> R["redis-writer"]
    W -->|"委托、成交、账户、仓位、资金费"| DB
    DB -.->|"冷启动回填"| R
    R -->|"热订单索引"| RC[("Redis")]
    RC -->|"订单查询与去重"| O
    K["kline-service"] -->|"已收盘 K 线"| DB
    DB --> Q["query-service"]
    Q -->|"私有 REST 查询"| U
    DB --> D["lightning-data"]
    D -->|"合约、成交历史、K 线"| V["公开 REST 客户端"]
    D -.->|"HTTP 历史行情补载"| P["market-data-gateway"]
```

| 需要的数据 | 入口 | 使用边界 |
|---|---|---|
| 当前订单、余额和仓位变化 | `gateway` 私有 WebSocket | 登录后收增量，重连后重新读取账户和仓位快照 |
| 个人订单、逐笔成交、资金账户、交易账户、仓位和划转记录 | `query-service` REST | 按身份读取 PostgreSQL，异步写入期间可能落后于私有回报 |
| 实时公开行情 | `market-data-gateway` WebSocket | 来自撮合公开流，不带账户状态 |
| 合约目录、市场成交历史和 K 线 | `lightning-data` REST | 从 PostgreSQL 读取，供客户端和内部服务查询 |

资金账户的钱包余额保存在 PostgreSQL。资金账户与交易账户之间通过 `/api/transfers` 划转，归属 OMS 管理交易保证金。Redis 保存热订单索引，也可供账户服务、网关和查询服务刷新令牌撤销信息。图中省略这些认证缓存连线。

## 5. 撮合同机热切换与异机恢复

```mermaid
flowchart TB
    O["各 OMS"] -->|"同一合约的请求"| A
    subgraph host["主机所在服务器"]
        A["主撮合<br/>定序"] -->|"本地有序输入"| M["撮合工作线程"]
        A -->|"异步写入"| W[("输入 WAL")]
        A -.->|"Aeron IPC 定序副本"| B["同机 standby<br/>静默撮合"]
        W -.->|"缺帧时追赶"| B
        W -.->|"读取 WAL"| T["撮合进程内 WAL 发布线程"]
    end
    M -->|"订单回报、成交、深度"| OUT["OMS 与行情消费者"]
    T -.->|"可选异机复制"| RP[("Redpanda")]
    RP -.->|"按合约重放"| C["异机 secondary"]
```

同机 standby 支持计划切换和滚动升级，接管前不对外发业务回报。快照与 WAL 用于恢复撮合状态。普通回报不等待备机确认或逐笔刷盘。异机 secondary 另需配置 `MATCHER_REDPANDA_BROKERS` 等复制参数，异步复制可能落后，不能据此承诺断电零丢失。公共交易链路不依赖 Redpanda、Aeron Archive 或 Cluster。

详细流程见 [docs/matcher/matcher-data-flow.md](../matcher/matcher-data-flow.md) 和 [docs/ops/matcher-hot-switch-upgrade.md](../ops/matcher-hot-switch-upgrade.md)。

## 6. 源码与进程对照

| 源码目录 | 可执行文件 |
|---|---|
| [services/pri-gateway](../../services/pri-gateway) | `gateway` |
| [services/pub-gateway](../../services/pub-gateway) | `market-data-gateway` |
| [services/oms](../../services/oms) | `oms`，另有合并网关与 OMS 的兼容入口 `desk-server` |
| [services/matching-engine](../../services/matching-engine) | `exchange-engine` |
| [services/external-data](../../services/external-data) | `external-data` |
| [services/market-maker-bot](../../services/market-maker-bot) | `market-maker-bot`、`ioc-bot` |
| [services/risk-feed](../../services/risk-feed) | `risk-feed` |
| [services/liquidator](../../services/liquidator) | `liquidator` |
| [services/account](../../services/account) | `account-service` |
| [services/query](../../services/query) | `query-service` |
| [services/market-data](../../services/market-data) | `lightning-data`、`kline-service` |
| [services/pg-writer](../../services/pg-writer) | `pg-writer` |
| [services/redis-writer](../../services/redis-writer) | `redis-writer` |
| [services/admin](../../services/admin)、[services/analytics](../../services/analytics) | `admin`、`analytics` 目前只有占位入口，未接入业务链路 |
