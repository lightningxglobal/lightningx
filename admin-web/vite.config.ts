import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'

// 同源代理：浏览器只访问本源，/admin、/dash 与公共行情 /api 转发到后端（目标可由环境变量覆盖）。
// changeOrigin: false 是刻意的：后端要看到浏览器真实的 Origin。
// dev 与 vite preview 是两套配置，preview 不继承 server.proxy，所以两处都给。
const adminApi = process.env['ADMIN_API'] ?? 'http://127.0.0.1:8099'
const dashApi = process.env['DASH_API'] ?? 'http://127.0.0.1:8098'
const pubApi = process.env['PUB_API'] ?? 'http://127.0.0.1:8091'
// 带斜杠的正则键：否则前缀 /admin 会把页面路径 /admins 也转发给后端（刷新或直开管理员页就得到 2013 的 JSON）。
const proxy = {
  '^/api/pri/v1/admin/': { target: adminApi, changeOrigin: false },
  '^/dash/': { target: dashApi, changeOrigin: false },
  '^/api/pub/v1/': { target: pubApi, changeOrigin: false },
}

export default defineConfig({
  define: { __ADMIN_TEST_FIXTURES__: process.env['ADMIN_TEST_FIXTURES'] === 'playwright' && process.argv.includes('build') },
  plugins: [vue()],
  server: { port: 5175, strictPort: true, proxy },
  preview: { port: 4175, strictPort: true, proxy },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.ts'],
    coverage: {
      provider: 'v8',
      include: ['src/**/*.{ts,vue}'],
      exclude: ['src/**/*.test.ts', 'src/test-utils.ts', 'src/main.ts', 'src/env.d.ts'],
      thresholds: { lines: 80, branches: 80, functions: 80, statements: 80 },
    },
  },
})
