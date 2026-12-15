# 2026-12-15 P-026 分层表 + Redpanda 通道：积压追赶与杀进程

**这是单机、同机部署的测试，不是系统最大吞吐。** 数字只代表本环境，不能外推到跨机部署。

## 环境
- 机器：Linux 88（AMD Ryzen 9 7945HX，16 核 32 线程，SMT 兄弟线程为相邻对 0-1、2-3…，单 NUMA）。测前负载均值 1.2，别的租户只有桌面进程（check-new-release / localsearch，合计 <1 核）。测试期间负载均值 6–8，来自本测试自己。
- 代码：feat/p026-tiered-tables 合并 main（含 Redpanda 通道）后的 614b6c2，release 构建（`cargo build --release`，独立 CARGO_TARGET_DIR，未设 TMPDIR）。
- 链路：`scripts/run_gateway_oms_smoke.py` 的双网关、双 OMS（2 分片）、单撮合引擎、aeronmd（IPC）、pg-writer（唯一一个）、risk-feed、liquidator、lightning-data；客户端是 `ws_ack_latency`（WS_PROBE_TRADES=1）：2 个 WebSocket 连接（用户 5、6，各连一个网关），闭环：GTC 挂单 → 对手 IOC 吃掉整笔 → 双方收到成交终态才发下一笔；每笔都成交。
- Redpanda：3 个 broker（v24.3.7，docker，每个 `--smp 2 --memory 3G`，各绑一个整物理核 24-25 / 26-27 / 28-29），4 个 topic 各 2 分区、3 副本；OMS 生产端幂等 + `acks=all`，`batch_frames` 128；pg-writer 一个实例，消费组手动分配全部分区，位置在 PG 写成功后提交。同机，无跨机网络。
- PostgreSQL 16：docker，绑核 22-23（核 22-23，即同一个物理核的两个 SMT 线程），**数据目录在根盘 ext4（不是 tmpfs）**，默认 fsync。
- 其余全部进程（引擎、OMS×2、网关×2、aeronmd、pg-writer、客户端等）用 `taskset -c 2-21` 限制在核 2–21，彼此会争用，没有逐进程绑核。
- 测试改动：只在 88 的脚本副本里加了「SIGSTOP pg-writer → 压测 → SIGCONT 计时」，补丁见 `2026-12-15-p026-redpanda-catchup.patch`（对 `scripts/run_gateway_oms_smoke.py` 的 diff；含 PG 绑核和数据目录改动）。

## 追赶：pg-writer 停住，OMS 照常下单成交，再恢复
- 方法：pg-writer 在建库和入金后被 SIGSTOP；跑 500 笔预热 + 10 万笔计量成交（共 100500 笔）；之后 SIGCONT，从恢复起到 PG 的 `trades` 数达到 100500 计时。
- 积压规模：约 109 万条 Redpanda 记录（ledger 29.7 万、orders 29.7 万、trades 20.1 万、matching 30.3 万，每条记录含 1 到 128 个 152 字节帧），写进 PG 后有 100500 笔成交、20.1 万条已成交订单（含双边明细）。
- 结果（3 次）：追平用时 13.2 s、19.1 s、15.2 s，即 5.2k–7.6k 笔成交/秒（约 5.7 万–8.3 万条记录/秒）。每次最后脚本核对：成交数、已成交订单数、双边明细、资金与仓位、`orders_recent` 完整、`orders_active` 无终态订单，全部通过；消费组最终 lag 为 0。
- 瓶颈：追赶期间 PG 容器 CPU 约 150–160%（上限 200%），pg-writer 进程累计 CPU 约 1–2 秒；瓶颈是 PostgreSQL 的 2 个线程，不是 Redpanda 也不是 pg-writer。给 PG 更多核或更快的盘，数字会变。
- 第一轮计时里 `rpk group describe` 的 lag 在新消费组未提交位置时显示 0，不可用，已改用 topic 高水位；脚本里输出的 "records in topics=8" 和 "records/s" 是我解析 `rpk` 列错位造成的无效值，以本节数字（事后读高水位）为准。

## 杀进程：追到约 1/3 时 `kill -9` pg-writer 再重启
- 4.05 万笔成交；PG 里有 16946 笔时杀掉，立刻重启同配置。结果：最终 40500 笔成交、81000 条已成交订单、双边明细、资金与仓位核对通过。没有丢也没有重复。

## 没测到的
- **OMS 被杀**：OMS 异步发送，只有送达 broker 的才算持久；`kill -9` OMS 时尚未送出的尾部会丢，这是通道设计的已知限制（见 docs/ops/pg-writer-redpanda.md），本次没做、也没量化。
- **broker 故障**：没有杀 broker、没有测 3 副本下的主节点切换。
- **与旧表/Aeron 对比**：没有测分层表前后的 PG 写入速度，也没有同条件的 Aeron 追赶对比（Aeron 路径 pg-writer 停住时没有积压队列，无从追赶）。
- **长时间**：每次约 1 分钟加追赶，没有长稳。
- **资源**：10 万笔成交只覆盖约 600 MB 的 Redpanda 数据，未测磁盘或保留期。
- 时延数字（ACK、成交回报）不是本测试目的：测试时 pg-writer 被停住，且进程未逐个绑核，不要引用。
