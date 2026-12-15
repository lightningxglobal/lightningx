# Catalog SDK 与 Instrument、Asset 变更分发

**状态**　已实现 SDK、lightning-data 事件发布、历史补发以及 pub-gateway 和 risk-feed 接入。交易服务的具体接入、主备定序和业务生效流程仍为设计。

合约字段、管理操作和网络边界见 [instrument_design.md](instrument_design.md)。本文约定数据如何到达每个实例、每个工作线程，以及何时可以开始使用新规则。

## 1. 设计决定

- **全量走 gRPC，增量走 Redpanda。** PostgreSQL 保存权威定义和历史。每个内部进程通过 `libs/catalog` 下载一次完整目录，再独立订阅同一条有序事件流。取消另建 `WatchCatalog` 长连接的计划。
- **交易线程只读自己的生效规则。** 下载、解码、校验、预计算、补发和内存回收由后台执行。正常委托路径不查版本、不请求授权、不等待配置服务。撮合主备使用同一个定序位置切换规则。
- **目录提交、事件送达、业务生效分开记录。** 管理接口返回版本说明数据已提交。停牌是否完成，取决于交易服务实际应用的状态。读到最新目录不能单独证明交易已经切换。

[catalog.proto](../libs/catalog/proto/catalog.proto) 定义查询和补发 RPC。[063_catalog_events.sql](../migrations/063_catalog_events.sql) 保存事件，[outbox.rs](../services/market-data/src/bin/data_server/catalog/outbox.rs) 顺序发布。[catalog.rs](../services/pub-gateway/src/catalog.rs) 订阅最新目录，按指定版本发布公开快照，避免未完成交易侧切换的目标状态直接对外显示。

```mermaid
flowchart LR
    A[内网 admin] -->|管理写入| D[lightning-data]
    D -->|一次事务| P[(PostgreSQL 目录与事件)]
    P -->|读未发布事件| B[lightning-data 后台发布任务]
    B -->|按版本发布| R[(Redpanda 分区 0)]
    subgraph S[每个内部服务进程]
        C[Catalog SDK 后台任务]
        V[不可变目录快照]
        H[服务自己的规则编译与分发]
        C --> V
        C --> H
    end
    D -->|gRPC 全量与历史补发| C
    R -->|完整变更对象| C
    V --> Q[普通查询线程]
    H -->|每个线程一条 SPSC| W[工作线程本地规则]
```

外部客户和机器人经 Nginx 访问 pub-gateway 的 `/api/pub/v1/assets`、`/api/pub/v1/instruments` 等公开接口。公网不直连 lightning-data、Redpanda 或管理端口。公开快照只含已允许对外发布的字段和状态。

## 2. 版本和消息

| 名称 | 含义 |
|---|---|
| `version` | 同一环境内 Asset 和 Instrument 共用的连续目录版本。普通管理事务每次推进 1 |
| `current_revision` | 单个 Instrument 自己的修订号。用于确认某笔业务使用的合约规则 |
| `offset` | Redpanda 分区中的物理位置，只用于续读。重复发布会占用不同位置 |
| `seq` | 撮合输入序号，决定规则变更和委托的先后关系 |

这四个值不能互换。删除资产或合约用禁用、下市事件表达。保留原 ID、代码和历史版本，禁止复用。首次启用事件流前，以当时完整目录作为基线，记录基线版本。已有历史目录没有对应事件时，不凭空构造过去的业务动作。

### 2.1 Topic

| 配置 | 建议初值 |
|---|---|
| Topic | `lightning.catalog.events`，按环境隔离，名称可配置 |
| 分区 | 1，所有资产和合约按目录版本有序发布 |
| 副本数 | 生产环境 3，按实际集群配置 |
| 保留 | 30 天起，按最长离线恢复窗口和磁盘容量调整。不按对象键压缩中间事件 |
| 生产者 | `acks=all`，启用幂等，等待 broker 确认后标记发布成功 |
| 消费者 | 每个实例独立 assign 分区 0，关闭自动提交和自动存储 offset |
| 编码 | Protobuf，沿用已有 Asset、Instrument 类型 |

同一个 OMS 分片的主、备，两个不同 OMS，撮合主、备以及每个网关副本都要拿到完整事件序列。默认直接指定分区和起始位置。若使用订阅组，每个实例要有独立、稳定的组名，例如 `catalog.oms.0.a` 和 `catalog.oms.0.b`。不能由所有副本共享一个组分摊消息。

### 2.2 事件合同

