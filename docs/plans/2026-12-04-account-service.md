# 账户服务实现计划：登录、资料类接口移出 OMS

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 新建 `services/account`，承接 OMS 里只读写 PG、不碰 OMS 内存状态的用户接口（登录注册、资料、实名、改密码、吊销令牌）。

**Architecture:** 新服务是一个只连 PG 和 Redis 的 axum 进程，业务逻辑复用 `lightning_domain::user::user_service`。前端和反向代理按路径把这些接口转给它。OMS 里的同名接口这次不删（与行情接口同样的原因：`legacy/exchange-server` 的去留未定），只在 OMS 的 WebSocket 登录处补上余额加载，使 OMS 不再依赖「用户先在 OMS 上登录过」。

**Tech Stack:** Rust 2024、axum 0.7、tokio、sqlx 0.8、redis、bcrypt（均为工作区已有依赖）。

**Spec:** 本文件「设计」一节。来自 2026-12-04 与用户的对话：用户选定方案 A（新建服务）；第二类接口（余额、充提、强平、运行配置）留在 OMS。

## 第 2 版修订（独立评审之后）

以下各条覆盖正文中与之冲突的内容。

1. **吊销、解除吊销两个管理接口不搬。** 这次的转发方案不会有任何流量到达账户服务的 `/api/admin/*`；没有 Redis 时在账户服务上吊销还会返回成功却不影响 OMS。账户服务只**读取**吊销名单。移入的接口因此是 7 个。Review Focus 第 5 条和 `admin_needs_token` 测试作废。
2. **端口默认 `4030`**（`4020` 已被压测脚本用作行情端口）。
3. **Redis 默认值与 OMS 一致**：`REDIS_URL` 未设置时用 `redis://127.0.0.1:6379/0`，设为空串才是不用 Redis。
4. **吊销名单**：监听端口之前先同步刷新一次（1 秒超时）；之后每 `ACCOUNT_REVOCATION_REFRESH_SECS` 秒刷新，连接失败则下一轮重连（照 `services/pri-gateway/src/revocation.rs`）。测试增加一个需要 Redis 的场景（无 Redis 时打印 `skip: no Redis`）：直接 `SADD auth:revoked <id>`，2 秒内该用户取资料 401；`SREM` 后恢复 200。
5. **任务 1 扩大**：拆分形态的会话建立（`gateway_link.rs`）也要检查风控账户；新增不覆盖已有余额的加载函数 `load_account_if_absent`，三处都用它，避免第二个连接登录时用 PG 的旧值盖掉内存里已冻结的资金。已实现。
6. **不执行迁移**（与 `lightning-data` 一致），测试自己调用 `db::run_migrations`。
7. **启动时调用一次 `user_service::verify_token("")`**，让密钥配置错误在启动时暴露而不是第一个请求时。
8. **加上与 OMS 相同的 `CorsLayer`**（任意来源、方法、请求头）。
9. **配置表补充**：`OMS_SHARD_COUNT` / `COUNTER_SHARD_COUNT`（登录响应里的 `counter_shard_id` 由它算出，必须与 OMS 相同）、`EXCHANGE_JWT_ACCESS_TTL_SECS`、`EXCHANGE_JWT_SECRET_FILE`、`EXCHANGE_ENV`。
10. **任务 2**：`bcrypt::verify` 返回错误与返回 `false` 都映射为 `WrongCurrent`（401）；`Hash` 只用于给新密码做哈希失败。
11. **测试**：文件放 `test-suite/tests/account_service/account_service.rs`（避免与已有的 `tests/accounts/` 混淆）；清理顺序 `accounts` → `audit_log` → `users`；启动子进程时 `env_remove` 掉 `EXCHANGE_JWT_SECRET_FILE`、`EXCHANGE_ENV`、`OMS_SHARD_COUNT`、`COUNTER_SHARD_COUNT`；测试进程内不自己签令牌、不调用 `is_revoked`（它们是进程内的全局状态）。
12. **88 上的检查只断言「被接受 / 被拒绝」**，不断言拒绝文案（旧二进制的实际拒绝原因是风控账户不存在，不是余额不足）。任务 2 之后在 88 上重跑一遍已有的 OMS 集成测试。
13. `Cargo.lock` 随任务 3 一起提交（`service_bin::path` 用 `--locked` 构建）。

