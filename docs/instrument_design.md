# Instrument 合约定义与交易规则设计

2026-12-15 · 目标设计，供后续实现使用。本文不改变现有数据库、交易参数或服务行为。

统一使用 **Instrument** 表示交易标的，数据库主表叫 `instruments`。`symbol` 是对外代码，例如 `BTC_USDT`。内部使用稳定的 `instrument_id`。资产与合约由 `lightning-data` 统一管理，各服务从同一份定义生成本地运行时数据。

## 1. 范围与现状

第一阶段提供资产、合约、交易规则、风险分档、资金费率参数和撮合路由，实际交易只开放 **USDT 结算、按基础资产计量的线性永续合约**。先支持启动加载和受控重启生效，保留历史版本供快照恢复与 WAL 重放。

当前 `symbols` 只有 `symbol`、`base_asset`、`quote_asset`、`active`、`created_at`、`instrument_id` 六列。[symbol_rules.rs](../libs/domain/src/symbol_rules.rs) 中的 `SymbolRules::try_for_symbol` 按代码选择 BTC、ETH、SOL 的参数。[main.rs](../services/market-data/src/bin/data_server/main.rs) 注册的 `GET /api/instruments` 提供 ID 与代码映射。当前仅插入一条数据库记录还不能让各服务按新合约规则交易。

设计参考 Go 仓库的 `internal/contract/instrument/types.go`、`internal/instrumentstore/schema/002_instrument.sql`、`internal/contract/riskparams/riskparams.go` 和 `internal/adminapi/catalogpkg/catalogpkg.go`。沿用稳定身份、规则版本和启动编译的做法，保留 Rust 的 16 位 ID。

## 2. 数据模型

```mermaid
erDiagram
    assets ||--o{ instruments : underlying
    assets ||--o{ instruments : quote
    assets ||--o{ instruments : settlement
    assets ||--o{ instruments : margin
    assets ||--o{ instruments : multiplier_unit
    instruments ||--o{ instrument_rules : revisions
    instrument_rules ||--o{ instrument_risk_tiers : tiers
    instrument_rules ||--o| instrument_funding : funding
    instruments ||--o| instrument_routes : routing
```

- Rust 的 `InstrumentId` 和 `AssetId` 均为 `u16`，0 保留，有效范围 1–65,535。PostgreSQL 用 `INTEGER` 加范围约束。两个 ID 空间独立分配，已分配的 ID 永不复用，下市保留记录。
- 下文列出逻辑类型。时间使用 UTC，数据库用 `timestamptz`。`?` 表示允许为空。精确小数在管理 API 中用十进制字符串传递，数据库使用定点数，加载时转换为整数。禁止用浮点数推导价格和数量是否合法。
- `scale` 表示小数位数。价格、数量、资产金额分别使用各自的精度。展示精度不参与记账。所有示例均用于说明字段含义，迁移时保留现行参数。

### 2.1 assets

| 字段 | 类型 | 含义 |
|---|---|---|
| `asset_id` | u16 | 主键 |
| `code` | string | 唯一资产代码，如 BTC、USDT |
| `name` | string | 资产名称，如 Bitcoin |
| `scale` | u8 | 记账精度，如 8 |
| `display_scale` | u8 | 默认展示精度，如 6 |
| `active` | bool | 是否可用于新业务，停用后仍可解释历史账目 |
| `created_at` | timestamp | 创建时间 |

### 2.2 instruments

