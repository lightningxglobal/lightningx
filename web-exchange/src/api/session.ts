export const bearer = () => active?.token
// 会话：访问令牌只放内存（模块变量），不写任何存储。刷新靠网关写的 HttpOnly cookie（脚本读不到），
// 页面加载时用它换一个新的访问令牌（api.ts 的 restoreSession）。
// sessionStorage 里只有非凭据信息：用户名（显示用）和「正在退出」标记（刷新页面后继续退出，不去刷新令牌）。
// 存取都包 try/catch——隐私模式或禁用站点数据时 sessionStorage 会抛，界面照常工作。
const KEY = 'matching.user'

export interface Session {
  token: string
  username: string
}

export interface StoredHint {
  username: string
  logoutPending: boolean
}

/** 后台刷新的结果：ok 已换上新令牌；denied 凭据没了（回登录页）；retry 暂时不可知（退避重试，不登出）。 */
export type RefreshOutcome = 'ok' | 'denied' | 'retry'

// 令牌续期（G1）与刷新：访问期过半时，REST 响应头 X-Session-Token 或私有 WS 的 session 帧带来新令牌；
// 过期前 ~70% 处没等到续期就主动刷新。新令牌就地替换（currentToken），不改 React 状态：
// 按登录建立的 WS 连接不因续期而重连。并发请求的响应可能乱序带回续期令牌：只留到期最晚的那个。
let active: {
  login: string
  username: string
  token: string
  /** 服务端给的到期时刻（毫秒），只用来比较两个令牌谁更晚，不与本机时钟比。 */
  expiresAt: number
  /** 最近一次拿到的访问期长度（秒，服务端的相对时长）。 */
  lifetimeS: number
  /** 本机单调推算的到期（毫秒，Date.now() + 相对时长）：0 表示不知道。 */
  deadline: number
} | null = null
let logoutPending = false
// 会话代号：每次建立（saveSession）或清除（clearSession）会话就加一。在飞的刷新回来时代号变了，说明它属于上一个会话或上一个账户，
// 结果必须丢弃——否则晚到的旧账户令牌会盖掉刚换上的新令牌（顶栏显示新账户，请求却落在旧账户上）。
let epoch = 0
export const sessionEpoch = (): number => epoch
/** 内存里现在有没有会话。 */
export const hasActiveSession = (): boolean => active !== null

function readHint(): StoredHint | null {
  try {
    const raw = sessionStorage.getItem(KEY)
    if (raw === null) return null
    const v: unknown = JSON.parse(raw)
    if (typeof v === 'object' && v !== null) {
      const { username, logoutPending: pending } = v as Record<string, unknown>
      if (typeof username === 'string') return { username, logoutPending: pending === true }
    }
  } catch {
    // 读不到就当没有
  }
  return null
}

function writeHint(h: StoredHint | null): void {
  try {
    if (h === null) sessionStorage.removeItem(KEY)
    else sessionStorage.setItem(KEY, JSON.stringify(h))
  } catch {
    // 存不了就只活在内存里
  }
}

/** 上一次页面留下的非凭据信息（用户名、是否在退出途中）。没有凭据：拿令牌要靠刷新。 */
export function storedHint(): StoredHint | null {
  return readHint()
}

/** lifetimeS：登录应答的 expires_in_s。不知道（测试替身）就不排主动刷新。 */
export function saveSession(s: Session, lifetimeS?: number, opts: { keepAccount?: boolean } = {}): void {
  epoch++
  // 新登录从主账户开始：上一个会话遗留的所选账户编号不能让新会话名不副实。切换账户与页面刷新后的恢复才保留它
  if (opts.keepAccount !== true) setSelectedAccount(null)
  active = { login: s.token, username: s.username, token: s.token, expiresAt: 0, lifetimeS: lifetimeS ?? 0, deadline: 0 }
  logoutPending = false
  writeHint({ username: s.username, logoutPending: false })
  arm(lifetimeS)
}

/** 现在该发的令牌：login（这次登录时拿到的令牌）最新的续期；没有续期、或已换了登录，就是它本身。 */
export function currentToken(login: string): string {
  return active !== null && active.login === login ? active.token : login
}

/** 这个登录的令牌是否在 withinMs 内到期（或已过期）。不知道到期时刻就当没到。 */
export function tokenExpiresWithin(login: string, withinMs: number): boolean {
  if (active === null || active.login !== login || active.deadline === 0) return false
  return Date.now() >= active.deadline - withinMs
}

/**
 * 记下 login（发出请求时的那次登录）的一次续期：只接受比已有续期到期更晚的。
 * 已经退出、换了登录之后才回来的旧响应不算——否则上一个用户的令牌会被存到这一个名下。
 */
export function renewToken(login: string, token: string, expiresAt: string): void {
  const at = Date.parse(expiresAt)
  if (active === null || active.login !== login || token === '' || Number.isNaN(at) || at <= active.expiresAt) return
  active.token = token
  active.expiresAt = at
  arm(active.lifetimeS) // 带内续期没有相对时长：按上一个访问期的长度重排计时器
}

