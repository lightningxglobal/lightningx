# web-exchange 迁移、接口修改与实现指南

依据 [assessment.md](assessment.md)。保留首页、市场、合约交易、资产、历史、账户安全及所有子页面，包括当前 Rust 缺少依赖的操作。以下为目标契约，进度单列。源码迁入、接口接通、真实链路验收分别记录。

## 当前进度（2026-12-15）

| 范围 | 源码 | Rust 业务接口 | 验收 |
|---|---|---|---|
| P1 首页、行情、交易、资产、账户 | 保留导入源码及历史测试 | 默认走 Rust，同源开发代理见 web-exchange/vite.config.ts | 构建、静态检查、单测及浏览器页面检查 |
| P2 行情与目录 | src/api/rust/market.ts、protocol.ts | 公共网关提供 /api/pub/v1/instruments、行情与二进制推送 | 本地 BTC_USDT，未覆盖全部合约 |
| P3～P5 认证、交易、资金及账户 | 原版 features 组件，src/api/rust/ 适配协议 | 邮箱、USDT 划转、限价与受保护市价 IOC、单撤和全撤、持仓、成交、密码修改 | 见下方验收范围 |

启动和测试步骤见 [web-exchange/README.md](../../web-exchange/README.md)。使用同一个路由表和交易组件。私有 WebSocket 由 src/api/rust/private.ts 管理，接收回报后刷新原组件数据。当前只在内存保存 JWT，整页刷新需重新登录。划转未确认时按原 client_transfer_id 查历史，保留标签页，不自动重发。断线期间未决委托按客户委托号查询，不能根据一次空结果自动补发。

## 接口与未接通项

| 归属 | 已接通 | 仍需实现的契约和限制 |
|---|---|---|
| account | 邮箱注册、登录、续期、读取本人资料、修改密码 | 发送和核验邮箱验证码、找回密码、解冻、修改邮箱、TOTP、恢复码、设备管理、通知偏好、冻结与撤销会话、交易子账户。原版上传 Ed25519 公钥并配置权限与 IP，现有网关用共享密钥，须与网关一起增加验签和权限检查，不能把创建按钮直接连到旧密钥表。 |
| query | 订单按客户或交易所编号查询，订单和成交按用户、合约、时间区间和状态或方向过滤再分页，原页 CSV 导出。/api/pri/v1/history/ledger 展示已完成划转及成交扣费后的交易钱包变化 | 不是完整总账。缺少个人资金费、调整、清算、出入金及余额链。分页沿用现有上限，活跃账户翻页时新增记录会移动边界。 |
| OMS 和私有网关 | 下单走 place_orders，撤单走 batch_cancel，按交易所编号跟踪。交易资金、持仓以 OMS 为准。USDT 双向划转 | 尚未支持只减仓、原版一键平仓及反手、杠杆切换、保证金模式切换、逐仓增减保证金、账户额度和平台状态。不得把只减仓降级成普通单。 |
| analytics | query 负责鉴权和 /api/pri/v1/history/futures-pnl，复用 services/analytics/src/lib.rs 按 UTC 和合约聚合用户成交的已实现盈亏与手续费 | 没有完整个人资金费、历史权益和现金流，不计算完整净收益率。历史平仓需要结算事件，不能用当前仓位倒推。 |
| lightning-data 与公共网关 | 合约目录、盘口、最近成交、K 线、ticker、公共资金费率历史。公共网关通过 /api/pub/v1/funding-history 和 /api/pub/v1/funding 提供已结算值和下次结算时间 | 暂无公开标记价和指数价、资金费率预测和覆盖率，暂不支持 K 线向前无限翻页。单边簿可能没有新深度，前端在两秒后清掉过期盘口。空盘口不代表没有活跃委托。 |

本轮验收使用原版组件。浏览器测试见 web-exchange/browser/rust.spec.ts。真实 PostgreSQL 中两用户相反仓位，卖单 2 BTC 成交 1 BTC 后撤余单，另一方撤掉未成交买单，分别检查交易权益和手续费。两个持续运行的机器人账户另外用于只读检查，确认按账户分页，买方向过滤到第二页后仍全部为买入，并检查本人 client_order_id 查询、资金流水、已实现盈亏与费用。未对这些机器人账户做测试性交易或改密。

