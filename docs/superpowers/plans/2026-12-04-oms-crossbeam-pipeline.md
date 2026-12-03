# OMS 专用线程流水线实施计划

规格见 `docs/superpowers/specs/2026-12-04-oms-crossbeam-pipeline-design.md`。

1. Gateway 拆分 Aeron 发送与接收。验证同一驱动、同一消息协议和现有 WebSocket 控制帧行为。
2. OMS 委托接收、按组处理、回报发送使用独立线程和有界 Crossbeam 队列。复用撮合发送线程。验证四个分组可以被同一 OMS 分区的用户全部命中。
3. 拆分撮合回流的接收和状态处理。私有回流和 maker 结算以用户归组，保留现有委托和资金语义。验证跨网关下撤单、部分成交再撤、双边结算和 PG 对账。
4. 二个 OMS 进行同机闭环和 W0 对照。记录实际发送和完成率、四分位数、核预算及数据一致性。运行环境的忙等线程超过物理核时记录该条件。

Gateway、OMS 和撮合内部沿用受信 Aeron IPC。用户入口始终为 Gateway。工作提交保留在本地分支。