评审指出、本计划不处理的既有问题：前端发送 `fullName` 而服务端要 `full_name`（改资料静默无效、提交实名 422）；前端读 `err.message` 而服务端给 `error`；管理令牌比较不是常数时间；改密码后不吊销旧令牌、不写审计；充提接口清掉余额缓存后只走 WebSocket 的用户要等下一次 REST 请求才重新加载。

## 设计

### 范围

移入新服务（路径、请求、响应、状态码与 OMS 现状一致，差异见下）：

| 方法 路径 | 鉴权 | OMS 中的处理函数 |
|---|---|---|
| `POST /api/auth/register` | 无 | `handle_register` |
| `POST /api/auth/login` | 无 | `handle_login` |
| `POST /api/auth/refresh` | 用户令牌 | `handle_refresh` |
| `GET /api/user/profile` | 用户令牌 | `handle_get_profile` |
| `PATCH /api/user/profile` | 用户令牌 | `handle_update_profile` |
| `POST /api/kyc` | 用户令牌 | `handle_submit_kyc` |
| `PATCH /api/user/password` | 用户令牌 | `handle_change_password` |
| `POST /api/admin/revoke` | `EXCHANGE_ADMIN_TOKEN` | `handle_admin_revoke` |
| `POST /api/admin/unrevoke` | `EXCHANGE_ADMIN_TOKEN` | `handle_admin_unrevoke` |
| `GET /health` | 无 | 新增，`{"status":"ok","service":"account-service"}` |

与 OMS 现状的差异（有意为之）：

1. 不做「用户是否属于本柜台分片」的检查（OMS 返回 421 的那条路）。账户服务不分片。
2. 注册、登录后不加载 OMS 的余额缓存和风控账户（那是 OMS 的内存）。由任务 1 在 OMS 侧补齐。
3. 鉴权只认 `Authorization: Bearer`，不认私有网关注入的 `Principal`（账户服务不在私有网关后面）。

不移（留在 OMS）：

- `GET /api/withdrawals`：与 `POST /api/withdrawals`（要动余额缓存）同路径，边缘代理按路径分不开。
- `/internal/withdrawal-owner/:id`：私有网关路由用。
- `/api/seed-demo`：会写 `orders`，只用于演示。
- 第二类接口全部。

### OMS 对「先登录」的隐含依赖

OMS 的 `handle_register`、`handle_login` 会调用 `warm_account_cache_for`，把用户余额装进内存并初始化风控账户。其他已有的加载点：

- REST 下单：`services/oms/src/entry/rest/trading/orders.rs:335`（缺则加载）。
- 拆分形态的网关会话建立：`services/oms/src/gateway_link.rs:558`（缺则加载）。
- **旧柜台形态的 WebSocket 登录没有加载**：`services/oms/src/entry/ws/trading/commands.rs` 的 `ClientMsg::Auth` 和 `ClientMsg::ApiKeyAuth`。

所以登录改走账户服务后，OMS 启动之后才注册的用户如果只用 WebSocket 下单，会因为内存里没有余额被拒。任务 1 在这两个分支补上「缺则加载」。

### 代码归属

OMS 的处理函数这次保留，所以资料、实名、改密码里的 SQL 会暂时存在两份。为避免两份逻辑走样，把这些 SQL 和校验移进 `lightning_domain::user::user_service`，OMS 和账户服务都调用它（任务 2）。处理函数本身（取令牌、拼响应）很薄，各写各的。

### 配置

| 环境变量 | 默认 | 说明 |
|---|---|---|
| `ACCOUNT_PORT` | `4020` | 监听端口 |
| `DATABASE_URL` | 与其他服务相同的默认值 | PG |
| `REDIS_URL` | 未设置或空 = 不用 Redis | 吊销名单。无 Redis 时吊销只在本进程内存生效，启动时打一条警告 |
| `ACCOUNT_REVOCATION_REFRESH_SECS` | `30` | 从 Redis 刷新吊销名单的周期 |
| `EXCHANGE_JWT_SECRET`、`EXCHANGE_ADMIN_TOKEN` | — | 与 OMS 相同，由 `user_service` 和管理接口读取 |

启动时执行 `db::run_migrations`（与 `kline-service` 相同）。