以下为已加入 `catalog.v1` 的协议。每个普通版本对应一条事件，负载是更新后的完整对象。合约包含该版本的规则、档位、资金费和路由。一次新增资产并上市合约时，先发布资产，再创建、配置和上市合约。

```protobuf
message CatalogEvent {
  uint64 version = 1;
  CatalogEventType event_type = 2;
  oneof payload {
    Instrument instrument = 3;
    Asset asset = 4;
  }
}

enum CatalogEventType {
  CATALOG_EVENT_UNSPECIFIED = 0;
  ASSET_CREATED = 1;
  ASSET_UPDATED = 2;
  ASSET_DISABLED = 3;
  INSTRUMENT_CREATED = 10;
  INSTRUMENT_UPDATED = 11;
  INSTRUMENT_LISTED = 12;
  INSTRUMENT_HALTED = 13;
  INSTRUMENT_RESUMED = 14;
  INSTRUMENT_CLOSE_ONLY = 15;
  INSTRUMENT_DELISTED = 16;
  RULES_UPDATED = 20;
  RISK_TIERS_UPDATED = 21;
  FUNDING_UPDATED = 22;
}
```

例如版本 101 创建 XRP_USDT，102 上市，103 修改 BTC_USDT 手续费。只处理 BTC_USDT 的线程不需要接收前两个业务指令，进程 SDK 仍须按顺序消费 101、102、103。未知类型、错误对象类型或无法解析的规则触发告警，保留旧快照并停止推进受影响的位置。

## 3. lightning-data 如何可靠发布

采用事务发件箱（Transactional Outbox）。在现有管理写入事务内同时更新目录版本、写对象历史、追加一条事件。以下是建议表结构，后续通过新迁移加入。

```sql
CREATE TABLE catalog_events (
    version BIGINT PRIMARY KEY,
    event_type SMALLINT NOT NULL,
    payload BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ
);

CREATE INDEX catalog_events_pending
    ON catalog_events (version) WHERE published_at IS NULL;
```

1. 沿用 `instrument_catalog_head` 的事务串行化。编码最终对象，保存完整事件字节。任一步失败都回滚，目录和事件一起提交。
2. 由 lightning-data 进程内的后台 Tokio 任务顺序发布，无需新增独立服务。多副本部署时使用 PostgreSQL 会话级 advisory lock 选出一个发布者，锁连接失效即停发，其他副本可接替。不能并行跳过未确认的低版本。
3. 发送成功以 broker 的 delivery report 为准。仅进入 rdkafka 本地缓冲不能设置 `published_at`。确认后更新对应行，失败则退避重试。管理写事务不等待网络发布。
4. 发布成功但标记前退出时允许重发。消费者以目录版本去重。发布者故障交接时迟到的旧版本同样按重复处理。保留已发布事件供历史补发，不清理未发布行。

复用 [libs/redpandalink](../libs/redpandalink/src/lib.rs) 的客户端能力前先核对编码与提交语义。目录使用独立 Topic 和 Protobuf，不复用 OMS 持久化事件的业务帧格式。

## 4. 可复用 SDK

各服务在 JSON 中只填写部署信息。目录地址指向同一份权威数据，不能同时连接不同环境。业务需要的本机身份（如下例的逻辑撮合实例）由服务配置提供。ID 映射、合约列表、精度、费率、风险参数均从目录读取。

```json
{
  "matcher_instance_id": 3,
  "catalog": {
    "grpc_endpoints": [
      "http://10.0.0.10:45002",
      "http://10.0.0.11:45002"
    ],
    "redpanda": {
      "brokers": ["10.0.0.20:9092", "10.0.0.21:9092", "10.0.0.22:9092"],
      "topic": "lightning.catalog.events"
    },
    "reconnect_interval_ms": 1000,
    "version_check_interval_ms": 30000
  }
}
```

正常在线实例默认持续订阅。离线回放用指定版本下载接口，不自动追随当前目录。客户端凭据通过部署密钥提供。生产者只授予 lightning-data 写权限，业务服务只读。

### 4.1 启用和接入

先创建单分区 Topic。启动 lightning-data 时设置内部 gRPC 地址 `DATA_CATALOG_GRPC_ADDR`，将 `CATALOG_CONFIG` 指向上述 JSON 文件。发布端只读取 `catalog.redpanda`，未配置文件时仍在管理事务内保存事件，后续启用发布时从最早未确认版本开始发送。未启用期间要监测表增长。当前使用内网明文连接，尚未提供 TLS 和 SASL 配置。

