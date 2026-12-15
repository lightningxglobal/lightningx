import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: './browser',
  use: { channel: 'msedge', baseURL: 'http://127.0.0.1:5174', locale: 'en-US' },
  webServer: {
    command: 'npm run dev -- --host 127.0.0.1',
    url: 'http://127.0.0.1:5174',
    reuseExistingServer: false,
  },
})
