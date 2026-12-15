// 资产与记录包的开发用模拟数据层的开关与登记（外壳见 api/mockFetch.ts，「模拟数据」条见 app/shell/MockBar）。
// 本地单进程后端没有余额、账本、划转这些读口，要看完整界面就打开模拟：
//   1. 环境变量 VITE_MOCK_ASSETS=1 启动 Vite；或者
//   2. 不重启：打开任一地址时带 ?mock-assets=1（如 /assets?mock-assets=1），站内跳转保持，整页刷新要再带；
//      不写任何存储，刷新后模拟数据本来就重置。
// 只在开发服务器里有效；生产构建里 import.meta.env.DEV 为 false，下面的调用整段被摇掉（vite build 后 grep 验证过）。
// 打开后：GET balance／orders／fills／ledger 与 POST transfer／transfer-out 由模拟应答（别的请求原样放行）。
import { installAssetsMock } from '../../api/assetsMock'
import { registerMockBadge } from '../../app/shell/mockRegistry'
import { i18n } from '../../shared/i18n'

function requested(): boolean {
  if (import.meta.env['VITE_BACKEND'] !== 'reference') return false
  if (!import.meta.env.DEV || typeof window === 'undefined') return false
  return import.meta.env['VITE_MOCK_ASSETS'] === '1' || new URLSearchParams(window.location.search).get('mock-assets') === '1'
}

let removers: (() => void)[] = []

/** 打开模拟层（幂等）。 */
export function enableAssetsMock(opts: { delayMs?: number } = {}): void {
  if (!import.meta.env.DEV) return
  disableAssetsMock()
  removers = [
    installAssetsMock(opts),
    registerMockBadge({ id: 'assets', title: () => i18n.t('assets:mock.title'), info: () => i18n.t('assets:mock.info') }),
  ]
}

/** 关掉模拟层（测试用）。 */
export function disableAssetsMock(): void {
  for (const r of removers) r()
  removers = []
}

if (import.meta.env.DEV && requested()) enableAssetsMock()