业务服务在 Cargo.toml 启用 `lightning-catalog = { workspace = true, features = ["live"] }`。在自己的 JSON 配置结构中声明 `catalog: lightning_catalog::CatalogConfig`，使用辅助 Tokio runtime 启动，保留句柄直到服务退出。未启用 live 的调用方可继续用原来的 `download`。

| 文件 | 职责 |
|---|---|
| [mod.rs](../libs/catalog/src/live/mod.rs) 和 [client.rs](../libs/catalog/src/live/client.rs) | 配置、gRPC 端点切换、版本检查、历史下载和状态 |
| [stream.rs](../libs/catalog/src/live/stream.rs) | 分区检查、offset 定位和消费 |
| [snapshot.rs](../libs/catalog/src/live/snapshot.rs) | 不可变快照和索引 |
| [workers.rs](../libs/catalog/src/live/workers.rs) | Handler、工作线程交接和后台回收 |

```rust
let catalog = CatalogClient::start(config.catalog).await?;
let snapshot = catalog.snapshot();
let instrument = snapshot.instrument(instrument_id);
let asset = snapshot.asset(asset_id);
let assigned = snapshot.instruments_for_matcher(instance_id);
```

需要独立工作线程的服务通过工厂函数生成本地表。下面的 `compile_table` 由业务服务实现，参数分别为完整快照和工作线程编号。

```rust
let (catalog, workers) = CatalogClient::start_with(
    config.catalog, restored_version,
    |s| WorkerGroup::new(s, worker_count, ring_capacity, compile_table),
).await?;
```

- `restored_version = 0` 下载最新目录。指定历史版本时，返回初始句柄后后台才逐条补发。先启动工作线程消费更新，管理侧检查 `status().applied_version` 追到 `target_version` 并满足业务恢复要求后再报告就绪。仅下载历史快照使用 `CatalogClient::download_version(&config.catalog, version)`。
- 将每个 `Worker` 移交对应工作线程。每轮批次之间调用一次 `poll()`，用 `current()` 借用当前表。需要定序的规则只能在业务指令指定的位置调用 `poll_at(version)`，返回 false 时不得用旧规则越过该指令。SDK 不生成定序指令。
- 当前实现每版在后台构建完整快照和每线程所需的表。内存预算要包含双向队列中尚未使用或回收的表。慢线程会让该组下一版交付暂停，已有规则仍可读取。先停工作线程再调用 `catalog.shutdown().await`。

普通服务通过 `ArcSwap` 发布不可变快照，一次请求只取一次快照，避免拼接不同版本。另提供 `instrument_by_symbol`、`asset_by_code`、`listed_instruments`、`status`、`download_version`。需要业务动作的服务在启动时注册初始化和变更处理器，先安装初始数据，再按序交付变化。回调运行在后台，可返回成功、稍后重试或拒绝并报告原因。SDK 不依赖 OMS、Aeron、撮合、强平或 WAL 实现。

### 4.2 pub-gateway 公开目录

将 `CATALOG_CONFIG` 指向网关专用 JSON，以下地址和版本仅供示例。

```json
{
  "public_catalog_version": 1,
  "risk_feed_grpc_url": "http://127.0.0.1:50051",
  "catalog": {
    "grpc_endpoints": ["http://127.0.0.1:45002"],
    "redpanda": {"brokers": ["127.0.0.1:9092"], "topic": "lightning.catalog.events"}
  }
}
```

- SDK 启动时取得最新目录和增量续读位置，随后持续追踪。首次启动依赖 gRPC 和 broker。未设置文件路径时，目录 API 返回 503，跳过 K 线预载，仍可接收实时行情。旧的目录环境变量已移除。
- 在交易侧确认相应版本可公开后，运维原子替换 JSON，调整正整数 `public_catalog_version`。所有变化都按整版发布，包括资产名称。当前没有自动确认交易生效的机制。不可预填未来版本，网关追上该版本后会按文件发布。连接参数变化需要重启。
- SDK 领先公开版本时，网关每秒检查文件。若指定版本落后于 SDK，则从 gRPC 读取精确历史快照。运行中配置不可读、版本回退或下载失败时保留上一版并重试。重启以文件为准，启动时指定的版本必须存在。每台副本独立切换。
- `GET /api/pub/v1/assets` 只返回启用资产。`GET /api/pub/v1/instruments` 和 `GET /api/pub/v1/instruments/{symbol}` 只返回 LISTED 合约，未知或未上市返回 404。每个请求只读一份内存快照。跨请求核对响应的 `version`，不同则重新下载。后台按公开合约差集从 `MARKET_DATA_FALLBACK_URL` 补载历史 K 线。补载完成前，新增合约的 24 小时行情统计可能暂不完整。
- 在内网 `MARKET_BBO_ADDR` 请求 `GET /internal/v1/catalog/status`，比较 `public_version` 与 `sdk.applied_version`，检查 `sdk.grpc_connected`、`sdk.redpanda_connected` 和 `sdk.last_error`。该端口不经 Nginx 公开。
- Linux 上将同一构建的 `lightning-data`、`market-data-gateway` 和 `aeronmd` 放入 PATH，配置 Aeron 动态库路径，执行 `python3 services/pub-gateway/tests/catalog_http.py`。测试自行创建和删除 Docker PostgreSQL、Redpanda 以及私有 IPC 目录。

