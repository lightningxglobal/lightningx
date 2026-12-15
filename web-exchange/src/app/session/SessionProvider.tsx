// 会话上下文：沿用原 App.tsx 的行为（规划第 3 节）——令牌只在内存、页面加载时用刷新 cookie 换令牌、
// 注销直到服务端确认。这里只是把它从「整站先登录」改成路由下的一个上下文：
// 行情不登录可看（6.1），需要登录的页面由 guards.tsx 拦。
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useLocation, useNavigate } from 'react-router'
import { ApiError, logout, restoreSession } from '../../api'
import { backoffMs, clearSession, markLogoutPending, onSessionLost, saveSession, setSelectedAccount, storedHint, type Session } from '../../api/session'
import { loginPath } from '../paths'

/**
 * 注销直到服务端确认：200（或两种凭据都无效的 2009）才算退出。9001、网络错误、别的失败都不清状态
 * （清了就失去重试注销的凭据，而别的网关在总线恢复前并不知道这个会话已退出）：保留令牌与 cookie，退避重试。
 * token 省略 = 刷新页面后只剩 cookie。cancelled 为真时停止重试（组件卸载）。
 */
export async function logoutUntilConfirmed(token: string | undefined, cancelled: () => boolean): Promise<boolean> {
  for (let attempt = 0; !cancelled(); attempt++) {
    try {
      await logout(token)
      return true
    } catch (e) {
      if (e instanceof ApiError && e.envelope?.errCode === 2009) return true
      await new Promise((resolve) => setTimeout(resolve, backoffMs(attempt)))
    }
  }
  return false
}

/**
 * restoring：上一次页面留下了用户名，正在用 cookie 换令牌（界面等它，不闪登录页）；
 * anonymous：没有会话（没留下用户名时也在后台试着换令牌——新标签页共用 cookie——换到了就变 authenticated）；
 * leaving：没有令牌、上一次注销还没确认，正在凭 cookie 接着退。
 */
export type SessionStatus = 'restoring' | 'anonymous' | 'authenticated' | 'leaving'

export interface SessionApi {
  status: SessionStatus
  session: Session | null
  /** 注销已发出、服务端还没确认（可能同时还持有会话）。 */
  leaving: boolean
  /** 会话是用户自己退出的（而不是丢了）：守卫据此决定回登录页时带不带回跳地址。 */
  loggedOut: boolean
  /** 登录成功：存会话。跳转由登录页自己做（回到原地址）。 */
  enter: (s: Session, expiresInS?: number, opts?: { keepAccount?: boolean }) => void
  /** 用户点退出：直到服务端确认才清状态，然后回登录页。 */
  logout: () => void
  /** 凭据没了（2009 且刷新也不认）：清会话，回登录页，登录后回到当前地址。 */
  authLost: () => void
}

const SessionContext = createContext<SessionApi | null>(null)

export function useSession(): SessionApi {
  const v = useContext(SessionContext)
  if (v === null) throw new Error('useSession must be used inside <SessionProvider>')
  return v
}

export function SessionProvider({ children }: { children: ReactNode }) {
  const hint = useRef(storedHint()).current
  const [session, setSession] = useState<Session | null>(null)
  const [restoring, setRestoring] = useState(!(hint?.logoutPending ?? false))
  const [leaving, setLeaving] = useState(hint?.logoutPending ?? false)
  const [loggedOut, setLoggedOut] = useState(false)
  const sessionRef = useRef<Session | null>(null)
  const alive = useRef(true)
  const navigate = useNavigate()
  const location = useLocation()
  const here = useRef('')
  here.current = `${location.pathname}${location.search}`

  const enter = useCallback((s: Session, expiresInS?: number, opts?: { keepAccount?: boolean }) => {
    saveSession(s, expiresInS, opts)
    sessionRef.current = s
    setSession(s)
    setRestoring(false)
    setLoggedOut(false)
  }, [])

  const leave = useCallback((returnHere: boolean) => {
    const had = sessionRef.current !== null
    clearSession()
    sessionRef.current = null
    setSession(null)
    setLeaving(false)
    setLoggedOut(!returnHere)
    // 本来就没登录（比如没有 cookie 的访客）不跳转：行情不登录可看
    if (had || !returnHere) void navigate(loginPath(returnHere ? here.current : undefined), { replace: true })
  }, [navigate])

  const startLogout = useCallback((token: string | undefined) => {
    markLogoutPending()
    setLeaving(true)
    void logoutUntilConfirmed(token, () => !alive.current).then((done) => { if (done && alive.current) leave(false) })
  }, [leave])

  useEffect(() => {
    alive.current = true
    const stopLost = onSessionLost(() => leave(true))
    if (hint?.logoutPending === true) {
      startLogout(undefined) // 刷新页面时上一次注销还没确认：凭 cookie 接着退
    } else {
      // 页面加载：用 cookie 换一个访问令牌；新标签页共用 cookie，不必重新登录。
      void restoreSession(() => !alive.current).then((g) => {
        if (!alive.current || sessionRef.current !== null) return // 期间已手动登录
        if (g === null) {
          setSelectedAccount(null) // 没有恢复出会话：遗留的所选账户编号作废
          setRestoring(false)
        } else enter({ token: g.token, username: hint?.username ?? '' }, g.expiresInS, { keepAccount: true }) // 页面刷新：保留所选账户
      })
    }
    return () => {
      alive.current = false
      stopLost()
    }
    // 只在挂载时跑一次：与原 App.tsx 相同
  }, [])

  const value = useMemo<SessionApi>(() => {
    const status: SessionStatus = session !== null ? 'authenticated' : leaving ? 'leaving' : restoring && hint !== null ? 'restoring' : 'anonymous'
    return {
      status,
      session,
      leaving,
      loggedOut,
      enter,
      logout: () => startLogout(sessionRef.current?.token),
      authLost: () => leave(true),
    }
  }, [session, leaving, loggedOut, restoring, hint, enter, startLogout, leave])

  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>
}
