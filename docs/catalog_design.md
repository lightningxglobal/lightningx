# Catalog SDK 与 Instrument、Asset 变更分发

**状态**　目标设计，供后续实现。基于 `feat/instrument-api` 的 `e3958b68`。本文不改变线上交易行为。

合约字段、管理操作和网络边界见 [instrument_design.md](instrument_design.md)。本文约定数据如何到达每个实例、每个工作线程，以及何时可以开始使用新规则。

## 1. 设计决定

- **全量走 gRPC，增量走 Redpanda。** PostgreSQL 保存权威定义和历史。每个内部进程通过 `libs/catalog` 下载一次完整目录，再独立订阅同一条有序事件流。取消另建 `WatchCatalog` 长连接的计划。
- **交易线程只读自己的生效规则。** 下载、解码、校验、预计算、补发和内存回收由后台执行。正常委托路径不查版本、不请求授权、不等待配置服务。撮合主备使用同一个定序位置切换规则。
- **目录提交、事件送达、业务生效分开记录。** 管理接口返回版本说明数据已提交。停牌是否完成，取决于交易服务实际应用的状态。读到最新目录不能单独证明交易已经切换。

目前 [catalog.proto](../libs/catalog/proto/catalog.proto) 已定义五个查询 RPC，[lib.rs](../libs/catalog/src/lib.rs) 提供一次性下载，[062_instrument_catalog.sql](../migrations/062_instrument_catalog.sql) 已保存对象版本。[pub-gateway 的 catalog.rs](../services/pub-gateway/src/catalog.rs) 在启动时构建公开快照。下文的事件表、发布任务、历史事件 RPC、自动订阅和工作线程更新均待实现。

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

外部客户和机器人经 Nginx 访问 pub-gateway 的 `/api/pub/assets`、`/api/pub/instruments` 等公开接口。公网不直连 lightning-data、Redpanda 或管理端口。公开快照只含已允许对外发布的字段和状态。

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

以下为拟加入 `catalog.v1` 的协议。每个普通版本对应一条事件，负载是更新后的完整对象。合约包含该版本的规则、档位、资金费和路由。一次新增资产并上市合约时，先发布资产，再创建、配置和上市合约。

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

| 建议模块 | 职责 |
|---|---|
| `config.rs`、`client.rs` | JSON 配置、端点切换、全量及历史下载 |
| `subscriber.rs` | 分区消费、重连、去重、缺口补发 |
| `snapshot.rs` | 不可变快照，按 ID、代码、撮合实例建立索引 |
| `event.rs`、`handler.rs` | 统一事件和有序回调，处理交付失败 |
| `status.rs` | 上报连接、版本、待处理事件及错误 |

接口示意。现有 Protobuf 消息已占用 `Catalog` 名称，运行时句柄建议叫 `CatalogClient`。

```rust
let catalog = CatalogClient::start(config.catalog).await?;
let snapshot = catalog.snapshot();
let instrument = snapshot.instrument(instrument_id);
let asset = snapshot.asset(asset_id);
let assigned = snapshot.instruments_for_matcher(instance_id);
```

普通服务通过 `ArcSwap` 发布不可变快照，一次请求只取一次快照，避免拼接不同版本。另提供 `instrument_by_symbol`、`asset_by_code`、`listed_instruments`、`status`、`download_version`。需要业务动作的服务在启动时注册初始化和变更处理器，先安装初始数据，再按序交付变化。回调运行在后台，可返回成功、稍后重试或拒绝并报告原因。SDK 不依赖 OMS、Aeron、撮合、强平或 WAL 实现。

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
- 新增内部 `GetCatalogEvents(after_version, through_version)`，按升序分页读取 PostgreSQL 事件，区间为左开右闭。现有 `GetCatalog(version)` 只能还原某一时刻的状态。需要执行每一条业务动作时必须使用事件历史或业务日志。
- offset 过期、目录版本跳跃或切换数据源时，普通快照服务可重新执行“取 P → 全量下载 → 从 P 消费”。关键服务从最后已执行版本逐条恢复，历史缺失时暂停对应合约启用并报警，不直接跳到最新。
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
| pub-gateway、query、account、analytics | 从同一快照读取公开字段和资产信息。公开展示只切换到允许发布的版本 |
| pri-gateway | 后台建立代码到 ID 的映射与路由，向相关工作线程交付准入更新。新合约就绪后再放行 |
| OMS | 分别给用到规则的下单、回报和风控线程投递。处理跨版本成交时按订单或成交绑定的规则计算，不能只看当前最新费率 |
| matcherd | 主定序线程接入控制命令，撮合线程只从已定序输入执行关键变化，详见第 7 节 |
| liquidator | 后台准备风险分档，按受影响合约分批重估并追平期间发生的账户变化。重估未完成前不得按不一致规则发出强平或 ADL |
| risk-feed | 更新需要计算的合约集合，保留行情源映射职责。缺少必需行情时报告未就绪 |
| pg-writer、redis-writer、kline-service | 更新 ID、精度及展示映射。历史数据按原始版本解释，禁止把当前定义套到历史金额 |

代码接入时核对实际循环，尤其是 OMS 的 [order_send.rs](../services/oms/src/runtime/threads/order_send.rs) 和 [return_recv.rs](../services/oms/src/runtime/threads/return_recv.rs)、撮合的 [symbol_thread.rs](../services/matching-engine/src/matching/symbol_thread.rs)、liquidator 的 [main.rs](../services/liquidator/src/main.rs)。这些文件是现有接入位置，尚未实现上述更新队列。

## 7. 主备撮合和跨服务生效

### 7.1 主备共用一个生效序号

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
  "downloaded_version": 105,
  "delivered_version": 105,
  "applied_version": 104,
  "pending_updates": 1,
  "last_update_time": "2026-12-15T10:30:00Z"
}
```

`downloaded_version` 表示已连续下载并校验的位置，`delivered_version` 表示已交付到全部相关目标的位置，`applied_version` 表示全部相关目标均已完成的连续位置。与本服务无关的事件可直接计为完成。另按需展示阻塞的合约、线程和错误原因。gRPC 使用短请求，连接状态按最近一次请求结果解释。发布端监控未发布事件数及最早未发布时间。

### 实现及验收顺序

1. **事件来源。** 增加事件表、历史补发 RPC 和发布任务。验证写入回滚、数据库提交后发布前退出、发布后标记前退出及发布者切换。无丢失，重复事件只应用一次。
2. **统一 SDK。** 验证初次下载并发写入、两实例独立消费、断线、重复、跳号、保留期过期和最后一条事件未送达。恢复后比较目录版本与对象内容。
3. **工作线程。** 在持续满负载下验证控制队列仍能前进。刻意放慢一个消费者，覆盖正反向队列满、重复交付、旧对象回收及线程版本落后。检查正常下单、ACK 和首条 OrderUpdate 均不等待后台。
4. **主备与恢复。** 在规则变化前后分别切换主备、执行快照和 WAL 恢复，核对订单簿、成交、费用及资金结果。测试缺失旧版本时拒绝错误接管。
5. **业务上线。** 验证新增合约、只平仓、停牌、恢复、下市以及风险档位变更；确认未就绪实例不会导致提前放行。对照同机、同负载、同绑核和相同 Aeron 设置，分别测无更新、持续更新与断线补发时的吞吐和 ACK、首条 OrderUpdate 的 P50、P99、P99.9、最大值。
