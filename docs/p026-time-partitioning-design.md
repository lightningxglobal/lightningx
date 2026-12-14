# P-026 订单、成交、matching_events 按时间分区：设计稿

状态：待用户确认，未动代码。依据：全部迁移（58 个）在干净 PG16 上跑完后的实际表结构，以及写入路径 `libs/storage/src/pg/pg_store/write/flush.rs`。

## 1. 现状（事实）

| 表 | 主键 / 唯一约束 | 写入方式 | 时间列 | 谁给时间 |
|---|---|---|---|---|
| `orders` | PK `(id)`；唯一 `(user_id, client_order_id) WHERE client_order_id IS NOT NULL` | `INSERT … ON CONFLICT (id) DO UPDATE`（`advance_order_state`，只前进、终态不动）；状态/成交变化 `UPDATE … WHERE id = …`，找不到就停在 `order_parked_updates` | `created_at`（OMS 收单时间，随插入帧到） | 帧里带 |
| `trades` | PK `(instrument_id, trade_id)` | `ON CONFLICT (instrument_id, trade_id) DO NOTHING`（重放幂等） | `created_at` | 帧里带 |
| `fills` | PK `(instrument_id, trade_id, liquidity)` | `ON CONFLICT … DO NOTHING` | `created_at` | 帧里带 |
| `matching_events` | 唯一 `(instrument_id, response_stream_id, sequence)`，无主键 | `ON CONFLICT DO NOTHING` | `created_at DEFAULT now()`（**入库时刻**）；事件时间在 `ts_ns` | 库默认值 |

- 没有任何外键指向这四张表（只有它们指向 `symbols`、`users`），分区不受外键约束影响。
- 四张表各有一个只读视图（`*_readable`），列不变就不用改。
- 读取侧：`FROM/JOIN orders` 54 处，`WHERE id = …` 约 34 处（查询服务、OMS、清算、ADL 等）。

## 2. PG 分区的硬约束（决定方案的原因）

1. 分区表的每个主键/唯一索引必须包含全部分区键列，且只在分区内唯一，跨分区不保证。
2. `ON CONFLICT (列…)` 的列必须与某个唯一索引一致，所以冲突目标也要带分区键。
3. 查询不带分区键就会扫所有分区（能用，慢一点，也失去"按时间丢旧分区"之外的剪枝收益）。

## 3. 三个难点

### 难点 A：orders 的状态更新只有订单号，没有时间
状态/成交帧只带 `order_id`。若 `orders` 按 `created_at` 分区，主键变 `(id, created_at)`，`ON CONFLICT (id, created_at)` 和 `UPDATE … WHERE id = …` 都拿不到 `created_at`：要么每个状态帧补带创建时间（改帧格式，要全进程一起升级），要么 UPDATE 扫全部分区、upsert 无法按 id 幂等。

→ **建议 orders 按 `id` 范围分区**（`PARTITION BY RANGE (id)`）：
- 主键仍是 `(id)`，`ON CONFLICT (id)`、`UPDATE … WHERE id` 都不用改，也能按 id 剪枝；
- **订单号不是一条按时间走的序列**（核对 `services/oms/src/runtime/mod.rs:4738`）：每个 OMS 实例用自己的计数器，起点是 `MAX(id) + 1 + desk_id × 10⁹`，也就是各实例各占一个 10 亿的号段，重启后又从库里当前 MAX 往上取。`libs/infra/src/snowflake.rs`（带时间戳的号）没有任何地方在用。所以 id 范围只在单个号段里近似时间，多实例时一个 id 范围里混着不同时间；
- 因此 orders 分区按**固定大小的 id 区间**（例如每段 1 亿个号），不假装它是时间分区；"到期"由运维查每段的 `max(created_at)` 判断，早于保留期的整段 `DETACH`；
- 代价：orders 的"按时间丢旧数据"粒度是 id 区间而不是日历月，一段里若混了新旧订单（多实例号段交错）要等最新那单过期才能丢。单实例或实例号段各自增长时影响很小。

### 难点 B：orders 的 `(user_id, client_order_id)` 唯一索引跨分区失效
分区后只能保证"同一分区内"唯一。现在 flush 里已有 `clear_taken_client_ids`（插入前查重，冲突就存成无 client_order_id），它本来就是应用层兜底，唯一索引是最后一道防线。

→ **建议**：把唯一性搬到一张不分区的小表 `order_client_ids(user_id, client_order_id) PRIMARY KEY, order_id`，只保留近期窗口（例如与 orders 保留期相同，或只留最近 N 天），`clear_taken_client_ids` 改查这张表；orders 上保留非唯一索引做按 client_order_id 查询。需要你确认：客户重复使用很久以前的 client_order_id 是否算冲突（现状算，因为唯一索引覆盖全部历史）；窗口化后超出窗口的重复不再被库挡住，只靠 OMS 内存去重（`coid 去重不读 PG` 已是现行设计）。

### 难点 C：matching_events 的时间是入库时间，重放会落进另一个分区
`created_at` 默认 `now()`，同一事件重放（引擎重启、pg-writer 重试）会得到不同的 `created_at`。若直接按它分区，唯一索引只在分区内生效，重放会产生重复行；现在的 `ON CONFLICT DO NOTHING` 也就失效。

