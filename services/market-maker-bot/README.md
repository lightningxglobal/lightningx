# market-maker-bot

单个 Tokio `current_thread` 运行行情任务和委托管理。一个进程使用一个交易账户，
通过一个私有网关 WebSocket 管理多个合约。行情来自 external-data 的
`externaldata.v1.BboFeed/GetBbos`。进程只保留最新行情和当前委托状态。

## 私有网关鉴权

两个机器人的 JSON 顶层可分别设置 `"auth_mode": "jwt"`（默认）或 `"auth_mode": "api"`。
只读取所选模式的环境变量。凭证缺失时启动失败，不回退。密钥请勿写入 JSON。

| 模式 | market-maker-bot | ioc-bot |
| --- | --- | --- |
| jwt | `MARKET_MAKER_BOT_TOKEN` | `IOC_BOT_TOKEN` |
| api | `MARKET_MAKER_BOT_API_KEY`、`MARKET_MAKER_BOT_API_PRIVATE_KEY` | `IOC_BOT_API_KEY`、`IOC_BOT_API_PRIVATE_KEY` |

API 模式使用 Account 签发的 24 位 Key ID 和客户端本地保管的 Ed25519 私钥种子（32 字节，标准 Base64）。在 Account 登记对应公钥及 read、trade 权限。每个进程单独使用一个 Key。旧 HMAC secret 无法转换。旧命令 market-maker 已移除。使用 MARKET_MAKER_BOT_CONFIG 和上表凭证，启动前请提前入金。

若 OMS 已接入 Redis，须确保同一环境的 `redis-writer` 已完成初始化并持续消费。
否则活跃单列表可能为空，导致启动时漏撤旧单。
WS 登录使用 op=login，HTTP 使用 X-Access-* 请求头签名方法、含查询串的路径及原始正文。网关跨实例拒绝重复签名。仅在可信网络或加密通道使用。

## 运行

1. 在 [../external-data/README.md](../external-data/README.md) 的 `markets` 配置中加入
   [example.json](example.json) 使用的外部市场。核对交易所、原生代码和合约类型。
2. 为已划入交易资金的账户配置上方鉴权方式。每个账户只运行一个实例，保留
   `mm-bot-` 客户委托号前缀供机器人独占。
3. 在仓库根目录运行以下命令。启动会向配置的私有网关提交真实委托。

```sh
export MARKET_MAKER_BOT_CONFIG=services/market-maker-bot/example.json
cargo run --release --locked -p market-maker-bot
```

`gateway_url` 使用 HTTP(S) 根地址，服务派生出 `/api/pri/v1/ws` 和 `/api/pri/v1/orders`。
`external_data_url` 为 gRPC 地址。`poll_ms` 控制一批行情查询的间隔。
每个 `pairs` 条目用 `external` 选择外部市场，用 `symbol` 指定唯一内部合约。
两边价格须使用相同的计价单位。每档 `quantity` 是内部下单数量的十进制字符串，
`step_ticks` 是相邻两档相隔的内部 tick 数。

每个交易对可单独配置 `levels_per_side`（每边档数，默认 20，至少 1）和
`quote_interval_ms`（两轮报价之间的最短毫秒数，默认 0）。例如设为 25 档、
200 毫秒，初次挂买卖各 25 笔，分两批发送 40 和 10 笔。最后一批发完开始计时，
等待期间只保留最新 BBO，到点按最新价计算差集。间隔同样适用于成交补单。
相同目标没有缺档时不会重复发单。`poll_ms` 独立控制行情采样频率。

## 启动与退出

- 进程先登录私有 WebSocket，再通过 `GET /api/pri/v1/orders?status=open&limit=500`
  下载账户活跃委托。通过同一条 WebSocket 发送 `batch_cancel`，逐笔接收
  `ORDER_UPDATE` 终态，复查没有 `mm-bot-` 前缀挂单后才开始报价。
  清理包含以前配置过的合约，保留其他客户委托号。查询满页时撤完再查，
  满页且没有可撤的机器人委托时暂停并报告。清理中断后重新查询。
- 下单、撤单和私有回报都走已登录的 WebSocket。运行中重连按合约查单并接管
  已有报价。查询依赖网关 Redis/PG 投影，投影滞后可能漏看在途单。
