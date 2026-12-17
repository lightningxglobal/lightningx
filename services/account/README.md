# 账户服务与邮箱认证

上线与恢复见 [docs/ops/account-operations.md](../../docs/ops/account-operations.md)。对外入口统一为 Nginx → pri-gateway → account-service。部署前通过现有迁移入口顺序执行至 `migrations/085_account_governance.sql`。只在内网开放账户服务，默认地址为 `127.0.0.1:4030`。网关的 `GATEWAY_ACCOUNT_URL` 指向该地址，网关、账户服务及查询服务使用同一套数据库与 JWT 签名配置。账户服务不可用时，网关返回 502。登录和邮件操作不经过 OMS。

## 配置

先按 [docs/account_design.md](../../docs/account_design.md#账户多网关部署与运维) 配置 ACCOUNT_GATEWAY_CONFIG 和各网关 GATEWAY_ACCOUNT_TOKEN。仅显式开发或测试环境的回环监听允许省略信任文件。

- 在 Google Cloud 创建 Web 客户端，填入实际用户访问的前端来源，包含协议和非默认端口。将客户端 ID 写入账户服务的 `GOOGLE_CLIENT_ID`。前端按需加载 [Google Identity Services](https://developers.google.com/identity/gsi/web/guides/verify-google-id-token)，使用 JavaScript 回调。如果网关配置了内容安全策略，需允许 Google 登录脚本和弹窗。
- 邮件配置见下方。未配置时，发送邮箱验证码返回 503。
- 正式环境使用 HTTPS，设置 `EXCHANGE_ENV=production`，禁用 `ACCOUNT_DEMO_FUNDS`。用测试替身的调试进程禁止接入真实账户。不要记录密码、验证码、Google 凭据或响应中的登录令牌。

## 私有网关接口

以下均为 POST，路径统一加 `/api/pri/v1/auth/` 前缀。

| 路径 | 调用说明 |
|---|---|
| google/nonce | 返回 client_id、nonce、browser。仅将 nonce 和 client_id 传入 Google 登录组件，browser 仅保留在当前页面内存。 |
| google | 传 credential 和 browser。已验证 Gmail 首次登录创建账户，之后按 Google sub 登录。已有同邮箱的本地账户返回 409。 |
| google/totp/nonce | 登录后申请一次性 Google 验证挑战，按会话和操作隔离。 |
| google/password | 已登录的 Google 无密码用户首次设置密码。传 new_password。已启用验证器时必须传新的六位 totp，未启用时传 password_set 专用邮件码 email_code。无需再次登录 Google。保留当前会话和 Google 绑定，撤销其他会话，提现暂停 24 小时。 |
| google/link/nonce、google/link | 需要同一登录会话。绑定时另传本地 password，邮箱必须一致。 |
| email/verify/send、email/verify/confirm | 需要登录，发送到当前账户邮箱，用六位 code 确认。有效 5 分钟，同用途 60 秒冷却，同地址每小时最多 10 封。错误 5 次锁 15 分钟。 |
| password/reset/request | 传 email 或 username。成功仅表示受理，后台只向已验证且可用的账户发信。邮件投递失败后可在冷却结束后重试。 |
| password/reset/confirm | 传邮件中的 32 位十六进制 token 和 new_password。15 分钟内可用一次。重置撤销现有会话和 API 密钥并写入 24 小时提现冷却时间。 |

账户服务实时校验会话。私有网关每秒刷新撤销记录，快照超过 5 秒即拒绝授权。浏览器从注册页进入验证页，也可以在安全中心验证或绑定 Gmail。通过忘记密码页输入邮箱和邮件中的重置码。

## 联调

使用 debug 构建，将测试二进制目录及 aeronmd 加入 PATH 后执行 `python3 -B services/pri-gateway/tests/account.py`。需要 Docker、OpenSSL 和空闲本机端口。测试启动独立数据库、Redpanda、交易服务和回环地址的邮件接收器与 JWKS 服务。真实 Google 弹窗和发件域送达需另外验证。

## 二次验证

按顺序执行迁移至 `migrations/085_account_governance.sql`，所有账户实例通过密钥管理系统注入同一 `ACCOUNT_TOTP_KEY`（32 字节随机密钥，64 个小写十六进制字符）。备份该密钥。丢失密钥会使已绑定账户无法完成验证，不能直接替换密钥。验证器按 30 秒时间步工作，服务主机需要对时。

密码与 Google 登录返回 `kind=mfa` 时，客户端保留 ticket，5 分钟内向 `/api/pri/v1/auth/login/mfa` 提交 ticket 和 code。email 使用邮件码，totp 使用动态码或一次性恢复码，totp_email 还需提供 email_code。设备识别使用网关提供的来源地址及浏览器摘要。代理部署须配置可信代理与真实客户端地址。

仅用 Google 登录的用户通过 POST auth/google/totp/nonce 获取绑定当前会话的挑战（action 为 enroll、disable 或 regenerate），用同一 Google 身份重新验证，替代下述密码。扫码后原会话只需提交动态码确认绑定。已绑定验证器的用户使用 Google 或密码登录新设备时，六位动态码即可完成验证。若改用恢复码，服务返回同一 ticket 和 totp_email，需再次提交恢复码及邮件码。未绑定验证器的新设备验证和使用恢复码停用仍要求邮件验证码。已设密码的用户须先验证邮箱。绑定后请离线保存 10 个恢复码。连续 5 分钟内错误 5 次会锁定 15 分钟。重新生成恢复码须输入当前密码及动态码，旧码全部失效。禁用验证器可使用当前密码和动态码，丢失设备时使用密码、恢复码和邮箱验证码。启用或禁用会撤销其他会话，暂停提现 24 小时。

## 安全设置

执行 `migrations/071_account_security.sql`。新注册账户在邮箱验证前只能读取交易数据。已存在的账户和显式启用赠金的本地测试账户沿用之前的权限。换邮箱后所有用户均需重新验证，刷新 JWT 并重新建立交易 WebSocket。私有网关在登录时读取令牌权限，每笔 WebSocket 委托只检查连接内的布尔值。

以下接口均在 `/api/pri/v1/auth/` 下。除解冻请求和确认之外都需要登录。

- POST `freeze` 使用密码和已启用的动态码，自冻后撤销全部会话和 API Key。POST `unfreeze/request` 和 `unfreeze/confirm` 通过密码、专用邮箱验证码、已启用的动态码或恢复码解冻。管理员冻结的账户无法自助解冻。
- POST `email/otp/send` 的 action 可取 password_set、email_change、totp_confirm、totp_disable。POST `email/change` 需要新邮箱、当前密码、已启用的动态码和已验证原邮箱的专用验证码。两次变更至少间隔 24 小时，变更会清除旧 Gmail 绑定、旧会话和 API Key。
- GET、PUT `notifications` 查看和修改通知偏好。只允许关闭 login_new_address 和 login_new_device。安全提醒按用户限频，每类 5 分钟最多一次，每小时最多 10 封。待发数据保存一小时，已发送后清空收件地址和防钓鱼码。无邮件配置时无法发送。
- GET、PUT `anti-phishing` 读取或设置安全提醒中的 phrase，空字符串可清除。GET、POST `withdrawal-addresses` 查询或新增地址，DELETE `withdrawal-addresses/{id}` 软删除。写操作需 Idempotency-Key。设置短语和新增地址需密码和已启用的动态码。最多 50 个有效地址，历史总数最多 200 条。新地址 24 小时后可用。当前提供地址簿管理，尚未提供按地址 ID 提现。直接输入地址提现沿用原有规则。

### Ed25519 API keys

Use a session JWT for GET/POST/DELETE `/api/pri/v1/api-keys`. POST requires
Idempotency-Key, password, public_key (32 bytes in standard base64), scope
(read, trade, transfer), optional label and ip_allowlist (up to 20 aligned IPv4 CIDRs).
DELETE takes ?key_id=... . Both creation and active key revocation require a fresh six-digit totp in JSON for every scope. Enroll an authenticator first. Recovery codes are not accepted.
Private keys stay on the client. Keys expire after 180 days.

Send X-Access-Key, X-Access-Timestamp (UTC YYYY-MM-DDTHH:mm:ss.sssZ within 30s)
and X-Access-Sign (standard base64 Ed25519 signature). Sign the timestamp, uppercase
method, original path with query, and exact body bytes separated by LF. Empty bodies
leave the last LF in place. Identical signatures are accepted once across gateways,
so vary the timestamp when repeating the same request. Gateway requires its auth
database for key checks and shared replay protection. REST supports read on live
accounts, balances, orders, fills, trades, positions, trigger-orders, trading-account
and transfers, trade on orders and trigger-orders and transfer on POST transfers.
Withdrawals and account management require a session. For WebSocket send op=login,
api_key, timestamp and sign for GET /api/pri/v1/ws with an empty body. Read is
required to connect and trade to submit commands. Existing connections use the
local revocation snapshot. Legacy robot credentials keep their own auth flow.

### Trading accounts

GET /api/pri/v1/subaccounts lists the main account and up to 19 children.
POST with Idempotency-Key and an optional label (32 characters) creates an
empty trading identity. POST /api/pri/v1/auth/refresh with account_id as a
decimal string selects an owned identity. Omitting it preserves the selection.
Reconnect private sockets with the new JWT. The SID and absolute expiry stay
unchanged. New keys bind to that selection.

Main user IDs must fit 41 bits. Migration 073 reserves [2^52, 2^53) for
non-login trading identities. The low 41 bits hold the parent. The upper bits
select a slot and align to OMS_SHARD_COUNT. Configure the same count on
account-service, gateway and OMS. Validate existing ownership before changing
the shard count. A directory mismatch prevents startup. The owner controls
sessions, limits and the PostgreSQL funding wallet. Transfers retain the actual
trading ID and the wallet audit references the transfer ID. Orders, positions,
private feeds and trading history follow the selected ID. Withdraw from the
main account only.

### Internal account administration

Configure the same dedicated ACCOUNT_ADMIN_TOKEN (at least 32 bytes) on the
private gateway and account service. Set ACCOUNT_ADMIN_ACTOR to the positive
operator ID in account-service. A credential represents one actor. Use the
loopback listener or protected service network with TLS termination. Never
publish /internal/ through the public load balancer. Both hops check the
credential. POST requires Idempotency-Key and a reason. Operation results are
kept in account_admin_changes for retries and audit.

Under /internal/v1/account/ the following routes are available.

- GET users/{id}/status and users/{id}/accounts, POST users/{id}/kyc with
  level 0–9 or users/{id}/freeze with frozen boolean. Unfreeze keeps self-freeze.
  Freeze revokes sessions and keys. Existing fills and settlement continue.
- GET accounts/{id} includes persisted balances and timestamps. GET/POST
  system-accounts manages a non-login directory separate from users. Provide
  kind (internal, system, insurance_fund), purpose, positive risk_group, label.
  Provisioning a directory entry does not credit funds or redirect settlement.
- GET fund-requests?kind=withdrawal (or deposit or transfer) with optional
  before, limit and pending=true. The chain table only contains credited
  deposits, so pending deposit lookup returns unavailable.
- GET insurance-ledger pages the opening balance and subsequent PG batch net
  changes by descending ID. Use before and limit. GET commission-balances
  reports retained net fill fees and covered timestamps. There is no separate
  authoritative commission wallet, so balance_available is false.

### Tier decisions and test coins

Internal GET /internal/v1/account/accounts/{id}/tier aggregates retained fills
over the configured number of UTC dates (including today) across the owner's
accounts. Count the owner's wallet once. The highest qualifying notional OR
asset threshold wins. POST the same path with /pin (tier 0–15, reason) or
/unpin (reason) and an Idempotency-Key. This controls the reported user tier.
Actual execution fees continue to come from the instrument. Without rules,
configured is false and computed_tier is null.

Example ACCOUNT_TIER_RULES on account-service, using 1e-8 atoms and 1–366 days

```json
{"window_days":30,"asset":"USDT","thresholds":[{"tier":1,"min_notional":100000000000,"min_assets":10000000000}]}
```

GET and POST /api/pri/v1/test-coins require a JWT. POST an empty JSON object
with Idempotency-Key (1–64 bytes). The outcome, wallet credit and fund audit
commit atomically in the owning OMS. A retry returns the recorded outcome.
Definite failures do not consume quota. The main account shares its quota and
last 100 requests with all children. HTTP 429 includes next_allowed_at and
retry_after_ms. Test credits are disabled by default. Example OMS_TEST_COINS
on an isolated development OMS only

```json
{"amount_atoms":1000000000,"window_seconds":3600,"max_requests":2,"cooldown_seconds":60}
```

The previous internal seed endpoints require OMS_LEGACY_DEMO_FUNDS=1 and
OMS_TEST_COINS unset. EXCHANGE_ENV=production disables both test credit modes. Keep these and ACCOUNT_DEMO_FUNDS off in production.

## 账户邮件

将 [services/account/mail.example.json](mail.example.json) 复制到部署目录，设置 `ACCOUNT_MAIL_CONFIG` 为该 JSON 文件的绝对路径。账户服务启动时读取一次。配置错误或缺少指定的凭据会阻止启动。验证码、找回密码和安全提醒共用发信方式。开启后后台会处理最近一小时的待发提醒，启用真实邮箱前先确认开发库中的收件人。

- Gmail 使用示例中的 `smtp.gmail.com`、587 和强制 STARTTLS。把 username 和 from 中的地址改为发件邮箱。为该账号开启两步验证，创建[应用专用密码](https://support.google.com/accounts/answer/185833)，只通过 password_env 指定的环境变量注入账户进程。不要把凭据写到 JSON、前端、启动参数或仓库。SMTP 超时重试可能重复投递提醒。
- 使用 Resend 时配置 `{"mail":{"provider":"resend","from":"LightningX <security@example.com>"}}`，替换为已验证域的地址，注入 `RESEND_API_KEY`。省略 ACCOUNT_MAIL_CONFIG 时继续使用 ACCOUNT_MAIL_FROM 与 RESEND_API_KEY。
- 切换后只需重启 account-service。健康检查不测试 SMTP 登录和投递。通过私有网关验证发码、收件和确认三个步骤。

### 本机启用 Gmail

已用本地启动器管理账户服务时，可从仓库根目录运行 [scripts/enable-gmail.py](../../scripts/enable-gmail.py)。将下面两个路径替换为本机实际文件。只使用可信的启动器，脚本会执行该 Python 文件。启动器需提供环境字典 `env` 和 `act(name, mode)`，支持 stop 和 start，账户健康检查地址为 `http://127.0.0.1:4030/health`。

```bash
ACCOUNT_MAIL_CONFIG=/absolute/path/mail.json \
ACCOUNT_OPS_PATH=/absolute/path/ops.py \
python3 scripts/enable-gmail.py
```

按 [services/account/mail.example.json](mail.example.json) 设置 Gmail 地址，username 和 from 的邮箱须一致，保留 ACCOUNT_SMTP_PASSWORD 变量名。在终端隐藏输入 16 位应用专用密码。脚本先验证 Gmail 登录，输入 YES 后只重启账户服务。启动失败时尝试按启动器原配置重新启动。密码不写入磁盘，旧进程独有的密码无法恢复。下次重启如需继续使用 Gmail，请再次运行脚本。

密钥轮换、Passkey 来源、密码迁移和邮件监控见 [docs/account_design.md](../../docs/account_design.md)。
