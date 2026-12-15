# LightningX 服务关系总览

本文按 `services/` 下的分离部署绘制。先从客户端看登录、交易、查询和历史行情，再展开交易、机器人、风控、存储与撮合主备。后端服务节点使用可执行文件名，同名节点在不同图中代表同一服务。

**读图约定**　箭头沿业务数据流向。实线表示常规路径，虚线表示按配置启用、启动恢复或管理路径。标有「拉取」的边从数据提供方指向消费方，连接由消费方发起。圆柱表示存储，菱形表示消息流。

## 两个 Web 前端分别连接哪些服务

下图展示规划中的接入方式。**`web-exchange` 面向终端交易用户，`admin-web` 面向平台管理员。** 两者是前端应用，不属于下方 Rust 可执行程序清单。

```mermaid
flowchart LR
    U["终端用户"] --> WEB["web-exchange<br/>交易前端"]
    WEB <-->|"REST · 注册、登录、JWT"| A["account-service"]
    WEB <-->|"私有 WebSocket · 委托与回报<br/>REST · 资金划转"| G["gateway"]
    WEB <-->|"REST · 账户、仓位、订单、成交"| Q["query-service"]
    WEB <-->|"公开 WebSocket · 订阅实时行情"| P["market-data-gateway"]
    WEB <-->|"REST · 合约目录、历史 K 线"| D["lightning-data"]
    OP["管理员"] --> UI["admin-web<br/>管理前端"]
    UI <-->|"管理命令与结果"| AD["admin"]
    classDef frontend fill:#dbeafe,stroke:#2563eb,color:#172554
    class WEB,UI frontend
```

以用户打开交易页为例，`web-exchange` 从 `lightning-data` 加载合约目录和历史 K 线，向 `market-data-gateway` 订阅实时深度、成交和 K 线。登录取得 JWT 后，前端用该令牌连接私有网关并查询本人数据。委托状态、余额与仓位变化走私有 WebSocket，重连后重新拉取快照。用户下单无需经过管理后台。

## 账户、管理与分析的职责

下图同时展示现有接口和目标分工。**仅在本图中，实线表示已有接口，虚线表示规划中的服务关系。** 管理员通过 `admin-web` 操作，交易用户通过 `account-service` 管理身份，通过 `query-service` 查询自己的数据。

```mermaid
flowchart TB
    U["交易用户"] -->|"注册、登录、安全认证"| A["account-service<br/>用户身份与凭证"]
    U -.->|"API Key 管理"| A
    U -->|"查询本人账户、仓位、订单、成交"| Q["query-service<br/>个人数据查询"]
    DB[("PostgreSQL")] -->|"只读"| Q
    OP["管理员"] -.->|"下达命令、查看结果"| UI["admin-web"]
    UI -.->|"管理请求"| AD["admin<br/>解析、转发、汇总结果"]
    AD -.->|"注册、上市、下市合约"| D["lightning-data"]
    AD -.->|"查询平台账户"| F["保险基金账户 / 佣金账户"]
    AD -.->|"检查运行状态"| SYS["各子系统"]
    DB -.->|"已落库的账户、仓位及交易记录"| AN["analytics<br/>对账与盈亏分析"]
    O["各分片 OMS"] -.->|"账户与仓位状态"| AN
    AN -.-> OUT["对账差异 / PnL 报表"]
    classDef planned fill:#fff7ed,stroke:#c2410c,color:#7c2d12,stroke-dasharray:4 3
    class UI,AD,AN planned
```

| 服务入口 | 职责与实现进度 |
|---|---|
| [services/account/src/main.rs](../../services/account/src/main.rs) | `account-service`（默认端口 4030）负责用户注册、凭证和安全认证。已有登录、JWT 刷新、个人资料、密码和 KYC 接口。API Key 的创建、查看和撤销归该服务负责，当前路由尚未提供这些接口。 |
| [services/admin/src/main.rs](../../services/admin/src/main.rs) | `admin` 是 `admin-web` 的后端，负责解析管理员命令、转发给对应子系统并返回结果。当前为占位入口。 |
| [services/analytics/src/main.rs](../../services/analytics/src/main.rs) | `analytics` 负责比对 PostgreSQL 与 OMS 的状态，列出差异，并根据历史数据分析盈亏（PnL）。当前为占位入口。 |
| [services/query/src/main.rs](../../services/query/src/main.rs) | `query-service`（默认端口 4050）提供本人资金账户、交易账户、仓位、订单、成交和划转的只读 REST 查询。它读取已落库的数据，不执行跨系统对账。 |

