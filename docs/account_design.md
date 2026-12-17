# LightningX 用户账户与登录安全设计

本文对应 Rust 账户服务及数据库迁移至 `085_account_governance` 的版本，供前端、后端、测试和运维共同使用。代码能力与部署状态分开记录。文中时间为当前实现值，测试环境的免验证和赠金开关不适用于生产。

**先看三个常见问题**

- **用 Gmail 登录还要输动态码吗？** 只有在交易所启用 TOTP 后才需要，可用一次性恢复码代替。Google 登录和本地密码登录通过第一步后，都由 LightningX 判断是否需要第二步。Google 账户自身的两步验证不代替交易所绑定的验证器。
- **同一台手机换了网络为什么又收到邮件？** 系统识别的是来源地址与浏览器标识的组合。换网络可能形成新组合。已验证邮箱且有登录历史时，新组合会触发新设备验证。已绑定验证器时输入六位动态码即可，使用恢复码才需额外邮件验证。未绑定时需要邮件码。
- **手机丢了可以只用邮箱重设密码并关闭验证器吗？** 不可以。启用验证器后，密码重置也要求动态码或一次性恢复码。丢失手机和全部恢复码后，当前没有自助跳过验证器的接口。

## 1. 服务边界

```mermaid
flowchart LR
    W["web-exchange / API 客户端"] -->|HTTPS / WSS| N["Nginx"]
    N -->|/api/pri/v1/| G["pri-gateway 多实例"]
    G -->|账户 HTTP 白名单| A["account-service"]
    G -->|交易、资金请求| O["OMS"]
    G -->|撤销快照、签名防重放| D[("PostgreSQL")]
    A -->|身份、会话、安全状态、审计| D
    A -->|获取签名公钥| J["Google JWKS"]
    A -->|验证码、重置邮件、安全提醒| E["邮件服务（SMTP 或 Resend）"]
    O -->|钱包、提现限制| D
    O -->|交易事件| P["pg-writer"]
    P -->|成交、保险基金等| D
    I["内网管理调用方"] -->|专用凭据 /internal/v1/account/| G
```

| 组件 | 决策和数据归属 |
|---|---|
| web-exchange | 处理登录分步交互、扫码、恢复码展示、切换交易账户。收到 MFA 挑战时不得进入已登录状态 |
| pri-gateway | 校验路径、方法、来源和凭据。将外部用户路由映射到内部接口，维护连接权限和撤销快照。Account 不可用时返回错误，无 OMS 登录回退 |
| account-service | 在 PostgreSQL 事务内创建用户及钱包，管理登录、会话、MFA、密钥、账户归属、KYC 与安全审计。无需参与逐笔撮合 |
| OMS | 处理交易余额、仓位、划转、提现和测试币。用户退出登录或被断开连接后，仍须处理既有成交、资金变动和清算 |
| PostgreSQL | 多个网关与 Account 实例共享身份和验证状态。登录第一步与第二步可以落到不同实例，仍须满足相同来源和浏览器条件 |

入口见 [ops/nginx/exchange.conf](../ops/nginx/exchange.conf)、[services/pri-gateway/src/account_client.rs](../services/pri-gateway/src/account_client.rs)、[services/account/src/main.rs](../services/account/src/main.rs)。以下用户接口均省略前缀 `/api/pri/v1/`，内部管理接口单列。

## 2. 用户、交易账户与会话

一个人用一个主身份登录。主账户和最多 19 个子账户分别持有订单、仓位、交易记录和私有数据流，共享登录安全设置、资金钱包与用户级限额。切换子账户无需重新设置密码或绑定另一套验证器。

| 标识 | 生命周期与用途 |
|---|---|
| 主用户 ID | 登录所有者与钱包所有者。主 ID 使用低 41 位。用户资料和安全操作归主用户 |
| 交易 ID / JWT 的 `sub` | 当前选择的交易账户。子 ID 在 [2^52, 2^53) 范围内，低 41 位保留主 ID。对外以十进制字符串传递账户选择 |
| `sid` | 每个登录会话独立生成。刷新 JWT、切换交易账户保持原 SID 与绝对截止时间 |
| `device_id` | 本次签发会话生成的随机标识，用于在设备列表中撤销指定会话。同一浏览器重新登录也可得到不同值 |
| `summary + source` | 历史成功签发会话时保存的浏览器和来源组合，用于下次登录的风险判断 |
| `security_version` | 用户安全状态版本。密码重置、验证器变更等操作推进版本，使绑定旧版本的挑战失效 |

通过 `GET/POST subaccounts` 查询或创建子账户，创建请求带 `Idempotency-Key`。用 `POST auth/refresh` 提交 `{"account_id":"目标交易ID"}` 切换。服务端检查归属和冻结状态。省略 ID 保持当前选择。客户端换用新 JWT 并重连私有 WebSocket，旧连接不会自动改为新账户。切换账户也不等于撤销旧 JWT。提现只允许主账户发起。

主子账户必须路由到相同 OMS 分片。Account、网关和 OMS 使用一致的 `OMS_SHARD_COUNT`。更改分片数量前核验既有 ID 归属。见 [services/account/src/directory.rs](../services/account/src/directory.rs) 和 [migrations/073_trading_directory.sql](../migrations/073_trading_directory.sql)。

## 3. 注册、验证邮箱和第一步登录

### 3.1 本地注册

1. `POST auth/register` 提交邮箱、密码和可选资料。登录名规范化为小写，允许 3–64 个 ASCII 字母、数字或 `._@-`。含 @ 的登录名必须与邮箱一致。
2. 建议每次注册使用独立的 `Idempotency-Key`。重试沿用该键和相同请求内容。重复请求返回已创建的 `account_id` 和 `replayed=true`，不会重发登录令牌。相同键换参数返回冲突。客户端丢失首次响应后可正常登录。
3. 用户、钱包、注册审计和初始会话共同提交。事务失败时不能留下半个账户。首次签发会话也会记录设备组合。
4. 普通新账户未验证邮箱时，交易权限为只读。登录后调用 `POST auth/email/verify/send`，再调用 `POST auth/email/verify/confirm` 提交六位验证码。验证成功后刷新 JWT 并重连私有 WebSocket。已有用户及显式开启赠金的测试账户有过渡例外，不能只用测试账号验证准入。

注册、Google 首次设密、改密和找回密码在所有环境要求至少 8 个 Unicode 字符，最多 128 个 UTF-8 字节，包含 ASCII 大写、小写、数字和标点各至少一项，拒绝常见弱密码及其大小写、数字与符号前后缀、常用字符替换变体。新密码采用 Argon2id（默认 19 MiB、2 轮、并行度 1，独立随机盐）。登录保留旧密码规则，PBKDF2-SHA256 或不足 72 字节的 bcrypt 密码验证成功后，在用户锁内核对原摘要再升级。bcrypt 的截断边界有歧义，达到或超过 72 字节须主动改密才能迁移。摘要升级不代替 MFA。密码计算放在阻塞任务池，每个进程最多并行 4 个，等待许可超过 2 秒返回忙。见 [services/account/src/identity.rs](../services/account/src/identity.rs)。

### 3.2 密码和 Google 两个入口

