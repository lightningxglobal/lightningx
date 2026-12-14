# P-026 订单、成交、matching_events 分区：设计稿（第 2 版）

状态：方向已定（用户 2026-12-15）：**按 `user_id` 分区；目的是分散写入、缩小单表和索引，不是按保留期整段丢旧数据**。其余细节待用户确认（第 7 节）。未动代码。

依据：58 个迁移在干净 PG16 上跑完后的实际表结构、`libs/storage/src/pg/pg_store/write/flush.rs` 的写入路径，以及一次性 PG 里的验证（第 3 节）。

## 1. 现状（事实）

| 表 | 主键 / 唯一约束 | 写入方式 | 谁带 `user_id` |
|---|---|---|---|
| `orders` | PK `(id)`；唯一 `(user_id, client_order_id) WHERE client_order_id IS NOT NULL` | 插入帧 `INSERT … ON CONFLICT (id) DO UPDATE`（`advance_order_state`，只前进、终态不动）；状态/成交帧 `UPDATE … WHERE o.id = v.id`，找不到行就停在 `order_parked_updates` | 插入帧有；**状态/成交帧（`OrderFillV2Payload`：id、filled、status、reason、6 字节空位）没有** |
| `trades` | PK `(instrument_id, trade_id)` | `ON CONFLICT (instrument_id, trade_id) DO NOTHING` | 无（只有买卖双方订单号） |
| `fills` | PK `(instrument_id, trade_id, liquidity)` | `ON CONFLICT … DO NOTHING` | 有 |
| `matching_events` | 唯一 `(instrument_id, response_stream_id, sequence)`，无主键 | `ON CONFLICT DO NOTHING` | 只有 `participant_id` 和订单号 |

- 没有任何外键指向这四张表，只读视图 `*_readable` 列不变就不用改。
- 读取侧：`FROM/JOIN orders` 54 处，`WHERE id = …` 约 34 处。

## 2. 分区方案

| 表 | 分区键 | 方式 | 主键 / 唯一 | ON CONFLICT |
|---|---|---|---|---|
| `orders` | `user_id` | HASH，N 个分区 | PK `(user_id, id)`；`(user_id, client_order_id)` 唯一照旧；每个分区另建非唯一 `(id)` 索引 | `(user_id, id)` |
| `fills` | `user_id` | HASH，N 个分区 | PK `(user_id, instrument_id, trade_id, liquidity)` | 同样加 `user_id` |
| `trades` | `instrument_id` | HASH，M=8 个分区（用户已定按 instrument_id；M=8 为默认） | 不变 `(instrument_id, trade_id)` | 不变 |
| `matching_events` | `instrument_id` | HASH，M 个分区 | 不变 `(instrument_id, response_stream_id, sequence)` | 不变 |

- 哈希分区不用预建、不会"漏建"：分区数固定，新用户/新合约自动落入。
- `trades`、`matching_events` 的现有唯一键本来就含 `instrument_id`，主键和 `ON CONFLICT` 一行都不用改，写法和语义都不变。
- `fills` 主键多了 `user_id`：同一笔成交同一方 `user_id` 恒定，重放仍幂等。
- 原先"按时间分区"带来的两个难点（matching_events 的入库时间不确定、orders 状态帧没有时间）不再存在。

## 3. 验证（一次性 PG16，4 个哈希分区、10 万行）

- 哈希分区 + 主键 `(user_id, id)` 建表成功；`INSERT … ON CONFLICT (user_id, id) DO UPDATE` 正常。
- `(user_id, client_order_id)` 唯一索引**在分区表上可建**（它含分区键），重复的 `client_order_id` 被库拒绝，行为与现在相同。
- 只给订单号的 `UPDATE … WHERE id = 77`：计划是对**每个分区各走一次 `id` 索引**（需要每个分区上有 `(id)` 索引），没有全表扫描。
- PG 的哈希分区用自己的哈希函数，和 OMS 的 `user_id % 分片数` 不一致（实测只有 26% 的行恰好相同），所以**分区与 OMS 分片不对齐**。要对齐只能再加一个生成列做列表分区，我认为收益不抵复杂度，不做。
- 分区键用表达式（`user_id % N`）同时带主键：PG 报 `unsupported PRIMARY KEY constraint with partition key definition`，不能用。

## 4. 对代码的影响