## 5. 初始下载、重连与补发

```mermaid
sequenceDiagram
    participant S as Catalog SDK
    participant R as Redpanda
    participant L as lightning-data
    participant W as 业务服务
    S->>R: 读取分区 0 末尾的下一条 offset P
    S->>L: GetCatalog 最新完整目录
    L-->>S: version 100
    S->>W: 初始化本地表与工作线程
    S->>R: 从 P 开始消费
    R-->>S: version 100 已在快照中
    R-->>S: version 101
    S->>W: 交付 101
    Note over S,R: 断线后从未处理位置续读
    R-->>S: version 103
    S->>L: 补发缺少的 102
    L-->>S: 完整事件 102
    S->>W: 顺序交付 102、103
```

**先取 P，再下载。** P 是下一条消息的位置，包含从 P 开始的所有后续记录。读取 P 之前已发布的事件必须已经在数据库提交，因此全量下载须读权威库或已追到对应版本的数据源。快照下载期间产生的变化会在从 P 续读时出现。若发件箱落后，迟到的旧事件由快照版本去重。

- 令 V 为已经连续接收并成功交给本地处理器的目录版本。收到版本 ≤ V 时忽略重复，等于 V + 1 时校验并交付。大于 V + 1 时先补缺口，再处理这条消息。回调失败不得越过该事件。
- 断线期间保留生效数据。从最后成功交付的下一 offset 续读。消费位点只代表 SDK 交付进度，关键业务重启还要依据自己的恢复位置补齐尚未生效的动作。
- 新增内部 `GetCatalogEvents(after_version, through_version)`，按升序每页最多 128 条读取 PostgreSQL 事件，区间为左开右闭。现有 `GetCatalog(version)` 只能还原某一时刻的状态。需要执行每一条业务动作时必须使用事件历史或业务日志。
- offset 过期、目录版本跳跃或切换数据源时，SDK 从已交付版本逐条恢复，offset 越界时先取新末尾再补历史并续读，历史缺失时暂停对应合约启用并报警，不直接跳到最新。
- 每 30 秒由后台调用 `GetCatalogVersion`。即使最后一条事件丢失、之后无消息，也能发现落后。版本相同无需全量下载。发现落后时查发布延迟与消费进度，必要时走同一补发逻辑。
- 首次启动无法取得可信快照或建立增量续读位置时，后台重试，实例暂不就绪。运行中 gRPC 断开仍可消费 Redpanda。Redpanda 断开时重连并用 gRPC 查缺补漏。两者同时断开时继续使用已生效版本，管理侧不得把未确认的关键更新标成完成。

## 6. Busy-spin 工作线程如何取得数据

**每笔委托只访问工作线程自己的本地表。** 目录更新是低频控制输入。生产线程不修改工作线程持有的对象，工作线程不轮询网络、不解析 Protobuf，也不为每笔订单做共享引用计数。

```mermaid
flowchart TD
    subgraph BG[进程内辅助 Tokio Runtime]
        SDK[一个 SDK 订阅任务] --> Build[校验并编译服务所需字段]
        Build --> Send[一个分发者]
        Reclaim[回收旧对象和汇总进度]
    end
    Send -->|rtrb SPSC 0| W0[工作线程 0]
    Send -->|rtrb SPSC 1| W1[工作线程 1]
    W0 --> T0[线程 0 独占规则表]
    W1 --> T1[线程 1 独占规则表]
    W0 -->|反向 SPSC 0| Reclaim
    W1 -->|反向 SPSC 1| Reclaim
    Orders[委托或业务事件] --> W0
    Orders --> W1
```

### 6.1 启动交接

