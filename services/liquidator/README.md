# Liquidator 的 Catalog 接入

设置 `CATALOG_CONFIG`，沿用 [services/oms/README.md](../oms/README.md) 的 JSON 和相同的 `trading_catalog_version`。启动需要访问 lightning-data 的 gRPC 服务。启动后 SDK 在后台监听 Redpanda 并通过 gRPC 补齐版本。计算线程在两轮处理之间切换风险规则。标记价由 liquidator 和 OMS 分别通过 `RISK_FEED_GRPC_URL` 拉取。持仓和资金来自 PostgreSQL 基线及 OMS 的持久化事件流。

- 仅观察时不要设置 `LIQUIDATOR_COMMAND_CHANNEL`。启用强平需要在双方配置相同的通道、分片数、`LIQUIDATOR_OWNER_EPOCH` 和 `LIQUIDATOR_EPOCH`。每个分片使用流 91000 加分片编号。V4 每批共享一个交易版本，头部 38 字节，每条 29 字节，最多 128 条，按 Aeron 的可用载荷拆批。
- 两端须协调升级。OMS 拒绝旧格式或交易版本不一致的批次。切换前检查两端管理端口的 `GET /mgmt/v1/catalog/status`，分别使用各自的 Bearer 令牌。liquidator 使用 `LIQUIDATOR_MGMT_ADDR` 和至少 32 字节的 `LIQUIDATOR_MGMT_TOKEN`。确认 `trading_version` 一致且 `sdk.applied_version` 已追上目标。交易版本不匹配时无法依赖自动补发。
- 停牌和只减仓状态仍允许强制降低风险。合约移除或交易参数不兼容时暂停相关逐仓或整个相关全仓池的指令。ADL 还要检查双方资格和合约开关，已经进入结算的操作由 OMS 收尾。新交易单位、费率和风险档位要协调批准并重启。
- 规则切换会复核待发队列。暂停期间越界的候选在规则恢复后按最新账户和有效标记价重新判断，约每 100 毫秒重试，直到风险消失、持仓消失或账户版本变化。账户变化走正常重估路径。OMS 在撤单前后复核资格和风险。

在仓库根目录运行以下测试。需要 Docker、Rust 工具链和 PATH 中的 aeronmd、lightning-data、risk-feed、pg-writer、oms、liquidator。脚本使用独立的 PostgreSQL、Redpanda 和 Aeron IPC 目录。

```sh
python3 services/liquidator/tests/catalog_risk.py
python3 services/liquidator/tests/catalog_risk.py --indexed-trigger
```

第一项检查双方共同更新、鉴权、断开 Redpanda 后通过 gRPC 补齐和恢复订阅。第二项用两个逐仓账户检查标记价越界后 V4 批次的目标分片、账户版本和顺序，由测试订阅者接收指令。

用 `cargo test --locked -p lightning-test-suite --test oms_mark_prices` 运行 `test-suite/tests/oms/oms_mark_prices.rs`。这项测试还需要 exchange-engine。它检查标记价缺失、异常、恢复和失效时交易账户能否转出资金。SDK 启动时需要 Redpanda 可读取主题偏移。运行中断开后能通过 gRPC 追赶。
