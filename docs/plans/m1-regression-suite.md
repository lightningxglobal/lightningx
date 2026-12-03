# 交易功能回归用例

每次修改 Gateway、Risk、Matcher、Ledger、Userdata 或持久化协议后，使用同一组交易输入复跑。以客户可见结果、撮合事实、风险状态和 PostgreSQL 实际记录作为独立证据。历史基线中的失败继续输出并返回非零，修复后同一断言应通过。

|探针|固定场景|核对内容|
|---|---|---|
| `scripts/m1_spot_baseline.py` |零费率，买方 1,000 USDT，卖方 10 BTC。买方以 100 买 5，成交 2 后撤余 3。|现货冻结 500 USDT、最终资产换手、冻结归零、同一成交的双侧历史。|
| `scripts/m1_margin_lifecycle.py` |零费率、10 倍杠杆。卖方零 USDT 被拒，在线充值 100 再下单。买方以 100 挂 5，成交 2，撤余 3。用 103 标记，再按 95 双侧平仓。|各阶段检查钱包和 PG、仓位、活动单、历史委托、历史成交、冻结与风险预留。改标记后未实现盈亏为多方 +6、空方 −6。平仓后已实现盈亏为 −10、+10。检查爆仓价方向，以及平仓后风险权益和净仓。|

脚本还核对充值和下单重试的幂等性、他人订单无法查询、可用余额等于总额减冻结、同一成交号和两侧明细一致、净仓为零、标记变化没有触发意外强平。平仓后的风险权益用于从账面反算已实现盈亏，成交 API 的盈亏字段另作独立检查。

## 本机复跑

- 每个探针用新建的独立 PostgreSQL 测试库和新的 Aeron IPC 目录。启动原生 `aeronmd`、`pg-writer`、`exchange-engine`、`desk-server`。只启用 BTC_USDT，maker 和 taker 费率均设为 0。保证金探针要求测试柜台设 `TEST_ENDPOINTS=1`，用测试接口控制标记价。
- 准备同一柜台分片的两个测试用户。当前盘用 desk 0 时，种子用户 ID 可以用 4 和 8。在柜台启动前写入两个用户资产，买方 1,000 USDT、0 BTC，卖方 0 USDT、10 BTC。冻结初值为 0，订单、成交、仓位与充值历史为空。币量 1 对应 100,000,000 atoms。
- 为每个探针设置 `M1_DESK_PORT`、`M1_BUYER_EMAIL`、`M1_SELLER_EMAIL` 和 `M1_TEST_PASSWORD`。保证金探针还需 `EXCHANGE_DEPOSIT_TOKEN`，与测试柜台一致，以及 JSON 数组 `M1_PSQL_COMMAND`，例如 `["psql","-d","exchange_m1"]`，或 `["docker","exec","-i","m1-pg","psql","-U","m1","-d","exchange_m1"]`。脚本在只读 SQL 事务中取证。
- 从仓库根目录运行 `python3 scripts/m1_margin_lifecycle.py`，保留 JSONL 输出。需要对照现货时在另一新库运行 `python3 scripts/m1_spot_baseline.py`。每条断言包含名称、期望值和实测值，最后一行汇总。服务无法启动或场景中途失败时同样返回非零。
- 迁移时保留数量、金额与状态语义。端口、鉴权和存储查询变化时更新探针的接入代码。恢复验收可以复用同一组输入和阶段快照，比较重启前后两个切面的订单、仓位和资金。

本次仍使用历史兼容构建，其编译条件见 `docs/plans/m1-local-baseline.md`。线上消息经过原生 IPC。

## 现有实现的运行结果

本机 M4 Pro 使用原生 IPC 和独立 PostgreSQL 完整走到平仓。脚本 exit 1，**128 项通过，15 项失败**。同一缺口可能在多个阶段被检出。