1. 每个进程只有一个 SDK 实例。辅助任务下载完整目录，并校验 ID 唯一性、资产引用、精度、网格和整数溢出。注册增量接收位置后，在初始表交接完成前不越过后续事件。
2. 服务的编译器只选该线程需要的字段。将价格转为 ticks、数量转为 lots、费率和金额转为定点整数，预先构建风险档位及路由。撮合通过实例 ID 筛选负责的合约，OMS 按用户分片，可能需要全部合约。
3. 启动工作线程时直接移交编译好的初始表及 SPSC 消费端，再进入 busy-spin。每个线程独占可变表，ID 直接索引槽位。ID 0 保留，未定义的槽位拒绝新单。单合约撮合线程可直接保留一份当前规则。
4. 从 P 追平初始化期间的变化，按服务的启用条件报告就绪。恢复进程先按业务快照和 WAL 重建旧状态，不能把最新目录直接覆盖到回放中的线程。

### 6.2 正常循环与更新交接

- **无更新时**，优先复用已有业务控制队列的轮询点。没有合适入口时，在每轮业务批次之间非阻塞检查一次专用 SPSC。持续有单也要经过这个检查点，不能只在空闲时检查。检查频率按实际循环和压测结果确定，不为等下一批而延迟已可处理的委托。
- **有更新时**，后台把事件编译成小型、带版本的控制指令。定长规则可按值移动。大型风险档位或索引由后台预建，移动所有权或传递预分配槽位编号。工作线程在完整业务事件之间替换对应条目，一笔委托从开始到结束使用同一版本。
- **一个生产者对应一个消费者。** 同一条更新需要通知多个线程时分别投递。不能让多个线程从同一条 SPSC 抢读。已有队列若已有生产者，须经该生产者转交或另开专用环。后台记录各目标的交付进度，重试时避免对已完成的线程重复执行。
- **队列满时**，由后台保留待处理更新并重试，必要时暂停该分区的业务交付，保持客户端连接。正常订单和回报不等待配置队列腾空。按预计突发量、最大处理停顿和可用内存配置容量。队列长度不限制合约数，滞留事件可从 Redpanda 或事件表继续读取。
- **回收与反馈**，线程按值覆盖小型规则。大型对象在没有在途引用后，通过反向 SPSC 交还后台析构。反向环满时在本地保留待归还对象，暂缓下一次需要回收的替换，继续处理允许的正常业务。后台汇总每个线程的实际生效位置，不逐笔发送确认。

以下伪代码只适用于允许本地直接生效的变化。涉及定序的规则由有序业务输入触发切换。

```rust
loop {
    if let Ok(update) = catalog_rx.pop() {
        local_rules.install_or_stage(update);
    }
    process_ready_business_batch(&local_rules);
}
```

SDK 后台任务使用辅助 Tokio Runtime，可以与已有管理任务共用，不要求独占 CPU。禁止热线程调用 `await`、阻塞式 channel、同步日志、数据库或配置 RPC。禁止在控制处理分支中同步扫描全部用户持仓。

### 6.3 服务接入点

| 服务 | 接收后做什么 |
|---|---|
| pub-gateway | 后台跟踪版本，按 public_catalog_version 发布公开快照。web-exchange 和两个做市机器人经公网接口读取，机器人每秒刷新 |
| pri-gateway | 后台构建限制表。鉴权后检查单笔请求，保留 OMS 的客户委托 ID 查重、批量逐笔判断及撤单路径 |
| OMS | 在下单批次之间切换准入表。批准版本固定成交单位、费用和风险参数，见 [services/oms/README.md](../services/oms/README.md) |
| exchange-engine | 主定序线程读取原子状态，将拒单决定写入定序帧。备机与恢复都执行原决定 |
| liquidator | 在计算轮次之间接收更新。发往 OMS 的强平批次带交易版本，见 [services/liquidator/README.md](../services/liquidator/README.md) |
| risk-feed | 按 LISTED 集合更新估值，保留行情源映射。通过 MarkStatus/GetStatus 查询应用版本和逐合约就绪情况，见 [services/risk-feed/README.md](../services/risk-feed/README.md) |
| query-service、pg-writer、redis-writer、kline-service | 使用持仓单位或合约身份映射，见下文 |

lightning-data 是目录源。admin 转发管理操作，account 处理账户身份，analytics 目前没有交易规则消费者，external-data 标识外部行情源。这些进程无需重复订阅。旧的一体化 desk-server 不在分拆部署范围内。