| 入口 | 校验与结果 |
|---|---|
| `POST auth/login` | 按登录名或邮箱查找，校验密码并在事务内复核用户状态。通过后进入统一 MFA 决策 |
| `POST auth/google/nonce` → `POST auth/google` | 取得 client_id、nonce、browser。Google 组件使用 client_id 和 nonce，页面保留 browser。提交 Google ID token 到 credential 字段并带回 browser |
| POST auth/google/password | 仅限已登录、邮箱已验证且未设置密码的 Google 用户。无需再次登录 Google。提交 new_password 和六位验证码。已绑定验证器时必须使用新的 totp，不能用恢复码或邮件码替代。未绑定时先向 POST auth/email/otp/send 提交 `{"action":"password_set"}`，再用 email_code 提交五分钟内有效的专用邮件码。成功后保留 Google 登录、验证器和当前会话，撤销其他会话，暂停提现至少 24 小时，并排队发送安全提醒。已有密码只能走改密或找回流程 |
| `POST auth/google/link/nonce` → `POST auth/google/link` | 已登录用户显式绑定。要求同一 SID、当前密码、同一邮箱及尚未绑定的 Google 身份。若已启用 TOTP，还须提供当前动态码，不能用恢复码代替 |

Google 登录仅接受已验证的 `@gmail.com`。服务端用 Google 公钥校验 RS256、签发方、受众、有效期、签发时间和主体等字段，核对并一次性消费 5 分钟有效的 nonce 与浏览器挑战。后续按 Google 的 `sub` 识别用户。

首次 Google 登录可创建已验证用户。如果同邮箱本地账户已存在且未绑定，返回 409，用户须先登录原账户再绑定。纯 Google 新用户可在安全中心的 Login password 一栏点击 Set password，直接输入两次新密码。已绑定验证器时输入新的动态码，未绑定时使用首次设密专用邮件码。无需再次登录 Google。Google 的 browser 随机值只服务于本次挑战，和长期设备记录分开。

实现见 [services/account/src/auth.rs](../services/account/src/auth.rs)、[services/account/src/google.rs](../services/account/src/google.rs)、[web-exchange/src/features/account/GoogleButton.tsx](../web-exchange/src/features/account/GoogleButton.tsx)。

### 3.3 注册邮箱如何完成验证

先区分三个角色。用户用 Google 登录时，Account 用 `GOOGLE_CLIENT_ID` 校验身份。平台用 Gmail 发信时，Account 用发件账号的应用专用密码登录 SMTP。用户在网页上输入的六位邮件码只用于验证收件邮箱。三种凭据不能互换。配置发件人见第 9.3 节。

普通邮箱注册后，用当前登录会话打开 `/verify-email` 或安全中心的邮箱验证入口。首次 Google 登录创建的账号已验证邮箱，可直接查看资料页的验证状态。

| 步骤 | 网页和私有网关 | Account 的处理 |
|---|---|---|
| 发送 | 点击 **Send code**，带 Bearer JWT 向 `POST /api/pri/v1/auth/email/verify/send` 提交 `{}` | 读取当前用户的未验证邮箱，客户端不能指定收件人。生成六位码，提交摘要和限频记录，再调用发信服务。成功返回 `{"sent":true}` |
| 确认 | 输入收到的最新验证码，点击 **Verify email**。向 `POST /api/pri/v1/auth/email/verify/confirm` 提交 `{"code":"012345"}`，用字符串保留前导零 | 核对用户、用途、邮箱、安全版本、有效期和摘要。在同一事务消费验证码、写入 `users.email_verified_at` 并记录 `email_verified` 审计。成功返回 `{"verified":true}` |
| 查看结果 | `GET /api/pri/v1/user/profile` 应返回 `email_verified=true` | Web 在活动会话中自动刷新 JWT。其他客户端也应刷新凭据并重连私有 WebSocket，避免沿用旧的只读权限 |

**重发与失败。** 注册验证码有效期 5 分钟。同一邮箱同一用途至少间隔 60 秒，同一邮箱各用途合计每小时最多 10 次，安全提醒另计。重发替换当前用途的旧码，旧码尚未过期时错误次数会延续。连续输错 5 次后，该用途锁定 15 分钟。服务先提交数据库事务再发信，投递超时也可能占用额度。不要连续点击重发。

注册验证使用 `verify`。首次设密、启用验证器、停用验证器和变更邮箱需要邮件码时，通过 `POST /api/pri/v1/auth/email/otp/send` 分别提交 action 为 `password_set`、`totp_confirm`、`totp_disable` 或 `email_change`。登录邮件码由 MFA 流程按需发出，找回密码另用 15 分钟重置令牌。各用途不能混用，具体触发条件见第 4 至 6 节。

实现见 [services/account/src/email.rs](../services/account/src/email.rs)、[web-exchange/src/features/account/VerifyEmail.tsx](../web-exchange/src/features/account/VerifyEmail.tsx) 和 [web-exchange/src/api/auth.ts](../web-exchange/src/api/auth.ts)。

## 4. 新设备判定与 MFA 登录

### 4.1 什么情况下算新设备

代码见 [services/account/src/sessions.rs](../services/account/src/sessions.rs) 和 [services/account/src/login_mfa.rs](../services/account/src/login_mfa.rs)。

- `summary` 取 User-Agent 去掉控制字符后的前 64 个字符。
- `source` 取网关传入的 X-Real-IP。IPv4 用完整地址，IPv6 用 /64 网段。缺失或无法解析时为空字符串。
- **新设备验证的判定条件为**邮箱已验证、已有至少一条历史组合、历史中找不到同一用户的相同 summary 和相同非空 source。空来源无法匹配已知组合。
- 第一次没有历史时跳过新设备邮件验证。已启用的 TOTP 仍然生效。成功签发会话后写入 `account_known_devices`。撤销某次会话只处理 SID，不删除设备历史。

例如，用户在家注册并验证邮箱，随后用同一浏览器在公司登录。IPv4 变化会触发新设备验证。已绑定验证器时使用动态码即可，未绑定时需要邮件码。回到家后原组合仍可命中。两台电脑若共享出口且浏览器标识前 64 个字符一致，可能命中同一组合。**这套判断不能证明使用者持有原设备**。需要独立验证因素时应启用 TOTP。

Nginx 应覆盖客户端提交的真实地址头。网关从访问控制组件提取客户端 IP，缺少该上下文时用直连对端地址，再写给 Account。上线前检查可信代理设置。若所有人都被识别为同一个代理地址，会削弱新设备识别。反之，登录两步间切换网络会使票据校验失败，需要重新登录。

### 4.2 第一阶段返回值与客户端动作

| 已启用 TOTP | 触发新设备验证 | 第一步结果 | 第二步请求字段 |
|---|---|---|---|
| 否 | 否 | 直接签发会话 | 无 |
| 否 | 是 | `factor=email` | `code` 填邮件码 |
| 是 | 否 | `factor=totp` | `code` 填动态码或一枚未使用的恢复码 |
| 是 | 是 | `factor=totp` | 六位动态码即可登录。提交恢复码会收到 `factor=totp_email`，需用同一票据再次提交恢复码和邮件码 |

