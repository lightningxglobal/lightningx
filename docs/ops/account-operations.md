# Account 上线与值班手册

先备份数据库和密钥，执行迁移 082 至 085。保留旧 audit_log。升级账户服务后再按网关逐台启用 SDK。首次升级旧版服务时旧进程没有持久维护协议，先由负载均衡摘流并排空。新部署要求每个账户副本有独立、固定的 instance_id，每个私有网关有独立 ID。不要复用同一 ID 并行启动两个进程。

## 授权同步

账户与网关分别设置 ACCOUNT_PROJECTION_CONFIG，指向各自的 JSON 文件。旧版 Read 与新版 Watch 协议不兼容。已有 SDK 的集群先把网关逐台切回数据库轮询并验证，再升级 Account，最后按网关启用新版。默认未启用 SDK 的集群直接先升 Account。无需新增迁移。

Account 实例 A 使用以下配置。实例 B 使用不同的监听地址，例如同机的 5062，两者共享 PostgreSQL 和授权 topic。

```json
{"grpc":"127.0.0.1:5061","brokers":"127.0.0.1:9092","topic":"account.auth.v1","secret_env":"ACCOUNT_BUS_SECRET"}
```

网关的授权配置只需要 gRPC 地址。alternates 可以省略。这个配置不控制普通账户 HTTP 的负载均衡，也不改变其他业务使用的 Redpanda 配置。

```json
{"grpc":"127.0.0.1:5061","alternates":["127.0.0.1:5062"]}
```

- 每个集群预建一个专用单分区 topic。仅账户实例需要授权 topic 读写权限和相同的随机 ACCOUNT_BUS_SECRET（至少 32 字节）。HMAC 校验来源和完整性，消息包含会话标识及 IP 等敏感信息。仅在隔离可信网络使用，跨机通过受保护的隧道。gRPC 只允许回环地址，使用本地代理校验远端身份。
- 先观察网关 gateway_auth_connected、gateway_auth_age_seconds、gateway_auth_revision。连入同一会话的第二条 WS 不应增加 gateway_auth_targets，关闭最后一条后目标数应回落。目标是用户、会话或密钥等授权记录，不能当作连接数。gateway_auth_changes_total 统计应用的授权行，gateway_auth_batches_total 包含空进度通知，gateway_auth_gaps_total 包含重连尝试。
- 关闭当前 Account 时，网关轮换到备用地址，重新订阅仍在线的凭据。确认连接恢复、授权年龄回落、实际冻结能断开测试连接。源端提交与全网生效存在时间差。全部来源失联满 5 秒时拒绝依赖过期缓存的 WS 命令，空闲连接由周期检查断开。先恢复授权再接流。
- 未配置时网关沿用数据库轮询。迁移后授权写操作仍在原事务更新全局版本和 outbox，避免按自增 ID 猜测提交顺序。观察写锁等待和积压。回退时先确认数据库可用，逐台摘流并移除网关配置、重启、验证。若恢复较旧的数据库，先隔离旧发布方，切换新 topic 和签名密钥，所有网关重启并重新订阅。
- HTTP 签名及 WS 签名登录仍查库并写入共享防重放记录。已认证 WS 发单只读本地授权状态。账户写操作等待本机同步有时间上限，超时先查询结果，切勿自动重发业务操作。

## 轮换网关凭据

账户端 ACCOUNT_GATEWAY_CONFIG 示例为 `{"7":{"1":"ACCOUNT_GW7","2":"file:/run/secrets/g7-next"},"8":"ACCOUNT_GW8"}`。每个版本使用独立 64 位十六进制字符串。网关用 GATEWAY_ACCOUNT_TOKEN_FILE 引用只含凭据的文件。文件限服务用户读取，使用同目录临时文件原子替换。先让所有账户实例同时接受两个版本，等待至少一轮重载（约一秒），再切换网关文件。确认每个副本接受新版本且旧版本已停用，最后移除旧版本并验证旧凭据被拒绝。配置解析失败会保留上次有效值，检查重载告警。格式正确但值错误时恢复已知可用版本。

## 滚动升级

ACCOUNT_MAINTENANCE_CONFIG 示例为 `{"instance_id":"account-a","paused":false}`。首次初始化后数据库保存的模式优先。未配置的临时实例不得用于自动升级。管理接口 GET 或 POST /internal/v1/account/maintenance 只走定向内网地址，带管理员 Bearer 和网关身份。手工操作提交 `{"instance_id":"account-a","mode":"DRAINING","reason":"planned upgrade"}`。确认 in_flight 为零再进入 MAINTENANCE。紧急撤权和后台任务仍可能写库。

