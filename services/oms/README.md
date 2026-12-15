# OMS Catalog 接入

分片 OMS 设置 `CATALOG_CONFIG` 指向 JSON 文件。下面的端口仅用于说明，实际地址与 lightning-data 和 Redpanda 部署一致。

```json
{
  "trading_catalog_version": 1,
  "catalog_worker_capacity": 64,
  "catalog": {
    "grpc_endpoints": ["http://127.0.0.1:50051"],
    "version_check_interval_ms": 1000,
    "redpanda": {"brokers": ["127.0.0.1:9092"], "topic": "catalog.events"}
  }
}
```

`trading_catalog_version` 必须填已经批准的正整数版本。启动时从 lightning-data 下载该版本，安装合约 ID、价格和数量单位、费率及基础保证金参数。合约集合由批准目录决定。`SYMBOLS` 仍用于 Aeron 流号分配，必须与撮合使用相同的完整路由表。每个下单线程有单独的更新环和回收环，`catalog_worker_capacity` 是每条环容纳的待切换版本数。工作线程在两条命令之间切换，批量委托内部沿用同一版。

后台从最新快照启动，从 Redpanda 跟踪后续变更，缺失的版本通过 gRPC 补齐。停牌、只减仓、恢复、价格上下限和数量上下限可以在线更新。只减仓仅允许通过 OMS 减仓检查的限价单。挂单撤销不受新单准入限制。条件单在创建时和触发时各检查一次，触发时不符合规则的父单以拒绝结束。

新增合约、改路由、改费率或风险规则时，未匹配批准版本的合约禁止新单。已接收的成交仍用原批准版本计算。不能靠重启时修改版本迁移已有持仓或挂单。更换交易版本前应先停止受影响合约的新单，清完挂单和在途回报，核对持仓及各参与服务的版本。旧目录缺少 `maintenance_rate_bps` 或 `margin_call_rate_bps` 时，先通过 lightning-data 管理接口 `PUT /api/pri/v1/admin/instruments/{id}/rules` 提交经核对的完整规则，使用生成的新版本。禁止直接改历史记录。

通过 OMS 内部管理端口带 Bearer 令牌查询 `GET /mgmt/v1/catalog/status`。检查以下字段。

- `trading_version` 是固定的交易参数版本。
- `admission_version` 是 REST 已拿到的最新准入版本。
- `sdk.applied_version` 是所有下单线程共同应用到的版本。它可以短暂落后于 `admission_version`。
- `pending_instruments` 列出当前尝试开放但与批准版本不匹配的合约。停牌和已下市的合约本身禁止新单。

## 杠杆档位

启用 Catalog 后，OMS 跳过环境变量 `RISK_TIERS`，按批准版本的合约 ID 读取档位。名义金额等于上限仍属于该档，超过最后一档时拒绝增加敞口。逐笔判断使用当前持仓与本笔新增名义金额，未合并其他挂单、在途订单或同一批中的其他委托。已通过方向和数量检查的 REST 减仓单不计为新增敞口，多个在途减仓单仍需撮合执行时保护。空表表示不设置额外的档位上限。初始保证金率必须等于该档最高杠杆的倒数。现有固定维持保证金模型只接受各档维持保证金率均等于基础费率且扣减额全为零的配置。无法表达的档位不会在启动时静默降级。

## 验证

在仓库根目录执行 `python3 services/oms/tests/catalog_live.py`。需要 Docker 和 PATH 上的 `aeronmd`、`lightning-data`、`oms`。测试会创建独立的数据库、Redpanda、IPC 目录和临时进程，覆盖两线程更新、断流追赶、鉴权和重启。测试不向实际交易环境发单。
