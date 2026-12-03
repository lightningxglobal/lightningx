# Gateway 与 OMS 专用线程流水线

## 线程与通信

客户端的 WebSocket 和外部认证留在 Gateway。Gateway、OMS 和撮合在本机通过 Aeron IPC 通信。内部服务按受信网络部署。单机首期使用独立的原生 C Media Driver。

```text
客户端 → Gateway Tokio 接收 → Crossbeam → Gateway Aeron 发送
         → Aeron IPC → OMS 委托接收 → Crossbeam → 委托处理组
         → Crossbeam → OMS 委托发送 → Aeron IPC → 撮合
撮合 → Aeron IPC → OMS 回流接收 → Crossbeam → 回流处理组
      → Crossbeam → OMS 回流发送 → Aeron IPC → Gateway Aeron 接收
      → Tokio mpsc.try_send → Gateway WebSocket 写任务 → 客户端
```

单组 OMS 有六条专用交易线程。它们都使用 busy spin。委托接收、委托发送、回流接收和回流发送各一条。委托处理和回流处理各有一条每组线程，所以配置 N 组时共 4 + 2N 条。主线程、管理面和外部 PG writer 单独统计。Gateway 的 Aeron 发送和接收各有一条专用线程。

专用线程间使用有界 Crossbeam 队列，发送使用 `try_send`，忙等消费者使用 `try_recv`。每条 Aeron 专用线程持有自己的发布或订阅句柄。正常委托 ACK 从委托处理组进入回流发送队列，与撮合回流共用 Gateway 的出站路由。Gateway 的 WebSocket 写任务继续使用有界 Tokio 队列。HTTP RPC、会话控制和查询保留各自的业务处理，避免等待数据库的操作占用交易线程。

## 分区、并行处理和顺序

一个用户归属于 `user_id % shard_count` 指定的 OMS。该 OMS 的委托和回流使用相同的分组函数 `(user_id / shard_count) % group_count`，分别进入对应的委托处理线程和回流处理线程。每组各自保持委托队列和回流队列的 FIFO。组数属于实例启动配置，实例在线时保持固定。

同一用户可以同时有委托和回流到达。保留这两条处理线程，以用户为粒度保护账户、冻结、仓位与订单的联合更新。锁只覆盖状态迁移，释放后再向下游投递。买卖双方按各自用户分别应用成交，保留该侧对应的撮合序号与去重键。现有 maker 结算依赖公开成交流，迁移时需要把那份业务事件也送到对应的回流处理组，否则拆线程会漏掉一侧结算。资金费和其他资金检查一起核对，现有 PG writer 继续独立运行，落库不在交易线程同步执行。

## 队列满与验证

受理前发生队列满，Gateway 或 OMS 返回可归属到原委托的过载结果。已经送达撮合、收到撮合回流或生成持久化事件后，队列满必须通过背压和重试处理。Aeron 接收先检查下游容量，发送遭遇临时背压时保留待发消息和顺序。WebSocket 写队列满按现有慢连接策略回收连接，核对已受理委托仍可通过查询找到。进程崩溃期间的完整重放按已有持久化里程碑验收。

1. 拆开 Gateway 的 Aeron 收发线程，保留原 WS 协议与用户路由。验证同一用户跨 Gateway 查询和撤单、慢连接与半帧读写。
2. 落地 OMS 委托和回流各自的接收、处理、发送。验证 2、4 OMS 的用户分组均匀可达、同组 FIFO、入队过载、撮合后回包背压、跨分区成交两侧结算、部分成交再撤单和 PG 对账。
3. 先用足够的物理核做 2、4 OMS 的专用线程对照，再单独记录核不足时的结果。4 个单组 OMS 已有 24 条忙等线程，部署预算还要加 Gateway、撮合、Media Driver 和 PG writer。闭环报告 ACK、OPEN、撤单和完整周期。W0 同时报实发率、OPEN 完成率以及四个时延分位数，按接近的实发率对比。

当前代码的差异是 Gateway 的 Aeron 收发共用线程，OMS 委托处理还在 Tokio 上，撮合回流接收还直接执行部分账户更新。上述线程边界是下一次改造的目标。