上线前为 OMS 和所有撮合实例配置相同的完整 `SYMBOLS` 路由表。它决定 Aeron 流号。合约定义取自批准目录。用 `MATCHER_SYMBOLS` 选择本机服务的子集。排序后的路由索引可能随新增合约变化，须协调切换。不要只改某一台的路由或依赖默认的三个流号。

## 7. 主备撮合和跨服务生效

### 7.1 主备共用一个生效序号

**当前实现**　主撮合在定序时将拒单决定随新单一起记录。普通新单、撤单的格式和大小不变。受限新单使用内部 TIF 的高位，低两位保留原值。回放与备机仅处理已定序的决定。只平仓保留只减仓限价单和强平 IOC。批准参数仍兼容的停牌合约只允许撤单和带 OMS 专用标记的强平 IOC。下市或参数不兼容时连强平 IOC 也拒绝，仍可撤单。当前合约配置由后台 SDK 维护，每合约一个本地准入状态，正常定序只读一次原子值。价格与数量单位、撮合规则在启动恢复前按批准版本安装。部署配置 SYMBOLS 和 MATCHER_SYMBOLS 用于路由与实例选择。管理路径在交接时携带批准版本和已应用版本，升主前向权威 gRPC 核对进度。版本落后拒绝升主。

以下示意图和序号表为独立控制记录的备选设计。当前没有单独的 InstrumentHalted WAL 记录，停牌期间如果没有订单，也没有新增 WAL 记录。

主备可各自订阅目录并预加载。只有主撮合把影响订单簿的变更放进定序流，备机不能因先看到 Redpanda 消息而提前生效。沿用 [matcher-data-flow.md](matcher/matcher-data-flow.md) 的本地线程、复制和 WAL 路径。

```mermaid
flowchart LR
    R[Redpanda] --> A[主机后台编译]
    R --> B[备机后台预加载]
    A -->|SPSC| S[主定序线程]
    O[多个 OMS] -->|Aeron| S
    S -->|本地有序输入| M[主撮合工作线程]
    S -->|Aeron IPC 有序复制| F[备撮合工作线程]
    S -->|异步 WAL 队列| W[记录规则变化与 seq]
    B -.准备数据，不触发生效.-> F
```

| seq | 输入 | 主备相同行为 |
|---:|---|---|
| 10001 | PlaceOrder | 按旧规则处理 |
| 10002 | CancelOrder | 处理撤单 |
| 10003 | InstrumentHalted | 从此位置切换到停牌状态 |
| 10004 | PlaceOrder | 拒绝普通新单 |
| 10005 | CancelOrder | 继续允许撤单 |

复制流及 WAL 中包含规则变更所需的完整有效数据，或引用已预置、可随恢复包取回的不可变版本。主线程不在看到控制命令时临时请求网络。若备机缺少必要版本，暂停其追平和升主资格，后台补齐后从该序号继续。主备切换后，新主沿用已经执行的序号和版本，避免重复定序。回放从快照记录的有效规则起步，按 WAL 的序号应用变化，不查询实时目录来决定历史行为。

### 7.2 哪些变化可以直接应用

| 类型 | 生效策略 |
|---|---|
| 展示名称、展示精度 | 后台替换普通查询快照 |
| 新资产、未上市合约 | 预建索引、订单簿及路由，不自动开放交易 |
| 上市、停牌、只平仓、恢复、下市 | 管理慢路径协调准入与交易状态，撮合按定序生效 |
| 手续费、风险分档、资金费 | 明确订单、成交或结算周期的生效边界。OMS 与 liquidator 使用相同风险版本 |
| 上市后的 ID、代码、资产关系、乘数、精度、tick 和数量步长 | 第一阶段拒绝原地修改，避免改变历史整数含义 |

上市时先由 admin 检查相关撮合、OMS、风控和行情实例已准备，再安排交易侧启用。交易侧完成后才更新网关准入和公开展示。下市时先关闭新单入口，保留撤单及存量处理能力，待订单、持仓和结算处理完毕后再下市。不能通过物理删除强行清理。

对尚不能安全在线切换的资金或保证金规则，先暂停对应合约的新单，处理在途业务，执行必要重估，确认相关实例使用同一版本后再开放。管理操作未完成时报告具体阻塞实例。所有准备检查都在管理路径执行，不给正常委托增加请求应答或等待。

## 8. 运行状态与验收

SDK 提供 `snapshot()`、`version()`、`status()`。由服务管理接口暴露运行状态。示例中最新事件已经下载并交付，仍有一个工作线程尚未生效。

