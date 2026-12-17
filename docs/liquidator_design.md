# Liquidator 设计：强平、保险基金与自动减仓

本文对应 Rust 实现 `13fe689a`，覆盖逐仓、全仓和多 OMS 共享的 USDT 保险基金。组合保证金不在本次实现范围内。

**决定能否动用基金的时点是强平 IOC 进入撮合之前。** 多个 OMS 共享同一笔资金，必须先扣除其他在途强平已占用的额度。额度不足时保留待处置仓位，后续按最新风险状态重评。行情恢复后可能解除接管，也可能需要重试 IOC。自动减仓（ADL）只在双边结算成功后减去对应数量，剩余仓位继续接受风险检查。

## 1. 服务职责与数据流

Liquidator 启动时从 PostgreSQL 加载账户和仓位基线，再消费 OMS 经 Aeron 发布的持久化事件，更新本地风险视图。OMS 和 Liquidator 分别订阅 risk-feed 的 gRPC 标记价，合约权限来自 Catalog。Liquidator 按风险索引筛选候选账户，向对应 OMS 批量发送强平指令。每个 OMS 以自己持有的最新账户状态做最终检查。

```mermaid
flowchart TD
    L[Liquidator 发现风险] -->|Aeron 批量指令| O[所属 OMS 限制下单并撤销挂单]
    O --> C{撤单和在途回报处理后仍需强平？}
    C -->|否| E[按当前风险解除接管]
    C -->|是| R[OMS 异步申请共享基金额度]
    R -->|预留成功| V{再次核验仓位和额度}
    V -->|失效且未发单| X[释放预留并重新评估]
    V -->|有效| M[撮合执行强平 IOC]
    M -->|终态| W[pg-writer 结算实际损益并释放预留]
    M -->|未成交余量| P[OMS 记录待处置余量]
    R -->|额度不足，未发 IOC| P
    R -->|数据库错误或结果不确定| U[不发单，核查在途预留]
    P --> A{破产、允许 ADL 且有合适对手方？}
    A -->|否| T[保留风险，后续重评]
    A -->|是| B[Liquidator 生成方案，双方 OMS 复核并准备]
    B -->|任一侧未通过| T
    B -->|双方准备有效| D[同一数据库事务结算双腿并写回执]
    D --> N[各 OMS 应用回执并经私有网关通知用户]
```

IOC 的已成交部分与未成交余量分开处理。部分成交既要结算已发生的基金损益，也要重评剩余仓位。ADL 不进撮合，不产生普通撮合成交。

## 2. 四个策略参数

各 OMS 和 Liquidator 的 `INSURANCE_FUND_CONFIG` 指向内容一致的 JSON 文件。以下为联测值，生产阈值需单独确定。

```json
{
  "reserve_floor_atoms": 0,
  "max_drawdown_bps": 2000,
  "drawdown_window_secs": 3600,
  "recovery_buffer_bps": 500
}
```

| 参数 | 取值 | 含义 |
|---|---|---|
| `reserve_floor_atoms` | 非负整数 | 不可动用的绝对余额。1 USDT 等于 100,000,000 atoms |
| `max_drawdown_bps` | 1 至 10,000 | 从窗口峰值允许下降的比例。2,000 表示 20% |
| `drawdown_window_secs` | 正整数 | 回看窗口，单位秒。3,600 表示一小时 |
| `recovery_buffer_bps` | 非负且小于最大回撤基点数 | 触线后恢复垫付所需的额外余额，按触发峰值计算 |

### 可垫付金额

设当前已结算余额为 B，窗口峰值为 P，所有 OMS 尚未结算的预留总额为 H。H 由数据库实时计算，不写入配置。金额按整数 atoms 计算，保护金额向上取整。

```text
保护线 F(P) = max(reserve_floor_atoms, ceil(P × (10000 - max_drawdown_bps) / 10000))
可垫付额    = max(0, B - F(P) - H)
恢复线      = F(触发峰值) + ceil(触发峰值 × recovery_buffer_bps / 10000)
```