| 字段 | 类型 | 含义或示例 |
|---|---|---|
| `instrument_id` | u16 | 主键 |
| `symbol` | string | 唯一交易代码，如 BTC_USDT。迁移期间遵守现有协议的 16 字节上限 |
| `display_name` | string | BTC/USDT Perpetual |
| `product_type` | enum | SPOT、PERPETUAL、FUTURE、OPTION |
| `payoff_type` | enum | LINEAR、INVERSE |
| `underlying_asset_id` | u16 | 标的资产，如 BTC |
| `quote_asset_id` | u16 | 报价资产，如 USDT |
| `settlement_asset_id` | u16 | 盈亏结算资产 |
| `margin_asset_id` | u16 | 保证金资产 |
| `qty_unit` | enum | BASE_ASSET 按基础资产计量，CONTRACT 按张计量 |
| `multiplier` | decimal | 每个数量单位对应的资产数量，必须大于 0 |
| `multiplier_asset_id` | u16 | 乘数的计量资产 |
| `price_scale` / `qty_scale` | u8 | 价格与下单数量精度，如 2 和 6 |
| `lifecycle` | enum | 当前生命周期 |
| `trading_mode` | enum | 当前交易模式 |
| `listing_time` / `last_trade_time` | timestamp? | 上市与最后交易时间 |
| `expiry_time` / `settlement_time` / `delisting_time` | timestamp? | 到期、结算和下市时间，永续合约通常没有到期时间 |
| `settlement_rule_id` | u32? | 预留交割规则引用 |
| `current_revision` | u32? | 当前生效的完整规则版本，未发布的草稿可为空 |
| `created_at` | timestamp | 创建时间 |

所有资产引用都指向 `assets.asset_id`。上市后固定 ID、代码、产品类型、收益类型、资产关系、计量单位、乘数及精度。不能通过修改这些字段重新解释存量订单、持仓和账本。

**乘数的单位必须明确。**

| 示例 | qty_unit | multiplier | multiplier_asset |
|---|---|---:|---|
| BTC_USDT 线性永续，按 BTC 下单 | BASE_ASSET | 1 | BTC |
| BTC_USDT 线性合约，按张下单 | CONTRACT | 0.001 | BTC |
| BTC_USD 反向合约，按张下单 | CONTRACT | 100 | USD |

按基础资产计量时，乘数固定为 1，计量资产为标的资产。线性合约按张交易时，100 张 × 0.001 BTC/张 = 0.1 BTC。若价格为 60,000 USDT/BTC，名义金额为 6,000 USDT。反向合约按报价资产定义每张面值，盈亏和保证金需要独立公式。现有 `notional_scale` 是定点换算参数，不能直接当成合约乘数。

**生命周期和交易模式共同决定准入。** 生命周期为 PRELISTED、LISTED、EXPIRED、SETTLING、SETTLED、DELISTED。只有 LISTED 可以接收普通新单。

| LISTED 下的模式 | 普通客户操作 |
|---|---|
| OPEN | 按交易规则下单、撤单 |
| CLOSE_ONLY | 只允许减少已有仓位的限价单及撤单，OMS 校验可平数量 |
| HALTED | 暂停客户新单，允许撤单。交易版本兼容时仍允许 OMS 专用强平 IOC |

下市前处理存量委托、持仓和结算。状态切换由管理流程明确执行，撮合状态机不读取本机挂钟自行切换。合约原有 `active` 在迁移完成后退出使用。

### 2.3 instrument_rules

主键为 `(instrument_id, revision)`。每个版本保存完整规则。限价单和市价单可以独立配置。下表数值为说明性示例。

| 字段 | 示例 | 含义 |
|---|---:|---|
| `tick_size` | 0.01 | 最小价格变动 |
| `min_price` / `max_price` | 0.01 / 10000000 | 委托价格上下限 |
| `limit_qty_step` | 0.000001 | 限价单数量步长 |
| `limit_min_qty` / `limit_max_qty` | 0.0001 / 100 | 限价单数量范围 |
| `market_qty_step` | 0.000001 | 市价单数量步长 |
| `market_min_qty` / `market_max_qty` | 0.0001 / 20 | 市价单数量范围 |
| `min_notional` / `max_notional` | 5 / 5000000 | 单笔名义金额范围，第一阶段以 USDT 计 |
| `allowed_order_types` | 位图 | 启用的委托类型 |
| `allowed_limit_tifs` / `allowed_market_tifs` | 位图 | 各自允许的有效期策略，沿用现有协议编码 |
| `max_open_orders` / `max_trigger_orders` | 整数 | 每用户在本合约的活跃单与条件单上限 |
| `limit_price_band_bps` / `market_price_band_bps` | 基点 | 限价单和市价单的价格保护范围 |
| `max_position_qty` / `max_open_interest` | 数量 | 单用户持仓上限与全市场未平仓量上限 |
| `default_leverage` / `max_leverage` | 倍数 | 默认和最大杠杆，实际还受风险档位限制 |
| `maker_fee_bps` / `taker_fee_bps` | 基点 | 默认手续费率，支持小数基点和负 Maker 费率 |
| `liquidation_fee_bps` | 基点 | 强平手续费率 |
| `adl_enabled` | bool | 是否启用自动减仓 |
| `isolated_enabled` / `cross_enabled` | bool | 是否支持逐仓、全仓 |
| `portfolio_margin_enabled` | bool | 组合保证金能力预留，第一阶段关闭 |
| `effective_at` | timestamp | 生效时间记录，实际采用的版本由发布流程确定 |