```mermaid
sequenceDiagram
    participant U as Web 客户端
    participant G as pri-gateway
    participant A as account-service
    participant D as PostgreSQL
    participant M as 邮件服务
    U->>G: 密码或 Google 登录
    G->>A: 转发凭据和来源
    A->>D: 查用户、历史组合和 TOTP 状态
    alt 可直接登录
        A->>D: 写会话、设备、审计并提交
        A-->>G: token 和账户信息
        G-->>U: 登录成功
    else 需要 MFA
        A->>D: 保存票据摘要、版本、来源和时限并提交
        opt 新设备且未绑定验证器
            A->>M: 投递本次登录邮件码
        end
        A-->>G: kind=mfa、ticket、factor
        G-->>U: 显示要求的输入框
        U->>G: POST auth/login/mfa
        G->>A: ticket、code、可选 email_code
        A->>D: 锁定用户和有效票据，核对来源、版本和所需凭据
        opt 新设备首次提交恢复码
            A->>M: 发送邮件码
            A-->>G: 同一 ticket 和 totp_email
            G-->>U: 要求补充邮件码
            U->>G: 提交恢复码和邮件码
            G->>A: 同一 ticket、code 和 email_code
        end
        alt 全部通过
            A->>D: 消费票据，签发会话并提交
            A-->>G: token 和账户信息
            G-->>U: 登录成功
        else 失败
            A-->>G: 拒绝，不签发会话
            G-->>U: 提示重试或重新登录
        end
    end
```

收到 `kind=mfa` 后只在当前交互中保留 ticket。5 分钟内调用 `POST auth/login/mfa`。新设备使用恢复码时，第二次提交的组合验证请求示意如下，示例中的占位符均不可使用。

```json
{
  "ticket": "<本次挑战>",
  "code": "<一次性恢复码>",
  "email_code": "<本次登录邮件码>"
}
```

票据存摘要，绑定用户、安全版本、浏览器摘要和来源。邮件码绑定本次 ticket。组合验证先检查邮件码，再消费恢复码。切换回六位动态码时无需邮件码。成功时删除票据，签发会话并记录审计。邮件服务不可用时需要邮件的登录无法完成，不会自动降级。

### 4.3 哪种错误会锁什么

| 失败类型 | 计数范围 | 处理 |
|---|---|---|
| 密码校验失败 | 用户，15 分钟窗口 | 第 5 次失败锁 15 分钟。密码登录第一步成功后重置密码失败计数 |
| 登录邮件码错误 | 当前 MFA ticket | 5 次错误后该票据不可再用，重新发起登录。原票据最长存活 5 分钟 |
| TOTP 或允许恢复码的验证失败 | 用户的验证器记录，5 分钟窗口 | 第 5 次错误锁 15 分钟。换网关或换登录票据不会清零 |
| 通用邮箱验证码错误 | 用户及用途 | 第 5 次错误锁 15 分钟。一般验证码 5 分钟有效，找回密码使用独立的 15 分钟令牌 |

邮件验证码按地址和用途限制发送，同用途间隔 60 秒，每地址每小时最多 10 封。重新请求某用途的验证码不会让它适用于其他用途。通知偏好只影响提醒，不能关闭登录校验。


## 5. Google Authenticator 绑定与恢复

### 5.1 从未绑定到启用

用户进入 Web 安全中心的验证器设置。邮箱必须已验证。扫码使用的是交易所为该用户生成的 TOTP 种子，生成动态码时手机无需访问交易所或 Google。

仅用 Google 登录的用户无需设置本地密码。选择启用，向私有网关 POST auth/google/totp/nonce，提交 action=enroll，再用同一 Google 账户确认。挑战绑定会话、用途和浏览器，5 分钟有效。向 auth/totp/enroll 提交 google 对象，包含 credential 和 browser。服务核对签名、Google 身份、已验证邮箱和账户状态，生成种子。10 分钟内用原会话向 auth/totp/confirm 提交六位 code。启用后离线保存 10 个恢复码。重新申请会替换待确认种子。

停用与重置恢复码分别用 disable 和 regenerate 获取新挑战，向对应接口提交 google 对象和动态码。使用恢复码停用仍需邮件验证码，新设备用动态码登录无需邮件验证。已设密码的用户即使绑定了 Google，仍按下表操作。


| 顺序 | 接口 | 服务端状态与前端动作 |
|---|---|---|
| 1 | `POST auth/totp/enroll` | 登录会话提交 password。核对密码及邮箱验证状态，生成 20 字节随机种子，进入 10 分钟待确认状态。返回 seed 和 uri |
| 2 | 浏览器本地操作 | 用 uri 本地绘制二维码。用户用 Google Authenticator 扫码或手输 Base32 种子。不得使用第三方二维码生成服务 |
| 3 | `POST auth/email/otp/send` | 提交 `{"action":"totp_confirm"}`，向已验证邮箱发送专用验证码 |
| 4 | `POST auth/totp/confirm` | 提交 password、code 和 email_code。核对密码、专用邮件码和手机生成的动态码，事务内启用验证器并生成 10 个恢复码 |
| 5 | 保存恢复码 | 只在本次响应显示明文。提示用户分开离线保管。当前 SID 保留，其他会话撤销，暂停提现至少 24 小时 |

待确认时取消可调用 `DELETE auth/totp/pending`。重新 enroll 会替换尚未启用的种子，旧二维码失效。已启用时重复 enroll 返回冲突。**只扫码未确认不会启用 2FA**。关闭页面后不应从浏览器缓存恢复种子或二维码。

前端见 [web-exchange/src/features/account/EnrollSteps.tsx](../web-exchange/src/features/account/EnrollSteps.tsx)、[web-exchange/src/features/account/QrCode.tsx](../web-exchange/src/features/account/QrCode.tsx)、[web-exchange/src/features/account/TwoStep.tsx](../web-exchange/src/features/account/TwoStep.tsx)。

### 5.2 服务端如何验证动态码

[services/account/src/totp.rs](../services/account/src/totp.rs) 和 [migrations/070_account_mfa.sql](../migrations/070_account_mfa.sql) 定义以下行为。

- 标准 TOTP，发行方 LightningX，HMAC-SHA1，6 位，30 秒一步。前端将验证码作为字符串提交，保留开头的零。
- 服务端计算当前时间步及相邻前后各一步，优先匹配较新的时间步。只接受严格大于该用户 `last_step` 的步号。验证成功并提交后，同一步的动态码不能在另一网关、登录或敏感操作中再次使用。
- 例如刚确认绑定就立即修改安全设置，手机可能仍显示刚才的码。等它刷新后再提交。若手机时钟提前导致服务端已接受下一步，后续也须超过已记录步号。
- 服务器需要用种子重算动态码。种子以 AES-256-GCM 加密，用户 ID 作为附加认证数据。所有实例必须共享相同的版本化密钥环。数据库备份无法单独恢复验证器。
- 恢复码每组 10 枚，每枚 10 个字符。校验时去除连字符并转大写，数据库只保存与用户关联的带密钥摘要。使用时在事务中删除匹配记录。验证器锁定时恢复码也不能绕过锁定。

### 5.3 手机丢失、换机和恢复码不足

下表中涉及验证器停用和恢复码重置的当前密码，仅用 Google 登录的用户用对应操作的 Google 身份确认代替。

| 用户处境 | 处理方式 |
|---|---|
| 旧手机可用，准备换机 | 用当前密码和动态码调用 `POST auth/totp/disable`，再在新手机上按绑定流程确认。重新保存新恢复码。两次安全变更都会更新提现冷却 |
| 已登录，手机丢失 | 用 `POST auth/email/otp/send` 申请 `totp_disable` 邮件码，再向 `POST auth/totp/disable` 提交 password、code（恢复码）和 email_code |
| 已退出，手机丢失 | 登录时用一枚恢复码代替动态码。若触发新设备验证还需登录邮件码。登录后禁用验证器还要**另一枚**恢复码和禁用专用邮件码 |
| 手机可用，恢复码即将耗尽 | `GET auth/recovery-codes` 只查询剩余数量。用密码和当前动态码调用 `POST auth/recovery-codes/regenerate`，新组生成时旧组全部失效 |
| 动态码和恢复码均不可用 | 当前没有自助重置验证器的流程。人工身份核验和人工解绑没有在本版实现。管理员解冻也不能解除验证器 |

