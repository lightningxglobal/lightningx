import { defineConfig } from '@playwright/test'
import base from './playwright.go.config'

// 主流程的浏览器版：后端是 test/mvpjourney 的真进程（accountd、gatewayd、riskd、matcherd、mdsd、pubgatewayd，
// 一个 Aeron 驱动，自己建、自己删的 PG 库），不是单进程 matchd，也不需要 Redis / Docker
// （网关 -revocation-local-only，公共网关 -admission-local-only）。
// 起后端的是 TestBrowserBed（go test 编出的二进制，收到 SIGTERM 才按逆序停进程、删库）：它同时起 vite，
// 因为端口是 bed 现分配的；就绪行 mvpjourney.browser.ready <文件> 里的 JSON 是预言值（来自 fixture，不是读回系统）。
// 需要环境变量 MATCHING_PG_HA_DSN（集群入口，bed 只在里面建临时库）、java 与 deploy/aeron/.build 的 jar。
const WEB_PORT = process.env['E2E_WEB_PORT'] ?? '15174'

export default defineConfig({
  ...base,
  testDir: './e2e-journey',
  use: { ...base.use, baseURL: `http://127.0.0.1:${WEB_PORT}` },
  webServer: {
    // 二进制放 .e2e-bin（gitignore）；工作目录必须是仓库根（aerontest.RepoRoot 按 go.mod 找，web/ 里也有一个 go.mod）
    command: `cd .. && go test -c -tags 'aeron pg' -o web/.e2e-bin/mvpjourney.test ./test/mvpjourney && exec env MVPJOURNEY_BROWSER_BED=1 E2E_WEB_PORT=${WEB_PORT} web/.e2e-bin/mvpjourney.test -test.run '^TestBrowserBed$' -test.v -test.timeout 30m`,
    wait: { stdout: /mvpjourney\.browser\.ready (?<mvpjourney_scene>\S+)\n/ },
    reuseExistingServer: false,
    timeout: 400_000,
    stdout: 'pipe',
    stderr: 'pipe',
    gracefulShutdown: { signal: 'SIGTERM', timeout: 90_000 },
  },
})
