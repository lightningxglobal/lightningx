// 地址（规划 6.1）与登录后的回跳。纯函数，路由表、顶栏、守卫、功能包都从这里取，不各写各的字符串。

export const PATHS = {
  markets: '/markets',
  trade: '/trade',
  assets: '/assets',
  historyOrders: '/history/orders',
  historyFills: '/history/fills',
  historyLedger: '/history/ledger',
  overview: '/account/overview',
  futuresPnl: '/account/pnl',
  security: '/account/security',
  securityHistory: '/account/security/history',
  apiKeys: '/account/api-keys',
  tradingAccounts: '/account/trading-accounts',
  login: '/login',
  register: '/register',
  verifyEmail: '/verify-email',
  resetPassword: '/reset-password',
  unfreeze: '/unfreeze',
  devComponents: '/dev/components',
} as const

/** 登录后默认去的地方：首页。 */
export const HOME = '/'

export function tradePath(symbol: string): string {
  return `${PATHS.trade}/${encodeURIComponent(symbol)}`
}

const AUTH_PAGES: readonly string[] = [PATHS.login, PATHS.register, PATHS.verifyEmail, PATHS.resetPassword, PATHS.unfreeze]

/**
 * 回跳地址只认站内路径：以单个「/」开头，不含反斜杠与控制字符，也不是登录注册页本身。
 * 「//evil.example」「/\evil」会被浏览器当成别的站点——不认的一律回首页，不做开放跳转。
 */
export function safeNext(next: string | null | undefined): string {
  if (typeof next !== 'string' || !next.startsWith('/') || next.startsWith('//')) return HOME
  for (let i = 0; i < next.length; i++) {
    const c = next.charCodeAt(i)
    if (c < 0x20 || c === 0x5c || c === 0x7f) return HOME
  }
  const path = next.split(/[?#]/)[0] ?? ''
  if (AUTH_PAGES.includes(path)) return HOME
  return next
}

/** 登录页地址；from 是登录后要回到的站内地址。 */
export function loginPath(from?: string): string {
  if (from === undefined || safeNext(from) === HOME) return PATHS.login
  return `${PATHS.login}?next=${encodeURIComponent(from)}`
}

/** 从登录页的查询串取回跳地址。 */
export function nextFromSearch(search: string): string {
  return safeNext(new URLSearchParams(search).get('next'))
}
