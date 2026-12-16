# 多网关 IP 黑白名单与用户下单频率限制

2026-12-16 · 设计稿，基于 `main` 的 `b35603fd`。本文约定分拆部署下的目标行为，示例额度和性能预算均待实测确认。

## 1. 设计决策

**网关判断来源 IP 是否允许访问，用户所属 OMS 的同一个 Worker 统一扣减下单额度。** 用户换网关、换 API Key、重连 WebSocket 或同时使用 HTTP，都沿用同一份计数。撮合不参与限流。

例如，用户通过三个网关在同一个 10 秒窗口内分别提交 400、350、250 笔，合计 1,000 笔。若 10 秒上限为 1,000，即使 60 秒仍有余额，从第四个网关提交的下一笔也会被拒绝。另一用户的额度不受影响。

```mermaid
flowchart LR
    U["同一用户的 HTTP 与多个 WebSocket"] --> N["Nginx"]
    N --> G1["私有网关 1 · IP 检查与认证"]
    N --> G2["私有网关 2 · IP 检查与认证"]
    N --> P["公共网关 · 系统 IP 检查"]
    G1 -->|Aeron| RX
    G2 -->|Aeron| RX
    subgraph OMS["用户所属 OMS"]
        RX["接收与分派"] -->|下单| W["用户所属 Worker"]
        RX -->|查询与管理请求| M["辅助线程"]
        W --> L{"10 秒和 60 秒额度均足够？"}
        L -->|否| E["按原请求路由返回限流拒绝"]
        L -->|是| R["风控、保证金检查和下单"]
    end
    R --> T["对应合约的撮合"]
```

- 不要求 Nginx 会话粘滞，不在网关之间同步计数，不给每个网关分配部分用户额度。
- 热路径只访问进程内数据。不逐笔访问数据库、Redis、Redpanda 或外部限流服务，不增加网络往返。
- 复用现有的用户分片与私有事件路由，见 [docs/multiple_connections_design.md](multiple_connections_design.md)。

## 2. 现有代码与需要改动的地方

| 代码位置 | 当前行为与改造方向 |
|---|---|
| [libs/transport/src/gateway_link/oms_link.rs](../libs/transport/src/gateway_link/oms_link.rs) | `OmsShardMap::owner` 按用户 ID 选择 OMS 分片。沿用现有映射。 |
| [services/pri-gateway/src/rest.rs](../services/pri-gateway/src/rest.rs) 和 [services/pri-gateway/src/websocket.rs](../services/pri-gateway/src/websocket.rs) | 在 HTTP 入口、WS 握手和认证阶段增加 IP 检查，保留已有认证和目录准入。 |
| [services/oms/src/gateway_link.rs](../services/oms/src/gateway_link.rs) | WS 交易命令按 `worker_index(user_id)` 分派，REST 目前进入 management 队列。需统一下单准入的执行线程。 |
| [services/oms/src/entry/rate_limit.rs](../services/oms/src/entry/rate_limit.rs) | `SharedRateLimiter` 使用进程内 DashMap 和令牌桶，按用户及操作类别计数，默认关闭。现有 `WS_RL_*` 参数无法表达双窗口上限。 |
| [services/oms/src/entry/ws/trading/place_orders.rs](../services/oms/src/entry/ws/trading/place_orders.rs) | 当前批量下单逐笔扣令牌。中途额度不足会拒绝整批，先前扣除的令牌没有恢复。改为一次检查、一次扣减。 |
| [services/oms/src/entry/ws/trading/place_order.rs](../services/oms/src/entry/ws/trading/place_order.rs) 和 [services/oms/src/entry/rest/trading/orders.rs](../services/oms/src/entry/rest/trading/orders.rs) | 单笔下单共用同一个准入函数，去掉重复扣减。 |

## 3. 来源 IP 准入

### 3.1 规则和优先级

| 规则 | 维护方 | 适用范围 |
|---|---|---|
| 系统级 IP 黑名单 | Admin | 公共、私有网关的 HTTP 和 WS 入口 |
| 用户级 IP 白名单 | Account | 该用户的私有请求与已认证连接 |
| API Key 级 IP 白名单 | Account | 使用该 Key 的私有请求与已认证连接 |

先检查系统黑名单，命中即拒绝。身份认证通过后，再检查该用户和本次使用的 Key。两层白名单都启用时取交集，任何白名单都不能覆盖系统黑名单。JWT 连接只应用系统和用户规则。明确区分白名单未启用和启用后列表为空，后者拒绝访问。

支持单个 IPv4、IPv6 和 CIDR。统一规范化 IPv4 映射的 IPv6 地址。精确地址可用 `HashSet<u32>`、`HashSet<u128>`，网段用前缀树。按用户 ID 或 Key ID 定位规则，不保存 Key 明文。列表很短时可直接扫描紧凑数组，按实测选择。

### 3.2 可信来源与连接生命周期

