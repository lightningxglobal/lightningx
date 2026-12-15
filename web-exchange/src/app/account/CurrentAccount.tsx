// 「当前账户」上下文（规划 7.6、第 9 节）：所有私有请求与私有订阅都经这里取身份。
// 今天它恒等于登录账户；第三步出现考核账户、出资账户时只改这个文件与顶栏的切换位。
// 组件里不许直接假设「一个用户只有一个账户」——拿身份用 useCurrentAccount()，不要直接读会话。
import { createContext, useContext, useMemo, type ReactNode } from 'react'
import { TradingAccountsProvider, useTradingAccounts } from '../../features/account/tradingAccounts'
import { useSession } from '../session/SessionProvider'

export interface Account {
  /** 账户在本站内的键：交易账户列表可用时是账户编号，否则是 'login'（登录账户）。 */
  key: string
  /** 顶栏切换位上显示的名字；null = 用默认叫法（主账户）。 */
  name: string | null
  /**
   * 私有请求与私有连接用的令牌句柄：登录时拿到的那个令牌。实际发出去的是它最新的续期（api/session.ts 的
   * currentToken），所以它在一次登录内保持不变，不会因续期而让依赖它的连接重建。
   */
  token: string
}

export interface CurrentAccountApi {
  /** 当前账户；未登录为 null。 */
  current: Account | null
  /** 可切换的账户（今天至多一个）。 */
  accounts: readonly Account[]
  /** 切换到另一个交易账户（换发令牌、整体换成新账户）；列表不可用时什么也不做。 */
  select: (key: string) => void
}

const CurrentAccountContext = createContext<CurrentAccountApi | null>(null)

export function CurrentAccountProvider({ children }: { children: ReactNode }) {
  // 交易账户（docs/specs/trading-accounts.md）：列表、当前账户与切换的状态在 TradingAccountsProvider 里；
  // 没有账户列表来源（功能没开、后端没有）时这里仍恒等于登录账户，与以前相同。
  return (
    <TradingAccountsProvider>
      <CurrentAccountValue>{children}</CurrentAccountValue>
    </TradingAccountsProvider>
  )
}

function CurrentAccountValue({ children }: { children: ReactNode }) {
  const { session } = useSession()
  const { state, list, currentId, switchTo } = useTradingAccounts()
  const value = useMemo<CurrentAccountApi>(() => {
    const entry = state === 'available' ? list.find((a) => a.id === currentId) : undefined
    // 所选账户存在而列表没读到（读失败、超时）：令牌仍属于它，不能退回成「登录账户／主账户」，按编号显示
    const name = entry !== undefined ? (entry.isMain ? null : (entry.label ?? `#${entry.id}`)) : currentId !== null ? `#${currentId}` : null
    // 令牌句柄只属于当前账户：切换后它整体换成新账户的令牌，别的账户没有可用的句柄，所以这里只列当前这一个
    const accounts: Account[] = session === null ? [] : [{ key: currentId ?? 'login', name, token: session.token }]
    return { current: accounts[0] ?? null, accounts, select: (key) => void switchTo(key) }
  }, [session, state, list, currentId, switchTo])
  return <CurrentAccountContext.Provider value={value}>{children}</CurrentAccountContext.Provider>
}

export function useAccounts(): CurrentAccountApi {
  const v = useContext(CurrentAccountContext)
  if (v === null) throw new Error('useAccounts must be used inside <CurrentAccountProvider>')
  return v
}

/** 当前账户；未登录为 null。 */
export function useCurrentAccount(): Account | null {
  return useAccounts().current
}
