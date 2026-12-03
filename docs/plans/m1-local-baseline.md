# M1 本机交易基线 · 2026-12-03

**结果**　真实 IPC 下单与撮合回报已跑通。当前 BTC_USDT 委托走报价币保证金模型。“买 5、成交 2、撤余 3”的现货资金契约未通过。里程碑保留现货断言。对照库额外给卖方 100 USDT 后，撮合返回卖方成交 2，账户及历史投影仍有未闭合的差异。

## 运行条件

Rust 平台使用原生 Aeron Media Driver 做在线传输。下述兼容副本仅用于复现旧源码的编译条件；实验期间没有启动 Aeron Archive 或写入 Archive 录制。

- 工作树提交 `b62c2b3`；macOS/Darwin arm64，Apple M4 Pro，14 个物理核，原生 `aeronmd 1.48.0-SNAPSHOT / 2dad1ce37c`。独立 IPC 目录，单 Matcher、单 desk、单 pg-writer，同一合约 BTC_USDT。用户 4 和 8 均归属 desk 0。PostgreSQL 16，maker/taker 费率均为 0。Redis 未接入，REST 查询走现有缓存或 PG 回退。此次使用 debug 构建，单次请求耗时只供事件关联。
- 基线源码直接构建报 E0432：本机 Cargo 路径依赖缺少 Journal 引用的五个 Archive 类型。隔离导出 `git archive b62c2b3`，以本机已有的 `.claude/worktrees/pm/aeron-wrapper` 兼容副本链接真实原生客户端；该副本的 Archive 方法只返回错误，本次关闭 Archive。另仅在导出副本套用已有提交 `10e9f2a` 对 `needs_reinjection` 调用的单行修正。该调用位于条件单恢复的 debug 断言。正式工作树的生产源码未改动。
- 三次独立数据库分别为 `exchange_m1`、`exchange_m1_control`、`exchange_m1_ws`。只向新库注入初始资产。原生驱动、三个测试服务及专用数据库容器 `exchange-m1-lblk-01` 已停止，数据保留。

## 逐事件对账

|业务节点|现货验收输入与结果|对照实验结果|
|---|---|---|
|开户后读取余额|买方 1,000 USDT、0 BTC，卖方 0 USDT、10 BTC，两侧冻结为 0。通过。|卖方改为 100 USDT、10 BTC；两个对照库资金相同。|
|买方以 100 挂 5|HTTP 201，订单 1，PENDING。预期冻结 500 USDT，实际冻结 50，可用 950。|同样冻结 50 USDT。|
|卖方以 100 卖 2|HTTP 400，Insufficient margin，无成交。|HTTP 201，订单 2，COMPLETED，filled=2。|
|查买单并撤余|买单累计成交 0；DELETE 返回 202 和 cancel_submitted=1。等待 6 秒后，买方仍冻结 50。|买单的 REST 行在成交等待窗口后仍为 PENDING、filled=0。撤单返回 202；观察窗口内买方仍冻结 50。|
|资金与客户历史|最终买方仍为 1,000 USDT、0 BTC，卖方仍为 0 USDT、10 BTC。双方成交查询为空。|资金查询未出现现货双边换币；两个用户的成交历史均为空。|
|停止服务后查 PG|买单 PENDING、filled_atoms=0，trades 0 行、positions 0 行，买方冻结 5,000,000,000 atoms。|两个对照库均为买单 PENDING/0、卖单 TRADING/0、trades 0 行、positions 1 行。PG 中买卖方各冻结 50 和 20 USDT。|

第一次对照仅用 REST；第二次保持双方私有 WS 鉴权连接，仍使用同一 REST 命令发单。两次取得相同的 PG 结果。探针的六秒等待是取证窗口；本次未取得撤单最终回报或真实清算凭证。带保证金的两次运行只用于区分风控拒单与撮合/投影路径，不是现货验收，不能把其中的卖方成交回报当作双边已结算。

## 协议与写权对照

|节点|当前边界|后续工作包|
|---|---|---|
|请求与委托号|REST client_order_id 为用户提供的字符串，desk 另分配数值订单号并在 Aeron 命令中关联，买卖双侧用不同请求键。入口为 `src/desk/api.rs::handle_place_order`。|P0/P1 明确 command_id、order_ref、幂等结果、冲突及历史代际。|
|风控受理|现有 REST 按合约默认杠杆计算 initial_margin，并对买卖两侧都从 quote_asset 预留。BTC_USDT 默认杠杆 10，实测 500 名义金额占用 50。没有独立可查询的持久风控 ACK。|P2/P3 在合约主数据显式区分现货和永续，再按相应币种预留。|
|撮合与撤单|Aeron 模式 POST 等待对应 OrderUpdate 后返回 201；DELETE 只确认命令已进入 desk 发送队列。WS 协议区分 CANCEL_SUBMITTED 和最终 ORDER_UPDATE。|P3 分别记录风险受理、撮合确认和撤单终态，并逐事件证明释放预留。|
|回流与 PG|desk 的回流归属判断依赖在线用户/未决请求/转发记录，且交易与订单投影异步。加 WS 对照未消除差异。此处仅确认现象，丢失或滞后的具体环节待定位。|P3/P4 对同一订单采集 Matcher 发布、Risk 应用、pg-writer 收帧和提交水位，逐段定位。|
|金融凭证与性能|历史 trade 查询、资金快照及单侧持仓不足以证明双方已结算。M1 交易样本与性能基准分开保存。|P4 建唯一结算键与双分录；M4 沿用里程碑已登记的三类时延。|

## 证据与复跑

结构化事件文件为 `docs/plans/evidence/m1-local-2026-12-03.jsonl`，按 run 区分原场景和两个对照。报告中的数据库行数来自进程停止后的独立 SQL 查询。