1 基点为 0.01%。价格和数量步长必须为正，边界必须对齐相应步长。**最小数量与数量步长分别校验**。例如步长为 0.000001、最小数量为 0.0001 时，0.000050 虽对齐步长，仍需拒绝。名义金额限制另行校验。

已存在挂单、持仓或以 ticks/lots 记账的历史记录时，改变网格会改变整数的经济含义。第一阶段禁止对已上市合约直接变更价格和数量网格。迁移旧数据时也不能根据已有示例补设新限制。

### 2.4 instrument_risk_tiers

主键为 `(instrument_id, revision, tier)`。每档保存 `max_notional`、`max_leverage`、`initial_margin_rate`、`maintenance_margin_rate` 和 `maintenance_margin_deduction`。扣减额使用结算资产金额，费率用定点比例，表中以百分比展示。

| tier | 持仓名义金额上限（USDT） | 最大杠杆 | 初始保证金率 | 维持保证金率 |
|---:|---:|---:|---:|---:|
| 1 | 50,000 | 100× | 1% | 0.5% |
| 2 | 250,000 | 50× | 2% | 1% |
| 3 | 1,000,000 | 25× | 4% | 2% |
| 4 | 5,000,000 | 10× | 10% | 5% |

按上限严格递增排序，选择首个覆盖持仓名义金额的档位，恰好等于上限仍属于本档。OMS 和 liquidator 使用同一版本、档位边界、扣减额和取整规则。上述示例不作为生产风险参数。

### 2.5 instrument_funding

每个永续合约规则版本最多一条，主键为 `(instrument_id, revision)`。

| 字段 | 含义 |
|---|---|
| `funding_interval_secs` | 结算间隔，单位秒 |
| `funding_anchor_time` | 结算时间基准 |
| `interest_rate` | 每期基础利率 |
| `funding_rate_cap` / `funding_rate_floor` | 每期资金费率上限和下限 |
| `premium_clamp` | 溢价调整限制 |
| `impact_notional` | 计算冲击价格使用的名义金额 |
| `enabled` | 是否启用资金费结算 |

参数、运行状态、结算事实分别存放。继续用 `funding_state` 保存结算进度，由 `pg-writer` 将实际结算结果写入 `funding_history`。历史费率按当期结果查询，不能用新参数重新推算。

### 2.6 instrument_routes

每个已上市合约有唯一的 `instrument_id → matcher_instance_id` 映射，目标是逻辑撮合实例。主备进程共用该身份，热升级和切换不改路由。OMS 按用户分片，多个 OMS 可向同一个 Instrument 所属的撮合实例发单。

## 3. 管理与分发

```mermaid
flowchart TD
    Web[admin-web] --> Admin[admin]
    Admin --> LD[lightning-data]
    LD <--> PG[(PostgreSQL)]
    LD --> GW[pri-gateway]
    LD --> Pub[pub-gateway]
    LD --> OMS[OMS]
    LD --> Match[matcherd]
    LD --> Liq[liquidator]
    LD --> Risk[risk-feed]
    LD --> Query[query-service]
    LD --> Bot[market-maker-bot / ioc-bot]
    LD --> Analytics[analytics]
```

图中下行箭头表示数据来源。第一阶段各服务在启动时主动获取所需目录，交易期间使用进程内数据。

