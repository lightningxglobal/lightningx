# P-026 订单、成交、matching_events：分层表 + 分区（设计稿第 3 版）

状态：设计已全部由用户确认（2026-12-15），含第 8 节的 5 个默认值。未动代码，等用户说开工。

依据：58 个迁移在干净 PG16 上跑完后的实际表结构、`libs/storage/src/pg/pg_store/write/flush.rs` 与 `lanes.rs` 的写入路径、一次性 PG 里的验证（第 3 节）。

## 0. 用户已定的决定

1. 目的：分散写入、缩小单表和索引。
2. 订单分三层表：**活跃表**（还没结束的订单）、**近期表**（已结束不到 7 天）、**归档表**（结束超过 7 天）。订单一结束就从活跃表挪到近期表，满 7 天由定时任务挪到归档表。
3. 成交（`trades`）、成交明细（`fills`）、撮合事件（`matching_events`）分两层：**近期表**、**归档表**，没有活跃表，按产生时间 7 天分界。
4. 近期/活跃表按 `user_id` 哈希分区，分区数 N=16（orders、fills）；trades、matching_events 按 `instrument_id` 哈希分区（个数 M=8，默认）。
5. 订单状态/成交帧加 `user_id`，新增帧 `OrderFillV3`，旧 `OrderFillV2` 仍认。
6. 挪表在 pg-writer 里，与状态更新同一事务、同一个 writer 分道；防回放"复活"：往活跃表插入前先查近期表。
7. 数据库写入用多连接、多 writer（pg-writer 已有，见第 6 节）。
8. "订单行永不删除"的约定改为"订单永不丢失，会挪表"（记忆已更新）；历史委托查询必须读全部三层。

## 1. 现状（事实）

| 表 | 主键 / 唯一约束 | 写入方式 | 谁带 `user_id` |
|---|---|---|---|
| `orders` | PK `(id)`；唯一 `(user_id, client_order_id) WHERE client_order_id IS NOT NULL` | 插入帧 `INSERT … ON CONFLICT (id) DO UPDATE`（`advance_order_state`，只前进、终态不动）；状态/成交帧 `UPDATE … WHERE o.id = v.id`，找不到行就停在 `order_parked_updates` | 插入帧有；状态帧 `OrderFillV2Payload`（24 字节：id、filled、status、reason、6 字节空位）没有 |
| `trades` | PK `(instrument_id, trade_id)` | `ON CONFLICT (instrument_id, trade_id) DO NOTHING` | 无 |
| `fills` | PK `(instrument_id, trade_id, liquidity)` | `ON CONFLICT … DO NOTHING` | 有 |
| `matching_events` | 唯一 `(instrument_id, response_stream_id, sequence)`，无主键 | `ON CONFLICT DO NOTHING` | 只有 `participant_id` 和订单号 |

- 没有外键指向这四张表；只读视图 `*_readable` 列不变就不用改（它们要改成跨层 `UNION ALL`，见第 5 节）。
- 读取侧：`FROM/JOIN orders` 54 处，`WHERE id = …` 约 34 处。
- 订单号不是一条按时间走的序列：各 OMS 实例按 `desk_id × 10⁹` 占号段，重启后从库里 MAX 往上取（`services/oms/src/runtime/mod.rs:4738`）。

## 2. 表与分区

| 层 | 表 | 放什么 | 分区 | 主键 / 唯一 |
|---|---|---|---|---|
| 活跃 | `orders_active` | status 非终态（挂单、部分成交、条件单未触发等） | HASH(`user_id`) 16 个 | PK `(user_id, id)`；`(user_id, client_order_id)` 局部唯一；每分区另建 `(id)` 索引（兼容 V2 状态帧） |
| 近期 | `orders_recent` | 终态、结束不到 7 天 | HASH(`user_id`) 16 个 | 同上，另加结束时间 `closed_at` |
| 归档 | `orders_archive` | 终态、结束超过 7 天，只追加 | RANGE(`closed_at`) 按月（默认） | PK `(closed_at, user_id, id)`；不再保证跨分区唯一，因为行只从近期表挪来 |
| 近期 | `trades_recent` | 产生不到 7 天 | HASH(`instrument_id`) 8 个 | 不变 `(instrument_id, trade_id)` |
| 归档 | `trades_archive` | 超过 7 天，只追加 | RANGE(`created_at`) 按月 | `(created_at, instrument_id, trade_id)` |
| 近期 | `fills_recent` | 同上 | HASH(`user_id`) 16 个 | `(user_id, instrument_id, trade_id, liquidity)` |
| 归档 | `fills_archive` | 同上 | RANGE(`created_at`) 按月 | `(created_at, user_id, instrument_id, trade_id, liquidity)` |
| 近期 | `matching_events_recent` | 同上 | HASH(`instrument_id`) 8 个 | 唯一 `(instrument_id, response_stream_id, sequence)` 不变 |
| 归档 | `matching_events_archive` | 同上 | RANGE(`created_at`) 按月 | `(created_at, instrument_id, response_stream_id, sequence)` |