运行 `python3 scripts/account_rollout.py /secure/roll.json`。配置顶层 instances 数组至少两项，每项结构如下，替换真实路径和摘要。脚本信任配置文件中的可执行命令，限制写权限。

```json
{
  "id":"account-a","endpoint":"http://127.0.0.1:4030","timeout":60,
  "admin_env":"ACCOUNT_ADMIN_TOKEN","gateway_env":"ACCOUNT_GW7","gateway_id":7,
  "sha256":"<64 lowercase hex digits>",
  "capacity":["/ops/capacity","account-a"],"drain":["/ops/drain","account-a"],
  "install":["/ops/install","account-a","/staging/account-service"],
  "verify":["/ops/verify","account-a"],"smoke":["/ops/smoke","account-a"],
  "join":["/ops/join","account-a"],"check":["/ops/check","account-a"]
}
```

由部署环境提供命令，成功返回 0。依次验证剩余容量、摘流、安装并重启、检查数据库和授权进度、恢复写入后用测试账号验证登录和撤权、接流、确认实际路由和错误率。脚本检查实例、启动标识、维护模式和制品摘要。失败立即停止，人工确认摘流状态，核实当前进程和数据库模式。仅当 Schema 兼容时回装旧制品，重复检查后恢复 RUNNING 和接流。禁止直接重跑掩盖失败。

## 分区与归档

账户服务启动及每小时预建 UTC 日分区，另开事务整理默认分区中最早的一个已结束 UTC 日。事务内临时分离默认分区，迁移当天全部记录，再重新挂载，失败整体回滚。整理会短暂锁定安全事件表，等锁上限 250 ms，整理语句上限 2 秒。超时下一轮再处理。连续超时需安排低峰维护。当天数据和已有归档清单日期的迟到事件留在默认分区，后者需人工核对，禁止直接清空。资金和管理员审计保留原表。

用受限 PGHOST、PGDATABASE、PGUSER 和 PGPASSFILE，配置每天执行 `python3 -B scripts/account_archive.py /secure/archive.json`。示例 `{"directory":"/archive/account","retention_days":365}`。提前创建独立加密磁盘目录，权限 0700。使用 psql 和 PostgreSQL 二进制 COPY，保留兼容的数据库版本、表结构和 account_archive_manifest 备份。脚本校验压缩文件摘要并读回逐行比对，失败检查退出码、空间、清单和源分区。

恢复演练在隔离数据库副本上用同一工具和 `{"directory":"/archive/account","restore_day":"2025-01-01"}`，检查 recovered_20250101 的行数、时间范围、匿名事件和指定用户记录。恢复表不自动并入在线历史。默认保留源分区。业务批准保留期且异地备份和恢复通过后，才可同时设置 remove_verified 和 restore_drill_confirmed 为 true，后续轮次重新校验后才移除已归档分区。

### 保留策略

- retention_days 控制在线日分区何时开始归档，默认 365 天。达到期限先归档，未开启源分区移除时仍在线。首次校验成功的分区最早下一轮才会被移除。
- archive_retention_days 按源分区实际移除时间起算，控制文件额外保留的天数。默认永久保留。只有同时启用上述两个开关、明确设置正整数天数并启用 remove_expired_archives 才会删除文件。到期再次校验摘要，记录 purge_started_at 后删除，并保留清单及 purged_at。恢复演练要在文件到期前完成。
- 示例为在线 30 天后开始归档，移除源分区后文件再留至少 335 天。示例保留所有删除开关为关闭，正式开启前须完成前述审批和演练。

```json
{"directory":"/archive/account","retention_days":30,"archive_retention_days":335,
 "remove_verified":false,"restore_drill_confirmed":false,"remove_expired_archives":false}
```

每个数据库只配置一个归档目录，调度和恢复共用支持 flock 的私有目录，重复启动会被拒绝。归档 I/O 或数据库调用失败后间隔 1 秒、2 秒重试，完整性校验失败立即退出。恢复操作不重试。任务失败触发 AccountArchiveFailed，下一次成功运行清除。超过一小时未结束触发 AccountArchiveStuck，曾成功但超过两天未成功触发 AccountArchiveLate。首次未启动、数据库完全不可达时依靠外部调度器监控启动、退出码和超时。通知接收端启用恢复通知。

在 Linux 隔离环境运行 `python3 -B scripts/account_ops_test.py` 和 `python3 -B scripts/account_archive_pg_test.py`。后者使用一次性 postgres:16 容器。

## 监控