→ **建议**：新增 `event_time timestamptz`，由 `ts_ns` 在插入时算出（`to_timestamp(ts_ns / 1e9)`），按它分区，唯一索引改为 `(instrument_id, response_stream_id, sequence, event_time)`。`ts_ns` 是引擎事件时间，同一事件重放值相同，所以幂等。
注意副作用：已知"引擎重启后序号从 0 开始，旧行被 `ON CONFLICT DO NOTHING` 静默丢掉"（见 matching_events_sequence_collision）。加入 `event_time` 后，重启后的新事件不会再被旧行吞掉（时间不同），这是行为变化，也是修复；需要你确认接受。

## 4. 各表方案

| 表 | 分区键 | 粒度 | 主键 / 唯一 | ON CONFLICT 改为 |
|---|---|---|---|---|
| `trades` | `created_at` | 按月 | `(instrument_id, trade_id, created_at)` | `(instrument_id, trade_id, created_at) DO NOTHING` |
| `fills` | `created_at` | 按月 | `(instrument_id, trade_id, liquidity, created_at)` | 同上加 `created_at` |
| `matching_events` | `event_time`（新列） | 按周 | `(instrument_id, response_stream_id, sequence, event_time)` 唯一 | `ON CONFLICT DO NOTHING`（无列名，不用改写法） |
| `orders` | `id` 范围 | 每段固定 1 亿个号（不按日历） | `(id)` 不变 | 不变 |

- `trades`、`fills` 的 `created_at` 来自帧（事件时间，确定性），重放得到相同值，所以带上它仍然幂等。
- 粒度是起点，不是定论：先按月（matching_events 因量大按周）；若单分区超过几百 GB 或单月订单量过大再细分为周。建表前我会先查现网各表每月行数再定。
- `price`、`quantity` 生成列、索引（`idx_*`）随分区表在每个分区上自动建；`idx_orders_live`、`idx_orders_untriggered` 这类带 WHERE 的局部索引照旧。

## 5. 新分区从哪来、旧分区怎么处理

- **预建**：由 pg-writer 启动和每天一次的定时任务，建出未来 N 个分区（N 按粒度，月分区预建 3 个月，matching_events 预建 6 周；orders 按"当前 MAX(id) 之上预留若干段"）。用 `CREATE TABLE … PARTITION OF … IF NOT EXISTS`，幂等。
- **`DEFAULT` 分区**：每张表带一个，万一预建漏了也不丢数据、不让写入报错；监控它的行数非 0 即告警（运维文档写事实，不做运维出错应对）。
- **保留与归档**：保留期用户定；到期分区 `DETACH PARTITION` 后由运维归档或删除，开发侧不做自动删除。
- **orders 的分区边界**：固定大小的 id 区间；预建到"当前 MAX(id) 之后若干段"，并覆盖 `desk_id × 10⁹` 的各个号段（每个实例的号段各自建段）。到期判断见 §3A。

## 6. 迁移步骤（每步可独立回退，数据可清空的环境直接重建）

当前开发期没有线上用户，库可清空，所以主路径是**直接按新结构建表**；对已有数据的库另给搬迁路径：

1. 迁移 059：建新分区表 `orders_p / trades_p / fills_p / matching_events_p` + 默认分区 + 首批分区；`matching_events_p` 带 `event_time`。
2. 停写入进程（pg-writer、OMS、引擎的直连写入点：`services/matching-engine/src/main.rs`、`services/oms/src/entry/**` 的 7 处 `INSERT INTO orders`）。
3. `INSERT INTO …_p SELECT …` 搬数据（`matching_events` 用 `ts_ns` 算 `event_time`），核对行数与主键重复数。
4. 同一事务里 `ALTER TABLE … RENAME`：旧表改名 `_old`，新表改回原名，视图重建。
5. 代码侧：`flush.rs` 里 trades/fills 的冲突目标加 `created_at`；matching_events 插入加 `event_time`；`clear_taken_client_ids` 改查 `order_client_ids`；`order_parked_updates` 不变。
6. 起写入进程，验证后删 `_old`。

升级顺序：库结构 → pg-writer → 其余（`trades/fills` 的冲突目标改了，旧 pg-writer 对新表会报"没有匹配的唯一约束"，所以 pg-writer 必须先升）。回退：改回旧表名（`_old` 保留到验证完）。

## 7. 测试

- 单元/集成（Mac，自起 PG 容器、新库）：重复插入同一 trade/fill/matching_event 仍幂等；跨分区边界的订单状态更新；`order_client_ids` 冲突；缺分区时落默认分区；迁移后行数与校验和相等。
- 性能（88 专有）：同一写入压测在分区前后各跑，对比 pg-writer 吞吐和 `trades` 按 `(instrument_id, created_at)` 查询延迟；列出每项差异的原因。

## 8. 需要你定的事

1. orders 按 **id 区间** 分区（建议；多实例时不是严格的时间分区），还是坚持 `created_at`（要改状态帧格式，全进程一起升级，不可回退）？另：订单号以后要不要改成带时间的（snowflake，现有代码未用）？那样 id 范围才真正等于时间，但会改订单号形态，是另一个决定。
2. `(user_id, client_order_id)` 唯一性窗口化（搬到 `order_client_ids`）是否接受？窗口取多长？
3. `matching_events` 加 `event_time`，并接受"重启后序号重叠不再吞事件"这一行为变化？
4. 粒度：trades/fills 按月，matching_events 按周，orders 按一个月订单量——可以先按这个落地、看现网行数再调？
5. 保留期（分区到期怎么处理，谁来做）写进运维文档即可，开发不做自动删除，对吗？

## 9. 不在范围内

- 不改任何外部协议、帧格式（orders 走 id 范围，就是为了不动帧）。
- 不做分区的自动删除/归档（运维范畴）。
- 不动 `order_parked_updates`、`positions`、`accounts` 等其它表。
