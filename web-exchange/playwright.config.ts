import { defineConfig } from '@playwright/test'

const isolated = process.env['RUST_TRADING_E2E'] === '1'
const baseURL = isolated ? 'http://127.0.0.1:45174' : 'http://127.0.0.1:5174'
export default defineConfig({
  testDir: './browser',
  workers: 1,
  use: { channel: 'msedge', baseURL, locale: 'en-US' },
  ...(!isolated && {
    webServer: {
      command: 'npm run dev -- --host 127.0.0.1',
      url: baseURL,
      reuseExistingServer: false,
    },
  }),
})
