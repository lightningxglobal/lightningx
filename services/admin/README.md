# Rust admin

管理库单独部署。不要对交易库执行以下命令。使用专用数据库连接 ADMIN_DATABASE_URL，先用迁移账号执行以下脚本，再为运行账号授予管理表所需的读写权限。

```sh
psql "$ADMIN_DATABASE_URL" -X -v ON_ERROR_STOP=1 -1 -f services/admin/migrations/001_console.sql
```

ADMIN_FACTOR_KEY 从独立密钥管理系统注入，格式为 32 个随机字节的小写十六进制。所有管理副本使用相同的密钥。不要与 account-service 共用密钥。

首次初始化在受控终端执行 `admin bootstrap`，标准输入提供单个 JSON 对象。name 为管理员名，password 为至少 12 字节的密码，code 为已安全配置到验证器的随机种子（至少 20 字节，Base32 大写无填充）。不要通过命令行参数或版本库传递秘密。存在管理员时拒绝重复初始化。登录使用 6 位动态码。

启动 admin 时设置 ADMIN_ADDR 为内网监听地址，ADMIN_ORIGIN 为浏览器访问的完整 HTTPS 来源，不带路径和尾斜杠。仅本地回环测试允许 HTTP。管理入口转发 /api/pri/v1/admin/ 并保留 Origin。管理会话 15 分钟过期。不得设置 LIMIT_IMPORT 或 LIMIT_LISTEN，这些变量供独立策略任务使用。

## 目录写入与回执

在管理库继续执行 `services/admin/migrations/002_operations.sql`。lightning-data 升级时在自己的数据库应用 `migrations/094_catalog_receipts.sql`。先升级后者，再配置 admin 的 DATA_MGMT_ADDR 和 DATA_MGMT_TOKEN。未配置地址时不开放目录写入。

沿用 lightning-data 的目录路径和 HTTP 方法，管理入口请求体使用 `{"version":12,"reason":"调整显示精度","ref":"OPS-42","body":{"name":"Example","display_scale":4,"active":true}}`。version 来自最近一次完整目录读取。请求头带 Idempotency-Key、X-CSRF-Token 和新的 X-Admin-TOTP。幂等键在同一操作的所有重试中保持一致。查询结果使用 GET /api/pri/v1/admin/operations/{operation_id}。pending 和 unknown 都不能作为成功处理。后台只查询回执，不重新投递。

本地隔离联测需 Docker Desktop、postgres:16-alpine、Chromium。先构建 admin、account-service 与 lightning-data 到同一目录。在 admin-web 下运行 `ADMIN_TEST_BINARY=/absolute/path/to/admin node scripts/test-rust.mjs`。脚本使用临时 PostgreSQL 容器及两个独立数据库。

## 管理目录

设置 DATA_CATALOG_GRPC_ADDR 为 lightning-data 内网 gRPC 地址（例如 127.0.0.1:14002），并使其与写入地址对应同一套目录。管理员在合约页选择资产或合约，查看完整定义，按权限更新。新合约先登记并设置规则和撮合路由，再执行上市。下市前必须先暂停交易。定点数字段使用十进制字符串。保存后显示目录版本，不能依据该版本推断所有交易实例均已应用。

读取 `GET /api/pri/v1/admin/instruments` 包含目录定义和未上市、下市记录。读取 `GET /api/pri/v1/admin/instruments/assets` 返回资产列表。响应丢失时可以使用原 Idempotency-Key 请求 `GET /api/pri/v1/admin/operations/by-key`，只允许查询本人操作。

## 管理员和角色

按顺序在管理库应用 `services/admin/migrations/003_iam.sql`。首次初始化管理员可创建和管理其他操作员，不能修改自己的角色或停用自己。内置角色只读，自定义角色不能分配保留功能和管理员管理权限。

1. 在受控终端为新管理员配置独立验证器。执行 `admin enroll`，标准输入传入 JSON，字段 name 为管理员名，seed 为该管理员独有的 Base32 种子。种子加密保存，30 分钟内创建管理员时只消费一次。勿将种子、密码或动态码写入工单。
2. 在 Admins 页面填同名管理员、角色、允许访问的来源和原因。确认目标，输入当前操作员的新动态码。密码只在成功创建时显示，重复提交、操作历史和审计中不包含密码。使用独立安全渠道交付。遗失时由其他管理员重置。
3. 来源按实际 TCP 对端校验。经 Nginx 时，配置 ADMIN_TRUSTED_PROXY 为直连的反向代理 IP。该代理须覆盖请求的 X-Real-IP 为真实来源，限制管理端口只接受代理连接。未受信来源的请求头不参与判断。修改来源、权限、密码或停用都会撤销已有会话。