提供独立客户端 `scripts/m1_spot_baseline.py`，仅使用 Python 标准库。使用全新测试库，在启动 desk 前准备同一 owner 的买卖测试账户、上述初始资产与零费率；预先启动原生驱动、pg-writer、exchange-engine、desk-server。向探针环境传入 M1_DESK_PORT、M1_BUYER_EMAIL、M1_SELLER_EMAIL、M1_TEST_PASSWORD 后执行 `python3 scripts/m1_spot_baseline.py`。每条输出为一个 JSON 事件；任一现货断言不满足返回非零。本次以该黑盒探针替代计划中建议的 Rust 集成测试文件，便于独立于服务端构建对同一协议重跑。


## 修复复测

- 无私有 WS 的 REST 撤单：订单受理后，请求等待器和待受理元数据已清除。旧的回流过滤因此丢掉后续撤单确认。柜台现在按活动订单元数据核对订单与用户，并要求撮合确认撤销数量大于零。在同样的原生 IPC 实验中，买方 50 USDT 冻结归零，PG 的冻结列也是 0。活动订单从旧投影移除。
- PG 对账：PostgreSQL 的 SUM(bigint) 返回 NUMERIC。旧的全量余额检查按 INT8 解码失败。查询现在显式把两个聚合结果转换为 bigint，超出范围时由数据库报错。复测时 desk 启动日志成功输出聚合结果。
- 成交消费根因已复现：关闭 DESK_PUBLIC_MARKET_DATA 时，柜台没有订阅逐笔成交，maker 更新、仓位及成交记录也因此缺失。隔离库开启该开关后，成交表从 0 变为 1，双方历史都返回同一笔成交，仓位行从 1 变为 2。买方订单的 filled 仍为 0，原因路径之一是 maker 订单投影要求双方运行时元数据同时可解析，而 taker 的终态可以先清理元数据。旧批处理还把报价币保证金与现货资产换手放在同一路径，成交消费修复需明确现货与永续的资金口径，再核对双边仓位及订单状态。
- 实验日志目录：`/private/tmp/exchange-m1.lBlqkA`。构建仍使用关闭 Archive 的临时兼容副本。现货双边资金验收继续保持待通过。


### Maker 累计成交修复

- 柜台常驻订阅逐笔成交。公共行情开关继续控制深度订阅和公共 WS 扇出。Maker 所属柜台只依赖该订单的运行时元数据，按手数累加并向 PG 和私有 WS 发布累计成交量。原双边钱包逻辑按原配置运行。
- 回归测试先重现缺少对手方用户时投影队列为空，再验证序号 10、11、10、12 产生累计 2、3、5，满量时标为 COMPLETED。当前去重保存在活动订单内，作用域是当前撮合发布序列；跨重启恢复仍需应用持久游标和明确的流代际。
- 原生 IPC 对照中，关闭公共行情，两笔成交均为 `taker_uid=0`。买单先显示 2、再显示 3，PG 成交为 2 行，双方各查到两笔成交，随后撤余 2，PG 中买方冻结归零。复测记录在 `/private/tmp/exchange-m1.lBlqkA/maker-final-result.log`。五项柜台单测通过。
- 原始 M1 现货用例仍检验零报价币卖方的现货成交。旧入口继续使用报价币保证金，现货双边资金门槛保持待通过。本机测试构建沿用上文的隔离兼容条件，在线传输为原生 IPC。


### 测试充值后继续交易

- 卖方先以零 USDT 下单，返回 `Insufficient margin`。通过 `POST /api/deposit/credit` 充值 100 测试 USDT，重复提交同一交易键返回 `credited=false`。钱包可用额为 100，PG 只有一条充值记录。在线重试仍被风控拒绝。充值接口更新钱包并清除余额缓存，现有风险账户的可用保证金没有同步更新。
- 本机复测在充值后、挂单前重启柜台，撮合和 PG writer 持续运行。买方挂 5，卖方成交 2，PG 的买单累计成交更新为 2，撤余 3 后买方冻结归零，PG 有一条成交。完整现货换币未发生。卖方钱包查询显示冻结 0，PG 却保留 20 USDT 冻结。
- 另一轮在买单已挂出后重启柜台。卖单同样成交 2，买单累计量更新为 2，但撤余后买方仍冻结 30 USDT。旧启动路径将恢复订单的剩余保证金初始化为 0。
- 实验日志为 `/private/tmp/exchange-m1.lBlqkA/funded-roundtrip-result.log` 和 `/private/tmp/exchange-m1.lBlqkA/live-deposit-result.log`。测试数据保留。


### 在线充值与冻结投影修复

- 充值接口仅在 PG 确认新充值后给已加载的 USDT 风控账户增加权益和可用保证金，保留原有订单预留。钱包缓存更新保留已冻结金额。
- 成交回流将释放后的钱包冻结值发给 PG writer，覆盖 maker、taker 和终态余量释放。风险仓位及其使用保证金仍由原来的风险投影保存。
- 使用原生 IPC 和新 PG 库复跑。卖方在 0 USDT 时被拒，充值 100 后在线重试成交 2，同一充值键重试只落一行。买单累计成交 2，撤余 3 后买卖双方钱包 API 和 PG 的 USDT 冻结均为 0。PG 有一条成交。复测日志为 `/private/tmp/exchange-m1.lBlqkA/deposit-verified-result.log`。
- 两项新增针对性测试及柜台全部六项单测通过。完整库测试中，两项强平断言与一项受沙箱网络限制的 metrics 测试也在修改前基线上失败。实测仍使用隔离兼容构建，当时只启动原生 Media Driver。
