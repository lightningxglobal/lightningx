# USDT 保险基金控制与跨 OMS 验收

原始反例见 [2026-12-17-oms-liquidation-reconciliation.md](2026-12-17-oms-liquidation-reconciliation.md)。旧版本从 0.5 垫付 1 后余额为 −0.5。

## 配置

先升级 pg-writer 并应用 `087_insurance_budget.sql`，再统一配置所有 OMS 和 Liquidator。激活前须排空旧版在途强平，不能混跑不识别结算帧的旧写入端。各进程的 `INSURANCE_FUND_CONFIG` 指向相同内容的 JSON。下面仅为测试值。

```json
{
  "reserve_floor_atoms": 0,
  "max_drawdown_bps": 2000,
  "drawdown_window_secs": 3600,
  "recovery_buffer_bps": 500
}
```

- 一个 USDT 为 100000000 atoms。窗口峰值取窗口起点结转余额与窗口内每次余额的最大值。回撤包含充值和划出造成的净变动。
- 保护线取绝对底线与峰值乘以剩余比例向上取整的较大者。可垫付额为当前余额扣除保护线和全部 held 承诺，最低为零。
- 余额实际触线时记住峰值。恢复要求达到触发时保护线再加该峰值的缓冲比例。仅单笔超额时仍允许额度内的小单。零垫付 IOC 可以继续。
- 首次启用写入 `insurance_policy`，OMS 后续启动校验一致性。没有启用过且没有配置时保持旧行为。当前不支持热改策略。需要外部强平通道、各 OMS 的 owner epoch、Liquidator 的 decision epoch、完整账户投影及合约 ADL 权限。无需打开手工提交测试开关。

## 处置和恢复

1. OMS 撤单并等回报，再按当前持仓、实际担保金和 IOC 限价预估整仓最大缺口，含拆分成交取整。强平 taker 手续费为零。分批强平也按整仓保守预留。
2. 异步任务锁定共享基金行申请额度。普通委托不访问此表。等候期间不持有账户锁。强平循环下一轮重新核验风险与金额，失效的未发单预留按零释放。
3. 核准后才发 IOC。实际价差和逐仓或全仓缺口合并为一笔带订单号的基金变动，终态交 pg-writer 在同一事务释放额度并更新基金。相同结果重放无副作用，冲突报错。账户和基金可能经过不同写入分片，须分别对账。
4. 不足时整笔转为待处置余量，使用分配的 ID 关联案件，不创建虚假撮合成交。仅破产且合约允许、对手方可用、方案无额外垫付、两侧 OMS 均通过准备校验才自动提交。Liquidator 的数据库线程每 100 ms 检查一次，复用双腿事务和 OMS 回执。逐仓破产价按剩余担保金计算。
5. 断电后未获终态的 held 继续占额。先核对 OMS、撮合执行记录、持久化进度，再恢复原终态。不能仅凭时间删除预留。未获 ADL 配对时风险仍在，须监控未平仓位和案件。diverted 是分流历史，不能直接当作未结案件数。

```sql
SELECT * FROM insurance_policy;
SELECT * FROM insurance_fund;
SELECT * FROM insurance_iocs WHERE state='held' ORDER BY created_at;
SELECT symbol,bankrupt_user_id,counterparty_user_id,ioc_order_id,status
FROM adl_cases_readable WHERE status <> 'completed' ORDER BY created_at;
```

## 2026-12-17 受控联测

Linux 88 使用独立临时 PostgreSQL 16、Redpanda、Aeron IPC。测试工具临时复用了 `scripts/run_gateway_oms_smoke.py` 的进程启动与清理。Account 注册用户 5 和 6，经两个私有网关分到 OMS 1 和 OMS 0，单 BTC_USDT 撮合，risk-feed 注入标记价 80、75、70。真实 Liquidator 和 pg-writer，手续费为零。以下结果均在逐仓和全仓分别验证。

| 场景 | 最大预留需求 | 基金变化 | 两侧终态交易现金 | 处置 |
|---|---:|---:|---|---|
| 多方 8，空方 1000，80 开 1 BTC，73 买盘 | 0 | 100 → 100.96 | 0.04、1007 | IOC 成交 |
| 多方 16，空方 1000，80 开 2 BTC，先按 70 减 1 BTC，再挂 73 买盘 | 1.96 | 100 → 99 | 0、1017 | IOC 实际净垫付 1 |
| 同样先减仓，基金余额 0.5，无买盘 | 1.96 | 0.5 → 0.5 | 0、1016 | 自动 ADL，74 结算 1 BTC |

两侧仓位清零，OMS 与数据库现金一致，WS 收到资金与仓位变更，ADL 仓位带原因 1。IOC 场景重启两侧 OMS，ADL 场景在结算完成后只重启用户 5 所属 OMS，再查两侧。没有使用手工 ADL 提交程序。

并发用例 `libs/storage/tests/insurance.rs` 可在独立空数据库中设置 `FUND_TEST_DATABASE_URL` 后执行 `cargo test -p lightning-storage --test insurance -- --ignored`，执行后销毁临时库。两个并发调用各争抢全部 20 额度，只有一个成功。断开连接后原占用保留，回滚不释放，重放只扣一次，冲突拒绝。余额从 80 回升到 84 仍暂停，到 85 恢复。该用例覆盖存储层并发，不代表两个 OMS 同时爆仓的吞吐测试。

未做整机断电、跨机恢复、生产容量或尾时延验收。预留按强平请求单独访问 PostgreSQL，会增加强平发单延迟，当前没有微秒级强平承诺。

补充三轮。全仓和逐仓各加用户 7 在 73 挂 1 BTC 买单，基金 0.5。两轮均按 74 自动 ADL。重启一侧后原买单仍为挂单，fills 仍为开仓和主动减仓产生的四条记录。另用全仓让用户 6 自己挂 73 买单，导致唯一对手方无法准备，案件 aborted，用户 5 保持 liquidation_pending，两侧各保留 1 BTC，基金仍为 0.5。重启后第一次读到 mark_available=false，未把这时的权益当作实时值。本轮未验证冲突消失后的重新配对。