1. 管理员通过 `admin-web` 注册资产和合约，配置规则、风险档位、资金费率和路由。外部行情交易对与内部合约的映射仍由相应行情源或机器人配置维护。
2. `admin` 校验管理员权限、记录操作并转发命令。`lightning-data` 统一分配 ID、校验引用和字段组合、保存定义。其他服务不得自行分配同一资产或合约的 ID。
3. 发布同一版本的交易规则、风险档位和资金费率时，在一个数据库事务中写入并更新当前版本。保留历史版本。生命周期和交易模式变化也要保留当时的状态，供恢复使用。
4. 启动时，服务获取包含资产、定义、版本、状态和所需规则的完整目录。原有 ID 映射接口保持兼容。已配置的合约缺失、引用不完整或产品模型不受支持时，明确报告错误并阻止该合约交易。
5. 第一阶段在受控重启窗口切换规则。恢复交易前核对各相关实例的 `instrument_id`、版本、交易状态和路由。同一合约的主备撮合、所有相关 OMS 及 liquidator 必须使用一致的有效规则。运行中不依赖各进程自行定时刷新来协调生效。

## 4. 运行时与恢复

服务启动时把十进制配置编译为可直接使用的整数。以下为运行时字段示意，各服务只保留需要的部分。

```rust
pub type InstrumentId = u16;
pub type AssetId = u16;

pub struct InstrumentRules {
    pub instrument_id: InstrumentId,
    pub revision: u32,
    pub tick_size_atoms: i64,
    pub lot_size_atoms: i64,
    pub min_price_ticks: i64,
    pub max_price_ticks: i64,
    pub limit_step_lots: i64,
    pub limit_min_lots: i64,
    pub limit_max_lots: i64,
    pub market_step_lots: i64,
    pub market_min_lots: i64,
    pub market_max_lots: i64,
    pub min_notional_atoms: i64,
    pub max_notional_atoms: i64,
    pub trading_mode: TradingMode,
}
```

- 所有订单共用一个最小成交单位 lot。新合约可取两种数量步长换成整数后的最大公约数。两种下单步长分别按 lot 的整数倍校验。存量合约保持原有 lot 含义。
- 使用 `instrument_id` 直接索引本地表。网关在外部边界完成代码与 ID 映射。热路径不查库、不发 RPC、不解析配置、不做字符串查找、不增加锁。加载时检查精度、整除关系和整数溢出。
- 快照保存适用的完整合约定义、资产精度、规则版本和交易状态，或引用随恢复包一并保存的不可变目录。按 WAL 覆盖的历史区间保留对应版本和生效边界。重放使用当时的规则，在服务恢复接单前再切换到目标版本。不能用当前目录覆盖历史定义。
- 受控启用新版本时，若跨版本重放尚未实现，先在旧版本停止接单并排空在途委托，生成可恢复的边界快照并记录对应 WAL 位置。恢复时从对应边界开始，禁止猜测版本。

## 5. 迁移与验收

| 顺序 | 工作 | 验收条件 |
|---|---|---|
| 1 | 盘点 `symbols`、`exchange_config`、代码默认值与部署覆盖项，建立资产与合约数据 | BTC_USDT、ETH_USDT、SOL_USDT 的 ID、步长、金额换算、费率与现行行为一致 |
| 2 | 将 `symbols` 迁至 `instruments`，补齐规则与路由，核对外键、触发器、视图和 `instrument_id_of` 等函数 | 历史订单、成交、持仓、K 线和资金费记录均可按原 ID 查询，旧接口兼容 |
| 3 | 由 `lightning-data` 提供完整目录，逐个替换依赖硬编码的服务 | 新增一组合规的线性永续合约无需改业务源码，各实例取得同一版本 |
| 4 | 验证两种订单网格、金额边界、档位边界、只平仓、暂停、撤单及主备切换 | 网关、OMS、撮合判定一致，OMS 与 liquidator 风险结果一致，切换不改逻辑路由 |
| 5 | 用旧快照和 WAL 重放，再与迁移前同负载对照 | 订单簿、成交、资金与持仓一致，比较吞吐、ACK 和首条 OrderUpdate 的时延分布 |
| 6 | 移除旧参数来源、硬编码和过渡映射 | 每项参数均可追溯到对应 Instrument 版本，服务不再维护各自的产品清单 |

