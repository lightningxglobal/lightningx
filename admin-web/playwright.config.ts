import { defineConfig } from '@playwright/test'

// 用 Playwright 自带 Chromium（本机缓存 ~/Library/Caches/ms-playwright 已有，不重复下载）。
// 被测对象是 build 后的产物，经 vite preview 提供（与线上同样无内联脚本）。
const PORT = process.env['E2E_WEB_PORT'] ?? '14175'
const CHANNEL = process.env['E2E_CHANNEL'] ?? ''
// 构建产物目录可由环境变量指定（并行跑时各用各的，用完自己删）。
const OUT = process.env['E2E_OUT_DIR'] ?? 'dist-e2e'

export default defineConfig({
  testDir: './e2e',
  workers: 1,
  fullyParallel: false,
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    locale: 'zh-CN',
    viewport: { width: 1440, height: 900 },
    ...(CHANNEL ? { channel: CHANNEL } : {}),
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  webServer: {
    command: `ADMIN_TEST_FIXTURES=playwright npx vite build --outDir ${OUT} && node scripts/check-dist.mjs ${OUT} --expect-mock && npx vite preview --outDir ${OUT} --port ${PORT} --strictPort --host 127.0.0.1`,
    url: `http://127.0.0.1:${PORT}/`,
    reuseExistingServer: false,
    timeout: 120_000,
    stdout: 'ignore',
    stderr: 'pipe',
  },
  reporter: [['list']],
})