本轮验证（2026-12-15）在 macOS 和 Linux 88 分别通过前端 93 个测试文件、1801 项测试，原有语言条件测试跳过 1 项。真实 PostgreSQL 查询测试通过 19 项。本机隔离 Rust 环境通过 Edge 导航和双账户交易两个场景，另验证了空历史、零费率、负费率、按时间查询和分页。未覆盖全部合约、全部账户操作或生产部署。

下文的历史基线和后续目标不代表当前所有功能都已验收。

前一版本机 Rust 验收（2026-12-15）。lightning-data 两项单测通过，前端 1794 项通过、原有 1 项跳过。Edge 访问五个页面，两个标签页分别注册、登录，各转入 1000 USDT。卖方挂 2 @ 100，买方挂 1 @ 99 后再买 1 @ 100，检查深度、部分成交，双方撤掉余单。卖方空仓方向、买方多仓方向，手续费分别为 0.01 和 0.05 USDT，权益为 999.99 和 999.95 USDT。两个场景共 46.4 秒，主要耗时在 Edge 初始化页面，不能当作交易时延。未模拟划转断网，未做生产验收。

P1 历史基线。Linux 88 用 Git 暂存树导出 web-exchange 和 docs/api/openapi.yaml，独立 npm ci、npm run build、npm run check、npm run e2e。基线 87 文件、1787 项通过，迁移后 88 文件、1788 项通过。两次均有 1 项语言条件跳过。BottomPanel.test.tsx 的 500 行批撤模拟测试耗时从 4.416 秒到 4.061 秒，主要操作为渲染和查询大量 DOM，未等待真实回报。Vite 提示主包约 977 kB，发布前评估按路由拆包。Edge 检查 /、/markets、/trade/BTC_USDT、/login、/register 的导航、模拟标识、图表和盘口，单场景用时 1.9 秒。无真实身份或资金参与。运行方法见 [web-exchange/README.md](../../web-exchange/README.md)。

## 服务与代码分工

```mermaid
flowchart LR
  Browser[web-exchange] <--> Edge[Nginx 或 Vite]
  Edge -->|登录、注册、刷新| Account[account]
  Edge -->|目录与历史行情| Pub
  Pub --> Data[lightning-data]
  Edge <-->|订阅与二进制推送| Pub[pub-gateway]
  Edge <-->|交易指令、回报、余额、仓位| Pri[pri-gateway]
  Edge -->|本人历史及快照| Query[query]
  Pri <-->|Aeron| OMS
  OMS <-->|Aeron| Matcher[matching-engine]
  Matcher --> Pub
  OMS --> Writer[pg-writer] --> PG[(PostgreSQL)]
  Query --> PG
```

- 浏览器同源。开发和预览代理与生产入口使用同一路径，公共和私有 WS 分开转发到各自 /ws。只转发公开业务路由，禁止将管理、测试入金、内部 BBO 端口暴露给浏览器。
- src/features 保留视图，src/shared 保留格式、主题和组件。src/api 按领域负责协议映射，src/app/streams 管理订阅、重连和连接世代，features/trade/tradeData.tsx 负责合并订单与仓位。不可在组件各自开 WS。
- 对照 libs/transport/src/wire/ws_sbe.rs 用 ArrayBuffer 和小端 DataView 解码。首字节是消息类型，变长字段核对长度。u64 保持 bigint 或十进制串，禁止经过 JS number。f64 行情只按目录精度展示，不能反向用作结算依据。下单金额从输入字符串按步长验证。
- 现有路径按服务区分。对新增字段先确认所有消费者，优先单独的只读接口，保持当前机器人兼容。没有可靠来源的字段显示不可用，绝不补假值。

## 接口清单与验收

表中左列沿用 Go /api/v1 下的业务名称。新增项需服务端评审后实施。

