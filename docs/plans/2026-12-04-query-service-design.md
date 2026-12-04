# query-service 设计（第一步：从 lightning-data 拆出）

状态：用户已确认（2026-12-05），第一步已实现。

## 修订 v2（独立评审后，与正文冲突时以本节为准）

评审对照代码确认：五个私有接口在 4002 上没有任何调用方；端口 4050 和新名字没有冲突；除持仓外的四个接口与当前表结构相符。以下是据评审所做的修改。

1. **`/api/positions` 不搬，直接从 `lightning-data` 删除。** 它现在是坏的：查询用了已被迁移 018 删掉的 `accounts.balance` 列，错误被吞掉，永远返回空数组。它也只是从现货余额和成交推算，不读永续持仓表。持仓接口在第二步按永续持仓表重新实现。附带好处：`query-service` 不再依赖 `lightning-oms`（否则要连带编译 Aeron 的静态库）。正文「留给实现者决定的」里关于该依赖的一条作废（且那里把文件写错了，依赖在 `accounts.rs` 不在 `orders.rs`）。
2. **第一步因此是四条路由**：`/api/orders`、`/api/orders/:id`、`/api/accounts`、`/api/trades`，加新增的 `/health`（返回 `{"status":"ok","service":"query-service"}`，与账户服务的写法一致）。
3. **令牌密钥的环境变量名是错的，搬完后单独一个提交修掉。** 现在读的是 `JWT_SECRET`，而签发方用的是 `EXCHANGE_JWT_SECRET`，两者只是碰巧有相同的开发默认值；一旦按正式方式设置了密钥，所有真实令牌都会被拒。修法：改用公共的 `user_service::verify_token`。吊销名单检查仍留在第二步。
4. **提交顺序**：① 纯移动（新 crate、三个文件、路由、脚手架；`handle_positions` 不带走）；② 清理 `lightning-data`（多余的导入、`AppState.jwt_secret`、`Cargo.toml` 里不再使用的 `lightning-oms`、`lightning-storage`、`lightning-domain`、`jsonwebtoken`、`chrono`，文件头注释，`README.md` 第 173 行的描述）；③ 修令牌校验；④ 测试。
5. **验证补充**：
   - 移动前先在 `lightning-data` 上取四个接口的响应存档，移动后在 `query-service` 上取同样的请求逐字节比对。
   - 测试必须真的执行：没有 PG 时现有测试会静默跳过并算通过，本次以输出里出现测试自己打印的完成标记为准。
   - 测试要先插入 `users` 行（余额和订单表有外键），用不与其他测试冲突的用户号和端口；`test-suite/Cargo.toml` 加 `[[test]]`；`Cargo.lock` 一并提交。
   - 增加用例：`/health`；取别人的订单返回 404；`status=open` 与 `status=history`；`limit` 上限；`lightning-data` 上被删的五个路径返回 404。
   - 测试用 `EXCHANGE_JWT_SECRET` 设置密钥，并用账户服务同样的方式签发令牌，以覆盖第 3 条。
6. **留给第二步的已知事实**：`pg-writer` 在撤单时会删除 `orders` 行，成交查询又关联 `orders` 表，所以真实数据下历史订单和成交可能比预期少。第二步与 OMS 逐项比对时要先查清这一点。

## 意图

客户查余额、持仓、订单、成交不该由 OMS 负责。查询由独立的只读服务提供，数据来自旁路写入（`pg-writer`、`redis-writer`）落下的库和缓存。`lightning-data` 里已经有这部分的雏形，与公共行情历史混在一个进程里。第一步把它拆出来成为 `query-service`。

## 用户已定的事

- 名字 `query-service`；「ledger」留给以后的双分录记账服务。
- 查询结果略微滞后可以接受；未实现盈亏、保证金率不要求及时。
- 数据完整性由后期的 Redpanda 慢路线保证，本项目不为事件丢失设计补齐。
- 拆开而不是合并：私有接口搬到 `query-service`，`lightning-data` 只留公共行情历史，继续给行情网关兜底。

## 做法的选择

| 方案 | 取舍 |
|---|---|
| **拆开（选定）** | 公共行情与私有数据的鉴权、缓存、访问量不同，互不影响；第一步只是搬文件 |
| 合并（把 `lightning-data` 改名） | 少一个进程，但大量拉 K 线会拖慢查余额，私有数据留在行情目录下 |
| 全新写一个 | 丢掉已有的可用代码 |

## 第一步的范围（只移动，不改逻辑）

- 新 crate `services/query`，包名 `lightning-query`，可执行文件 `query-service`，端口 `QUERY_PORT`，默认 `4050`（我的决定；4002 数据、4010 行情网关、4030 账户、4040 留给 admin）。
- 从 `services/market-data/src/bin/data_server/` 整体搬走 `accounts.rs`、`orders.rs`、`auth.rs`，以及 `main.rs` 里对应的五条路由：`/api/orders`、`/api/orders/:id`、`/api/accounts`、`/api/positions`、`/api/trades`。函数体不改。
- `lightning-data` 删去这五条路由和 `JWT_SECRET` 的读取，只剩 `/api/tickers`、`/api/symbols`、`/api/klines`、`/api/agg-trades`、`/api/market-trades`。
- 新增 `/health`，返回 `{"status":"ok","service":"query"}`。
- `scripts/dev.sh` 加一个窗口；根 `Cargo.toml` 的 `members` 和 `default-members` 加上新 crate。
- 行为保持原样，包括两处已知的不足（留给第二步）：只校验令牌签名、不查吊销名单；`JWT_SECRET` 有开发用默认值。

## 第一步不做

- 不切换前端和私有网关：这五个接口对客仍由 OMS 提供，`query-service` 先独立存在并经过测试。
- 不读 Redis，不加「数据截至」字段。
- 不删 OMS 里的查询接口。

## 之后的步骤（各自另行确认）

1. 第二步：补吊销名单检查；当前状态（余额、持仓、挂单）改读 Redis；返回里带「数据截至」；与 OMS 的同名接口逐项比对结果。
2. 第三步：私有网关把这些查询用 HTTP 转给 `query-service`，不再经 Aeron 进 OMS；`admin-service` 的查询也读它。
3. 第四步：删除 OMS 里对应的查询接口。

## 验证

- 新增集成测试（自己起 docker PG）：写入一个用户的余额、订单、成交、持仓，带该用户令牌逐个接口取回并核对；不带令牌 401；用户甲的令牌取不到用户乙的数据。
- `lightning-data` 上这五个路径返回 404；已有的 `data_klines` 测试仍通过。
- 工作区告警与基线一致；单元测试全过。

## 留给实现者决定的

- `query-service` 内部文件划分（现有三个文件原样放入即可）。
- `orders.rs` 目前依赖 `lightning_oms::positions`；第一步保留这个依赖，是否挪到公共库放在第二步。