/** 刷新端点换来的新访问令牌（同一个会话）。到期用服务端给的相对时长 expiresInS 推算。 */
export function applyRefresh(token: string, expiresAt: string, expiresInS: number): void {
  if (active === null || token === '') return
  const at = Date.parse(expiresAt)
  if (!Number.isNaN(at) && at >= active.expiresAt) {
    active.token = token
    active.expiresAt = at
  }
  active.lifetimeS = expiresInS
  arm(expiresInS)
}

// 交易账户切换（docs/specs/trading-accounts.md 5.2）：所选账户编号记在本标签页的会话存储里，页面刷新时带着它去刷新令牌，
// 两个标签页可以各看一个账户。账户编号不是凭据（只有数字）；令牌与口令仍不进任何存储。与用户名一样放在这个会话模块里，退出时一并清掉。
const ACCOUNT_KEY = 'matching.tradingAccount'

/** 本标签页所选的交易账户编号；null = 主账户（或没选过）。只认纯数字。 */
export function getSelectedAccount(): string | null {
  try {
    const v = sessionStorage.getItem(ACCOUNT_KEY)
    return v !== null && /^\d+$/.test(v) ? v : null
  } catch {
    return null
  }
}

export function setSelectedAccount(id: string | null): void {
  try {
    if (id === null) sessionStorage.removeItem(ACCOUNT_KEY)
    else sessionStorage.setItem(ACCOUNT_KEY, id)
  } catch {
    // 存不了就只活在内存里
  }
}

/** 退出（本地）：丢掉令牌与用户名，停掉计时器。cookie 由网关在退出成功时清。 */
export function clearSession(): void {
  epoch++
  setSelectedAccount(null)
  active = null
  logoutPending = false
  disarm()
  writeHint(null)
}

/** 退出途中：不再刷新令牌；刷新页面后也记得（cookie 还在，继续凭它退出）。 */
export function markLogoutPending(): void {
  logoutPending = true
  disarm()
  writeHint({ username: active?.username ?? readHint()?.username ?? '', logoutPending: true })
}

export function isLogoutPending(): boolean {
  return logoutPending
}

// ---- 主动刷新计时器 ----

type Refresher = () => Promise<RefreshOutcome>
let refresher: Refresher | null = null
let timer: ReturnType<typeof setTimeout> | null = null
let backoffAttempt = 0
let lostListeners = new Set<() => void>()
let listening = false

const REFRESH_AT = 0.7 // 访问期的 70% 处刷新（≈ 到期前 45–65 s，3 分钟时）
const WAKE_WINDOW_MS = 30_000
const BACKOFF_BASE_MS = 1_000
const BACKOFF_MAX_MS = 30_000

/** api.ts 在加载时登记：session 不直接依赖网络层。 */
export function setRefresher(fn: Refresher): void {
  refresher = fn
}

/** 后台刷新得到「凭据没了」时通知（App 回登录页）。返回取消订阅。 */
export function onSessionLost(fn: () => void): () => void {
  lostListeners.add(fn)
  return () => { lostListeners.delete(fn) }
}

function disarm(): void {
  if (timer !== null) clearTimeout(timer)
  timer = null
  backoffAttempt = 0
}

function arm(lifetimeS: number | undefined): void {
  disarm()
  if (active === null || logoutPending || lifetimeS === undefined || lifetimeS <= 0) return
  active.deadline = Date.now() + lifetimeS * 1000
  listen()
  timer = setTimeout(fire, lifetimeS * 1000 * REFRESH_AT * (0.9 + 0.2 * Math.random()))
}

/** 指数退避加抖动：首次 ≥ 0.5 s、不超过 30 s。服务端的 retry_after_ms（刷新 9003、注销 9001 都是 1 s）不高于首个下界，所以不另读。 */
export function backoffMs(attempt: number): number {
  const base = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** attempt)
  return base * (0.5 + 0.5 * Math.random())
}

function fire(): void {
  timer = null
  const a = active
  if (a === null || logoutPending || refresher === null) return
  void refresher().then((o) => {
    if (active !== a) return // 期间退出或换了登录
    if (o === 'retry') timer = setTimeout(fire, backoffMs(backoffAttempt++))
    else if (o === 'denied') for (const f of lostListeners) f()
    // ok：applyRefresh 已重排计时器
  })
}

// 后台标签页的计时器会被冻结，合盖再开更是如此：回到前台或网络恢复时，令牌若快到期或已过期，
// 随机延迟 0–1 s（避免多个标签页同时涌上去）后刷新一次。
function listen(): void {
  if (listening || typeof document === 'undefined') return
  listening = true
  const wake = () => {
    if (active === null || logoutPending || document.visibilityState === 'hidden') return
    if (!tokenExpiresWithin(active.login, WAKE_WINDOW_MS)) return
    if (timer !== null) clearTimeout(timer)
    timer = setTimeout(fire, Math.random() * 1000)
  }
  document.addEventListener('visibilitychange', wake)
  window.addEventListener('online', wake)
}

/** 测试用：回到初始状态。 */
export function resetSessionForTest(): void {
  active = null
  logoutPending = false
  disarm()
  lostListeners = new Set()
}