写入（`flush.rs`）：
1. `orders` 插入：`ON CONFLICT (id)` → `(user_id, id)`；插入帧有 `user_id`，不用改帧。
2. 状态/成交更新（`flush_order_fills`）：**帧里加 `user_id`（用户 2026-12-15 选 B）**，SQL 改为 `WHERE o.user_id = v.user_id AND o.id = v.id`，只落一个分区、走主键。`order_parked_updates` 加 `user_id` 列并按 `(user_id, id)` 找（它是按订单号暂存状态、等插入帧到的表；同样会被分区键影响，需要同步改）。
   - 帧：新增 `PersistKind::OrderFillV3 = 20`，载荷 32 字节：`id i64, user_id i64, filled_atoms i64, status u8, reason u8, 6 字节空位`；无损类（`is_lossless`）。**不改 `OrderFillV2` 的含义和长度**（现有 24 字节，空位只有 6 字节放不下 `user_id`）。
   - 生产者 OMS 改发 V3；消费者 pg-writer、redis-writer（`redis_store.rs`）、`lanes.rs`（按订单号分道，保持按 `id` 不变）、`write/batch/push.rs`、OMS 自己读回 `as_order_fill_v2()` 的 6 处（`runtime/mod.rs`）都要认 V3。
   - **仍然认 V2**：pg-writer 收到 V2 时没有 `user_id`，退化为"对 16 个分区各探一次 `(id)` 索引"的老办法，所以升级过程中新旧混发也不丢数据。
   - 升级顺序：先升 pg-writer、redis-writer（能读 V2 和 V3），最后升 OMS（才开始发 V3）。回退顺序相反：先回退 OMS，再回退写入进程。**老的写入进程不认识 kind 20，若 OMS 先升，状态更新会丢**，README 要写清，部署流程负责保证顺序，代码不做双写。
3. `fills`：冲突目标加 `user_id`，帧里已有。
4. `trades`、`matching_events`：不用改。
5. `clear_taken_client_ids`：不变。
6. 其它写入点（`services/matching-engine/src/main.rs`、`services/oms/src/entry/**` 的 `INSERT INTO orders/trades/fills`）：同样的冲突目标；没有 `ON CONFLICT` 的直插不用改。

读取（约 54 处 `orders` 查询）：带 `user_id` 的只扫一个分区（`idx_orders_user_created`、`idx_fills_user_created` 的场景）；只带订单号的（约 34 处 `WHERE id`）会对 N 个分区各探一次索引，N 取 16 时多 15 次索引查找，每次是内存里的 B 树，量级几十微秒到毫秒；性能要在 88 上实测（见第 6 节）。

外部协议不变；OMS→写入进程的持久化帧新增一个 kind（`OrderFillV3`），升级回退顺序见上，其余进程不受影响。

## 5. 迁移步骤（开发期无线上用户、库可清空；有数据的库另走搬迁）

1. 迁移 059：建分区表 `orders_p / fills_p / trades_p / matching_events_p`（含每个分区的 `(id)` 索引和现有局部索引）。
2. 停写入进程；`INSERT INTO …_p SELECT …`；核对行数、主键重复数、`client_order_id` 唯一冲突数。
3. 同一事务内改名：旧表 → `_old`，新表 → 原名，重建 `*_readable` 视图。
4. 升级顺序：库结构 → pg-writer、redis-writer（新冲突目标要求新表；同时认 `OrderFillV2/V3`）→ OMS（开始发 V3）→ 其余。回退：先回退 OMS，再回退写入进程，最后改回旧表名（`_old` 保留到验证完）。

## 6. 测试

- 功能（Mac，自起 PG 容器、新库）：分区后 trades/fills/matching_events/orders 重复插入仍幂等；状态更新能找到任意分区的订单；`client_order_id` 冲突；`order_parked_updates` 路径；迁移前后行数与校验和一致；`*_readable` 视图返回相同结果。
- 性能（88）：同一写入压测在分区前后各跑（交错，同脚本绑核），对比 pg-writer 吞吐、`orders` 按 `id` 更新延迟、按 `user_id` 查询延迟；每项差异给原因。

## 7. 还需要你定的事

1. 分区个数 N（orders、fills）：**已定 16**（用户 2026-12-15）。
2. 状态/成交帧加 `user_id`：**已定 B**（用户 2026-12-15），做法见 §4 第 2 条。
3. `trades`、`matching_events` 按 `instrument_id` 哈希分区：**已定 A**（用户 2026-12-15）；个数 M=8 是我的默认（你没反对即用，合约少，多了没意义）。
4. 以后要不要按保留期丢旧数据？这版不支持；若要，需要另做（按时间分区或归档到别处），属于后续事项。

## 8. 不在范围内

- 不改外部协议；持久化帧只新增 `OrderFillV3`，不改已有帧的含义。
- 不做分区的保留/归档/删除（运维范畴）。
- 不动 `order_parked_updates`、`positions`、`accounts` 等其它表。