### 管理命令如何分发

- 管理员在 `admin-web` 的**合约管理**页面注册、上市或下市合约。`admin` 解析命令并交给 `lightning-data` 执行，再把处理结果返回页面。当前 [services/market-data/src/bin/data_server/main.rs](../../services/market-data/src/bin/data_server/main.rs) 已提供合约目录查询，管理写接口尚未接入。
- 管理员通过后台检查**平台资金**，分别查看保险基金账户和平台收取手续费的佣金账户。图中这两项是查询对象，具体由哪个子系统提供查询接口尚未指定。
- `admin` 汇总各子系统的**运行状态**供后台查看。现有 OMS 管理接口见 [services/oms/src/entry/rest/router.rs](../../services/oms/src/entry/rest/router.rs) 和 [services/oms/src/mgmt/server.rs](../../services/oms/src/mgmt/server.rs)，目前尚未经过 `admin` 转发。

### 对账和 PnL 分析看什么

对账时，`analytics` 按账户找到归属 OMS，对照同一时点的交易账户余额、委托保证金和各合约仓位。OMS 异步写库，核对时需要区分尚未落库的更新和实际差异。

即使用户已平仓，`analytics` 仍可从 `fills` 按用户汇总已实现盈亏和手续费。`funding_history` 只记录合约级资金费汇总，无法直接查出某位用户的资金费。从迁移 `064_funding` 起，`funding_payments` 按用户保存实际入账的收付明细，正值为收入、负值为支出。旧结算没有回填个人账单。计算未实现盈亏还需要相应时点的仓位和标记价。

## 永续资金费

```mermaid
flowchart LR
    ME[exchange-engine] -->|Aeron 深度| PUB[pub-gateway]
    PUB -->|内部 WebSocket 盘口| RF[risk-feed]
    EX[external-data] -->|外部现货 BBO| RF
    LD[lightning-data] -->|Catalog 费率参数| RF
    RF -->|gRPC 最新价格和费率| PUB
    PUB -->|快照和二进制推送| WEB[web-exchange]
    RF -->|分钟采样及结算决定| PG[(PostgreSQL)]
    RF -->|已持久化的决定| RP[Redpanda 专用单分区]
    RP -->|按分片独立消费| OMS[OMS]
    OMS -->|原有持久化通路| PW[pg-writer]
    PW -->|账户、收付明细及结算历史| PG
    PG -->|公共历史和采样| LD
    LD -->|历史查询| PUB
    PG -->|个人收付明细| Q[query-service]
    Q -->|经 Nginx 认证请求| WEB
```

- 交易页先读 `GET /api/pub/v1/funding?symbol=BTC_USDT`，随后通过 `/api/pub/v1/ws` 订阅 `funding.BTC_USDT`。网关从内存提供快照。费率按十亿分之一传输，空值表示不可用，零是有效费率。
- 公共历史和分钟采样分别用 `GET /api/pub/v1/funding-history` 和 `GET /api/pub/v1/funding-samples`。传入 `symbol`，时间范围为 `(from_ns, until_ns]`，按 `limit` 和 `offset` 分页。
- 登录后通过 `GET /api/pri/v1/history/funding-payments` 查询本人明细，可指定 `symbol`、`page`、`page_size`。用户身份来自令牌。确认结算后，已打开的历史弹窗会刷新。
- 启用前先应用 [migrations/064_funding.sql](../../migrations/064_funding.sql)，升级 pg-writer 和历史查询服务，再在结算边界之外为全部 OMS 和 risk-feed 指定相同的 `FUNDING_CONFIG` 文件。未配置的 OMS 仍使用原定时器，不能混用。合约参数和采样条件见 [services/risk-feed/README.md](../../services/risk-feed/README.md)。
- 每个 OMS 在处理决定时使用本地持仓。单分区统一了各合约的决定顺序，但它和成交通道没有共享序号。上线前仍需验证结算瞬间并发成交的持仓归属，以及分片在内存扣费和落库之间重启的恢复行为。过期的未结决定需要核对历史持仓，不能直接向新持仓补扣。

## 行情服务的两个可执行程序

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
| [services/admin](../../services/admin) | `admin`，规划为 `admin-web` 的管理后端 |
| [services/analytics](../../services/analytics) | `analytics`，规划用于对账和 PnL 分析 |