| 功能 | Rust 服务和现状 | 改动及验收 |
|---|---|---|
| home、market/instruments、currency | lightning-data /api/instruments、/api/symbols | 增加合约规则和币种目录，含 ID、symbol、基准/报价/结算资产、价格和数量步长、最小量与金额、杠杆上限和交易状态。只展示真实在市品种，缺规则禁止提交 |
| market/ticker、klines、trades | lightning-data /api/tickers、/api/klines、/api/market-trades | 验证周期、起止时间、分页、单位与成交方向，成交按 (symbol, trade_id) 去重，K 线按 (symbol, interval, open_time) 合并，切品种丢弃旧请求 |
| market/ws、depth | pub-gateway /ws，发送 type=subscribe 与 channels | depth.SYMBOL 全量替换，TRADE 20、DEPTH 21、TICKER 22、KLINE 23 分别解码。重连重订并清掉旧深度，不构造 prev_depth_seq |
| index、mark、funding、funding/history | pub-gateway、lightning-data 待补 | 由行情服务发布有时效的标记价、指数和结算历史。区分缺失、零费率和预测值，浏览器不连接 risk-feed |
| auth/login、register、refresh、password/change | account /api/auth/{login,register,refresh}、/api/user/profile、/api/user/password | 邮箱登录，Bearer 续期只在有效期内进行，退出清令牌并关闭私有连接。验证过期、切用户、不重放写入 |
| /ws、orders、order | pri-gateway /ws，JSON auth 加 JWT，回包 1/2。查单 /api/orders?order_id= | 参照 services/market-maker-bot/src/gateway 和 ioc-bot，按实际支持的类型发送，回报 3～7、10、11、14。补按 client_order_id 查询后才能自动处理未知结果。验证拒单、部分成交、全成、撤单竞态 |
| orders、fills、positions、balance | query /api/orders、/api/fills、/api/positions、/api/funding-account、/api/trading-account | 按本人分页。私有 8、9、16、17 更新对应账户，零仓移除。验证 ADL、强平、划转、异步落库与重连 |
| transfer、transfer/status、transfer-out、transfer-quota、ledger | pri-gateway 转 OMS /api/transfers，query /api/transfers | 核对方向、精度、幂等和状态。补额度、流水及出金状态查询，禁止把外部提现当内部划转 |
| leverage、margin-mode、isolated-margin、risk-params、order-quota | OMS 需核对并补齐读写 | 逐仓、全仓、只减仓、平仓和反手按服务端权限执行。先确认平仓结果再决定后续动作，拒绝后恢复实际值 |
| account/pnl、positions/history | analytics、query 待补 | 按成交、费用、资金费和已平仓历史核对，不能用当前持仓倒推 |
| api-keys、subaccounts、sessions、notifications | account 待补 | 核对权限、账户隔离、撤销与通知。切换账户若不受支持则禁用 |
| MFA、TOTP、邮箱验证与变更、OTP、恢复码、密码重置、冻结解冻、全端退出 | account 待补 | 按服务端挑战流程和失效语义接入，不能本地伪造成功 |
| platform-status、test-coins、开发者下载 | 公共状态待补，测试币仅限隔离测试环境 | 不显示未经确认的运行状态，不发布 Go 接口文档作为 Rust 协议 |

## 状态合并

1. 登录后先建立私有连接，认证成功再取快照，快照期间记录本次连接收到的更新。切换用户立即丢弃旧连接、未完成请求和缓存。
2. 下单生成 client_order_id，收到交易所 ID 后建立关联。ACK 只表示提交阶段，OrderUpdate 决定成交、撤销和拒绝。允许回报先于 ACK。撤单提交不移除挂单，批撤逐笔处理。
3. 已见终态不被旧 OPEN 覆盖，累计成交不倒退，成交按真实 ID 去重。超时标记待确认，禁止自动重发。PG 未出现记录时不推导为拒单。
4. 重连重新订阅并补快照。账户和仓位若缺少可比较版本，不能保证快照期间的并发顺序，显示同步中并向权威来源复查。若接口不足，先补版本或权威读再开放依赖该状态的写操作。

## 执行顺序

- P1 独立导入与品牌。对比源文件清单，补齐测试输入，构建、类型检查、单测和浏览器启动。保留 Go 联调场景供改写，不能计入 Rust 验收。
- P2 先补目录，再做行情 REST、二进制与页面接线。使用 Rust 编码结果作样本，测试正常、截断、多合约切换、空盘、重连。
- P3 登录注册及续期，验证认证失败、退出和账户隔离。P4 接入交易 WS，使用真实订单验证上述生命周期。
- P5 接入资金、仓位、历史与划转，逐项补表中缺口。每个未接通操作均保留页面，禁用并说明原因。
- P6 在 Linux 88 隔离启动数据库、Aeron、两网关、OMS、撮合、account、query、lightning-data、pg-writer、行情和风控依赖。用 market-maker-bot 挂单、ioc-bot 吃单，浏览器独立账户走注册、登录、下撤单、成交和刷新。比对 WS、查询及数据库，记录缺陷并清理测试进程、数据和目录。