## 6. 找回密码、冻结与其他安全操作

### 6.1 找回密码

1. `POST auth/password/reset/request` 提交 email 或 username。接口成功表示请求已受理，不能据此确认账户存在或邮件已投递。后台只向符合条件的已验证邮箱投递。
2. 邮件中的重置令牌为 32 位十六进制字符串，15 分钟有效。与登录用六位邮件码分开。前端调用 `POST auth/password/reset/confirm`，提交 token、new_password。已启用验证器时还要在 code 中提供动态码或恢复码。
3. Account 在用户锁内核对令牌摘要、用途、当前邮箱、验证状态、有效期和安全版本。成功后更新密码、重置密码失败计数、撤销现有会话和密钥，原令牌不能再次使用。用户必须重新登录。
4. 变更密码和启用或禁用验证器都会把提现截止时间设为原截止时间与当前时间加 24 小时中的较晚者。OMS 在建立提现资金冻结前核对数据库状态。到期后仍需通过正常提现检查。

实现见 [services/account/src/email.rs](../services/account/src/email.rs)、[services/account/src/profile.rs](../services/account/src/profile.rs)、[libs/storage/src/pg/account_repository.rs](../libs/storage/src/pg/account_repository.rs)。

### 6.2 敏感操作对照表

下表中“动态码”仅在验证器已启用时要求。只有明确写出“或恢复码”的操作接受恢复码。普通受保护接口另外要求有效会话。

| 接口 | 额外凭据 | 成功后的影响 |
|---|---|---|
| `PATCH user/password` | 当前密码、动态码、新密码 | 撤销全部会话和密钥，提现冷却 24 小时 |
| `POST auth/email/change` | 密码、动态码，原邮箱已验证时另需 `email_change` 专用邮件码 | 两次变更至少间隔 24 小时。清除旧 Google 绑定、邮箱验证状态及旧邮件码，撤销会话和密钥。重新验证新邮箱 |
| `POST auth/freeze` | 密码、动态码 | 设置用户自冻标志，撤销全部会话和密钥 |
| `POST auth/unfreeze/request` → `POST auth/unfreeze/confirm` | 无需旧会话。密码、解冻专用邮件码、动态码或恢复码 | 只允许已有验证邮箱的自冻用户解除自冻。管理员冻结期间不可自助解冻，旧凭据不会复活 |
| `POST auth/logout` | 当前会话 | 只撤销当前 SID |
| `POST auth/sessions/revoke` | 密码、动态码和 device_id | 撤销指定会话 |
| `POST auth/sessions/revoke-others` | 密码、动态码 | 保留当前 SID，撤销其余会话 |
| `POST auth/logout-all` | 密码、动态码 | 所有会话及 API Key 一并撤销 |
| `POST api-keys` | 当前密码和六位动态码，所有权限均须先绑定验证器，不接受恢复码 | 创建绑定当前交易账户的密钥。只读账户不能创建 |
| `DELETE api-keys?key_id=…` | 主动撤销任意有效密钥需要六位动态码，不接受恢复码 | 禁用该密钥并传播撤销状态 |

**注意两个边界。** 启用或禁用 TOTP 会保留当前 SID，不自动撤销全部 API Key。换邮箱的 24 小时限制是变更间隔，与提现冷却是两个字段。自冻、管理员冻结也分别存储，解除其中一个不会清除另一个。

### 6.3 提醒、防钓鱼与地址簿

- `GET/PUT auth/notifications` 只允许关闭新地址和新设备登录提醒。历史中未出现过的地址和未出现过的组合分别判断，可能同时触发两种提醒。提醒按用户限频，每类 5 分钟内最多一次，每小时最多 10 封。待发内容保留一小时，发送后清除收件地址和防钓鱼码。
- 在 Web 的 Account → Security → Anti-phishing code 设置、修改或关闭防钓鱼码。使用 `GET/PUT /api/pri/v1/auth/anti-phishing`，写入携带 `Idempotency-Key`、当前密码及已启用的 TOTP。Google 用户尚无密码时先设置密码。短语去除首尾空白，最多 32 个 UTF-8 字节，不允许控制字符。关闭时明确提交空字符串。当前会话保留。
- [services/account/src/mail.rs](../services/account/src/mail.rs) 在投递前统一追加短语。已验证邮箱的登录、密码重置、敏感操作验证码和安全提醒均适用。初次验证和换邮箱时发往未验证地址的邮件不附加。已排队的提醒保留事件发生时的收件人和短语，修改后可能仍收到带旧码的在途邮件。短语仅供识别邮件，不能用作登录凭据，勿使用密码或恢复码。
- `GET/POST auth/withdrawal-addresses` 和 `DELETE auth/withdrawal-addresses/{id}` 管理地址簿。写操作携带幂等键。设置防钓鱼短语和新增地址要求密码与已启用的动态码。最多 50 个有效地址、200 条历史记录，新增地址有 24 小时等待期。
- 地址簿目前只提供管理能力。尚未实现按地址 ID 提现，直接输入地址的提现沿用原有校验。不能把地址簿等待期解读为所有提现均经过地址白名单。

见 [services/account/src/security.rs](../services/account/src/security.rs)、[services/account/src/notice.rs](../services/account/src/notice.rs)、[services/account/src/settings.rs](../services/account/src/settings.rs)。

## 7. 多网关会话、撤销传播与 API Key

### 7.1 三个有效期

| 对象 | 时间 | 如何更新 |
|---|---|---|
| 用户会话 | 创建后最长 12 小时 | 刷新 JWT 不延长绝对期限。到期重新登录 |
| 会话空闲窗口 | 30 分钟 | Account 的 authorize 校验且更新 last_seen。不能假定 WebSocket 心跳或每笔下单都会续期 |
| 会话 JWT | `EXCHANGE_JWT_ACCESS_TTL_SECS`、1800 秒和会话剩余时间三者取最短 | 在 JWT 有效期内调用 `POST auth/refresh`。未配置时会话 JWT 仍受 1800 秒上限约束 |

`GET auth/sessions` 返回仍有效的会话。Account 在授权事务内检查主用户状态、交易账户归属、安全版本和会话记录。检查代码见 [services/account/src/state.rs](../services/account/src/state.rs) 和 [libs/domain/src/user/user_service.rs](../libs/domain/src/user/user_service.rs)。

### 7.2 从网关 A 撤销网关 B 的连接

1. 用户在 A 撤销一个设备。Account 提交对应会话的 revoked_at。密钥撤销使用指纹，冻结使用用户状态。
2. 默认各网关后台约每秒从 PostgreSQL 刷新一次只读快照。配置 ACCOUNT_PROJECTION_CONFIG 时独立线程通过一条双向 gRPC 流按需订阅活跃用户及凭据，通过 ArcSwap 发布分片快照。授权 Redpanda 仅连接账户副本。快照检查包括主用户和当前交易账户的冻结状态、撤销的 SID、密钥指纹和已迁移用户的旧凭据限制。
3. B 的存量连接检查会移除凭据已过期或被撤销的连接。撤销传播有刷新和连接检查延迟，不承诺提交同一瞬间跨网关断开。快照年龄达到 5 秒时依赖该策略的鉴权拒绝放行。5 秒是快照新鲜度阈值，不能当作断开连接的硬时限。
4. 私有 WebSocket 每笔命令使用连接权限，开启 SDK 后每次命令在本地复核授权，后台还会断开已撤权的空闲连接。无需逐笔请求 Account、发送邮件或等待数据库校验 TOTP。**签名 REST 请求仍有数据库校验成本**，不能用 WebSocket 的处理方式估算其时延。

