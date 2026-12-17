# 多网关准入上线与验收

## 发布前

1. 按 [docs/gateway_admission_plan.md](../../gateway_admission_plan.md) 清点旧客户端。Maker 和 IOC 可使用 JWT，或在 Account 登记 Ed25519 公钥并在客户端配置 Key ID 和私钥。为机器人单独准备测试资金。私有网关拒绝旧 X-API-KEY、auth_key 和混合凭证。退役旧 market-maker，不沿用内建账户。先验证客户端重连、发单、撤单，再排空使用旧认证的网关。
2. 替换 [docs/ops/admission/nginx.conf](nginx.conf) 的上游地址。示例假设已在受控入口终止 TLS 且 Nginx 直接看到用户 IP。若前方还有代理，先按受信任来源恢复客户端 IP。后端仅允许受控入口访问，管理端口保持内网隔离。trusted_proxies 只填写网关实际看到的代理地址。绝不照搬测试网段。
3. 按 [docs/limit_design.md](../../limit_design.md) 第 8 节准备内部 gRPC、Redpanda、PostgreSQL 和分实例配置。先升级 Admin、Account 和全部 OMS，再启用新额度。切换 OMS 使用 LIMIT_SAVE、SIGINT 排空及 LIMIT_RESTORE，核对退出码和新快照。旧快照仅含下单窗口，首次升级的撤单和全撤计数从零开始。无快照冷启动可能重新获得当前窗口额度。
4. 用 [docs/ops/admission/admin.json](admin.json) 作为 Admin 导入样例。数字仅供演示。保留现有黑名单、等级、覆盖项和代理地址，提交的顶层字段整体替换。Account 另行导入 users、keys、user_tiers。独立文件模式需增加递增 version，并合入需要的身份规则。
5. 网关和 OMS 均设置 `LIMIT_REQUIRED=true`。每个实例核对日志中的 instance、version、last_refresh_unix 和最近 30 秒的 ip、short、long 拒绝数。断流时实例保留最后有效策略，先检查 Admin、通知和定时补查，待所有实例追上再放量。

## 计量和检查

三个额度都使用 orders_10s 和 orders_60s。按主账户汇总，HTTP、WS、跨网关、不同凭证共同消耗。业务操作只影响指定交易账户。

| 配置 | 计量单位 | 检查方法 |
| --- | --- | --- |
| order_rate_limit | 提交的委托笔数 | 剩余 3 笔时拒绝 64 笔整批，随后仍能提交 3 笔 |
| cancel_rate_limit | 提交的订单 ID 数 | 额度为 2 时批撤一笔已成交和一笔挂单，拒绝第 0 项，确认第 1 项最终撤销，下一次单撤返回 429 |
| cancel_all_rate_limit | 每次全撤请求 1 次 | 单撤额度耗尽后，仍可按合约或账户全撤。相同账户和范围在生成及投递中返回忙 |

超额整批不扣。通过准入后业务拒绝不返还。HTTP 超额返回 429，WS 检查拒绝帧或 rate_limited 错误。单笔状态与批量结果分开核对。订阅限流后验证仍可撤单。

Nginx 的握手和并发连接限制初始均为 dry-run。先检查共享出口峰值和错误日志，逐项修改为 off 以结束观察并执行限制。先验证配置再重载。网关的 connections 独立生效，登录超时从建立连接起计算，登录尝试按连接累计，订阅变更按每连接 10 秒计。

异常时摘除受影响实例，保留健康入口。恢复上一次有效配置并发布更高版本。禁止通过重新启用旧认证或清空计数恢复流量。