Prometheus 采集各账户实例 /metrics 和网关 /internal/v1/authorization/metrics。网关使用 ACCOUNT_ADMIN_TOKEN 的 Bearer 认证，采集路径仅开放给受控内网。导入 [ops/grafana/account.json](../../ops/grafana/account.json)，选择 Prometheus 数据源。加载 [ops/grafana/account.rules.yml](../../ops/grafana/account.rules.yml)，接入值班通知。分别检查目标在线、授权过期、积压、邮件延迟、重载失败、清理和归档。测试环境注入过期后恢复，确认收到触发和恢复两次通知。

## OMS 交易账户控制

仅部署到内网管理入口。先执行 `migrations/086_oms_controls.sql`，升级所有 OMS，再升级 pri-gateway。每台私有网关配置一致的 `EXCHANGE_ADMIN_TOKEN`（至少 32 字节），用 Bearer 认证。禁止通过公网代理暴露 `/internal/`。普通用户的 JWT、API Key 和 Account 管理令牌均不用于这些操作。

请求使用 POST 和 JSON。网关按交易账户 `user_id` 选择 OMS。一次只指定一个交易账户。修改经 OMS 执行，禁止直接更新数据库中的控制表，运行中 OMS 不轮询此表。

| 内部接口 | 请求示例 | 效果 |
|---|---|---|
| `/internal/v1/admin/account-control` | `{"user_id":42}` | 查询持续策略 |
| `/internal/v1/admin/account-control` | `{"user_id":42,"policy":{"close_only":true,"block_outflow":true,"max_leverage":5}}` | 整体替换策略，返回生效值 |
| `/internal/v1/admin/account-control` | `{"user_id":42,"policy":{"close_only":false,"block_outflow":false,"max_leverage":null}}` | 清除三个限制，合约自身限制仍然有效 |
| `/internal/v1/admin/cancel-all` | `{"user_id":42,"request_id":"incident-12-cancel"}` | 撤销该账户所有合约挂单及未触发条件单 |
| `/internal/v1/admin/force-close` | `{"user_id":42,"request_id":"incident-12-close","symbol":"BTC_USDT"}` | 先全账户撤单并等终态，再按指定合约剩余净仓发一笔只减仓 IOC |
| `/internal/v1/admin/account-control` | `{"user_id":42,"request_id":"incident-12-close"}` | 查询单次指令进度、订单号、委托和剩余手数 |

交易准入与登录分离。下单由 OMS 在已有保证金检查中读取本地策略，成交结算、资金费和用户撤单继续处理。合约固定杠杆超过上限时禁止新增风险，不重算旧仓位。只平仓用 REST `reduce_only=true`，必须反向且数量不超过持仓。受限时先撤清其他委托再平仓，避免多笔委托合计反向开仓。当前 WS 下单未携带只减仓标记，按普通委托处理。变更策略不追撤已受理的订单，如需禁止再开仓并清空存量，先设置只平再强撤。

禁转出阻止该交易账户转回钱包。主账户禁转出还限制共享钱包新提现及转入其他交易账户，仍允许钱包转入主交易账户、子账户转回钱包、已受理提现和已受理划转继续结算。变更记录在 `audit_log`。重启先恢复余额仓位，再加载本分片控制。

单次操作以账户和 `request_id` 去重。网络超时用原编号查询或重试。相同编号换操作或合约返回 409。执行期间暂停普通下单，自动风控已接管时返回 `busy`。人工平仓复用 OMS 优先队列和成交结算，限价沿用标记价上下 5% 的保护范围，不动用保险基金，不发 ADL。Liquidator 的自动爆仓判定保持独立。

- `draining`、`submitting` 表示尚在处理。撤单等待 10 秒超时返回 `cancel_timeout`，不发平仓单。
- `completed` 或 `flat` 表示完成或已经空仓。`partial`、`unfilled` 保留真实余仓。核对后若要再次执行，使用新的请求编号。
- `busy`、`no_mark`、`instrument_restricted`、`not_drained`、`cancel_failed`、`failed` 需检查账户、行情、合约或持久化状态。已撤的挂单不会恢复。
- IOC 超过 10 秒未确认时标记 `unknown` 并继续监听。重启遇未决动作同样隔离该账户，不自动补发。根据 `order_id` 对照撮合终态、OMS 仓位和成交记录，确认没有在途委托且已对账，才向 `account-control` 发送 `{"user_id":42,"request_id":"incident-12-close","reconciled":true}` 解除隔离。仍有挂单或预留时会返回 409。解除隔离不清除持续策略，不替代资金和仓位对账。
