// 交易账户功能的开关与开发用模拟层的登记。
//   功能开关：后端有账户列表来源（网关配了账户服务客户端与授权投影，GET /api/v1/subaccounts 存在）时就能用，所以默认开启：
//   登录后探测一次列表，得 404/1017（单进程 matchd 之类没有这条路由）就退回静态标签、管理页显示「本环境尚未开启此功能」。
//   显式关掉（不探测，也不产生 404 的控制台错误）：VITE_TRADING_ACCOUNTS=0。
//   交易账户之间不允许转账（只能与资金账户互转），所以这里没有账户间划转。
//   模拟层（只在开发服务器里有效，生产构建里整段被摇掉）：VITE_MOCK_TRADING_ACCOUNTS=1，或打开任一地址时带
//     ?mock-trading-accounts=1（站内跳转保持，整页刷新要再带）。它会同时打开账户模拟层（令牌与用户来自那里），
//     与 ?mock-account=1、?mock-assets=1 可以同时开：同一套 fetch 外壳，各自登记自己的路由与「模拟数据」标记。
import { installTradingAccountsMock } from '../../api/tradingAccountsMock'
import { registerMockBadge } from '../../app/shell/mockRegistry'
import { i18n } from '../../shared/i18n'
import { enableMock, isMock } from './mock'

function requested(): boolean {
  if (import.meta.env['VITE_BACKEND'] !== 'reference') return false
  if (!import.meta.env.DEV || typeof window === 'undefined') return false
  return import.meta.env['VITE_MOCK_TRADING_ACCOUNTS'] === '1' || new URLSearchParams(window.location.search).get('mock-trading-accounts') === '1'
}

let on = false
let removers: (() => void)[] = []

export function tradingAccountsEnabled(): boolean {
  return on || import.meta.env['VITE_TRADING_ACCOUNTS'] !== '0'
}

/** 打开交易账户模拟层（幂等）；账户模拟层没开就一起打开。 */
export function enableTradingMock(opts: { delayMs?: number } = {}): void {
  if (!import.meta.env.DEV) return
  disableTradingMock()
  if (!isMock()) enableMock(opts)
  removers = [
    installTradingAccountsMock(opts),
    registerMockBadge({ id: 'trading-accounts', title: () => i18n.t('account:tradingMock.title'), info: () => i18n.t('account:tradingMock.info') }),
  ]
  on = true
}

/** 关掉（测试用）。 */
export function disableTradingMock(): void {
  for (const r of removers) r()
  removers = []
  on = false
}

if (import.meta.env.DEV && requested()) enableTradingMock()