- 归档表按时间分区，旧分区可以整段 `DETACH` 归档或删除，**保留期问题由此顺手解决**（保留多久、怎么处理写运维文档，开发不做自动删除）。
- 原表名（`orders`、`trades`、`fills`、`matching_events`）改成视图，由三层/两层 `UNION ALL` 组成；`*_readable` 视图基于这些视图。
- 活跃表按设想只放"还在动"的订单，量很小；仍然哈希分 16 个是为了分散写入和锁争用，与近期表保持同一套分区方式。

## 3. 验证（一次性 PG16，4 个哈希分区、10 万行）

- 哈希分区 + 主键 `(user_id, id)` 建表成功；`INSERT … ON CONFLICT (user_id, id) DO UPDATE` 正常。
- `(user_id, client_order_id)` 唯一索引在分区表上可建（含分区键），重复的 `client_order_id` 被库拒绝，行为与现在相同。
- 只给订单号的 `UPDATE … WHERE id = 77`：对每个分区各走一次 `id` 索引，没有全表扫描（V2 兼容路径）。
- PG 哈希分区用自己的哈希函数，与 OMS 的 `user_id % 分片数` 不一致（实测只有 26% 的行相同）：分区与 OMS 分片不对齐，不做对齐。
- 分区键是表达式（`user_id % N`）同时带主键：PG 报 `unsupported PRIMARY KEY constraint with partition key definition`，不能用。

## 4. 写入逻辑（pg-writer）

订单：
1. **插入帧**：终态订单直接写入 `orders_recent`；非终态写入 `orders_active`，写入前 `NOT EXISTS (近期表 (user_id, id))`，防止重放把已结束订单复活。`(user_id, client_order_id)` 冲突仍走 `clear_taken_client_ids`，需同时看活跃表和近期表（归档表不查，见 §5 假设）。
2. **状态/成交帧（V3，带 `user_id`）**：在活跃表按 `(user_id, id)` 更新；变成终态时，**同一事务里** `DELETE FROM orders_active … RETURNING`，写入 `orders_recent`（带 `closed_at = NOW()`）。在活跃表找不到：近期表里有 → 订单早已结束，忽略；都没有 → 存入 `order_parked_updates`（加 `user_id` 列、按 `(user_id, id)` 找），等插入帧。
3. **V2 状态帧**（没有 `user_id`，升级过程中混发）：对活跃表各分区按 `id` 探索；找到后同样挪表；找不到的处理同上。
4. **满 7 天**：定时任务每分钟（可配置）分批把 `orders_recent` 中 `closed_at < NOW() - 7 days` 的行 `INSERT INTO orders_archive … SELECT`，再按同一范围删除，同一事务，每批几千行，避免长事务。

成交类（`trades`、`fills`、`matching_events`）：写入 `*_recent`，冲突目标不变（`fills` 加 `user_id`）；同一个定时任务按 `created_at` 把超过 7 天的行挪到 `*_archive`。

**防回放假设**：pg-writer 从最近检查点之后重放，重放窗口是分钟到小时，远小于 7 天，所以防复活只查近期表，不查归档表；若这个假设变化，需要同时查归档表（每次插入多一次索引探测）。

