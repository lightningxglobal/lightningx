import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'
import { BRAND, faviconDataUri } from './src/shared/brand.ts'

import type { ProxyOptions } from 'vite'

const target = (key: string, port: number) => process.env[key] ?? 'http://127.0.0.1:' + port
const data = target('LIGHTNING_DATA_URL', 4002)
const pub = target('PUBLIC_GATEWAY_URL', 4010)
const pri = target('PRIVATE_GATEWAY_URL', 4003)
const account = target('ACCOUNT_URL', 4030)
const query = target('QUERY_URL', 4050)
const ws = (target: string) => ({ target, ws: true, rewrite: () => '/ws' })
const proxy: Record<string, ProxyOptions> = {
  '^/ws/public$': ws(pub),
  '^/ws/private$': ws(pri),
  '^/api/(trading-rules|market-trades|funding-history)([?]|$)': { target: data },
  '^/api/(tickers|klines)([?]|$)': { target: pub },
  '^/api/(user/(profile|password)|kyc)$': {target:account},
  '^/api/auth/(login|refresh|register)$': { target: account },
  '^/api/funding([?]|$)': { target: pri },
  '^/api/(positions|trading-account)$': { target: pri },
  '^/api/(ledger|futures-pnl|orders|fills|funding-account)([?]|$)': { target: query },
  '^/api/transfers[?]page=[0-9]+$': { target: query },
  '^/api/transfers$': { target: pri },
}

export default defineConfig({
  plugins: [
    react(),
    // 站名与标签页图标只在 src/shared/brand.ts 一处：index.html 里的占位符由这里填。
    {
      name: 'brand-html',
      // order: 'pre'——在 Vite 自己解析 index.html 里的地址之前换掉占位符
      transformIndexHtml: {
        order: 'pre' as const,
        handler: (html: string) => html.replaceAll('%BRAND_NAME%', BRAND.name).replaceAll('%BRAND_ICON%', faviconDataUri()),
      },
    },
  ],
  server: {
    port: 5174,
    // 5173 在本机被别的进程占了；端口被占时宁可报错也不要悄悄换端口
    strictPort: true,
    fs: { allow: ['.', '../docs/api'] },
    proxy,
  },
  preview: { port: 4173, strictPort: true, proxy },
  test: {
    env: { VITE_BACKEND: 'reference' },
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test/setup.ts'],
  },
})