```json
{
  "grpc_connected": true,
  "redpanda_connected": true,
  "target_version": 105,
  "downloaded_version": 105,
  "delivered_version": 105,
  "applied_version": 104,
  "pending_updates": 1,
  "last_update_time": {"secs_since_epoch": 1797330600, "nanos_since_epoch": 0},
  "last_error": null
}
```

`target_version` 是已观察到的最高版本，`pending_updates` 为它与 `applied_version` 的差。`downloaded_version` 表示已连续下载并校验的位置，`delivered_version` 表示已交付到全部相关目标的位置，`applied_version` 表示全部相关目标均已完成的连续位置。与本服务无关的事件可直接计为完成。另按需展示阻塞的合约、线程和错误原因。gRPC 使用短请求，连接状态按最近一次请求结果解释。发布端监控未发布事件数及最早未发布时间。

### 复现 SDK 测试

```sh
cargo test --locked -p lightning-catalog --features live --lib
cargo test --locked -p lightning-market-data --test catalog_api -- --ignored --nocapture
```

第二条使用有建库权限的测试 `DATABASE_URL`。指定 `CATALOG_TEST_CONFIG` 为测试 JSON 路径才能同时验证 Redpanda，测试会覆盖 gRPC 地址并启动独立 lightning-data。必须使用一次性独占 Topic，测试会主动注入重复及跳号事件。用完销毁测试 Topic。未指定时只测 PostgreSQL、管理 API 和 gRPC。

### Linux 88 故障验证记录

2026-12-15，独立 PostgreSQL 16、单节点 Redpanda v24.3.7。常规集成测试主动跳过版本 2、重复投递版本 3，两个订阅者都按顺序应用到版本 4。另用临时测试程序执行以下停启演练，常规测试不会操作 Docker。

1. 两个实例将版本检查间隔设为 60 秒，另一个实例设为 100 毫秒。等到版本 4 全部生效，停止专用测试 broker。
2. 通过管理接口新增测试资产并禁用。等待 6 秒，覆盖发布端 5 秒交付超时。检查数据库仍有两条未确认事件，短周期实例已通过 gRPC 追到版本 6，长周期实例仍在版本 4。
3. 重启同一个 broker。首次排查发现重复处理连接错误并重设消费位置会拖延恢复。修复后，普通断线保留分区位置，后台等待水位时仍运行版本检查。此次从 Docker 启动命令返回到第一个工作线程应用版本 6 约 1.13 秒。两个实例均依次应用版本 5、6，与短周期实例的完整目录相同，未确认事件清零。
4. 新增一条停牌事件，两个工作线程均应用版本 7。销毁测试容器与数据。以上为单次目录恢复观察值，不代表交易系统切换时延。

### 设计验收清单（含已实施和待验证场景）

1. **事件来源。** 增加事件表、历史补发 RPC 和发布任务。验证写入回滚、数据库提交后发布前退出、发布后标记前退出及发布者切换。无丢失，重复事件只应用一次。
2. **统一 SDK。** 验证初次下载并发写入、两实例独立消费、断线、重复、跳号、保留期过期和最后一条事件未送达。恢复后比较目录版本与对象内容。
3. **工作线程。** 在持续满负载下验证控制队列仍能前进。刻意放慢一个消费者，覆盖正反向队列满、重复交付、旧对象回收及线程版本落后。检查正常下单、ACK 和首条 OrderUpdate 均不等待后台。
4. **主备与恢复。** 在规则变化前后分别切换主备、执行快照和 WAL 恢复，核对订单簿、成交、费用及资金结果。测试缺失旧版本时拒绝错误接管。
5. **业务上线。** 验证新增合约、只平仓、停牌、恢复、下市以及风险档位变更；确认未就绪实例不会导致提前放行。对照同机、同负载、同绑核和相同 Aeron 设置，分别测无更新、持续更新与断线补发时的吞吐和 ACK、首条 OrderUpdate 的 P50、P99、P99.9、最大值。

### query-service 持仓单位

启动前将 `CATALOG_CONFIG` 指向 OMS 使用的交易 JSON。后台按批准版本和当前目录的合约 ID、名称、tick 和公共 lot 编译持仓单位。每页共用一份表，响应的 `catalog_version` 表示查询时已应用的目录版本。停牌、下市和费率变更保留原单位。无法确定单位时返回原始 lots、ticks 和已存保证金，数量和开仓均价为 null。positions 没有独立的单位版本，切换到改变存量单位的新批准版本前必须清仓或迁移。交易账户仍受现有结算账本的单币种约束。

### pg-writer 和 redis-writer