## Account 接入

在 admin 设置 ACCOUNT_ADMIN_ADDR（内网 IP 和端口）、ACCOUNT_ADMIN_TOKEN（与 Account 一致，至少 32 字节）、ACCOUNT_ADMIN_PEER_ID 和 ACCOUNT_ADMIN_PEER_KEY。在 Account 的 ACCOUNT_GATEWAY_CONFIG 里给 admin 单独分配一个未使用的编号，指向存放 64 位十六进制随机密钥的环境变量名。两个密钥独立，浏览器均不可见。Account 的 ACCOUNT_ADMIN_ACTOR 为固定正整数服务身份。所有副本保持该值一致，按 operation_id 关联 account_admin_changes 与管理库 admin_operations.operator 查询实际操作员。

用户状态、名下账户、邮件投递和 KYC 在账户页查询。用户解冻只解除管理冻结，保留自冻结。风险页的佣金来自成交手续费汇总，不代表可划转余额。账户快照保留来源和时间，实时权益应由 OMS 提供。更改内置功能权限后须核对现有自定义角色，user.freeze 写权限包含 KYC。

## 准入策略

在管理库执行 004_admission.sql。ADMISSION_DATABASE_URL 指向与 Account、策略分发进程相同的策略库，应用 migrations/095_admission_operations.sql，管理连接只需要 admission_policies 表的管理权限。LIMIT_LISTEN、LIMIT_BROKERS、LIMIT_TOPIC、LIMIT_TOKEN、DATABASE_URL 用于单独的分发进程，不设置 ADMIN_ADDR。分发进程继续发送版本通知并提供 gRPC 快照。

网关准入页按权限选择 Admin 或 Account。Admin 管理 deny、trusted_proxies、connections、order_rate_limit、cancel_rate_limit 和 cancel_all_rate_limit。每个限额分别指定 enabled、default 下的 orders_10s 和 orders_60s，可配置 tiers 及 overrides。Account 管理 users、keys 和 user_tiers。keys 的索引为 API Key 的小写 SHA-256，禁止输入原始密钥。空白名单拒绝所有来源，删除某个白名单条目才解除其限制。

GET /api/pri/v1/admin/admission 和 /api/pri/v1/admin/admission/account 返回各自可见的字段。修改时向对应路径追加 /changes，POST 提交 version、reason 和 body。仅替换提交的完整顶层字段。并发版本冲突须重读、重新确认。sent 表示通知发送状态，不能作为实例生效依据。

应用 migrations/096_admission_instances.sql 后，可配置 ADMISSION_INSTANCES 为 JSON，例如 `{"PRIVATE":["gateway-1"],"PUBLIC":["public"],"OMS":["oms-0"]}`。实例名与各服务的 LIMIT_INSTANCE 一致。使用 gRPC 策略源的实例启动后上报一次，随后每 30 秒上报。状态基于策略库接收时间，超过 75 秒标为过期。首个样本无拒绝计数。加载版本表示实例已装入策略，OMS Worker 在处理业务时读取。单机文件模式不向管理后台上报。

## 子系统探测

ADMIN_INSTANCES 指向仅管理进程可读的 JSON 文件。以下为配置示例，地址按实际部署填写。

```json
[
  {"id":"accounts-a","service":"account","addr":"127.0.0.1:4030"},
  {"id":"oms-a","service":"oms","addr":"127.0.0.1:4050","token_env":"OMS_MGMT_TOKEN"},
  {"id":"oms-a-catalog","service":"oms-catalog","addr":"127.0.0.1:4050","token_env":"OMS_MGMT_TOKEN"},
  {"id":"analytics","service":"analytics"}
]
```

支持无需凭据的 account、query、pri-gateway、pub-gateway、public-catalog、lightning-data，以及需 token_env 的 oms、oms-catalog、liquidator、pg-writer。缺少 addr 表示尚未接入。lightning-data 检查合约索引读取，pg-writer 检查事件旁路管理口，liquidator 检查目录 SDK。探测成功仅涵盖被检查接口。每个目标独立采集，单次超时 2 秒，结束后 5 秒再次采集。失败时保留最后采样值及其时间。GET /api/pri/v1/admin/subsystems 只读缓存，不触发下游请求。

## OMS 实时账户

在 ADMIN_INSTANCES 中为每个可查询的 OMS 条目增加数字字段 shard，例如 `{"id":"oms-0","service":"oms","addr":"127.0.0.1:4050","shard":0,"token_env":"OMS_MGMT_TOKEN"}`。每个分片只能配置一台提供查询的 OMS，Account 和 OMS 的 OMS_SHARD_COUNT 必须一致。只读探测无需 shard。

