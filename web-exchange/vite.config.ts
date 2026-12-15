import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'
import { BRAND, faviconDataUri } from './src/shared/brand.ts'


// Only an explicitly selected reference backend can serve the old contract.
const reference = process.env['MATCHING_API']
const proxy: Record<string, import('vite').ProxyOptions> = reference ? {
  '/api/v1/market': { target: process.env['MATCHING_PUBLIC_API'] ?? reference, ws: true },
  '/api/v1': { target: reference, ws: true },
} : {}

export default defineConfig({
  plugins: [
    react(),
    // 站名与标签页图标只在 src/shared/brand.ts 一处：index.html 里的占位符由这里填。
    {
      name: 'brand-html',
      // order: 'pre'——在 Vite 自己解析 index.html 里的地址之前换掉占位符
      transformIndexHtml: { order: 'pre' as const, handler: (html: string) => html.replaceAll('%BRAND_NAME%', BRAND.name).replaceAll('%BRAND_ICON%', faviconDataUri()) },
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
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test/setup.ts'],
  },
})