## Global Constraints

- 回复、注释、提交信息只用英文或简体中文。
- 提交格式 `type(scope): message`，结尾 `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`。
- 不引入新的第三方依赖。
- 工作目录 `/Users/alphawu/.codex/worktrees/cbd1/matching`，分支 `refactor/workspace-layout`，`CARGO_TARGET_DIR=/private/tmp/m1-matching-cargo-build`。
- 任务 2 是「只移动」：OMS 四个处理函数的对外行为（状态码、响应体、错误文案）不得变化。
- 工作区编译警告不得增加。
- 本机 PG 测试容器 `m1-test-pg` 在运行时集成测试才真正执行；没有 PG 时测试打印 `skip: no PG` 并通过。提交前必须在有 PG 的情况下跑过。
- 只提交到本地分支。

## Review Focus

1. **OMS 启动后才注册的用户只走 WebSocket 下单**：登录后第一笔下单不得因内存里没有余额被拒。→ 任务 1。
2. **被吊销的用户**：账户服务的所有带令牌接口返回 401 `token revoked`；在 OMS 上吊销后 30 秒内账户服务生效（经 Redis）。→ 任务 3 `revoked_user_is_rejected`。
3. **改密码**：旧密码错 401；新密码短于 8 位 400；成功后旧密码不能登录、新密码能登录。→ 任务 3 `password_change_roundtrip`。
4. **重复注册同一邮箱**：409。→ 任务 3 `duplicate_email_is_conflict`。
5. **管理令牌未配置或短于 32 字节**：吊销接口 401（管理接口整体关闭）。→ 任务 3 `admin_needs_token`。

---

## 文件结构

```text
services/account/
  Cargo.toml                 # lightning-account；bin account-service
  src/main.rs                # 启动：连库、迁移、吊销刷新、监听
  src/state.rs               # AppState { db, redis }；auth_claims；admin_authorized
  src/auth.rs                # register / login / refresh
  src/profile.rs             # profile get/patch、kyc、password
  src/admin.rs               # revoke / unrevoke
  src/revocation.rs          # 周期性从 Redis 刷新吊销名单
libs/domain/src/user/user_service.rs      # 改：新增资料类函数
services/oms/src/entry/rest/user/profile.rs   # 改：调用 user_service
services/oms/src/entry/ws/trading/commands.rs # 改：登录时缺则加载
test-suite/tests/account/account_service.rs   # 新：集成测试
test-suite/Cargo.toml、Cargo.toml（workspace members / default-members / 依赖别名）
scripts/dev.sh                             # 改：多一个窗口
```

---

### Task 1: OMS 的 WebSocket 登录补上余额加载

**Files:**
- Modify: `services/oms/src/entry/ws/trading/commands.rs`（`ClientMsg::Auth`、`ClientMsg::ApiKeyAuth` 成功分支）

**Interfaces:**
- Consumes: `crate::entry::rest::warm_account_cache_for(&AppState, i64)`（已存在，`pub(crate)`）。

- [ ] **Step 1:** 在两个分支里，`session.user_id = Some(uid)` 之前加入：用户属于本柜台（`lightning_domain::counter_shard::is_user_owned_by_desk(uid, state.desk_id)`）且 `!state.account_cache.contains_key(&uid) || !state.risk_engine.accounts.contains_key(&uid)` 时 `warm_account_cache_for(state, uid).await`。条件与 `orders.rs:335` 一致。已加载的用户不产生任何额外开销（两次内存查表）。
- [ ] **Step 2: 验证方式。** 这两个分支需要完整的 `AppState` 和 Aeron，仓库里没有它的单元测试构造器，本机也没有 Aeron 驱动（依赖 Aeron 的集成测试在本机会被跳过，等于没有验证）。因此：
  1. 代码评审逐行核对两个分支的条件与 `orders.rs:335` 一致；
  2. 在 88 上用真实服务验证（任务 4 Step 1）：通过**账户服务**注册一个新用户，只用 WebSocket 连接柜台、登录、下一笔限价单，断言被接受而不是余额不足。
- [ ] **Step 3:** `cargo test -p lightning-oms --lib` 通过，`cargo check --workspace --all-targets` 警告不变。
- [ ] **Step 4: Commit** `fix(oms): load balances on WebSocket login when missing`