实现见 [services/pri-gateway/src/session_policy.rs](../services/pri-gateway/src/session_policy.rs)、[services/pri-gateway/src/subscriptions.rs](../services/pri-gateway/src/subscriptions.rs) 和 [services/pri-gateway/src/websocket.rs](../services/pri-gateway/src/websocket.rs)。

#### 按需授权流

```mermaid
sequenceDiagram
    participant W as 私有 WS
    participant G as pri-gateway
    participant A as Account 副本
    participant P as PostgreSQL
    W->>G: JWT 或 API Key 认证
    G->>A: 首次关注用户、主账户、SID 或密钥指纹
    A->>P: 同一快照读取提交版本和关注记录
    A-->>G: 订阅代次、版本、授权状态
    G->>G: 原子发布并复核凭据
    G-->>W: 认证结果
    P-->>A: 已提交变更（Redpanda 通知或轮询）
    A-->>G: 仅相关变更以及源端进度
    W->>G: 最后一个使用该凭据的连接退出
    G->>A: 退订不再使用的记录
```

网关引用计数以授权记录为单位，同一用户的不同凭据分别验证。重复连接共享用户记录。HTTP 不登记在线关系，启用 SDK 时独立查库。首次 WS 准入等待对应订阅代次已完整发布。每次只发一组订阅变更，传输分块不作为在线数上限。授权流断开时，Account 释放该流的关注集合，网关保留仍在线的本地引用。新流按当前集合重新查询，包括断线期间的撤权。增量版本跨度超过 2048 或有缺口时重取关注集合。没有用户级租约。配置与切换见 [docs/ops/account-operations.md](ops/account-operations.md)。

#### 后续需求：API Key 断线撤单（本次未启用）

计划允许用户选择在程序异常退出、所有相关交易连接消失后，撤销受保护的活动委托。当前只跟踪网关内授权引用，不能直接作为跨网关撤单信号。后续需明确按 Key 还是按交易账户保护、订单归属及重连等待时长。应跨网关汇总实际交易连接，由订单所属 OMS 执行。单条 WS 退出、授权流重连、Account 滚动升级、HTTP 请求结束均不能单独触发撤单。HTTP-only 客户端没有常驻连接，需另定存活信号。

### 7.3 程序化交易

使用会话 JWT 调用 `GET/POST/DELETE api-keys`。新密钥采用 Ed25519，客户端保管私钥，只上传标准 Base64 编码的 32 字节公钥。创建时带幂等键，可设置最多 20 个规范 IPv4 CIDR。密钥 180 天到期。旧机器人 HMAC 凭据走独立认证流程。

- read 用于获准的账户和交易读接口，trade 用于委托及条件单，transfer 用于划转。提现和账户管理要求用户会话。
- REST 签名原文依次为时间戳、大写方法、含查询串的原始路径、原始请求体，字段之间用 LF 分隔。空请求体仍保留末尾 LF。请求头为 X-Access-Key、X-Access-Timestamp、X-Access-Sign。时间戳必须是 UTC 的 RFC 3339 字符串，固定三位毫秒并以 Z 结尾，如 `2026-12-17T01:02:03.456Z`。允许 30 秒偏差。
- 多网关共享 `account_signatures` 防重放。重复同一签名会被拒绝。重试应更新签名时间，同时保留该业务接口要求的幂等键。签名防重放与业务幂等解决不同问题。
- WebSocket 用 `op=login` 和 api_key、timestamp、sign 登录，签名对象是 GET /api/pri/v1/ws 和空请求体。连接需 read，发单需 trade。

见 [services/account/src/keys.rs](../services/account/src/keys.rs) 和 [services/pri-gateway/src/signed.rs](../services/pri-gateway/src/signed.rs)。

## 8. 资料、合规和运营

用户通过 `GET/PATCH user/profile` 查询或修改资料，当前可修改姓名。通过 `POST kyc` 提交 full_name，状态从 NONE 变为 PENDING。此处实现了提交和内部审核状态管理，未连接证件识别或外部身份核验服务。

内部管理接口前缀为 `/internal/v1/account/`。网关与 Account 分别校验专用管理凭据。写请求携带幂等键和原因，操作者与结果记录在 `account_admin_changes`。公共 Nginx 不得转发该前缀。普通用户 JWT、交易 API Key 都不能取代管理凭据。

| 业务 | 内部路径与口径 |
|---|---|
| 用户查询与合规 | `users/{id}/status`、`users/{id}/accounts`、`users/{id}/kyc`、`users/{id}/freeze`。审核等级 0–9。冻结用户时撤销会话和密钥 |
| 持久化账户和系统身份 | `accounts/{id}` 查询已落库余额和时间。 `system-accounts` 管理不可登录的系统身份目录。创建目录项不会入金或改变结算去向 |
| 资金请求 | `fund-requests` 查询充值、提现或划转。充值表仅记录已入账数据，无法返回待处理充值 |
| 保险基金与佣金 | `insurance-ledger` 展示迁移时的期初余额和此后每个写库批次的净变动。 `commission-balances` 按保留的成交记录汇总净手续费，返回覆盖时间。没有独立的权威佣金钱包，余额字段为 null，不能按零处理 |
| 用户等级 | `accounts/{id}/tier` 及其 `pin`、`unpin`。取主子账户在配置的 1–366 个 UTC 自然日内的留存成交额，主钱包资产只算一次。任一启用门槛达标即参与取最高等级。手工指定覆盖计算结果。当前实际成交费率仍按合约执行 |

测试币是独立的开发功能。用户通过 `GET/POST test-coins` 查询或领取 USDT，POST 带空 JSON 对象和幂等键。OMS 以主钱包为单位串行核对额度和冷却，将钱包入账、资金审计及领取结果放在同一事务内。主子账户从不同网关重复同一操作只能入账一次。额度受限时返回 429 和下一次可领取时间。

见 [services/account/src/admin/mod.rs](../services/account/src/admin/mod.rs)、[services/account/src/admin/ledger.rs](../services/account/src/admin/ledger.rs)、[services/account/src/admin/tiers.rs](../services/account/src/admin/tiers.rs)、[services/oms/src/entry/rest/user/test_coins.rs](../services/oms/src/entry/rest/user/test_coins.rs)。

## 9. 数据库与生产部署

### 9.1 按顺序执行迁移

| 迁移文件 | 主要数据 |
|---|---|
| [migrations/068_account_identity.sql](../migrations/068_account_identity.sql) | 登录身份、用户安全版本、设备会话、幂等结果、撤销指纹 |
| [migrations/069_account_email.sql](../migrations/069_account_email.sql) | 邮箱验证时间、Google 绑定与挑战、邮件码摘要和发信限频 |
| [migrations/070_account_mfa.sql](../migrations/070_account_mfa.sql) | 加密种子、已接受时间步、恢复码摘要、历史设备和登录挑战 |
| [migrations/071_account_security.sql](../migrations/071_account_security.sql) | 邮箱验证要求、通知偏好、安全通知和地址簿 |
| [migrations/072_account_keys.sql](../migrations/072_account_keys.sql) | Ed25519 公钥、权限、来源限制、已使用签名 |
| [migrations/073_trading_directory.sql](../migrations/073_trading_directory.sql) | 交易账户归属及 ID 约束 |
| [migrations/074_account_admin.sql](../migrations/074_account_admin.sql) | 系统身份、管理变更和保险基金批次流水 |
| [migrations/075_account_tiers_coins.sql](../migrations/075_account_tiers_coins.sql) | 用户等级覆盖和测试币领取历史 |
| [migrations/077_account_security_upgrade.sql](../migrations/077_account_security_upgrade.sql) | 验证器密钥版本、Passkey、挑战和用户历史索引 |
| [migrations/076_google_totp.sql](../migrations/076_google_totp.sql) | 新增 `account_totp.pending_sid`，将 Google 待确认绑定限制在发起会话，启用后清空 |

