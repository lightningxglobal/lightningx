# Rust admin

管理库单独部署。不要对交易库执行以下命令。使用专用数据库连接 ADMIN_DATABASE_URL，先用迁移账号执行以下脚本，再为运行账号授予管理表所需的读写权限。

```sh
psql "$ADMIN_DATABASE_URL" -X -v ON_ERROR_STOP=1 -1 -f services/admin/migrations/001_console.sql
```

ADMIN_FACTOR_KEY 从独立密钥管理系统注入，格式为 32 个随机字节的小写十六进制。所有管理副本使用相同的密钥。不要与 account-service 共用密钥。

首次初始化在受控终端执行 `admin bootstrap`，标准输入提供单个 JSON 对象。name 为管理员名，password 为至少 12 字节的密码，code 为已安全配置到验证器的随机种子（至少 20 字节，Base32 大写无填充）。不要通过命令行参数或版本库传递秘密。存在管理员时拒绝重复初始化。登录使用 6 位动态码。

启动 admin 时设置 ADMIN_ADDR 为内网监听地址，ADMIN_ORIGIN 为浏览器访问的完整 HTTPS 来源，不带路径和尾斜杠。仅本地回环测试允许 HTTP。管理入口转发 /api/pri/v1/admin/ 并保留 Origin。管理会话 15 分钟过期。不得设置 LIMIT_IMPORT 或 LIMIT_LISTEN，这些变量供独立策略任务使用。