- Nginx 根据可信代理链解析客户端地址，覆盖发往网关的 `X-Real-IP`。网关只在 TCP 对端属于配置的可信代理时读取该头。受信代理转发的地址缺失或格式无效时拒绝。允许直连的测试环境使用实际对端地址，忽略客户端自带的转发头。参见 [Nginx ngx_http_realip_module](https://nginx.org/en/docs/http/ngx_http_realip_module.html)。
- HTTP 每个请求都检查，包括复用连接的请求。IP 拒绝返回 HTTP 403，不披露具体命中规则。
- WS 握手先查系统规则，认证或切换身份时再查用户和 Key。连接保存规范化 IP、用户 ID、Key ID 和已检查的策略版本。正常帧只比较版本，版本变化才重新匹配。
- 网关后台线程发布新快照后，检查受影响的存量连接，关闭不再允许的连接并执行现有退订流程。正在处理新帧的连接若发现版本落后，先检查再放行。空闲连接也要主动处理。
- IP 封禁本身不触发自动撤单。封禁后是否由管理员撤销存量挂单属于独立业务操作。

## 4. 用户下单限额

### 4.1 统计口径

第一版选择 **按 UTC 对齐的 10 秒和 60 秒固定窗口**。每分钟的第 0、10、20、30、40、50 秒开始新的短窗口，整分钟同时重置两个窗口。按 OMS 执行准入的时间计数，不信任客户端时间。

固定窗口允许边界突发。例如前一窗口最后 100 毫秒和后一窗口最初 100 毫秒可分别用完各自的额度，仍受 60 秒额度约束。若产品要求任意连续 10 秒或 60 秒严格不超额，需要改用精确滑动窗口。按秒分桶只能近似滑动窗口。

| 操作 | 下单额度 |
|---|---|
| 限价、市价、IOC、FOK、PostOnly | 每笔 1 |
| 一批 N 笔新单 | 统一检查 N，两个窗口均够才各扣 N |
| 用户主动重复提交，包括相同客户订单号 | 每次按实际提交笔数计 |
| 撤单、批量撤单、查询、订阅 | 0 |
| 系统强平、ADL、恢复重放 | 0，豁免只由可信内部入口决定 |

计数键为认证后的 `user_id`，跨合约、网关、连接、JWT 和 API Key 汇总。限流落在认证、归属校验和请求结构解析之后，业务风控、订单号分配和保证金预留之前。无法解析的请求不扣额度。通过限流后即计入，后续风控拒绝或未成交不返还。触发单若纳入限额，按用户提交时计一次，系统触发时不重复扣。

**下单额度耗尽不能阻止用户撤单。** 第一版不新增撤单限额，已有独立撤单策略与下单额度隔离。后续需要限制撤单时使用独立计数，批量按笔数计。

### 4.2 单写者与 REST 路由

1. 私有网关完成身份认证，按已有分片表将请求发往用户所属 OMS。OMS 检查路由和认证用户一致。
2. WS 下单沿用当前命令通路。REST 下单在网关识别为交易命令，携带原请求路由和响应类型，经现有 Aeron 通道发往同一 Worker。普通查询和管理请求继续走辅助线程。
3. Worker 只执行一次准入和已有交易处理。REST 的 HTTP 响应组装、异步等待和数据库访问留在辅助线程。不得在 Worker 中等待撮合、HTTP 或数据库，也不得先往返询问 Worker 是否有额度。
4. 每个 Worker 独占所属用户计数，可直接放入用户状态或按本地用户索引存放。用户未分配本地索引时使用 Worker 私有表，不按稀疏用户 ID 分配巨型数组。连接断开不清零。两窗口都过期后才可回收空闲状态。

REST 和 WS 统一归属之前，不允许给两个入口分别创建计数器。切换时确保新旧限流逻辑互斥，同一请求只扣一次。

### 4.3 双窗口算法

每个用户的基础计数占 16 字节，100 万用户约 16 MB，另计用户索引、策略和容器开销。Worker 每轮处理一批命令前采样一次时间，批次跨边界时及时刷新。时间回拨不重复开启旧窗口。计数按需重置，无需定时扫描全部用户。

```rust
#[derive(Default)]
struct OrderRateState {
    window_10s: u32,
    count_10s: u32,
    window_60s: u32,
    count_60s: u32,
}

impl OrderRateState {
    #[inline]
    fn try_consume(&mut self, now_secs: u64, n: u32, max_10s: u32, max_60s: u32) -> bool {
        let w10 = (now_secs / 10) as u32;
        let w60 = (now_secs / 60) as u32;
        if w10 > self.window_10s {
            self.window_10s = w10;
            self.count_10s = 0;
        }
        if w60 > self.window_60s {
            self.window_60s = w60;
            self.count_60s = 0;
        }
        if n > max_10s.saturating_sub(self.count_10s)
            || n > max_60s.saturating_sub(self.count_60s)
        {
            return false;
        }
        self.count_10s += n;
        self.count_60s += n;
        true
    }
}
```

调用方先验证批量长度合法且非零。若剩余 30 笔却提交 64 笔，整批拒绝，两个窗口都不扣额度。随后再提交 30 笔仍可通过。这条规则仅适用于批量下单的限流检查。批量撤单仍逐笔校验，已成交的订单不影响其他有效撤单。

### 4.4 客户端响应

- REST 超限返回 HTTP 429，原因沿用 `rate_limited`。若返回 `Retry-After`，取本次命中窗口中最晚的重置时间。单批超过策略上限时提示缩小批次。
- WS 单笔沿用 `ORDER_REJECTED`，批量沿用 `ORDERS_PLACED`，按原顺序逐笔标记 `OrderReason::RateLimited`。仅回复原请求连接。
- 超限立即拒绝，不休眠延迟、不预留保证金、不分配交易所订单号、不进入撮合。

## 5. 策略配置与下发

使用 JSON，以下为配置示例，不代表生产默认额度。优先级为用户覆盖、用户等级、默认策略。选中一套完整策略，两个窗口都要配置正整数，整体关闭使用 `enabled`。

```json
{
  "order_rate_limit": {
    "enabled": true,
    "default": { "orders_10s": 1000, "orders_60s": 5000 },
    "tiers": {
      "vip1": { "orders_10s": 5000, "orders_60s": 25000 },
      "market_maker": { "orders_10s": 50000, "orders_60s": 250000 }
    },
    "overrides": [
      { "user_id": 10086, "orders_10s": 100000, "orders_60s": 500000 }
    ]
  }
}
```

```mermaid
flowchart LR
    A["Admin · 系统 IP 与额度策略"] --> DB["PostgreSQL · 规则及变更记录"]
    B["Account · 用户和 API Key 白名单、用户等级"] --> DB
    DB --> OUT["后台发布已提交的变更"]
    OUT --> RP["Redpanda · 规则变更"]
    RP --> G["网关后台线程"]
    RP --> O["OMS 后台线程"]
    G --> IP["不可变 IP 规则快照"]
    O --> W["Worker 本地额度策略"]
    S["Admin / Account 快照接口"] -->|gRPC 启动和补齐| G
    S -->|gRPC 启动和补齐| O
```

沿用 [docs/catalog_design.md](catalog_design.md) 的快照与变更订阅思路，安全策略独立管理。网关和 OMS 只订阅各自所需规则。每个实例都要收到适用的变更，不能让多个网关在同一消费组中分摊一份黑名单。

- 启动时下载带版本的完整快照并衔接增量。启用规则但没有可用初始快照时，相关入口不进入就绪状态。
- 后台线程校验规则，构建不可变快照并用 `ArcSwap` 发布。Worker 在批次边界应用变更。用户等级或限额改变时保留当前计数，降低上限后超额用户等待窗口重置。
- 重复变更忽略，发现版本缺口时重新拉取。短时断连沿用最近有效快照并告警，恢复后自动追平。策略版本、最后更新时间和异常状态可按实例查询。
- Redpanda 只传规则变化。用户额度消耗不逐笔写入外部系统。

## 6. 重启、切换与边界

固定窗口计数属于 OMS 运行状态。计划升级或调整分片时，在旧 Worker 停止接单后交接未过期窗口和计数，再由新 Worker 接管。已有主备输入若未覆盖限流前的全部请求，仅重放成交或已接受的订单无法还原额度。

第一版不为限流单独增加同步复制。如果冷重启或故障切换无法恢复当前计数，建议从空计数恢复并告警，每次丢失计数都可能让用户在当前窗口多用一份额度。这个取舍需要上线前确认。IP 规则仍须先完成快照加载。

## 7. 验收与性能预算

| 场景 | 验收标准 |
|---|---|
| 多网关并发 | 同一用户跨 3 个网关混用 HTTP、WS、多个 Key，合计不超任一窗口限额。其他用户额度独立。 |
| 双窗口 | 覆盖临界值、短窗口重置而长窗口仍满、整分钟重置、边界突发、时钟回拨。 |
| 批量 | 验证 64 笔一次扣减、额度不足零扣减、后续小批仍可提交、风控拒绝不返还。 |
| 额度耗尽 | 下单被拒绝后，用户仍可撤单，强平和 ADL 不受普通用户额度影响。 |
| IP | 验证 IPv4、IPv6、CIDR、可信代理、伪造请求头、黑白名单冲突以及已连接 WS 的动态封禁。 |
| 策略更新 | 验证断流重连、漏版本补齐、重复消息、等级调整、计划交接和冷启动的计数行为。 |
| 时延和吞吐量 | 同一机器、相同绑核、Aeron 预分配和预触页、连接数、批量和成交比例。对比改造前、改造后关闭和开启限流三组。 |

微基准目标为双窗口计数 10～30 ns，含用户状态查找的准入低于 100 ns。分别测试单笔、64 笔批量、单用户集中流量和多用户分散流量。以实际测量决定是否达标。

端到端分别记录发单到 ACK、发单到首条 Order NEW 的 P50、P90、P99、P99.9 和吞吐量。分开统计准入成功、限流拒绝和其他拒绝，避免快速拒绝拉低成功请求的时延。后台汇总 IP 拒绝数、各窗口拒绝数、策略版本落后和队列积压，热路径不逐笔写日志。