本阶段不实现现货、反向合约、交割合约、期权的实际交易与结算逻辑，不实现组合保证金计算、跨服务动态参数同步或撮合实例自动迁移。预留的枚举与开关不能单独启用尚未支持的业务。

## 6. 目录 API 与本阶段交付范围

数据服务使用 Axum 0.7 提供 HTTP + JSON，Tonic 0.12 提供内部 gRPC，两者都运行在 Tokio 上。管理地址与原有行情 HTTP 端口独立。管理写入经 admin 转发，内部服务用 gRPC，外部客户从 pub-gateway 读取公开快照。

### 6.1 管理写入

以下路径均以 `/api/pri/v1/admin` 开头，ID 使用十进制整数。POST 创建时由服务分配 ID。禁止物理删除。

| 方法 | 路径 | 操作 |
|---|---|---|
| POST | `/assets` | 注册资产 |
| PUT | `/assets/{id}` | 更新名称、展示精度和启用状态 |
| POST | `/instruments` | 创建 PRELISTED 合约 |
| PUT | `/instruments/{id}` | 更新展示名和草稿路由 |
| PUT | `/instruments/{id}/rules` | 替换交易规则 |
| PUT | `/instruments/{id}/risk-tiers` | 替换完整风险档位数组 |
| PUT | `/instruments/{id}/funding` | 替换资金费参数 |
| POST | `/instruments/{id}/list` | PRELISTED → LISTED / OPEN |
| POST | `/instruments/{id}/halt` | 暂停新委托 |
| POST | `/instruments/{id}/resume` | 恢复 OPEN |
| POST | `/instruments/{id}/close-only` | 进入只平仓模式 |
| POST | `/instruments/{id}/delist` | HALTED 后下市，保留历史 |

### 6.2 内部下载

协议见 [catalog.proto](../libs/catalog/proto/catalog.proto)。各服务启动时优先通过一次 GetCatalog 获取一致快照。版本号 0 代表最新版本，指定非零版本可读取历史数据。

| RPC | 用途 |
|---|---|
| `GetAssets` | 全部资产 |
| `GetInstruments` | 全部合约，含草稿、已下市合约和内部规则 |
| `GetInstrument` | 按 ID 或代码查询一个合约 |
| `GetCatalog` | 整体下载资产、合约、规则、分档、资金费参数和路由 |
| `GetCatalogVersion` | 读取当前目录版本 |

增量分发采用 Redpanda 单分区事件流，gRPC 用于全量下载、历史补发和版本检查，不再规划第二条 `WatchCatalog` 订阅链路。SDK、热线程交付和业务生效边界见 [catalog_design.md](catalog_design.md)。

### 6.3 公开查询

pub-gateway 从已发布的内存快照提供 `GET /api/pub/v1/assets`、`GET /api/pub/v1/instruments`、`GET /api/pub/v1/instruments/{symbol}`。合约列表及详情只包含 LISTED 合约。公开字段由白名单选取，不返回撮合路由或内部风险配置。启动后 lightning-data 离线不影响已加载的查询。

旧 `/api/instruments` 仍返回完整的 ID 与代码映射，包含未交易的历史身份。旧 `/api/symbols` 保留活跃代码查询。不要将这两个兼容接口当作新版公开目录。

### 6.4 网络边界与部署配置

```mermaid
flowchart LR
    Client[终端用户] --> Edge[Nginx]
    Edge -->|/api/pub/v1/| Pub[pub-gateway]
    Edge -->|/api/pri/v1/ 客户白名单| Pri[pri-gateway]
    Pub -->|启动时 GetCatalog| Data[lightning-data]
    Pub -->|内网历史行情| Data
    Ops[内网 admin-web] -->|/api/pri/v1/admin/| Admin[admin]
    Admin -->|独立服务凭证| Data
    Data --> DB[(PostgreSQL)]
```