### 9.2 配置和上线检查

| 配置 | 作用和检查方法 |
|---|---|
| `ACCOUNT_HOST`、`ACCOUNT_PORT`、`GATEWAY_ACCOUNT_URL` | 默认 Account 监听 127.0.0.1:4030。跨机部署只允许内网访问，检查每台网关都能访问对应服务 |
| `DATABASE_URL`、`EXCHANGE_JWT_SECRET` | 相关服务共享同一身份数据和签名配置。该密钥也参与操作指纹、恢复码和挑战摘要计算，不能只考虑旧 JWT 就直接更换 |
| `ACCOUNT_TOTP_KEY` | 所有 Account 副本共享 32 字节密钥，以 64 个小写十六进制字符注入。独立备份并限制读取权限。当前没有多版本种子解密，直接换密钥会使已绑定用户无法验证 |
| `GOOGLE_CLIENT_ID` | 使用 Web 客户端 ID，登记实际协议、域名和端口。验证前端能加载 Google 登录组件，Account 能取签名公钥 |
| `ACCOUNT_MAIL_CONFIG` | 账户服务的邮件 JSON 路径。Gmail、通用 SMTP 和 Resend 的凭据与启用流程见第 9.3 节 |
| `ACCOUNT_ADMIN_TOKEN`、`ACCOUNT_ADMIN_ACTOR` | 双端使用专用凭据，至少 32 字节。Account 配置正整数操作者 ID。每份凭据代表一位操作者 |
| `EXCHANGE_ENV=production` | 关闭 `ACCOUNT_DEMO_FUNDS`，不设置 `OMS_TEST_COINS` 和 `OMS_LEGACY_DEMO_FUNDS`。生产模式阻止两个 OMS 测试入金入口 |
| `ACCOUNT_TIER_RULES` | 可选等级规则。未配置时未计算等级。示例见 [services/account/README.md](../services/account/README.md) |

- 对外使用 HTTPS/WSS。检查代理真实来源、服务器时间同步、数据库迁移版本及跨实例密钥一致性。
- 不在日志、监控标签、工单或截图中记录密码、邮件码、重置令牌、JWT、Google 凭据、ticket、TOTP 种子、二维码、恢复码或私钥。排查时使用脱敏用户 ID、时间、网关实例、操作名和错误类别。
- Account 连接失败时私有网关可返回 502，超时可返回 504。需要的外部认证配置缺失时相关接口可返回 503。排障时先分清首步登录失败、挑战失效、邮件投递失败和连接撤销。
- 灾备恢复时同时验证身份库、TOTP 密钥、摘要密钥及撤销记录的一致性。若恢复到旧时间点，已消费的恢复码或已撤销的凭据可能回到旧状态。当前联测没有覆盖回档后的凭据处置，恢复对外登录前需单独核查。

### 9.3 配置 Gmail 发信

