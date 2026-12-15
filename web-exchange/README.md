# LightningX web-exchange

从 Go matching 的 web/ eefa97e3 导入。接口范围见 [docs/web-exchange/migration.md](../docs/web-exchange/migration.md)。开发环境默认连接本机 Rust 服务。保留的 Go 场景用于迁移参考。

在本目录运行 `npm ci` 和 `npm run dev -- --host 127.0.0.1`，打开 http://127.0.0.1:5174/trade/BTC_USDT 。只有 Vite 开发服务器提供下列代理，部署静态包时需在同源入口按 vite.config.ts 配置 HTTP 和 WebSocket 路由。

| 环境变量 | 默认本机端口 | 用途 |
|---|---:|---|
| LIGHTNING_DATA_URL | 4002 | 合约规则、近期成交、历史资金费率 |
| PUBLIC_GATEWAY_URL | 4010 | 行情、K 线、/ws/public |
| PRIVATE_GATEWAY_URL | 4003 | 交易账户、持仓、下一次资金费结算时间、划转写入、/ws/private |
| ACCOUNT_URL | 4030 | 邮箱注册、登录、资料、密码 |
| QUERY_URL | 4050 | 委托、成交、资金账户、划转历史、交易流水、已实现盈亏 |

令牌只在内存保存，刷新页面需重新登录。划转结果未确认时按原 ID 查历史。若仍查不到，请保留当前标签页，点刷新按钮重新查询，联系运维核对原 ID，避免重复转账。

运行 `npm run check` 和 `npm run build`。普通 `npm run e2e` 需要 Microsoft Edge 和空闲的 5174 端口。使用 `RUST_TRADING_E2E=1 npm run e2e` 前，须在 45174 启动连接独立测试库、缓存及 Rust 套件的 Vite，BTC_USDT 空簿，标记价 100，测试注册用户有足够 USDT。该测试会创建用户、划转和真实撮合，结束后销毁测试套件及数据。禁止连接生产。
