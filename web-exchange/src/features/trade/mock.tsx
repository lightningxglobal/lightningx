// 交易包的开发用模拟数据层的开关与登记（外壳见 api/mockFetch.ts，「模拟数据」条见 app/shell/MockBar；处理器在 api/tradeMock.ts）。
// 本地单进程后端没有余额、仓位、风险参数、杠杆与保证金模式，下单区的杠杆设置与风险条只会显示「未提供」。要看完整效果就打开模拟：
//   1. 环境变量 VITE_MOCK_TRADE=1 启动 Vite；或者
//   2. 不重启：打开任一地址时带 ?mock-trade=1（如 /login?mock-account=1&mock-trade=1），站内跳转保持，整页刷新要再带；
//      不写任何存储，刷新后模拟数据本来就重置。
// 登录用 ?mock-account=1 的示范账号（模拟令牌真后端不认，所以这里也替身了私有连接）。可与 mock-account、mock-market、mock-assets 同时开。
// 只在开发服务器里有效；生产构建里 import.meta.env.DEV 为 false，下面的调用整段被摇掉（vite build 后 grep 验证过）。
import { installTradeMock } from '../../api/tradeMock'
import { registerMockBadge } from '../../app/shell/mockRegistry'
import { i18n } from '../../shared/i18n'

function requested(): boolean {
  if (import.meta.env['VITE_BACKEND'] !== 'reference') return false
  if (!import.meta.env.DEV || typeof window === 'undefined') return false
  return import.meta.env['VITE_MOCK_TRADE'] === '1' || new URLSearchParams(window.location.search).get('mock-trade') === '1'
}

/** 模拟令牌登录（mock-account）时才替身私有连接：用真账号登录时私有连接要连真后端。 */
function accountMockRequested(): boolean {
  if (typeof window === 'undefined') return false
  return import.meta.env['VITE_MOCK_ACCOUNT'] === '1' || new URLSearchParams(window.location.search).get('mock-account') === '1'
}

let removers: (() => void)[] = []

/** 打开模拟层（幂等）。 */
export function enableTradeMock(opts: { delayMs?: number; privateSocket?: boolean } = {}): void {
  if (!import.meta.env.DEV) return
  disableTradeMock()
  removers = [
    installTradeMock({ ...opts, privateSocket: opts.privateSocket ?? accountMockRequested() }),
    registerMockBadge({ id: 'trade', title: () => i18n.t('trade:mock.title'), info: () => i18n.t('trade:mock.info') }),
  ]
}

/** 关掉模拟层（测试用）。 */
export function disableTradeMock(): void {
  for (const r of removers) r()
  removers = []
}

if (import.meta.env.DEV && requested()) enableTradeMock()