- 峰值取当前余额、窗口内余额记录和窗口开始前最后一笔结转余额的最大值。长时间无流水也保留窗口起点余额。充值、划出会影响净回撤。
- 单笔申请超过可垫付额时，只分流这一笔，其他能被覆盖的申请仍可继续。
- 实际余额更新触及保护线时，记录触发峰值 `paused_peak`。恢复前可垫付额为零，仍允许最坏垫付为零的 IOC。窗口滚动不会自行降低本次恢复线。
- 例中峰值为 100 USDT，保护线为 80。若余额为 90，其他 OMS 已预留 7，还能垫付 3。若余额触及 80，则回升到 84 仍暂停，到 85 恢复。

## 3. OMS 如何预留和结算

1. **先撤单。** OMS 限制账户新委托，撤销挂单，等待在途订单和回报处理完毕。期间可能发生真实成交，必须按最新仓位、资金、标记价及合约状态重新判断。
2. **算最坏缺口。** 取 IOC 限价，保守地按当前整仓计算，即使实际分批发送也不折减预留。逐仓只动用该仓位剩余担保金，全仓末仓清算要保护其他逐仓担保金。预留包含拆分成交时卖出金额和买回成本的取整余量。强平 taker 手续费为零，不能提前把可能获得的有利成交价差计入可用余额。
3. **跨 OMS 串行申请。** 异步任务在事务中锁定 `insurance_fund.id=1`，读取策略、峰值及所有 `held` 金额。最坏缺口不超过剩余额度才写入预留。相同用户只能有一笔未结预留。等待 SQL 期间不占用账户锁，普通下单不访问这条预留路径。
4. **重新检查后发单。** OMS 在强平循环中取回结果，再检查是否仍需强平和金额是否变化。确定没发出的失效预留按零结算。额度不足时记录待处置余量，用分配的 ID 关联案件，不虚构撮合订单。数据库报错或已有未决预留时不能当作额度获批。
5. **按终态记账。** OMS 归集同一强平订单的成交价差、逐仓补足和全仓末仓缺口，不再把这些金额重复计入普通基金增量。终态发布携带订单号的 `InsuranceFundDelta`。pg-writer 在同一事务中更新基金余额并释放预留。账户和基金可能由不同写入分片持久化，对账时需分别核对。

| `insurance_iocs.state` | 含义 | 占用额度 |
|---|---|---|
| `held` | 已获批，尚未确认最终损益 | 按 `reserved_atoms` 占用 |
| `settled` | 已结算，`actual_atoms` 为基金净变化，正数收入、负数支出 | 否 |
| `diverted` | 申请被拒，记录本次所需金额 | 否，不能据此判定 ADL 已完成 |

相同订单、相同金额的终态重放不会再次扣款。冲突金额或损失超过预留会报错，需要核账。数据库保护触发器也会拒绝侵占保护线或其他在途承诺的扣减。

## 4. ADL 选人与双边结算

- **准入。** 只有存在待处置余量、当前仍为 `Bankruptcy` 且合约允许 ADL 才能配对。仅处于 `LiquidationPending` 的账户仍可按强平流程重试。再次申请额度被拒时沿用已有余量 ID，避免替换正在处理的案件。
- **选人和定价。** Liquidator 按合约和方向查找反向盈利仓位，按盈利与保证金计算的优先级选择合格对手方，数量不超过双方可处置数量。逐仓按剩余担保金和实际持仓成本反推破产价，全仓考虑其他仓位权益并扣除受保护的逐仓担保金。自动结算只接受无需额外基金垫付的方案。
- **双方准备。** Liquidator 写入 `adl_cases`。两侧 OMS 分别复核归属、任期、账户版本、仓位、价格、挂单冲突和结算方案。单侧通过不能扣款。准备阶段限制冲突操作。
- **原子提交。** Liquidator 数据库线程约每 100 ms 检查当前决策任期内双方均已准备的案件。事务再次核验准备条件，锁定双方仓位和账户，应用双腿并保存 `ledger_receipt`。一侧失败则回滚。100 ms 是检查间隔，不是完成时延保证。
- **通知与恢复。** 各 OMS 根据同一份持久化回执更新本地资金与仓位，经私有网关通知订阅连接，ADL 仓位更新携带原因值 1。已提交案件不能因某一侧尚未应用回执而重新配对。不可配对或准备中止时保留风险，不能将 `aborted` 当作已平仓。