---

### Task 2: 资料类逻辑移进 `user_service`

**Files:**
- Modify: `libs/domain/src/user/user_service.rs`
- Modify: `services/oms/src/entry/rest/user/profile.rs`

**Interfaces:**
- Produces（均在 `lightning_domain::user::user_service`）：

  ```rust
  pub async fn get_profile(pool: &PgPool, user_id: i64) -> Result<Option<User>, sqlx::Error>;
  pub async fn update_profile(pool: &PgPool, user_id: i64, full_name: Option<&str>) -> Result<Option<User>, sqlx::Error>;

  pub enum KycError { NameRequired, AlreadySubmitted, Db(sqlx::Error) }
  /// 成功返回更新后的用户（kyc_status = 'PENDING'）
  pub async fn submit_kyc(pool: &PgPool, user_id: i64, full_name: &str) -> Result<User, KycError>;

  pub enum PasswordError { TooShort, UserNotFound, WrongCurrent, Hash(String), Db(sqlx::Error) }
  pub async fn change_password(pool: &PgPool, user_id: i64, current: &str, new: &str) -> Result<(), PasswordError>;

  impl KycError      { pub fn status_and_message(&self) -> (u16, String) }
  impl PasswordError { pub fn status_and_message(&self) -> (u16, String) }
  ```

  `status_and_message` 给出与 OMS 现状逐字相同的状态码和文案：

  | 错误 | 状态 | 文案 |
  |---|---|---|
  | `KycError::NameRequired` | 400 | `full_name required` |
  | `KycError::AlreadySubmitted` | 400 | `KYC already submitted or user not found` |
  | `PasswordError::TooShort` | 400 | `new_password must be at least 8 characters` |
  | `PasswordError::UserNotFound` | 404 | `User not found` |
  | `PasswordError::WrongCurrent` | 401 | `Current password is incorrect` |
  | `Hash(e)` / `Db(e)` | 500 | `e` 的文本 |

  校验顺序保持 OMS 现状：改密码先查长度、再取用户、再验旧密码。

- [ ] **Step 1: 写失败的测试**（`libs/domain/src/user/` 下现有测试的位置；需要 PG 的测试照仓库惯例无 PG 时跳过）：

  ```rust
  #[test] fn error_mapping_matches_the_rest_contract() { /* 上表六行逐一断言 */ }
  #[tokio::test] async fn kyc_rejects_blank_name_without_touching_db() { /* "  " => NameRequired；用一个连不上的 lazy pool 证明没有访问库 */ }
  #[tokio::test] async fn password_too_short_is_checked_first() { /* 同上，lazy pool */ }
  ```

- [ ] **Step 2: 运行确认失败** → **Step 3: 实现**，SQL 从 `profile.rs` 原样搬来 → **Step 4:** OMS 的四个处理函数改为调用它们（鉴权、分片检查、响应拼装留在 OMS）。
- [ ] **Step 5:** `cargo test -p lightning-domain && cargo test -p lightning-oms --lib`，全部通过；`cargo check --workspace --all-targets` 警告不变。
- [ ] **Step 6: Commit** `refactor(domain): move profile, KYC and password logic into user_service`

---

### Task 3: 账户服务

**Files:** 见「文件结构」。根 `Cargo.toml`：`members` 和 `default-members` 加 `services/account`。

**Interfaces:**
- Consumes: 任务 2 的函数；`user_service::{register, login, refresh_token, verify_token, is_revoked, revoke_user, unrevoke_user, refresh_revocations, audit}`。
- Produces:

  ```rust
  // state.rs
  #[derive(Clone)] pub(crate) struct AppState { pub db: Arc<PgPool>, pub redis: Option<redis::aio::MultiplexedConnection> }
  /// Bearer 令牌 -> Claims；缺失 401 "Missing token"；无效 401 <错误文本>；已吊销 401 "token revoked"
  pub(crate) fn auth_claims(headers: &HeaderMap) -> Result<user_service::Claims, Response>;
  /// EXCHANGE_ADMIN_TOKEN 已配置、长度 >= 32 且与 Bearer 相同
  pub(crate) fn admin_authorized(headers: &HeaderMap) -> bool;
  // main.rs
  fn router(state: AppState) -> Router;
  ```