常驻进程读取 `CATALOG_CONFIG` 的 `catalog` 段。迁移完成后一次性加载 `symbols` 的历史 ID，随后订阅完整目录，只追加身份，拒绝 ID 或名称复用。下市不删除。原始持久化事件的金额和数量不重新定价。写入遇到本地缺失的正 ID 时，先查同一数据库的 `symbols` 再处理该帧。查不到或收到零 ID 则退出报错，运维需检查数据源和未提交进度。未持久化的 Aeron 输入无法依赖重启重放。

一次性回填和水合使用历史表。仅不启动目录服务的旧测试夹具在无配置时显式设置 `TEST_WRITER_HISTORY_ONLY=1`。在线环境禁止设置该测试变量。运行 `python3 services/pg-writer/tests/catalog_writers.py` 可在隔离环境验证两个进程的增量和 gRPC 补齐。

### kline-service

使用同一环境的 `CATALOG_CONFIG` 和 `DATABASE_URL`。仅在 K 线闭合入库时读取 SDK 快照，以合约名和目录 ID 一起匹配数据库。目录尚未收录的历史名称可由同库不可重用的身份表解析。名称未知或 ID 冲突时记录写入错误，禁止写入其他合约。成交接收和逐笔聚合不访问目录。

### 2026-12-16 Linux 88 接入前后对比

基线为 `cccc1820`。均使用 Aeron IPC、驱动预分配和客户端预触页。下列观测针对目录稳定、交易开放的状态。测试使用隔离数据库和测试账户。未验证持续变更规则时的尾延迟上限。

**主备撮合**　主备工作线程、定序、WAL 和压测线程分别使用逻辑 CPU 0、2、4、6、8、10。每轮预热 20 万条，再测 100 万条混合指令，目标 20 万条/秒。旧、新、新、旧四轮均达标，无错误、拒单或重试。新单 ACCEPTED 的 P50 / P99 单位为 µs。

| 构建 | 第一轮 | 第二轮 |
|---|---:|---:|
| 基线 | 1.282 / 2.595 | 1.092 / 1.643 |
| 接入 | 1.072 / 2.295 | 1.082 / 2.324 |

**网关、OMS 和单撮合进程**　同时更换三者，固定基线 pg-writer、客户端和数据库配置。每轮 8 条 WebSocket 连接，每连接目标间隔 400 µs，10 万条样本。客户端计时从发送到收到对应消息。初测用两个 OMS 下单工作线程、六个网关 Tokio 线程，网关 I/O 使用普通核。基线 ACK P99 为 945–1709 µs，接入后为 1491–2286 µs。另一次尝试单独绑定 rdkafka 后台线程时，两轮有超过 10 个逻辑核的外部负载，无法据此判断后台线程影响。

下表为单独的隔离核实验。每版都使用一个 OMS 下单工作线程，撮合占 0，客户端定时发送占 1，网关 Aeron 占 2、3，OMS 收发和处理占 4–9，两个网关 Tokio 线程占 10、11。相邻逻辑核共享 SMT 资源。rdkafka 后台线程限制在 30。按执行顺序列出每轮结果，时间单位为 µs。

| 构建 | 实发条数/秒 | ACK P50 / P99 | 首条 OrderUpdate P50 / P99 |
|---|---:|---:|---:|
| 基线 | 18594 | 72.947 / 342.124 | 76.303 / 414.731 |
| 接入 | 18565 | 69.591 / 151.275 | 72.456 / 193.605 |
| 接入 | 18562 | 71.094 / 447.372 | 74.270 / 522.334 |
| 基线 | 19463 | 65.774 / 108.855 | 68.449 / 113.845 |
| 基线 | 19404 | 68.018 / 238.269 | 71.064 / 274.436 |
| 接入 | 19460 | 65.654 / 110.288 | 68.239 / 114.886 |

各轮实发速率有差异。隔离核下两版 P50 接近，P99 仍有波动。两组实验间同时改变了绑核和线程数，不能将改善单独归因于某一个参数。压测后修正了兼容停牌时强平 IOC 的放行，OPEN 分支仍在读取一次状态后直接返回。

修正强平 IOC 后，再按相同主备撮合负载复测一对基线与最终构建。两轮均完成 20 万条/秒，错误、拒单和发送重试均为零。基线新单 P50 / P99 为 1.653 / 4.518 µs，最终构建为 1.443 / 5.149 µs。撤单分别为 1.232 / 3.296 µs 和 1.102 / 3.837 µs。此轮两版的 P99 都高于前四轮，不能保证没有尾延迟回退。
