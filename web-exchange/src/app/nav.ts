// 顶栏导航与分区的子导航：按数组配置（规划第 9 节）——加一个入口只加一项，不改布局。
import { PATHS } from './paths'

type NavLabel = 'nav.markets' | 'nav.trade' | 'nav.assets' | 'nav.history' | 'nav.historyOrders' | 'nav.historyFills' | 'nav.historyLedger' | 'nav.overview' | 'nav.security' | 'nav.apiKeys' | 'nav.tradingAccounts' | 'nav.futuresPnl'

export interface NavItem {
  key: string
  /** common 命名空间里的文案键。 */
  label: NavLabel
  to: string
  /** 地址以它开头时算「当前」。 */
  match: string
}

const ASSETS_NAV_ITEM: NavItem = { key: 'assets', label: 'nav.assets', to: PATHS.assets, match: PATHS.assets }

/** 顶栏：行情、交易、资产、记录。 */
export const NAV: readonly NavItem[] = [
  { key: 'markets', label: 'nav.markets', to: PATHS.markets, match: PATHS.markets },
  { key: 'trade', label: 'nav.trade', to: PATHS.trade, match: PATHS.trade },
  ASSETS_NAV_ITEM,
  { key: 'history', label: 'nav.history', to: PATHS.historyOrders, match: '/history' },
]

/** 记录分区的子导航。 */
export const HISTORY_NAV: readonly NavItem[] = [
  { key: 'orders', label: 'nav.historyOrders', to: PATHS.historyOrders, match: PATHS.historyOrders },
  { key: 'fills', label: 'nav.historyFills', to: PATHS.historyFills, match: PATHS.historyFills },
  { key: 'ledger', label: 'nav.historyLedger', to: PATHS.historyLedger, match: PATHS.historyLedger },
]

/** 账户中心的子导航（也是顶栏用户菜单的内容）。 */
export const ACCOUNT_NAV: readonly NavItem[] = [
  { key: 'overview', label: 'nav.overview', to: PATHS.overview, match: PATHS.overview },
  { key: 'security', label: 'nav.security', to: PATHS.security, match: PATHS.security },
  { key: 'tradingAccounts', label: 'nav.tradingAccounts', to: PATHS.tradingAccounts, match: PATHS.tradingAccounts },
  { key: 'apiKeys', label: 'nav.apiKeys', to: PATHS.apiKeys, match: PATHS.apiKeys },
]

export const ACCOUNT_WORKSPACE = [
  { label: 'nav.funds', items: [ASSETS_NAV_ITEM, { key: 'pnl', label: 'nav.futuresPnl', to: PATHS.futuresPnl, match: PATHS.futuresPnl }] },
  { label: 'nav.history', items: HISTORY_NAV },
  { label: 'nav.account', items: ACCOUNT_NAV },
] as const
