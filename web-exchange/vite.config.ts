import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'
import { BRAND, faviconDataUri } from './src/shared/brand.ts'

import type { ProxyOptions } from 'vite'

const target = (key: string, port: number) => process.env[key] ?? 'http://127.0.0.1:' + port
const pub = target('PUBLIC_GATEWAY_URL', 4010)
const pri = target('PRIVATE_GATEWAY_URL', 4003)
const query = target('QUERY_URL', 4050)
const internal = (target: string): ProxyOptions => ({
  target, rewrite: (path) => path.replace(/^\/api\/pri\/v1\/(history\/)?/, '/api/'),
})
const proxy: Record<string, ProxyOptions> = {
  '^/api/pub/v1/(assets|instruments(/[A-Za-z0-9_-]+)?|market-trades|agg-trades|funding-samples|funding-history|funding|prices|tickers|klines|ws)([?]|$)': { target: pub, ws: true },
  '^/api/pri/v1/(user/(profile|password)|kyc|subaccounts|api-keys|auth/(unfreeze/request|unfreeze/confirm|freeze|email/change|notifications|anti-phishing|withdrawal-addresses|withdrawal-addresses/[0-9]+|history|passkeys|passkeys/(register|login)/(start|finish)|login/mfa|totp/enroll|totp/confirm|totp/disable|totp/pending|recovery-codes|recovery-codes/regenerate|email/otp/send|google/nonce|google|password/reset/request|password/reset/confirm|google/password|google/totp/nonce|google/link/nonce|google/link|email/verify/send|email/verify/confirm|login|refresh|register|logout|logout-all|sessions|sessions/revoke|sessions/revoke-others))([?]|$)': { target: pri },
  '^/api/pri/v1/history/(ledger|futures-pnl|orders|fills|funding-account|funding-payments|transfers)([?]|$)': internal(query),
  '^/api/pri/v1/(positions|test-coins|trading-account|transfers|ws)([?]|$)': { target: pri, ws: true },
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