所有公网入口均通过 Nginx。参考 [exchange.conf](../ops/nginx/exchange.conf)，在 Nginx 的 http 块中加载，示例监听本机 8080，生产环境在受控 TLS 入口后使用。公开接口只转发到公共网关。私有历史查询转给 query，用户认证转给 account，其余客户请求转给私有网关。保留查询参数与 WebSocket Upgrade。仅允许客户路径。不要把 `/api/pri/v1/` 整段无条件代理，不配置 lightning-data 上游，不发布数据库、管理、内部行情或 gRPC 端口。主机防火墙或容器网络须限制源地址，仅网关和获准的内部服务能访问数据服务。跨机明文示例只适用于可信内网。

| 服务 | 配置示例 | 用途 |
|---|---|---|
| lightning-data | `DATABASE_URL_FILE` 或 `DATABASE_URL` | 持久化。启用目录时执行迁移并首次导入 |
| lightning-data | `DATA_ADDR=127.0.0.1:4002` | 内部兼容 HTTP，未指定时读取 DATA_PORT 并绑定回环 |
| lightning-data | `DATA_CATALOG_GRPC_ADDR=127.0.0.1:45002` | 内部下载，未配置时不监听 |
| lightning-data、admin | `DATA_MGMT_ADDR=127.0.0.1:45003`、`DATA_MGMT_TOKEN` | 内部管理地址和服务密钥。lightning-data 不配地址时不监听管理端口 |
| admin | `ADMIN_ADDR=127.0.0.1:45004`、`ADMIN_TOKEN` | 仅管理网络使用，入口密钥必须与服务密钥不同 |
| pub-gateway | `MARKET_DATA_ADDR=127.0.0.1:4010`、`CATALOG_CONFIG=/etc/lightning/pub-catalog.json` | 持续订阅，未配置时目录 API 返回 503 |
| pub-gateway | `MARKET_DATA_FALLBACK_URL=http://127.0.0.1:4002` | 历史行情接口 |
| pri-gateway | `GATEWAY_ADDR=127.0.0.1:4003` | 私有客户接口 |

数据服务监听仅允许回环或私有 IP。公开行情走 `/api/pub/v1/tickers`、`/api/pub/v1/klines`、`/api/pub/v1/agg-trades`、`/api/pub/v1/market-trades`，交易请求如 `/api/pri/v1/orders`。两个 WebSocket 分别走 `/api/pub/v1/ws` 和 `/api/pri/v1/ws`。旧版客户路径返回 404。内部服务协议独立，网关仅允许白名单路径映射。管理接口的 `/api/pri/v1/admin/` 前缀只在管理网络可达，公网 Nginx 不转发。两个管理入口均验证 `Authorization: Bearer <token>`，admin 转发时换用服务密钥。不要把服务密钥放进浏览器。当前 admin 只提供受信任管理客户端的凭证校验与转发，尚未提供管理员用户体系或角色管理。

### 6.5 写入和发布示例

以下为新建合约的一组示例请求。先通过内部 GetAssets 查到实际 ID，假设 USDT 为 2，新资产为 5。向 admin 的 `/api/pri/v1/admin/assets` 发送 POST，正文如下。

```json
{"code":"ABC","name":"ABC","scale":8,"display_scale":6,"active":true}
```

向 `/api/pri/v1/admin/instruments` 发送 POST。路由 ID 由运维按部署指定，示例不代表已有交易实例。

```json
{
  "symbol":"ABC_USDT","display_name":"ABC/USDT Perpetual",
  "product_type":"PERPETUAL","payoff_type":"LINEAR","qty_unit":"BASE_ASSET",
  "underlying_asset_id":5,"quote_asset_id":2,"settlement_asset_id":2,"margin_asset_id":2,
  "multiplier":"1","multiplier_asset_id":5,"price_scale":2,"qty_scale":6,
  "matcher_instance_id":1,
  "rules":{
    "tick_size":"0.01","min_price":"0.01","min_notional":"5",
    "limit_qty_step":"0.000001","limit_min_qty":"0.0001",
    "market_qty_step":"0.000001","market_min_qty":"0.0001",
    "cross_enabled":true,"isolated_enabled":true
  }
}
```

