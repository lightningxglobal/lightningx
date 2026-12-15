import { defineConfig } from '@playwright/test'

// 用本机已装的 Edge（channel: 'msedge'），不下 Playwright 自带的 Chromium。
// 理由：这套测试要回答的问题是「人在真浏览器里会看到什么」，
// 所以引擎要尽量贴近用户真用的那个；顺带省掉几百 MB 的下载。
//
// 环境：每次都起**全新的** matchd（上一次的挂单会污染这一次）和指向它的 vite。
// 端口刻意避开 8091（长期实例）和 5174（日常 dev）；被占用时直接失败，不复用——
// reuseExistingServer: false 是刻意的，复用等于拿脏状态做断言。
const API_PORT = process.env['E2E_API_PORT'] ?? '18091'
const WEB_PORT = process.env['E2E_WEB_PORT'] ?? '15174'
// E2E_CHANNEL= （空串）用 Playwright 自带的 Chromium（npx playwright install chromium），给没有 Edge 的 Linux 机器用。
const CHANNEL = process.env['E2E_CHANNEL'] ?? 'msedge'

export default defineConfig({
  testDir: './e2e',
  // 撮合是有状态的：并发跑会互相污染盘口。串行。
  workers: 1,
  fullyParallel: false,
  use: {
    baseURL: `http://127.0.0.1:${WEB_PORT}`,
    // 用例在固定的一种界面语言下跑（英文），不依赖运行机器的语言设置（规划第 8 节）；视口固定，截图比对才稳定
    locale: 'en-US',
    viewport: { width: 1440, height: 900 },
    ...(CHANNEL ? { channel: CHANNEL } : {}),
    // 失败时留证据——手写 CDP 那套最缺的就是这个
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    video: 'off',
  },
  webServer: [
    {
      // 二进制放在 .e2e-bin（gitignore），不放 test-results：后者每次跑之前会被 Playwright 清空
      command: `cd .. && go build -o web/.e2e-bin/matchd ./cmd/matchd && exec web/.e2e-bin/matchd -addr 127.0.0.1:${API_PORT} -session-access-ttl 6s`,
      url: `http://127.0.0.1:${API_PORT}/api/v1/market/instruments`,
      reuseExistingServer: false,
      timeout: 120_000,
      stdout: 'ignore',
      stderr: 'pipe',
    },
    {
      command: `npx vite --port ${WEB_PORT} --strictPort --host 127.0.0.1`,
      env: { MATCHING_API: `http://127.0.0.1:${API_PORT}` },
      url: `http://127.0.0.1:${WEB_PORT}/`,
      reuseExistingServer: false,
      timeout: 60_000,
      stdout: 'ignore',
      stderr: 'pipe',
    },
  ],
  reporter: [['list']],
})