## 5. 启用与异常处理

先排空旧版强平和持久化在途数据，升级能识别带订单号结算帧的 pg-writer，应用 [migrations/087_insurance_budget.sql](../migrations/087_insurance_budget.sql)，再统一启用 OMS 和 Liquidator。不要让旧版写入端处理新版结算帧。

- 核对 `DATABASE_URL` 与 Liquidator 基线读取使用的 `LIQUIDATOR_DB_URL` 指向同一套账务数据。核对 `OMS_SHARD_COUNT`、`LIQUIDATOR_COMMAND_CHANNEL`、`LIQUIDATOR_OWNER_EPOCH`、`LIQUIDATOR_EPOCH` 和合约 ADL 权限。
- 首次启用将策略写入 `insurance_policy`。已登记策略后，OMS 启动要求配置匹配。未登记且未配置时维持旧逻辑，不提供本设计的额度保护。当前不支持热改策略，不能靠删除配置文件回退。启用完整流程无需 `LIQUIDATOR_ADL_INCOMPLETE_OK` 测试开关。
- **重启后仍有 held。** 先按订单号核对 OMS、撮合执行记录及 pg-writer 消费进度，再恢复原终态。无法确认时继续占额，不按超时删除。
- **用户仍有仓位。** 联查最新仓位、风险状态、案件及两侧回执。重启后若 `mark_available=false`，等待有效标记价再判断实时权益。

```sql
SELECT * FROM insurance_fund WHERE id = 1;
SELECT * FROM insurance_policy WHERE id = 1;
SELECT order_id, user_id, instrument_id, reserved_atoms, created_at
FROM insurance_iocs WHERE state = 'held' ORDER BY created_at;
SELECT symbol, bankrupt_user_id, counterparty_user_id, ioc_order_id, status
FROM adl_cases_readable WHERE status <> 'completed' ORDER BY created_at;
```

## 6. 验收与边界

双网关、双 OMS、单撮合联测中，用户 5 和 6 分属两个 OMS。以下金额单位为 USDT，全仓和逐仓分别执行。

| 场景 | 预留需求 | 基金变化 | 结果 |
|---|---:|---:|---|
| 80 开仓 1 BTC，73 成交 | 0 | 100 → 100.96 | IOC 成交，差价归基金 |
| 80 开仓 2 BTC，70 减仓 1 BTC，再以 73 强平 | 1.96 | 100 → 99 | 价差抵扣后实际垫付 1 |
| 同样减仓后余额仅 0.5 | 1.96 | 0.5 → 0.5 | 按 74 自动 ADL，双方交易现金为 0 和 1016 |
| 余额仅 0.5，第三方另挂 73 买单 | 1.96 | 0.5 → 0.5 | 仍走 ADL，第三方买单保留，无新增撮合成交 |

另一次全仓测试中，唯一对手方有挂单，案件中止，双方各保留 1 BTC。独立 PostgreSQL 测试验证争用最后一份额度、重连、回滚、重放及恢复线。已验证结算完成后重启单侧 OMS，未验证双腿提交瞬间断电、冲突消失后自动重配或生产尾时延。共享基金行锁和异步预留会增加强平发单等待时间。

原始记录见 [docs/reviews/2026-12-17-oms-liquidation-reconciliation.md](reviews/2026-12-17-oms-liquidation-reconciliation.md) 和 [docs/reviews/2026-12-17-insurance-budget.md](reviews/2026-12-17-insurance-budget.md)。