写入成功返回 `version` 和 `asset` 或 `instrument`。资产更新提交 `name`、`display_scale`、`active`。合约更新提交 `display_name` 和可选的 `matcher_instance_id`。rules、risk-tiers 和 funding 分别接收完整对象、数组和完整对象，替换时未提交的可选参数不会保留。数值字符串最多 8 位小数。示例分档和资金费请求体如下。

```json
[{"tier":1,"max_notional":"50000","max_leverage":10,"initial_margin_rate":"0.1","maintenance_margin_rate":"0.05","maintenance_margin_deduction":"0"}]
```

```json
{"funding_interval_secs":28800,"funding_anchor_time":"2026-01-01T00:00:00Z","interest_rate":"0.0001","funding_rate_cap":"0.003","funding_rate_floor":"-0.003","premium_clamp":"0.0005","impact_notional":"10000","enabled":true}
```

生命周期动作使用无正文的 POST。缺少规则或路由无法上市。错误凭证返回 401，未知资源 404，重复代码或状态冲突 409，非法字段组合 422。每次成功写入获得新的全局版本，失败事务不推进目录。多次 PUT 分别提交，部署时选择全部变更完成后的版本。传输层 ID 使用 uint32，业务 ID 仍限 1–65,535。GetInstrument 的 instrument_id 与 symbol 二选一。

### 6.6 当前实现与目标模型的差异

- [062_instrument_catalog.sql](../migrations/062_instrument_catalog.sql) 在过渡期保留 symbols 分配器、存量 ID 和外键。assets 和 instruments 按对象与目录版本追加，规则、风险分档、资金费、路由按 [catalog.proto](../libs/catalog/proto/catalog.proto) 类型共同存入单个合约版本的 JSONB。第 2 节为逻辑模型。回读历史目录时按对象取不晚于目标版本的最后记录。
- 首次启动按现有 BTC、ETH、SOL 规则导入，保留可取得的状态和费率，不猜测未配置的撮合实例、风险档位和资金费规则。其他旧 ID 仍保留在兼容字典中。核对部署覆盖项并补齐配置后再使用。
- pub-gateway 持续接收变更。交易侧确认后，通过 JSON 中的 `public_catalog_version` 在线发布整版，逐台核对响应 version。详见 [docs/catalog_design.md](catalog_design.md) 第 4.2 节。
- **交易准入与公开展示分别生效。** 分拆部署的私有网关、OMS、撮合和 liquidator 各自跟踪目录，生效时间可能不同。停牌不会自动清理挂单、持仓和在途结算。已批准且规则兼容的停牌合约保留专用强平 IOC。新上市合约需要先确认交易版本和路由，再切换公开版本。详见 [catalog_design.md](catalog_design.md)。

### 6.7 构建与验收

在仓库根目录显式选择四个服务包。admin 不在 Cargo 默认构建集合中。构建前安装 `protoc`，运行时按 6.4 分别设置环境变量。

```sh
cargo build --release --locked -p admin -p lightning-market-data -p lightning-pub-gateway -p lightning-gateway \
  --bin admin --bin lightning-data --bin market-data-gateway --bin gateway
```

先启动 lightning-data，确认内部目录版本，然后启动 admin、连接 Aeron 的两个网关和 Nginx。单机示例通过本机 Nginx 查询。

```sh
curl -fsS http://127.0.0.1:8080/api/pub/v1/assets
curl -fsS http://127.0.0.1:8080/api/pub/v1/instruments/BTC_USDT
```

发布后对照每台 pub-gateway 的 version，检查草稿和内部字段未公开。通过公网路径访问 `/api/pri/v1/admin/assets` 和旧 `/api/instruments` 应返回 404。不要把 4002、目录下载及管理端口映射到公网。

[catalog_api.rs](../services/market-data/tests/catalog_api.rs) 使用独立测试数据库验证 gRPC、认证和版本回读。将 `DATABASE_URL` 指向具备建库权限的测试 PostgreSQL 后运行下列命令。

```sh
cargo test --locked -p lightning-market-data --test catalog_api -- --ignored
```
