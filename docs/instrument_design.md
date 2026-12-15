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
| HALTED | 暂停新单，允许撤单 |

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
