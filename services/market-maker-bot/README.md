# market-maker-bot

单个 Tokio `current_thread` 运行行情任务和委托管理。一个进程使用一个交易账户，
通过一个私有网关 WebSocket 管理多个合约。行情来自 external-data 的
`externaldata.v1.BboFeed/GetBbos`。进程只保留最新行情和当前委托状态。

## 运行

1. 在 [../external-data/README.md](../external-data/README.md) 的 `markets` 配置中加入
   [example.json](example.json) 使用的外部市场。核对交易所、原生代码和合约类型。
2. 在私有网关登录已划入交易资金的账户，将有效的 JWT 放入环境变量
   `MARKET_MAKER_BOT_TOKEN`。同一账户、同一合约只运行一个实例，保留
   `mm-bot-` 客户委托号前缀供机器人独占。
3. 在仓库根目录运行以下命令。启动会向配置的私有网关提交真实委托。

```sh
export MARKET_MAKER_BOT_CONFIG=services/market-maker-bot/example.json
cargo run --release --locked -p market-maker-bot
```

`gateway_url` 使用 HTTP(S) 根地址，服务派生出 `/ws` 和 `/api/orders`。
`external_data_url` 为 gRPC 地址。`poll_ms` 控制一批行情查询的间隔。
每个 `pairs` 条目用 `external` 选择外部市场，用 `symbol` 指定唯一内部合约。
两边价格须使用相同的计价单位。每档 `quantity` 是内部下单数量的十进制字符串，
`step_ticks` 是相邻两档相隔的内部 tick 数。

## 报价与回报

- 买一向下取整、卖一向上取整到内部 tick。从买一向下、卖一向上各挂 20 档
  `post_only` 限价单。若最低档无法满足最小名义金额、价格无效、缺源或
  外部行情年龄加上本地请求以来的耗时达到 `max_age_ms`，撤掉对应合约的报价。
- 同方向同价保留原委托。以 tick 和档距均为 0.01 为例，100.00 / 100.01
  移至 100.01 / 100.02 时，保留 38 笔，撤买 99.81 和卖 100.01，
  补买 100.01 和卖 100.21。批量撤单后等逐笔终态，再按最新行情补缺。
- 按合约发 `place_orders`，每批最多 40 笔。批回执按批号及请求顺序分配委托号，
  逐笔 `ORDER_UPDATE` 按客户委托号或交易所委托号关联。部分成交保留剩余数量，
  全成后补足该档。拒单或被动撤销后该合约等待一秒再补单，期间继续撤出过时报价。
- 启动、连接中断或批回执和撤单终态超时后，先连接私有流，再按合约查询
  `GET /api/orders?status=open&limit=500`。只接管专属前缀的委托。
  查询达到 500 条时暂停报价并报错。恢复依赖网关 Redis/PG 投影的可见性，
  投影滞后时可能漏看在途委托并短暂重复挂单。
- SIGINT / SIGTERM 触发撤单，最多等待 10 秒。超时退出会报错，需从网关核查余单。
  修改合约清单或切换账户前先正常停机。网关不可达或进程被强杀时，挂单可能留在市场。

运行 `cargo test --locked -p market-maker-bot` 检查报价和委托状态转换。
