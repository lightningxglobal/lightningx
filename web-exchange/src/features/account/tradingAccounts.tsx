// 交易账户的状态：列表、当前账户、切换、创建。挂在「当前账户」上下文里（app/account/CurrentAccount.tsx）。
// 切换 = 带目标账户编号刷新令牌，再用新令牌重新建立会话（SessionProvider.enter）：
//   令牌句柄一变，依赖它的一切（私有 WS 连接、各页的取数、数据流订阅）就整体换成新账户——连接用新令牌重建，
//   取数钩子清掉旧数据重取；旧令牌从此不再被页面使用。切换期间 switching 为真，界面禁用重复点击。
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { onAccountDropped, registerAccountSwitch } from '../../api/client'
import { createSubaccount, getSelectedAccount, listSubaccounts, MAX_TRADING_ACCOUNTS, setSelectedAccount, switchAccount, type SubAccount } from '../../api/subaccounts'
import { useSession } from '../../app/session/SessionProvider'
import { isNotEnabled } from '../../shared/errors/capability'
import { isAuthLost } from '../../shared/errors/errors'
import { clearSecurityKnown } from './securityKnown'
import { tradingAccountsEnabled } from './tradingMock'

/** idle 还没取；unavailable 没有账户列表来源（功能没开或后端没有）；error 取失败（可重试）。 */
export type ListState = 'idle' | 'loading' | 'available' | 'unavailable' | 'error'

export interface TradingAccountsApi {
  state: ListState
  error: unknown
  list: readonly SubAccount[]
  /** 当前账户的编号：列表可用时是所选账户（没选就是主账户）；列表还没读到、读失败时仍是所选账户的编号（令牌属于它），没选过才是 null。 */
  currentId: string | null
  /** 本标签页所选的账户编号（只有功能开着、已登录才有）；它存在就说明令牌属于这个账户，界面不能显示成主账户。 */
  selectedId: string | null
  /** 正在切换：界面显示「切换中」并禁用重复点击。 */
  switching: boolean
  /** 切换到某个账户；返回 null 成功，否则是错误（会话保持原样）。 */
  switchTo: (id: string) => Promise<unknown>
  /** 创建；幂等键由调用方给。成功后列表里已有它。 */
  create: (label: string, idempotencyKey: string) => Promise<SubAccount>
  reload: () => void
  /** 服务端不认本标签页遗留的所选账户、已回到主账户：界面提示一次后调 ackDropped。 */
  dropped: boolean
  ackDropped: () => void
  /** 新建对话框（顶栏与管理页共用一个，挂在顶栏）。 */
  createOpen: boolean
  setCreateOpen: (open: boolean) => void
  full: boolean
}

const Ctx = createContext<TradingAccountsApi | null>(null)

const OFF: TradingAccountsApi = {
  state: 'idle', error: null, list: [], currentId: null, selectedId: null, switching: false,
  switchTo: async () => null, create: () => Promise.reject(new Error('trading accounts are not enabled')), reload: () => undefined, createOpen: false, setCreateOpen: () => undefined, full: false, dropped: false, ackDropped: () => undefined,
}

/** 没有 provider（单独渲染的测试）时给一个「未开启」的值。 */
export function useTradingAccounts(): TradingAccountsApi {
  return useContext(Ctx) ?? OFF
}