- 行情失效、Ctrl+C 和 SIGTERM 跳过报价间隔。退出时停止补单，撤单并等待
  终态。网关不可用时最多等待 10 秒，超时以错误退出，需核查余单。

## 报价与回报

- 买一向下取整、卖一向上取整到内部 tick。从买一向下、卖一向上默认各挂 20 档
  `post_only` 限价单。若最低档无法满足最小名义金额、价格无效、缺源或
  外部行情年龄加上本地请求以来的耗时达到 `max_age_ms`，撤掉对应合约的报价。
- 同方向同价保留原委托。以 tick 和档距均为 0.01 为例，100.00 / 100.01
  移至 100.01 / 100.02 时，保留 38 笔，撤买 99.81 和卖 100.01，
  补买 100.01 和卖 100.21。批量撤单后等逐笔终态，再按最新行情补缺。
- 按合约发 `place_orders`，每批最多 40 笔。批回执按批号及请求顺序分配委托号，
  逐笔 `ORDER_UPDATE` 按客户委托号或交易所委托号关联。部分成交保留剩余数量，
  全成后补足该档。拒单或被动撤销后该合约等待一秒再补单，期间继续撤出过时报价。

运行 `cargo test --locked -p market-maker-bot` 检查报价和委托状态转换。

## 委托时延

机器人每 60 秒通过 tracing 输出上一分钟收到的回报，所有交易对合计。
每个 `place_orders` 帧在序列化完成、调用 WebSocket 写入前读取单调时钟，
收到二进制帧时取结束时间。一个批次的委托共用发送时间。

- `event="ack"` 统计 `ORDERS_PLACED` 中成功受理的每笔委托。批量拒单条数
  通过 `placement refusals` 的 `rejected` 字段单独输出。
- `event="order_new"` 统计每笔委托首次收到的 `ORDER_UPDATE(Open)`。
  这段时间从原始发送开始计算。已恢复的挂单、撤单和重复回报均不计入。
- 两组 HDR Histogram 用纳秒记录，保留三位有效数字，日志输出样本数
  `samples` 和微秒值 `p50_us`、`p90_us`、`p99_us`、`p99_9_us`、`max_us`。
  空窗口只输出样本数。跨分钟的回报按接收时间归入对应窗口。

## ioc-bot

同一个包里的独立测试程序，仅连接本机隔离测试网关。使用专用测试账户，
与 maker 分开。不要接入真实市场。将以下 JSON 保存为 ioc.json，端口按测试环境填写。

```json
{"public_port":4010,"private_port":4000,"symbol":"BTC_USDT","quantity":"0.002","interval_ms":100}
```

配置 IOC 账户鉴权后运行
`IOC_BOT_CONFIG=ioc.json cargo run --release --locked -p market-maker-bot --bin ioc-bot`。
原有默认 binary 仍为 `market-maker-bot`。

程序订阅 pub-gateway 的 `depth.<symbol>`。先按卖一买入，再按买一卖出，
每笔至少间隔 `interval_ms` 毫秒。价格档没有对手量时跳过。
私有订单流中当前 client_order_id 收到 Filled（全成）或 Canceled（部分成交撤余量或零成交撤单）后才能发送下一笔。
ACK、单独的 PartiallyFilled 和其他委托的回报均不放行。丢失终态回报会持续等待。
拒单或连接断开时程序退出，排查后再启动。Ctrl+C 停止发单。

测试部分成交后撤余量时，IOC 数量应大于限价内的可成交量。例如 maker 每档
0.001 BTC，只有一个 maker 时可用 0.002 BTC。行情变动仍可能导致全成或零成交。

### 合约规则

做市配置必须提供 `public_gateway_url`，例如 `http://127.0.0.1:4010`。IOC 使用已有的 `public_port`。两个程序每秒从 `/api/pub/v1/instruments` 读取公开版本，独立 HTTP 客户端不携带私有凭据。只有公开版本发布后才可见，最终准入由交易服务控制。

仅对已上市、开放交易、满足限价数量、价格和名义金额要求的合约发单。未下载、请求失败、版本回退、ID 变化、停牌或只减仓时暂停新单，做市端撤下报价，IOC 仍等在途委托终态。重新发布有效规则后自动恢复。公开协议尚未定义权限位图的位号。若返回非空的委托类型或限价有效期位图，两个机器人暂停该合约。
