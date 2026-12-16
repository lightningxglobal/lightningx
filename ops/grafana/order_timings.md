# 单笔委托时延

本面板使用 Beacon 的 `ExchangeOrderTimings` 场景。网关、OMS、撮合都设置 `TRACER_ENABLED=1`、`TRACE_ORDER_TIMINGS=1`，网关设置 `TRACE_SAMPLE_PERCENT=100`，OMS 设置 `WS_INLINE_ORDER_SUBMITTED=1`。未开启新场景时仍使用 `ExchangeOrderPath`。先启动 Aeron Media Driver 和 Beacon，再启动交易服务。Beacon 订阅同一目录的 IPC stream 1001，向 VictoriaMetrics 发布，示例刷新周期为 5 秒。

Grafana 使用 Prometheus 类型的数据源，UID 为 `beacon-vm`。运行以下命令生成 Grafana 文件，导入或放到 dashboard provider 目录。

```sh
python3 ops/grafana/order_timings.py > order-timings.json
```

- 使用独立的单笔 `place_order` 流量。批量下单、撤单也经过网关和 OMS 入口，混入后没有逐笔关联，只要起止打点齐全，Beacon 超时清算时也可能计入入口分段。同场景的实例会一起聚合。
- E2E 从网关开始处理已认证的委托帧，到网关完成相应 WebSocket 批次的写入。ACK 是 OMS 的 `ORDER_SUBMITTED`。首条订单状态是本单的首条客户 `ORDER_UPDATE`。两者用同一个 trace ID 分别计时，网络传输到浏览器及浏览器处理不在范围内。
- OMS 发 ACK 和发送撮合指令的线程可以并行。两段从 OMS 收到委托起算。各段的分位数不能相加或相减来推算另一段分位数。
- 撮合首条更新以第一次成功提交 Aeron OrderUpdate 为准，可能是成交明细。状态回报排除内部的 TakerExecution。排队重试沿用原标记。OMS 回报段从订阅线程取到状态消息起算，包含内部队列与账户处理。
- 单机 IPC、实时委托路径。本面板不覆盖未携带 trace ID 的恢复、重放和主备输入。采样丢失、拒绝或断线时，缺少任一端的区间不产生读数。每个分位点对应一次聚合窗口，样本较少时 P99 和 P99.9 可能相同。

## 批量下单和批量撤单

只在私有网关配置 `GATEWAY_BATCH_METRICS_URL`，例如本机 VictoriaMetrics 的 `http://127.0.0.1:18428/api/v1/import/prometheus`，未配置时关闭。为同一数据源中的每个网关分配唯一的 `GATEWAY_ID`。批量面板独立于 Beacon 的单笔采样比例，使用同一个 Grafana 数据源。已有看板可调用 `order_timings.py` 的 `batch_panels(existing)` 追加四个面板。

- 从网关处理已认证的 WebSocket 交易帧起，计到包含该批 ACK 的写入完成。仅匹配 `ORDERS_PLACED` 和 `BATCH_CANCEL_OK`，同一写入里的各批分别计时。单笔接口、通用错误、未写完的回执、IOC 自动撤余和最终订单状态均不计入。
- 每 5 秒按网关和操作分别记录 P50、P90、P99、P99.9，空窗口只报零吞吐。吞吐量按实际窗口秒数折算，各网关相加。批/秒统计写完的 ACK 数，笔/秒统计 ACK 表示的明细数。下单取结果条数，撤单取提交数加拒绝索引数。整批排队失败时 ACK 可能缺少部分明细，不能用它推算入口请求数或成功撤单数。
- 开启后 WebSocket 交易请求使用连接内递增的单调时钟纳秒值作为内部请求 ID，OMS 原样回送。客户订单号、交易所订单号和消息格式不变。网关写完后非阻塞投递样本，后台聚合并上报。样本队列满或上报失败会记录警告，该窗口的数据可能不完整。