export function TradingAccountsProvider({ children }: { children: ReactNode }) {
  const { session, enter, authLost } = useSession()
  const [state, setState] = useState<ListState>('idle')
  const [error, setError] = useState<unknown>(null)
  const [list, setList] = useState<readonly SubAccount[]>([])
  const [dropped, setDropped] = useState(false)
  const [switching, setSwitching] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)
  const [nonce, setNonce] = useState(0)
  const tokenRef = useRef<string | null>(null)
  tokenRef.current = session?.token ?? null
  const authed = session !== null
  const enabled = tradingAccountsEnabled()
  // 显式登记：刷新（页面加载、到点续期）带不带所选账户编号，由功能开关决定；子组件的 layout effect 先于 SessionProvider 的恢复会话 effect
  useLayoutEffect(() => {
    registerAccountSwitch({ enabled: tradingAccountsEnabled })
    return () => registerAccountSwitch(null)
  }, [])
  const enterRef = useRef(enter)
  enterRef.current = enter
  const usernameRef = useRef<string | null>(null)
  usernameRef.current = session?.username ?? null
  // 所选账户被服务端拒绝（已删除、不再属于本人等）：回到主账户，不登出。已有会话时客户端层带来主账户的令牌，
  // 以它重新进入会话：各页的取数与私有连接随之换成主账户，旧账户的数据不留在页面上（docs/specs/trading-accounts.md 5.2）。
  useEffect(() => onAccountDropped((fallback) => {
    setDropped(true)
    const username = usernameRef.current
    if (fallback !== null && username !== null) enterRef.current({ token: fallback.token, username }, fallback.expiresInS, { keepAccount: true })
  }), [])
  const authLostRef = useRef(authLost)
  authLostRef.current = authLost
  const busy = useRef(false)
  const wasAuthed = useRef(false)

  // 登录期间取一次列表（换账户不换用户，不重取）；退出或会话丢了就清掉列表与所选账户
  useEffect(() => {
    if (!authed) {
      setState('idle')
      setList([])
      setError(null)
      // 页面刷新后会话还在恢复（session 暂时为空）时要保留所选账户；真的退出、丢了会话才清
      if (wasAuthed.current) { setSelectedAccount(null); clearSecurityKnown() }
      wasAuthed.current = false
      return
    }
    wasAuthed.current = true
    if (!enabled) { setState('unavailable'); return }
    const token = tokenRef.current
    if (token === null) return
    let alive = true
    setState('loading')
    listSubaccounts(token).then(
      (items) => { if (alive) { setList(items); setState('available'); setError(null) } },
      (e: unknown) => {
        if (!alive) return
        if (isAuthLost(e)) { authLostRef.current(); return }
        setError(e)
        setState(isNotEnabled(e) ? 'unavailable' : 'error')
      },
    )
    return () => { alive = false }
  }, [authed, enabled, nonce])

  const mainId = list.find((a) => a.isMain)?.id ?? null
  // 所选编号以存储里的为准（登录时已清、切换时才设）；不在列表里就当主账户
  // 功能关着时刷新不带账户编号、令牌是主账户的，所以遗留的编号不算；功能开着时它就是令牌实际所属的账户
  const selectedId = authed && enabled ? getSelectedAccount() : null
  // 列表读到之前（读失败、超时、限流）也不能当成主账户：令牌属于所选账户，界面按编号显示并给重试
  const currentId = selectedId ?? (state === 'available' ? mainId : null)

  const switchTo = useCallback(async (id: string): Promise<unknown> => {
    if (busy.current) return null
    if (session === null) return null
    busy.current = true
    setSwitching(true)
    try {
      const g = await switchAccount(id)
      const isMain = list.find((a) => a.id === id)?.isMain === true
      setSelectedAccount(isMain ? null : id)
      // 新令牌 = 新的会话句柄：私有连接、各页的取数都随之换成这个账户（keepAccount：这是切换，不是新登录）
      enter({ token: g.token, username: session.username }, g.expiresInS, { keepAccount: true })
      return null
    } catch (e) {
      if (isAuthLost(e)) authLostRef.current() // 刷新 cookie 已失效：回登录页
      return e
    } finally {
      busy.current = false
      setSwitching(false)
    }
  }, [enter, list, session])

  const create = useCallback(async (label: string, idempotencyKey: string): Promise<SubAccount> => {
    const token = tokenRef.current
    if (token === null) throw new Error('not logged in')
    const made = await createSubaccount(token, label, idempotencyKey)
    setList((prev) => (prev.some((a) => a.id === made.id) ? prev : [...prev, made]))
    return made
  }, [])

  const value = useMemo<TradingAccountsApi>(() => ({
    state, error, list, currentId, selectedId, switching, switchTo, create, reload: () => setNonce((n) => n + 1), createOpen, setCreateOpen,
    full: list.length >= MAX_TRADING_ACCOUNTS, dropped, ackDropped: () => setDropped(false),
  }), [state, error, list, currentId, selectedId, switching, switchTo, create, createOpen, dropped])
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>
}