## 边界

不改 Go 源仓库，不删除 Vue 工程，不并入 admin-web。不引入 BFF、协议转换进程或新交易热路径。不改撮合、OMS 定序、Aeron、WAL 或 HA。前端不自行维护合约、计算权威保证金或判断强平。不把 Go 的错误码、去重窗口或 API 成功语义套到 Rust。不为通过测试跳过认证、伪造余额、使用生产凭证或接触真实资金。生产禁用模拟数据，不将未验收页面描述为已上线。合并、发布与退役旧站单独决定。

## 接口修改明细与首批失败用例

### 行情与目录

1. 在 services/market-data/src/bin/data_server/market.rs 保留 /api/instruments 的现有 ID 对照，给完整规则提供独立只读视图。按 symbols 上市记录和平台共用规则提供精度，规则缺失时标不可交易。src/api/instruments.ts 校验后传给现有 SymbolInfo，新增字段不得在多个页面自行推断。
2. 当前 KlinesQuery 只有 symbol、interval、limit，支持 1m、5m、15m、1h，最多 1500 根。Go 前端向左滚动时带 end_time。若忽略会重复最新一页。先定义毫秒 UTC 的开区间上界，并验证相邻两页无重叠；其他周期只能基于完整短周期聚合或增加服务端支持。
3. pack8 截到 8 字节。两个名称前八字节相同会串行情。新接入前先验证目录可无损编码，超长合约等待使用 instrument_id 的兼容协议。深度帧的固定部分为 25 字节，数量在 17 和 19 偏移处，后面每档两个 f64，共 16 字节。测试一侧为空、双空、同毫秒两笔成交、异常长度以及订阅 A 后切到 B 时迟到的 A 帧。
4. src/api/ws.ts 目前以文本 JSON 解帧，浏览器需设置 binaryType 为 arraybuffer。行情用 type 和 channels 订阅，公共连接不得携带 JWT。映射订阅名称时核对 services/pub-gateway/src/subscribe.rs，不能把不支持的 tob 和 mark 频道标成已订阅。

### 身份与委托

1. src/features/account/Login.tsx 的用户名校验拒绝邮箱中的 @。Rust 登录使用 email 和 password，注册可选 full_name，返回 token、user、counter_shard_id，刷新返回 token。先测邮箱登录、过期和换用户。不能把分片号当交易账户 ID。未支持的 MFA 与找回流程保留界面和错误态。
2. OrderForm.tsx 拼出 web- 加 UUID，共 40 字节。libs/model/src/order.rs 的 ClientOrderId 只接受 1～32 个 ASCII 字符。Rust 下单可使用 UUID 去连字符后的 32 位十六进制串，保留原始随机位，重查用同一个值。不要改共享的账户操作幂等键。测 32、33 字节、非法字符和编辑草稿后旧请求回包。
3. 对照 services/market-maker-bot/src/gateway/protocol.rs。WS place_orders 中用 qty，REST 返回 quantity。批撤 batch_cancel 的 order_ids 为整数数组，必须无损序列化。用 9007199254740993 做往返测试。类型 11 包含提交数和被拒的 u16 下标，未携带批号；同一连接避免多个未关联批撤并发，断线后查单。不能把整批都标成撤销。
4. 类型 6 固定 49 字节，随后为最多 32 字节客户端标识。filled_qty 是累计量，重复帧不能重复计入成交。该帧缺少完整的合约、方向和委托量，应与原请求或查询结果关联。trade_id 为零时不能据此生成成交流水，也不能把不同成交合并，改查 fills。
5. query 的订单筛选支持 order_id 与 status，未知提交可能只有 client_order_id。补本人范围内的关联查询，明确同一标识复用的语义。未定义去重或仍在异步入库时只显示待确认，不提供自动补发。
