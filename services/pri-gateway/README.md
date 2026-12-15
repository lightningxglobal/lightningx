# 私有网关的合约准入

`gateway` 在监听前读取 `CATALOG_CONFIG`，与所属 OMS 使用相同的 [services/oms/README.md](../oms/README.md) 交易版本配置。启动时需要 lightning-data 的 gRPC 接口和可读取的 Redpanda 目录主题。

- lightning-data 记录合约交易状态变更。网关和 OMS 各自通过 Catalog SDK 读取 Redpanda 事件，后台还会经 gRPC 用 `GetCatalogVersion` 检查版本，发现缺口后用 `GetCatalogEvents` 补齐。检查周期由 `catalog.version_check_interval_ms` 指定，默认 30 秒。网络故障期间会沿用最近应用的版本，两个服务不保证同时生效。
- 网关后台按合约 ID 对照批准版本，更新受限合约表。REST 和 WebSocket 在鉴权后读取整张表的同一版。没有限制时直接转发。停牌、下市、待批准和不兼容的无客户委托 ID 单笔新单，网关返回 `instrument_not_trading`。只减仓状态下，REST 的减仓请求交给 OMS 校验仓位。WebSocket 现有单笔格式不支持减仓。
- 带客户委托 ID 的单笔请求和混合批次由 OMS 查重后逐笔判断。撤单、查询和回报不经过新单限制。用户分片路由不变。网关不接收 liquidator 的强平批次。

仓库根目录执行 `python3 services/pri-gateway/tests/catalog_admission.py`，需要 Docker 和 PATH 里的 lightning-data、aeronmd、gateway。测试使用没有 OMS 订阅者的独立 IPC 目录区分本地拒单与转发。真实下单与撤单用 `scripts/run_gateway_oms_smoke.py` 验证。