- 响应体与 OMS 现状相同：注册 201 + `AuthResponse`，重复邮箱 409，其他注册错误 400；登录 200 / 401；刷新 200 `{"token"}`；资料 200 用户对象 / 404；实名 200 `{"kyc_status","message":"KYC submitted, pending review"}`；改密码 200 `{"message":"Password updated"}`；吊销 200 `{"revoked":id}` / `{"unrevoked":id}`（以 OMS 的 `handle_admin_unrevoke` 实际返回为准）；未授权 401 `{"error":"unauthorized"}`。审计日志（`user_service::audit`）的事件名与 OMS 相同。

- [ ] **Step 1: 写失败的集成测试** `test-suite/tests/account/account_service.rs`（`[[test]] name = "account_service"`）。启动 `service_bin::path("account-service")`，环境 `DATABASE_URL`、`ACCOUNT_PORT=14920`、`EXCHANGE_JWT_SECRET`（64 字符）、`EXCHANGE_ADMIN_TOKEN`（64 字符）、`REDIS_URL=""`；无 PG 跳过；每个场景用 `Uuid` 生成的邮箱，结束时删除这些用户。一个 `#[tokio::test]` 顺序执行：

  ```text
  register_login_refresh      注册 201 且有 token；同密码登录 200；错误密码 401；用 token 刷新 200 且新 token 能取资料
  duplicate_email_is_conflict 同邮箱再注册 409
  profile_roundtrip           GET 200 email 相符；PATCH full_name 后 GET 看到新值；无令牌 401 "Missing token"
  kyc_flow                    空名 400 "full_name required"；提交 200 kyc_status "PENDING"；再提交 400
  password_change_roundtrip   旧密码错 401；新密码 7 位 400；成功 200；旧密码登录 401；新密码登录 200
  admin_needs_token           无令牌 / 错令牌吊销 401
  revoked_user_is_rejected    管理令牌吊销 200；该用户 GET profile 401 "token revoked"；unrevoke 200；GET profile 200
  ```

  另起一次进程不设 `EXCHANGE_ADMIN_TOKEN`：带任意 64 字符令牌吊销仍 401。

- [ ] **Step 2: 运行确认失败**（二进制不存在）→ **Step 3: 实现** → **Step 4: 运行确认通过**（有 PG）。
- [ ] **Step 5:** `scripts/dev.sh` 加一个窗口 `account`（`ACCOUNT_PORT=4020`）。
- [ ] **Step 6: Commit** `feat(account): add the account service for auth and profile endpoints`

---

### Task 4: 88 上的实机验证与前端转发

- [ ] **Step 1:** 写 `scripts/check_ws_login_after_account_register.py`：启动 PG、aeronmd、pg-writer、engine、desk-server、account-service；经账户服务注册新用户；只用 WebSocket 连柜台、登录、下限价单；被接受则输出 `WS-LOGIN-WARM-OK`。在 88 上运行，预期 `WS-LOGIN-WARM-OK`。同时在**不含任务 1 改动**的旧二进制上跑一次，预期失败——证明这个检查确实能发现问题。
- [ ] **Step 2（需用户确认）:** `exchange-frontend/vite.config.ts` 在 `'/api'` 之前加 `'/api/auth'`、`'/api/user'`、`'/api/kyc'` 指向 `http://localhost:4020`。
- [ ] **Step 3:** 结果向用户报告；`docs` 里的部署依赖说明加上 `account-service`。

## 推迟的任务

与行情接口相同，等 `legacy/exchange-server` 的去留确定后再做：从 OMS 删除这九个接口及 `user/auth.rs` 里的三个处理函数、`user/profile.rs`；私有网关 `rest.rs` 去掉对应的转发分支；`tools/clients`（`trade_bot.rs`、`pressure_client/users.rs`）、`scripts/*.py|sh` 和四个集成测试里对柜台 `/api/auth/*` 的调用改指账户服务。

## 已知局限

- 私有网关这次不改：经私有网关进来的 `/api/auth/*` 仍然转给 OMS。只有边缘代理（vite、nginx）按路径分流到账户服务。
- 账户服务没有 Redis 时，在它上面做的吊销不会传播到 OMS 和私有网关，反之亦然。
- 注册仍然会给新用户写入测试资金（`user_service::register` 的现有行为），本计划不改。