帧（`libs/transport/src/wire/persist_event.rs`）：
- 新增 `PersistKind::OrderFillV3 = 20`，载荷 32 字节：`id i64, user_id i64, filled_atoms i64, status u8, reason u8, 6 字节空位`；无损类。`OrderFillV2` 的含义和长度不改（现有空位只有 6 字节，放不下 `user_id`）。
- 生产者 OMS 改发 V3；消费者要认 V3：pg-writer（`write/batch/push.rs`、`lanes.rs` 仍按订单号 `id` 分道）、redis-writer（`redis_store.rs`）、OMS 自己读回 `as_order_fill_v2()` 的 6 处（`runtime/mod.rs`）。
- 升级顺序：先升 pg-writer、redis-writer，最后升 OMS；回退先回退 OMS，再回退写入进程。**老的写入进程不认识 kind 20，若 OMS 先升，状态更新会丢**；部署流程保证顺序，代码不做双写，README 要写清。

## 5. 读取侧

- `orders`、`trades`、`fills`、`matching_events` 改成 `UNION ALL` 视图；带 `user_id` 的订单查询只会扫每层的一个分区；带订单号的订单查询对三层依次探索，最常见的"查活跃订单"只命中活跃表。
- 约 54 处 `orders` 查询、约 34 处 `WHERE id` 查询逐处核对：只查在途订单的（如 OMS 启动时加载活跃订单、`idx_orders_live` 相关）直接改成只读 `orders_active`；历史委托、按订单号查询读视图。
- 需要在测试里覆盖：同一订单在三层之间移动前后，历史查询结果不变、不重不漏。

## 6. 多连接、多 writer

- 现状：`PG_WRITER_PARALLEL`（默认 4）个分道（`PgWriteLanes`），每道一条连接、一个事务；同一订单、同一 `(symbol, trade_id)`、同一用户的帧落在同一道，保持顺序，所有道一起刷盘并各自记检查点。
- 新设计沿用并强化它：订单挪表（删活跃表、插近期表）发生在**同一道的同一个事务里**，不同 writer 不会抢同一个订单；分区后不同用户的订单落在不同分区，各道的写入天然分散。
- 连接池大小 = 分道数 + 1（归档定时任务专用连接）+ 少量管理连接；`PG_WRITER_PARALLEL` 默认值是否上调，要在 88 上按写入压测定（见第 7 节），先测 4、8、16。
- 归档定时任务单独一条连接，批量小、可限速，不占用分道的连接。

## 7. 测试

- 功能（Mac，自起 PG 容器、新库）：
  - 重复插入同一订单/成交/事件仍幂等；
  - 订单从活跃表挪到近期表后，重放同一个插入帧不复活；
  - 状态帧 V2 与 V3 混发都能找到订单；
  - 挪表中途失败回滚（两边不重不漏）；
  - 近期表到归档表的分批挪动；
  - 历史委托查询在三层之间的一致性；
  - 迁移前后行数与校验和一致。
- 性能（88）：分区/分层前后各跑一遍同一写入压测（交错、同脚本绑核）：对比 pg-writer 吞吐、订单终态那一刻的"一删一插"成本、按 `user_id` 和按订单号的查询延迟、`PG_WRITER_PARALLEL` 取 4/8/16 的吞吐；每项差异写原因。

## 8. 默认值（2026-12-15 用户已确认，全部按此执行）

1. 归档表按**月**分区；
2. 近期表到归档表的挪动由 pg-writer 里的定时任务做，每分钟一次、每批几千行；
3. 活跃表也哈希分 16 个（与近期表一致）；
4. `closed_at` 是 pg-writer 应用终态时的 `NOW()`（订单结束的近似时刻），不是引擎时间戳；
5. `trades/fills/matching_events` 的 7 天按行的 `created_at` 计（`matching_events` 的 `created_at` 是入库时间）。

## 9. 迁移步骤（开发期无线上用户、库可清空；有数据的库另走搬迁）

1. 迁移 059：建新分层表、视图；
2. 停写入进程；把旧表数据按订单是否终态、结束是否超过 7 天分别搬入活跃/近期/归档表（`closed_at` 取 `updated_at`）；核对行数、主键重复数；
3. 同一事务里把旧表改名 `_old`，新视图以原名上线；
4. 升级顺序：库结构 → pg-writer、redis-writer（同时认 V2/V3）→ OMS → 其余；回退顺序相反，最后改回旧表名（`_old` 保留到验证完）。

## 10. 不在范围内

- 不改外部协议；持久化帧只新增 `OrderFillV3`，不改已有帧含义。
- 不做归档数据的删除、导出（运维范畴）。
- 不动 `order_parked_updates`（仅加 `user_id` 列）、`positions`、`accounts` 等其它表。