**准备发件账号。** 使用专门的发件邮箱，在 [Google 账号安全设置](https://myaccount.google.com/security) 开启两步验证。进入[应用专用密码](https://myaccount.google.com/apppasswords)，以 `LightningX` 为名称创建 16 位应用专用密码并安全保存。若没有该入口，检查组织策略、仅使用安全密钥的两步验证设置和高级保护计划。修改 Google 主密码会撤销原应用专用密码，需要重新生成并更新部署凭据。见 [Google 应用专用密码说明](https://support.google.com/accounts/answer/185833?hl=zh-Hans)。

**准备 JSON。** 将 [services/account/mail.example.json](../services/account/mail.example.json) 复制到仓库外、仅部署用户可读的位置。把下面两处邮箱替换为同一个发件地址。按 [Google SMTP 连接说明](https://developers.google.com/workspace/gmail/imap/imap-smtp) 使用 587 端口。当前实现强制 STARTTLS 并校验证书，不能只改成 465 端口。

```json
{
  "mail": {
    "provider": "smtp",
    "host": "smtp.gmail.com",
    "port": 587,
    "security": "starttls",
    "username": "yourname@gmail.com",
    "password_env": "ACCOUNT_SMTP_PASSWORD",
    "from": "LightningX <yourname@gmail.com>"
  }
}
```

`password_env` 填环境变量名。应用专用密码只注入账户服务进程，禁止写入 JSON、命令行、前端或日志。启用真实投递前先核对开发库里的收件人。服务启动后，后台任务会处理最近一小时仍待发送的安全提醒。SMTP 请求超时后重试可能产生重复提醒。

#### 本机使用已有启动器

在仓库根目录执行以下命令，替换两个绝对路径。第二个文件是本机部署提供的可信 Python 启动器，脚本会执行它。它必须提供环境字典 `env` 及 `act(name, mode)`，支持对 `account-service` 执行 `stop` 和 `start`。没有该启动器时使用下一节的部署方式。

```bash
ACCOUNT_MAIL_CONFIG=/absolute/path/mail.json \
ACCOUNT_OPS_PATH=/absolute/path/ops.py \
python3 scripts/enable-gmail.py
```

1. [scripts/enable-gmail.py](../scripts/enable-gmail.py) 检查上述 Gmail 参数和发件地址，要求变量名为 `ACCOUNT_SMTP_PASSWORD`。在终端隐藏输入应用专用密码，允许粘贴带分组空格的值。
2. 看到 `Gmail login OK` 表示脚本已完成加密连接和身份验证，尚未发送测试邮件。登录失败或未输入 `YES` 时，现有服务保持运行。
3. 确认后只重启账户服务，并检查 `http://127.0.0.1:4030/health`。启动或健康检查失败时，脚本尝试用启动器原配置重启。仅存在旧进程中的密码无法恢复。
4. 脚本不保存密码。以后重启要继续用 Gmail 时，重新运行脚本，或改由部署系统注入凭据。真实收件验收见第 10.2 节。

#### 由部署系统启动或切换到 Resend

在每个账户服务实例设置 `ACCOUNT_MAIL_CONFIG` 指向 JSON 文件，并通过部署系统注入所选服务的密钥。直接使用 SMTP 时，密码变量名取自 `password_env`。无需设置 `ACCOUNT_OPS_PATH`。修改配置后逐个重启账户服务，不需要重启网关、OMS 或撮合。

使用 Resend 时将 JSON 替换为 `{"mail":{"provider":"resend","from":"LightningX <security@example.com>"}}`，改用已验证域名并注入 `RESEND_API_KEY`。未设置 `ACCOUNT_MAIL_CONFIG` 时沿用 `ACCOUNT_MAIL_FROM` 和 `RESEND_API_KEY`。两者未配置时服务仍可启动，需要发信的接口不可用。

显式配置在启动时读取。文件不可读、配置格式错误或缺少必需密钥会阻止启动。服务只用选定的发信方式，投递失败不会自动切换。验证码、重置邮件和安全提醒共用 [services/account/src/mail.rs](../services/account/src/mail.rs)，提醒由 [services/account/src/notice.rs](../services/account/src/notice.rs) 异步投递。

## 10. 验收与排障

### 10.1 应回归的场景

| 场景 | 操作和预期 | 参考测试 |
|---|---|---|
| 双网关与会话隔离 | 确认两个不同端口及两个进程均存活。分别登录，在 A 撤销 B 的会话，B 的存量私有连接断开，A 保留 | [services/pri-gateway/tests/account.py](../services/pri-gateway/tests/account.py) |
| Gmail、邮件和密码 | 验证首次注册、同邮箱冲突、显式绑定、挑战重放、重置令牌过期和旧凭据失效 | [services/pri-gateway/tests/email_provider.py](../services/pri-gateway/tests/email_provider.py) |
| 新设备和 MFA | 交叉覆盖密码与 Google 登录、已知与陌生组合、开关 TOTP。分别验证过期、锁定、恢复码消费和禁用 | [services/pri-gateway/tests/second_factor.py](../services/pri-gateway/tests/second_factor.py) |
| 账户安全 | 检查自冻与管理冻结互不覆盖、变更邮箱、通知偏好、地址簿和提现冷却 | [services/pri-gateway/tests/security_settings.py](../services/pri-gateway/tests/security_settings.py) |
| API Key | 检查签名内容、权限、来源、跨网关重放和在线撤销 | [services/pri-gateway/tests/public_keys.py](../services/pri-gateway/tests/public_keys.py) |
| 主子账户和资金 | 切换账户并重连，核对交易流隔离、共享钱包及划转审计 | [services/pri-gateway/tests/trading_directory.py](../services/pri-gateway/tests/trading_directory.py) |
| 管理与测试币 | 核对并发领取幂等、成交后基金余额、事务回滚、等级与冻结 | [services/pri-gateway/tests/admin.py](../services/pri-gateway/tests/admin.py) |

### 10.2 邮箱验收与常见现象

使用自己控制的未验证测试邮箱，按第 3.3 节完成一轮真实验证。分别确认 SMTP 登录、账户服务健康、收件箱实际收到邮件、提交后资料显示已验证。发信接口返回成功只说明上游接受了请求。记录从点击发送到实际收件的时间，确认验证码仍在有效期内。可在网关 A 发码、网关 B 确认，再验证同一码不能重复使用。

| 现象 | 优先检查 |
|---|---|
| 脚本显示 Gmail 登录失败 | 核对发件账号、应用专用密码是否已撤销、587 出站网络和 TLS 证书。不要关闭证书验证 |
| 发码返回 503 | 检查实际账户进程是否加载配置、凭据是否随重启丢失，以及服务到邮件提供方的连接。新设备登录返回 `login_email_unavailable` 时先核对发信配置 |
| 发码返回 429 | 检查 60 秒间隔、每小时额度和该用途是否已锁定。发信超时后也可能需要等待 |
| 发码成功但收不到 | 核对当前账户的邮箱、垃圾邮件和上游退信记录。只排查脱敏信息，不索取验证码 |
| 确认返回 400 | 核对最新验证码、前导零、用途、过期时间及是否已使用。检查期间是否变更了邮箱或安全版本 |
| 每次登录都要求邮件码 | 来源是否为空、代理是否变化、IPv4 出口或 User-Agent 前 64 个字符是否改变。不要通过关闭提醒尝试取消 MFA |
| 验证器显示正确但提交失败 | 是否重复使用同一步，手机与服务器是否对时，是否误扫旧的待确认二维码，是否处于锁定期，多副本密钥是否一致 |
| 只在切换网关后失败 | 对比两台网关解析得到的 source、转发的 User-Agent、身份数据库、JWT 签名配置和后端密钥 |
| 邮箱已验证但仍无法发单 | 刷新 JWT 后重新建立私有 WebSocket，检查选择的交易账户、主子冻结状态和撤销快照新鲜度 |
| 能登录却不能提现 | 检查是否选择主账户、是否处于密码或验证器变更后的冷却期，以及独立的提现风控 |

### 10.3 已验证范围

`50ecf825` 的历史隔离联调使用两个真实 pri-gateway 进程，连接 Account、OMS、撮合、pg-writer 等服务。Google 签名密钥和邮件投递使用测试替身。四笔真实测试成交生成八条双方成交记录，净手续费和保险基金余额均为 24,000,000 原子单位，即 0.24 USDT。回滚后流水与回滚前一致。这也说明测试应以成交后的实际余额为起点。

邮件改动 `eac02167` 在隔离 SMTP 环境验证了 STARTTLS、认证、发码和跨网关确认，同时验证了拒绝明文和不可信证书。脚本 `cb4aca5d` 的测试见 [scripts/test_enable_gmail.py](../scripts/test_enable_gmail.py)，使用模拟 SMTP。服务端邮箱验证回归见 [services/pri-gateway/tests/email_provider.py](../services/pri-gateway/tests/email_provider.py)。

本次文档核对不代表已完成真实手机扫码、Google 生产登录、真实邮件送达、生产 Nginx 分流或灾备恢复演练。上线前应在授权的预发布环境对这些路径分别验收。

## 敏感操作与 Passkey

[services/account/src/step_up.rs](../services/account/src/step_up.rs) 按操作统一检查密码、动态码、恢复码和专用邮箱码。新增操作应显式选择策略，处理器仍负责锁定本人、核对操作凭据和写入审计。创建 API Key 需要密码和动态码，吊销需要动态码。恢复码不能替代这两项的动态码。首次设密和增删 Passkey 在已启用验证器时要求动态码，未启用时要求对应用途的邮箱码。

为全部副本设置相同的 `ACCOUNT_WEBAUTHN_ORIGIN`，填写浏览器实际访问的 HTTPS 来源，例如 `https://trade.example.com`。本地可用 `http://localhost:5174`。一次部署只接受一个来源，主机名是 RP ID。未配置时关闭注册和登录，可查询或删除已有凭据。浏览器需要支持 WebAuthn JSON 接口。

- 在安全中心管理 Passkey。账户先验证邮箱。用 `POST /api/pri/v1/auth/passkeys/register/start` 取得挑战，再将浏览器创建的可发现凭据、ticket 和 code 送至同路径的 `finish`。绑定当前会话及安全版本。增删成功时撤销其他会话、暂停提现 24 小时。
- 登录使用 `POST /api/pri/v1/auth/passkeys/login/start` 和对应的 `finish`，校验签名、用户验证标志、凭据归属及计数。挑战保存在共享 PostgreSQL，限时 2 分钟，绑定来源和浏览器。签名通过后仍走已有登录检查与 MFA。管理使用 `GET` 和 `DELETE /api/pri/v1/auth/passkeys`。
- 在 `/account/security/history` 查看自己的登录结果和安全操作。接口 `GET /api/pri/v1/auth/history?before=<id>` 按 ID 倒序每页最多 50 条，第一页省略 before。仅返回允许的事件、时间及已记录的 IP 和浏览器，不返回原始审计详情。无法归属到用户的请求不展示。

## 密钥轮换与升级顺序

先顺序应用迁移至 085，再升级全部账户副本。旧程序不能验证 Argon2id，切换写入后不可直接回滚到仅认识旧摘要的程序。升级前备份数据库及独立密钥，确保所有登录入口使用支持新摘要的实例。更新 pri-gateway、Nginx 私有路由和 web-exchange 后再开放 Passkey。

1. 原有 `ACCOUNT_TOTP_KEY` 默认对应版本 1。为新版本生成独立的 32 字节随机密钥，以 64 位小写十六进制通过密钥管理系统注入 `ACCOUNT_TOTP_KEY_2`。不要覆盖旧版本。
2. `ACCOUNT_TOTP_CONFIG` 指向私有 JSON 文件。先在每个副本配置 `{"active":1,"keys":{"1":"ACCOUNT_TOTP_KEY","2":"ACCOUNT_TOTP_KEY_2"}}`，确认每台的版本和密钥一致后，再将 active 改为 2 并滚动重启。启动时每个已有版本抽取一条密文验证。
3. 后台每批最多重加密 100 行，跳过已锁行，只更新密文和版本。用户无需重新扫码。检查 `account_totp_rotation_pending` 和 `SELECT key_version,count(*) FROM account_totp GROUP BY key_version`。全部副本切换、旧版本归零后才可从在线配置移除旧密钥。备份保留期内仍需保管对应历史密钥。若失败，恢复正确的密钥环并重启，不可手改数据库版本。

## 邮件可观测性与本地捕获

Prometheus 使用 job 名 `account-service` 抓取各副本内网 `/metrics`。在 rule_files 加载 [ops/alerts/exchange_alerts.yml](../ops/alerts/exchange_alerts.yml)，由 Alertmanager 处理 warning 和 page。不要经公网转发指标。失败、过期、配置不可用、积压、限频和密钥轮换失败分别告警。sent 只表示服务商接受或本地写入成功，不能确认进收件箱。限频计数反映应用拦截，供应商拒绝计入投递失败。队列指标只覆盖异步安全通知，多副本共享队列时取最大值，不能求和。

开发或自动化测试可设置 `EXCHANGE_ENV=test` 或 `development`，用 `mktemp -d` 创建独立的 0700 目录。让 `ACCOUNT_MAIL_CONFIG` 指向 `{"mail":{"provider":"capture","directory":"/absolute/private/test-directory"}}`。服务只写 0600 的 JSON 文件，含 to、subject 和 text，不连接邮件服务。文件包含真实可用的测试验证码，只连接隔离测试库，测试后删除目录。未显式选择开发或测试环境时拒绝启动此模式。

## 账户多网关部署与运维

顺序执行 078（过期索引）、079（邮件投递）、080（登录分析索引）、081（Passkey 名称）、082（授权变更）、083（维护状态）、084（安全事件分区）、085（默认分区整理和归档任务状态）。以下以 CONFIG 结尾的变量均指向 JSON 文件。先部署能发送凭据的网关，再切换账户服务，最后升级前端。网关身份凭据用于账户 HTTP 转发与授权 gRPC 同步，无需改动 OMS 或撮合。

### 网关身份

- 账户实例设置 ACCOUNT_GATEWAY_CONFIG，例如 `{"7":"ACCOUNT_GW7","8":"ACCOUNT_GW8"}`。在账户进程中分别注入两个不同的随机 32 字节密钥，编码为 64 个十六进制字符。不要把值写入配置仓库或访问日志。
- 每个 pri-gateway 设置 GATEWAY_ID 及其自己的 GATEWAY_ACCOUNT_TOKEN，后者与对应的账户进程变量逐字符相同。只向本机回环地址允许 HTTP，跨机 GATEWAY_ACCOUNT_URL 必须使用 HTTPS，由内网 TLS 代理转至同机账户进程。禁止公网访问内部入口、健康和指标端点。
- 除 /health、/metrics 外，账户服务检查网关身份，缺失或错误返回 403。密钥为可复用凭据，独立于用户登录和管理员授权。轮换时可用新 ID 加入信任表、重启加载、切流后再撤销旧 ID。仅 EXCHANGE_ENV 为 development 或 test 且账户监听回环地址时可以不配置认证。
- 内部管理路径统一为 pri-gateway 的 `/internal/v1/account`，两端配置 ACCOUNT_ADMIN_TOKEN，账户端配置 ACCOUNT_ADMIN_ACTOR。管理员使用 Bearer 凭据，禁止向普通用户或浏览器暴露。

### 数据保留与邮件排查

ACCOUNT_RETENTION_CONFIG 默认 `{"interval_seconds":60,"batch":2000,"session_days":30}`。按表短事务清理，跳过已锁行。满批后 100 ms 继续。管理员 POST /retention/run 执行一轮并返回各表清理数。会话过期后保留 30 天，邮件限频记录保留 1 小时，投递元数据保留 30 天。过期登录票据、挑战、签名、验证码和未启用的验证器临时数据按失效时间清理，保留仍在锁定期的记录。已发布授权变更保留 1 小时，未发布变更最长保留 7 天。新增账户安全事件按 UTC 日分区，account_event_history 联合读取旧审计表与新表。已知设备和未归档审计仍会增长。导出有用户主体的审计行时，在受限目录按 UTC 日期执行，妥善保护导出的 IP 和详情。此命令不删除数据。

```sh
umask 077
psql -X -q -v ON_ERROR_STOP=1 -v day=2026-12-17 -f scripts/export-account-audit.sql > account-2026-12-17.csv
```

管理员 GET /users/{uid}/mail 查看最近 50 条尝试，以最末 id 作为 before 翻页，pending 独立展示最近 50 条待投递通知。accepted 表示服务商接受，不能据此断定进入收件箱。captured 表示本地捕获，failed 表示失败，expired 表示超时。接口不返回邮箱、正文、验证码或防钓鱼码。POST /mail/{notice_id}/retry 只提前调度一小时内已失败且仍在等待重试的安全通知，尝试不足 60 次才允许。重复请求或不符合条件返回 409。验证码须由用户重新申请。

### 密码和设备

ACCOUNT_ARGON2_CONFIG 默认 `{"memory_kib":19456,"iterations":2,"parallelism":1,"slots":4,"wait_ms":2000}`。slots 限制单进程同时执行的哈希数，wait_ms 限制等待槽位的时间。登录成功后，仅在三个成本参数均不下降且至少一项提高时更新原 Argon2id 摘要。容量测量见 [docs/account_argon2_benchmark.md](account_argon2_benchmark.md)。

安全历史在登录时记录新地址、新地址与浏览器组合、最近 15 分钟至少三次失败。标记供用户判断，共享出口、网络切换也会影响识别。Passkey 注册可传 name，修改名称用 PATCH /api/pri/v1/auth/passkeys，传字符串 id 和 name（最多 64 字符）。只允许修改本人的显示名称。列表显示创建时间和最后使用时间，空值显示从未使用。

### 计划维护

ACCOUNT_MAINTENANCE_CONFIG 可设置稳定实例 ID 和首次启动状态 `{"instance_id":"account-a","paused":true}`，默认开放。逐个实例 POST /maintenance 设置 paused，GET /maintenance 核对 pid、paused 和 in_flight，等待所有受控请求排空再升级。期间新登录、注册和普通写操作返回 503 account_maintenance，允许查询、退出、撤销会话、删除 API Key、自助冻结。后台投递和清理仍运行，不能据此认定数据库已停写。恢复时逐个 POST `{"paused":false}` 并检查查询和登录。配置稳定实例 ID 后重启恢复数据库保存的模式。未配置时仅进程内有效。授权同步、凭据轮换、滚动升级和归档步骤见 [docs/ops/account-operations.md](ops/account-operations.md)。
