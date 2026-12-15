import { defineConfig } from '@playwright/test'
import base from './playwright.go.config'

// 拆分拓扑（MDS 计划 5.4b）：同一组用例，后端换成 test/splitdev 起的整套进程——
// Media Driver + Archive、matcherd、带金融核心与标记价门禁的 riskd、只提供私有接口的 gatewayd、mdsd ×2、pubgatewayd、
// riskfeedd（标记价 MDS → riskd，没有 markd）。splitdev 就绪前按 docs/LISTING.md 上市两个合约：种子标记价 +
// 做市商双边挂单（BTC 60000/70000、ETH 3000/3600），所以盘口一开始就不空；用例不能吃掉做市商的挂单
// （它一侧被吃光，盘口单边，标记价就停了）。用例的账户注册后从 splitdev 的开发入金接口拿余额（helpers.ts）。
// vite 按路径分流：公共行情（/api/v1/market/*）→ pubgatewayd，其余 → gatewayd。
// 每次都是全新的状态目录（splitdev 自己建临时目录），理由同 playwright.config.ts。
// AERONMD=/path/to/aeronmd 时用 C 媒体驱动（Archive 仍是 Java 进程）；不设时用仓库的 Java ArchivingMediaDriver。两种都要 java。
const API_PORT = process.env['E2E_API_PORT'] ?? '18091'
const PUBLIC_PORT = process.env['E2E_PUBLIC_PORT'] ?? '18092'
const INTERNAL_PORT = process.env['E2E_INTERNAL_PORT'] ?? '18093'
const FAUCET_PORT = process.env['E2E_FAUCET_PORT'] ?? '18094'
const WEB_PORT = process.env['E2E_WEB_PORT'] ?? '15174'
const aeronmd = process.env['AERONMD'] ? ` -aeronmd '${process.env['AERONMD']}'` : ''
const bins = ['matcherd', 'gatewayd', 'redisrelayd', 'riskd', 'mdsd', 'pubgatewayd', 'riskfeedd', 'riskctl'].map((b) => `./cmd/${b}`).join(' ')

export default defineConfig({
  ...base,
  webServer: [
    {
      // riskdtestopen: riskd opens for business by itself (-open-on-start); production builds lack the flag.
      command: `cd .. && go build -tags riskdtestopen -o web/.e2e-bin/ ${bins} ./test/splitdev && exec web/.e2e-bin/splitdev -bin web/.e2e-bin` +
        ` -gateway-listen 127.0.0.1:${API_PORT} -public-listen 127.0.0.1:${PUBLIC_PORT} -public-internal 127.0.0.1:${INTERNAL_PORT}` +
        ` -faucet-listen 127.0.0.1:${FAUCET_PORT} -session-access-ttl 6s${aeronmd}`,
      // 就绪 = splitdev 打印 splitdev.ready：全部进程起来、两个合约上市完成（riskd 已收到 MDS 的标记价）之后才打印。
      // 行里的入金接口地址经命名分组导出成测试进程的 process.env.MATCHING_FAUCET（webServer.env 只给服务进程）。
      wait: { stdout: /splitdev\.ready .*faucet=(?<matching_faucet>\S+)\n/ },
      reuseExistingServer: false,
      timeout: 300_000,
      stdout: 'pipe',
      stderr: 'pipe',
      // splitdev 收到 SIGTERM 才会按逆序停掉子进程；默认的 SIGKILL 会把整套进程留成孤儿
      gracefulShutdown: { signal: 'SIGTERM', timeout: 60_000 },
    },
    {
      command: `npx vite --port ${WEB_PORT} --strictPort --host 127.0.0.1`,
      env: { MATCHING_API: `http://127.0.0.1:${API_PORT}`, MATCHING_PUBLIC_API: `http://127.0.0.1:${PUBLIC_PORT}` },
      url: `http://127.0.0.1:${WEB_PORT}/`,
      reuseExistingServer: false,
      timeout: 60_000,
      stdout: 'ignore',
      stderr: 'pipe',
    },
  ],
})