- 成交后两侧各有 2 BTC 等值合约仓位，入场价 100、每侧持仓保证金 20 USDT。钱包和 PG 的冻结一致，买方部分成交后冻结 30、撤余后归零。以 95 平仓后 PG 仓位归零，风险权益从 1,000/100 变为 990/110，符合已实现亏损/收益 −10/+10。
- 订单投影有残留。卖方已成交订单仍在活动列表，历史中缺少卖方完成单与买方撤销单。平仓后买方历史成交查询只返回 1 笔，PG 记录 2 笔。
- 风险账户投影晚于钱包。挂买单后 PG 还没有买方风险账户行，撤余后钱包已释放 30 USDT，PG 风险账户的 order_margin 仍是 30，平仓后该值归零。
- 当前 positions API 由现货余额/VWAP 生成，缺风险仓位的实时未实现盈亏和爆仓价。成交 API 缺已实现盈亏字段。脚本保留这些断言，供后续实现完整客户接口时验收。

本机结果日志为 `/private/tmp/exchange-m1.lBlqkA/margin-regression-result.log`。


### 订单终态与风险读数复测

使用原生 IPC 和新 PG 测试库重跑同一个脚本。143 项断言中，141 项通过。风险预留在挂单后落库、撤余后清零。买卖双方订单终态留在历史，已完成委托离开活动列表，两侧都能查询两笔逐笔成交。仓位接口提供合约多空方向、标记价、爆仓价和未实现盈亏。

仍失败的两项为 `closed.buyer.reported_realized_pnl` 与 `closed.seller.reported_realized_pnl`。平仓后风险权益的变化已对上 −10/+10 USDT。逐笔成交 API 还没有持久关联每个成交侧的已实现盈亏。同一 taker 委托可跨多笔成交，必须按成交侧关联，不能将整单或账户增量复制到每笔成交。

六项柜台单测通过。复测日志为 `/private/tmp/exchange-m1.lBlqkA/terminal-smoke-result.log`，构建沿用本报告的隔离兼容条件。


### 按成交侧保存已实现盈亏后的复测

- 默认用例 143 项全部通过，平仓成交明细返回买方 −10 USDT、卖方 +10 USDT，与双方风险权益一致。
- 同一脚本增加 `--multi-fill`。在新测试库运行该选项，一张 taker 平仓单分别在 95 和 96 成交一单位，145 项全部通过。两笔成交各自返回 −5/+5 和 −4/+4 USDT，终态释放了价格改善产生的 0.1 USDT 剩余风险预留。
- Matcher 在同一私有回报流发送每笔 taker 成交细节和最终订单回报。柜台按实际成交价与数量记入风险状态，并将买卖两侧的已实现盈亏写入 PG 的 `trade_side_pnl`。PG 使用成交的买卖订单对与己方订单号去重。无已实现盈亏记录的历史成交返回 null。此次变更需同步部署 Matcher、Desk 和 PG writer。
- 原生 IPC 复测日志为 `/private/tmp/exchange-m1.lBlqkA/realized-final-single-result.log` 与 `/private/tmp/exchange-m1.lBlqkA/realized-final-multi-result.log`。六项柜台单测及有符号盈亏编码测试通过。本机仍使用历史兼容构建。

### 两条独立撤单回归

每条命令使用一个新的隔离数据库和一组初始测试账户。两个场景均在本机通过原生 IPC 验证。

|命令|验收结果|
|---|---|
| `python3 scripts/m1_margin_lifecycle.py --cancel-scenario resting` |126 项通过。买方以 100 挂买 5，冻结 50 USDT。全撤后钱包与 PG 风险预留均归零。历史委托为 CANCELED，累计成交为 0。两侧没有合约仓位或成交。|
| `python3 scripts/m1_margin_lifecycle.py --cancel-scenario partial` |133 项通过。买方以 100 挂买 5，成交 2 后冻结 30 USDT，撤余 3 后归零。历史委托为 CANCELED，保留累计成交 2。成交绑定原订单，两侧仓位仍各为 2，标记价 100，未实现盈亏 0，多方爆仓价 90.05，空方 109.95。|

两条用例都核对撤单前活跃委托、撤单后历史委托、API 与 PG 资金、风险权益、持仓保证金和成交数。再次撤单返回 404，PG 的钱包、委托、仓位与风险账户快照均保持一致。
