# P-026 实施计划（分支 feat/p026-tiered-tables）

设计依据：docs/p026-partitioning-design.md（定稿，2026-12-15）。每个任务一个提交，先写会失败的测试。迁移编号从 060 起（059 已被 instrument_id 迁移占用）。

## 待用户确认
- OMS 里直接写 PG 订单的非 Aeron 路径（place_order.rs、place_orders.rs、cancel.rs、orders.rs、triggers.rs、trigger_inject.rs 等）是否仍是正式路径？
  - 倾向：不是（pg-writer 是唯一写入者），则这些路径不改、不再维护，并在 README 标注；
  - 若是：每处都要改成三层表写入。

## 任务
1. **迁移 060：建分层表。** `orders_active`/`orders_recent`（HASH(user_id) 16 分区，PK (user_id,id)，每分区 (id) 索引，(user_id,client_order_id) 局部唯一）、`orders_archive`（按月 RANGE(closed_at)）；trades/fills/matching_events 的 `*_recent`（HASH，instrument_id 8 / user_id 16）与 `*_archive`（按月）；`order_parked_updates` 加 user_id。旧表此时不动。测试：分区数、唯一约束、重复 coid 被拒（在 libs/infra 的迁移测试里）。
2. **帧：** `PersistKind::OrderFillV3 = 20`（32 字节，带 user_id），编码/解码和单测；OMS 暂不发，只让消费者认识。
3. **pg-writer 写入：** 插入帧写活跃表/近期表（终态直接进近期表，插入前查近期表防复活）；V2/V3 状态帧在活跃表更新，终态同事务挪到近期表；parked 更新带 user_id。测试：幂等、防复活、V2/V3 混发、挪表中途回滚。
4. **成交类写入：** trades/fills/matching_events 写 `*_recent`（冲突目标不变，fills 加 user_id）。
5. **归档任务：** pg-writer 内的定时任务把超过 7 天的行分批挪到 `*_archive`（订单按 closed_at，成交类按 created_at），独立连接。测试：边界、分批、重复执行幂等。
6. **读取侧：** 旧表名改成跨层 `UNION ALL` 视图；约 38 处读取逐处核对（只查在途订单的改读 `orders_active`）；`*_readable` 视图基于新视图。
7. **OMS 改发 V3。** 升级顺序写入 README（先升 pg-writer、redis-writer，最后升 OMS；回退相反）。
8. **迁移旧数据**（有数据的库）：按终态/7 天搬入三层，核对行数。
9. **验证：** Mac 功能测试；88 全集；88 写入压测前后对比（PG_WRITER_PARALLEL 4/8/16），报告带环境说明。