风险页按交易账户 ID 查看 OMS 实时资金、逐仓和全仓仓位及最近 50 笔划转。GET /api/pri/v1/admin/accounts/{id}/live、/positions 和 /transfers 都要求 risk.read。管理后台从 Account 查询所属分片，OMS 再校验一次。as_of 是管理后台读取时间。划转流水来自 OMS 的数据库，资金和持仓来自内存，两者独立读取。标记价缺失时禁止将未完成的估值当作可用权益。

### 风险和账户历史

在 query-service 和 admin 各配置同一组 `QUERY_ADMIN_ADDR`（回环或私网的独立监听地址）与 `QUERY_ADMIN_TOKEN`（至少 32 字符，通过密钥管理注入）。仅允许 admin 访问该端口。未配置时不开放查询，不影响现有用户查询端口。管理网内部跨主机通信需使用受保护的网络或加密隧道。

管理员进入 `/liquidations`，需 `risk.read` 权限。浏览器调用 `GET /api/pri/v1/admin/reports/{adl,insurance,orders,fills,pnl}`，参数 `from`、`to` 为带时区的起止时间，左闭右开。`symbol` 可选，订单、成交、每日已实现盈亏必须指定 `account`。每次读取前记录审计。超过 200 行显示截断提示，可缩短时间范围。

ADL 区分两个分片的落账时间和账本回执，单边完成显示 pending。查询只反映已落库投影，queried_at 是查询时间，watermark 为空表示无法确认写入进度。按 UTC 日汇总的成交盈亏和手续费分列，未计入资金费和未实现盈亏。没有在线风险排名和组合保证金数据。

### 撮合切换与升级

在本机撮合控制器设置 `MATCHER_CONSOLE_TOKEN`，至少 32 个字符，独立生成。启用后旧的控制器接口及运维 CLI 也需要这个令牌。未设置时不开放 /console 接口。Admin 配置 `ADMIN_MATCHERS='{"btc":"MATCHER_BTC"}'`、`MATCHER_BTC_ADDR=127.0.0.1:9061`，并向其注入相同的 `MATCHER_BTC_TOKEN`。地址必须指向本机控制器。升级包由运维预先登记，浏览器只选版本。

部署已有管理库时应用 `migrations/005_matcher.sql`。matcher.read 可查看每五秒采集的状态，matcher.write 还可选择目标槽位、核对当前 epoch 并提交原因和动态码。操作覆盖该控制器管理的所有合约。等待结果时按原操作编号查询。结果未知时核查切换点、在途委托核对结果和两台进程状态，不要换编号重试。

### 资金与交易账户间划转

资金页需要 `ledger.adjust`，提交前核对交易账户 ID、方向和 USDT 金额，填写原因及新的 TOTP。资金账户按该交易账户的归属确定。仅支持同一所有人，不能指定任意收款人。先更新 OMS 以支持精确回执，再启用后台。

`POST /api/pri/v1/admin/funds/transfers` 使用通用写入请求头。请求体示例为 `{"version":0,"reason":"核对划转","body":{"account":"1001","direction":"to_funding","atoms":"100000000"}}`。一亿原子单位为 1 USDT。反向使用 to_trading。通过 Account 选择 OMS，由 OMS 校验、执行并记账。超时后仅查原操作，流水 pending 或尚未可见时保持结果未知。用待处理页面核对，勿换请求编号再次提交。

### 对账与行情

分析页使用 reconcile.read，调用 `GET /api/pri/v1/admin/reports/{volume,fill-gaps,wallet}`。指定 UTC 的 from、to，起始包含，截止不包含。volume 按 UTC 日和合约统计不同成交号及两侧手续费，fill-gaps 按合约与成交号找缺少一侧、方向异常、数量或价格不符的成交，返回订单号。两者支持 symbol。跨窗口、跨日或仍在入库的成交要扩大区间复查。

wallet 按完成时间筛选已成功划转，按划转 ID 关联完整 fund_audit。核对钱包所属用户、币种、方向、金额，另报缺失、重复和异常退款。它不能确认 OMS 内存余额或资金流水之外的账务。结果最多 200 行，看到截断提示应缩短时间区间。没有入库水位时不作全量一致性结论。

资金页 risk.read 展示 Account 的成交净手续费、基金流水、充提和划转。fund-policy 展示当前保险基金余额、预留和数据库策略。缺配字段显示未知。OMS 与 Liquidator 启动时各自校验配置，这个读数不能确认每台在运行的实例。

定价页读取同源公共网关的 `/api/pub/v1/prices`、`/api/pub/v1/funding`。子系统页的链路表只展示已采集字段，pg-writer 的 queued 指匹配事件发布队列。
