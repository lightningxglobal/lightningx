# Rust 交易所 Workspace 实施规划

**目标**　按进程部署边界、数据写权和实际依赖组织 Cargo workspace。撮合算法归撮合服务，线上服务和测试直接依赖实际提供功能的 crate。

**架构**　服务、共享库、开发工具和过渡程序各自归类。独立服务通过协议交互，持久化由数据的归属方决定。首阶段按单实例验证功能和恢复，再单独规划 HA 与 DR。

**技术**　Rust Cargo workspace、现有 SBE 和 Aeron IPC、PostgreSQL、Redis、Vue。平台功能范围见 `docs/plans/exchange-platform-inventory.md`。现状以 `cf3511f` 为准。

## 1. 为什么重排

目前 `lightning-matching-core` 的直接 Cargo 调用方是 `lightning-exchange-runtime`。后者把 `matching` 转发给 `exchange-engine`、旧版 `exchange-server`、测试和 benchmark。现有 `desk/api.rs` 和 `desk/ws_handler.rs` 还包含进程内的 `MatchingEngine` 调用，以及撮合状态和订单类型的引用。共享 `transport` 也引用了行情 DTO。因此简单合并两个 crate 会让这些依赖改为指向整个撮合服务，或形成 Cargo 循环。

目标是把撮合算法、订单簿、对象池、撮合快照和撮合执行日志收回同一个 `matching-engine` package，`exchange-engine` 继续是它的二进制。bench 和单测跟随该 package。暂时需要复用算法的旧程序可以依赖同一 package 的库目标，前提是撮合 package 已经不依赖旧程序或其共享组合运行时。生产 OMS 只使用命令、回报和共享值类型。跨进程测试通过二进制或协议验证撮合。

## 2. 目标目录

```text
crates/
  services/
    matching-engine/   # exchange-engine、订单簿、执行恢复
    private-gateway/   # gateway、客户鉴权、私有 REST 和 WS
    public-gateway/    # market-data-gateway 起步，公开 REST 和 WS
    oms/               # 用户分区、委托、交易预留、风险仓位
    account-service/   # accountd、用户和账户目录及权限
    market-data/       # marketdatad、聚合和落库，现有 kline-service 先迁入
    user-data/         # userdatad、私有历史投影和查询
    ledger/            # ledgerd、资金分录和结算
    admin-api/         # adminapid、运营授权、审计和产品控制
    liquidation/      # 后续强平和 ADL 协调进程
    persistence/      # 现有 pg-writer、redis-writer，迁移期的投影工作进程
  shared/
    exchange-protocol/ # 跨进程值类型、消息和编解码
    exchange-transport/ # 复用的 Aeron 客户端适配
    redpandalink/      # Redpanda 备份链路
  tools/
    exchange-clients/  # 做市、模拟交易、压测
    journal-tools/     # 执行日志审计和离线工具
    test-suite/        # 跨服务测试和用例
  legacy/
    exchange-server/   # 旧进程内 API，迁移期间保留
```

目录表示目标归属。首批只移动已存在且边界清楚的代码。账户、账本、管理和强平等在实现各自的接口和验收时建立 package。过渡期的 `desk-server` 仍随 `oms` 保留，`exchange-runtime` 只承接尚待迁移的代码。现有客户交易前端继续使用独立 Vue 仓库 `../exchange-frontend`，平台管理前端按独立 `admin-web` 应用发布。两套前端都在 Cargo workspace 之外。

### 服务和数据写权

| 服务 | 负责的数据和行为 | 主要协作 |
|---|---|---|
| 私有网关 | 客户 REST、私有 WS、会话和请求路由 | 从账户服务获得账号授权及撤销状态。委托发往用户所属 OMS，私有历史读取 User Data。用户连接网关。 |
| 公有网关 | 匿名 REST、公开快照及 WS 订阅 | 从 Market Data 获取快照和增量。只挂载公开端点。 |
| OMS | 用户分区内的订单受理、预留、在途状态和风险仓位 | 向撮合提交获准命令。消费成交和终态，提交风险变化。消费 Ledger 的结算或额度结果。 |
| 撮合 | 每合约订单簿、成交序列、执行终态及撮合快照 | 消费 OMS 命令。已提交的成交与订单事件供 OMS、Ledger、User Data 和 Market Data 独立消费。 |
| Account Service | 用户、子账户、凭证权限、限制和充提申请 | 发布权限与风险组路由版本。充提申请关联 Ledger 和资金通道。 |
| Market Data | 盘口和逐笔衍生视图、ticker、聚合成交和 K 线 | 从撮合事件构建公开读模型，向公网网关发布快照和增量。 |
| User Data | 当前/历史委托查询、用户成交、资金流水视图及消费游标 | 消费 OMS 受理、撮合执行和 Ledger 凭证。私有查询校验资源归属。 |
| Ledger | 双分录凭证、已结算余额、手续费、资金费、保险基金资产和独立消费游标 | 成交和资金操作按稳定业务键幂等入账。事务提交覆盖凭证、分录和消费位置，再向 OMS 和 User Data 发布结果。 |
| Admin API | 操作员授权、配置和审计记录、操作回执 | 产品与合约控制首阶段作为其内部模块。冻结、调账和停市发往各数据归属服务。 |
| Liquidation | 强平案件、撤单屏障、接管和 ADL 协调 | OMS 或 PM 风险模块签发限量许可，撮合决定执行，Ledger 记账。按风险组维持单一写者。 |

