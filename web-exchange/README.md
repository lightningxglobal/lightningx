# LightningX web-exchange

从 Go matching 的 web/ eefa97e3 导入。范围与状态见 [migration.md](../docs/web-exchange/migration.md)。此阶段仅用于开发预览，尚不能以真实账户交易。

Node 26.5、npm 11.17 下在本目录运行 npm ci、npm run check、npm run build。npm run dev 后打开 http://127.0.0.1:5174/trade/BTC_USDT?mock-market=1 可预览带标记的模拟行情。npm run e2e 需要 Microsoft Edge，仅验证浏览器页面。原 e2e、e2e-journey、docs-e2e 和 playwright.go.config.ts 等历史场景依赖 Go 环境，保留供移植，不计入 Rust 验收。