PG、Redis、Aeron Media Driver 和 Redpanda 属于部署基础设施。PG 可先共享实例，各服务分别拥有自己的 schema 写权和恢复位置。Redis 投影可重建。现有 `pg-writer` 和 `redis-writer` 在迁移期间继续承载现有投影，逐项移交后再决定保留哪些跨域投影工作进程。

### 共享库边界

- `exchange-protocol` 放已经跨进程使用的消息 DTO、值类型、格式和编解码。第一批从 `transport/sbe.rs`、`oms_link.rs`、`order_update.rs` 和 `persist_event.rs` 核对可直接迁移的部分。市场快照 DTO 和订单侧、有效期等值类型只在实际共享时迁出。订单簿内对象、ORM 行、会话凭证和 Axum 请求对象归各自领域。
- `exchange-transport` 放确实被多个服务使用的 Aeron 连接、发布、订阅和分片适配。流配置与报文结构分开。队列容量、轮询与忙等策略、反压处理、HTTP 转发及用户状态由服务持有。HTTP 适配中对 Claims 和请求上下文的依赖需分别核对。
- 服务间的业务调用走 IPC 或专用查询接口。撮合、OMS 和网关不得为了共享类型依赖彼此的运行时或 SQL 表。共享库不得反向依赖服务。测试工具可以依赖服务的测试入口。
- 命令/回报编码、流号、序号含义、订单 ACK 与首条 OPEN、持久化断点和线程通信按原口径验收。新增接口及数据写权移交单独验收。

## 3. 迁移顺序

### 1. 清理撮合依赖并合并 package

- [ ] 以 `crates/exchange-runtime/src/lib.rs`、`src/desk/api.rs`、`src/desk/ws_handler.rs`、`src/transport/` 为入口，列出调用点。将共享 DTO 和 codec 迁到协议库，将仅为旧版进程内撮合使用的调用留在旧路径。
- [ ] 将现有 `crates/matching-core/src/matching/` 移到撮合 package。将快照 SQL 适配和 Aeron I/O 放在撮合一侧，迁入撮合 benchmark。旧版入口保留当前行为，直到替换方案单独验收。
- [ ] 核对 `cargo metadata` 的二进制、测试和 benchmark 名称，检查 `cargo tree -p lightning-matching-engine`，运行撮合、恢复、SBE 和旧入口测试。确认生产 OMS 不依赖撮合实现，编解码样本逐字节一致。

### 2. 校正已有服务的职责

- [ ] 将 `crates/gateway` 归入私有网关，现有 `market_data_gateway.rs` 归入公有网关。根据 `crates/market-data/src/bin/data_server.rs` 的路由表，逐条记录公开行情端点与鉴权端点的目标归属。路由切换和端口调整单独验收。
- [ ] 将行情聚合、落库和公开读模型归 Market Data，将私有历史查询归 User Data。保留撮合已有的盘口和成交事件发布接口。
- [ ] 保留原有 `gateway`、`oms`、`exchange-engine`、`market-data-gateway`、`lightning-data` 和 `kline-service` 命令用于本阶段回归。验收匿名快照和 WS、鉴权与跨用户隔离、K 线聚合落库，以及原 OMS 热路径的回包和吞吐基线。

### 3. 落实账户、账本、用户数据与管理服务

- [ ] 为 Account Service 建立账户目录和权限版本接口，再从 `desk/user_service.rs` 和账户 API 移出相应职责。通过停撮合查询账户、跨用户授权、撤销传播和同键重试验收。
- [ ] 从 `desk/account_repository.rs`、`fund_audit` 和 `pg-writer` 的现有资金投影起步，为 Ledger 单独设计双分录和可恢复游标。影子对账覆盖两侧成交、手续费、充提、重复投递和故障恢复，按指定水位移交写权。
- [ ] 为 User Data 落实现有订单、成交、资金视图和持久化游标。为 Admin API 迁出操作员权限、操作审计和产品控制，接入独立运营前端。验收包括不越权查询、停复市回执、重复操作以及客户站端到端下单。
- [ ] 完成单实例系统的快照、数据库独立恢复和对账验收，再推进 PM、强平和 ADL 的独立协调与 HA/DR 阶段。

## 4. 贯穿各阶段的验收

- [ ] 根目录仍可使用现有 `cargo run --bin ...`、`cargo test --test ...` 和 `cargo bench --bench ...`。同步更新脚本、Docker、Compose、fuzz 和当前文档路径。
- [ ] 挂单、全成、全撤、部分成交后撤单覆盖资金、仓位、委托、成交和 PnL。特别核对重复成交、冻结释放、恢复后消费位置和用户归属。
- [ ] 复跑 `docs/perf/baseline.md` 已记录的同机基线配置。按原口径对比 ACK 和每单首个 OPEN 的分位数、吞吐量及样本完整性。
- [ ] 核实本机真实 `aeron-wrapper` 的 Archive API 版本。临时兼容层只可用于结构检查，归档和恢复验收使用真实依赖。
