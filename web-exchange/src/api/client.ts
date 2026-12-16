import { rust, grant, read, RustError } from './rust/http'
import { bearer } from './session'
// REST 客户端的请求内核：一个函数一个端点，返回解码后的本地类型；各领域的端点在同目录的领域文件里（index.ts 汇总基座的那些）。
// 一律用相对路径 /api/v1/...（dev 由 Vite 代理到服务端），代码里不出现 host 和端口。
import { V1 } from '../apiPaths'
import { errorEnvelope } from './fromWire'
import type { ErrorEnvelope } from './types'
import { applyRefresh, backoffMs, currentToken, getSelectedAccount, hasActiveSession, sessionEpoch, setSelectedAccount, isLogoutPending, renewToken, setRefresher, tokenExpiresWithin, type RefreshOutcome } from './session'

/** 请求失败。envelope 为 null 表示根本没拿到信封（网络不通、网关 502、响应不是 JSON）。 */
export class ApiError extends Error {
  readonly status: number
  readonly envelope: ErrorEnvelope | null
  /**
   * 没有信封时是哪一种失败（界面按它给本站文案，见 shared/errors）：network 请求没发出去或没有应答；
   * bad-response 应答不是合法 JSON；session-renewed 会话续上了但这个请求不能自动重放；http 其余（如代理层的 502）。
   */
  readonly kind: ApiErrorKind
  /** 错误应答信封里的 data（没有就是 null）：例如 2016 的 ticket、切换被拒的 account_id。 */
  readonly data: unknown
  constructor(status: number, envelope: ErrorEnvelope | null, message: string, kind: ApiErrorKind = 'http', data: unknown = null) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.envelope = envelope
    this.kind = kind
    this.data = data
  }
}

export type ApiErrorKind = 'http' | 'network' | 'bad-response' | 'session-renewed'

interface RequestOptions {
  token?: string
  body?: unknown
  idempotencyKey?: string
  onResponseHeaders?: (headers: Headers) => void
  /** 认证端点本身（刷新、退出）：2009 不再触发「刷新后重放」。 */
  noRefresh?: boolean
  /** 超时（毫秒）：到点就中止请求，按网络错误处理。不给就不设（行情类读取靠自己的重试节奏）。 */
  timeoutMs?: number
  signal?: AbortSignal
}

const AUTH_LOST = 2009
/** 令牌有效但账户的权限范围不含此操作（403）：刷新和重新登录都没用，不刷新、不重放、不登出。 */
export const SCOPE_DENIED = 2015

export function isScopeDenied(e: unknown): boolean {
  return errCodeOf(e) === SCOPE_DENIED
}

function errCodeOf(e: unknown): number | undefined {
  return e instanceof ApiError ? e.envelope?.errCode : undefined
}

/** 自动重放只限 GET，或带幂等凭据（Idempotency-Key / client_order_id）的写请求：同一个凭据，服务端判重。 */
function replayable(method: string, opts: RequestOptions): boolean {
  if (method === 'GET') return true
  if (opts.idempotencyKey !== undefined) return true
  const b = opts.body
  return typeof b === 'object' && b !== null && typeof (b as Record<string, unknown>)['client_order_id'] === 'string'
}

/**
 * 带令牌的请求。得 2009（令牌过期或被撤销）时：单飞刷新一次，成功就把这个请求只重放一次（2009 是网关在认证阶段、
 * 请求执行之前返回的，重放安全；仍只限可判重的请求）。刷新也 2009 或重放又 2009，把 2009 抛给调用方（回登录页）；
 * 刷新得 9003（暂时无法确认）原样抛出，不当成登出。退出途中不刷新。
 */
export async function request(method: string, path: string, opts: RequestOptions = {}): Promise<unknown> {
  try {
    return await send(method, path, opts)
  } catch (e) {
    if (opts.token === undefined || opts.noRefresh === true || errCodeOf(e) !== AUTH_LOST || isLogoutPending()) throw e
    opts.signal?.throwIfAborted()
    const r = await refreshNow()
    if (!r.ok) throw r.denied ? e : r.error
    if (!replayable(method, opts)) throw new ApiError(0, null, '会话已自动续期，请重试刚才的操作', 'session-renewed')
    return await send(method, path, opts)
  }
}

async function send(method: string, path: string, opts: RequestOptions): Promise<unknown> {
  if (rust) throw new ApiError(404, {errCode:1017,errMsg:'Unavailable',retry:'RETRY_NEVER',retryAfterMs:0n,requestId:''}, 'Unavailable on Rust')
  opts.signal?.throwIfAborted()
  const headers: Record<string, string> = {}
  // 调用方传的是登录时的令牌；发出去的是它最新的续期。
  if (opts.token !== undefined) headers['Authorization'] = `Bearer ${currentToken(opts.token)}`
  if (opts.idempotencyKey !== undefined) headers['Idempotency-Key'] = opts.idempotencyKey
  const init: RequestInit = { method, headers, credentials: 'same-origin' }
  if (opts.timeoutMs !== undefined) {
    const timeout = AbortSignal.timeout(opts.timeoutMs)
    init.signal = opts.signal === undefined ? timeout : AbortSignal.any([opts.signal, timeout])
  } else if (opts.signal !== undefined) {
    init.signal = opts.signal
  }
  if (opts.body !== undefined) {
    headers['Content-Type'] = 'application/json'
    init.body = JSON.stringify(opts.body)
  }

  let res: Response
  try {
    res = await fetch(path, init)
  } catch (e) {
    throw new ApiError(0, null, `网络不可达：${e instanceof Error ? e.message : String(e)}`, 'network')
  }

  const renewed = res.headers.get('X-Session-Token')
  const renewedUntil = res.headers.get('X-Session-Expires-At')
  if (opts.token !== undefined && renewed !== null && renewedUntil !== null) renewToken(opts.token, renewed, renewedUntil)

  const text = await res.text()
  let json: unknown
  try {
    json = text === '' ? null : JSON.parse(text)
  } catch {
    json = undefined
  }

  if (!res.ok) {
    let envelope: ErrorEnvelope | null = null
    try {
      envelope = errorEnvelope(json, 'error')
    } catch {
      // 不是信封形状（比如代理层的 502）：保留 null，不编造码
    }
    const data = envelope !== null && typeof json === 'object' && json !== null ? ((json as Record<string, unknown>)['data'] ?? null) : null
    throw new ApiError(res.status, envelope, envelope ? `${envelope.errCode} ${envelope.errMsg}` : `HTTP ${res.status}`, 'http', data)
  }
  if (json === undefined) throw new ApiError(res.status, null, '响应不是合法 JSON', 'bad-response')
  opts.onResponseHeaders?.(res.headers)
  return json
}

export function strField(v: unknown, key: string): string {
  if (typeof v !== 'object' || v === null || typeof (v as Record<string, unknown>)[key] !== 'string') {
    throw new Error(`响应缺少字符串字段 ${key}`)
  }
  return (v as Record<string, string>)[key] as string
}

export function intField(v: unknown, key: string): number {
  const n = typeof v === 'object' && v !== null ? (v as Record<string, unknown>)[key] : undefined
  if (typeof n !== 'number' || !Number.isInteger(n) || n < 0) throw new Error(`响应缺少整数字段 ${key}`)
  return n
}

export interface Granted {
  token: string
  /** 访问期的到期（之后靠续期延长），不是会话的到期。 */
  accessExpiresAt: string
  /** 访问令牌的剩余寿命（秒，相对时长）：定时用它，不拿 expires_at 与本机时钟比。 */
  expiresInS: number
}

export function granted(r: unknown): Granted {
  return { token: strField(r, 'token'), accessExpiresAt: strField(r, 'expires_at'), expiresInS: intField(r, 'expires_in_s') }
}

/**
 * 注销。token 省略时只凭 cookie（刷新页面后内存里没有访问令牌）。
 * 只有 200（或两种凭据都无效的 2009）才算退出；9001、网络错误都抛出，调用方保留状态重试。
 */
export async function logout(token?: string): Promise<void> {
  if (rust) {
    if (!token) return
    try {
      await read('auth/logout', token, {})
    } catch (e) {
      if (!(e instanceof RustError && e.status === 401)) throw e
    }
    return
  }
  await request('POST', `${V1}/auth/logout`, { ...(token === undefined ? {} : { token }), noRefresh: true })
}

// ---- 刷新 ----

/** 与网关的刷新路由一致；换 /api 前缀时只改这里。 */
export const REFRESH_PATH = `${V1}/auth/refresh`

/**
 * 交易账户切换（docs/specs/trading-accounts.md 4.1）：刷新时要不要带本标签页所选的账户编号。由账户包在应用挂载时显式登记
 * （enabled 为假——功能没开——刷新一律不带 account_id）；没登记就是不带。页面刷新与到点续期都经 refreshNow，
 * 所以切换之后的续期不会悄悄换回主账户。
 */
let accountSwitch: { enabled: () => boolean } | null = null
export function registerAccountSwitch(cfg: { enabled: () => boolean } | null): void {
  accountSwitch = cfg
}

const droppedListeners = new Set<(fallback: Granted | null) => void>()
/** 服务端不认所选账户、已经清掉它时通知（界面提示用户）。返回取消订阅。 */
export function onAccountDropped(fn: (fallback: Granted | null) => void): () => void {
  droppedListeners.add(fn)
  return () => { droppedListeners.delete(fn) }
}

/**
 * 带账户编号的刷新被拒成「所选账户不可用」：422/1001 且应答 data 带 account_id（docs/specs/trading-accounts.md 5.2）。
 * 只认这一种：没有 account_id 的 1001 是请求本身不合规、别的码是暂时失败，都不触发回到主账户。
 */
export function isTargetRejected(e: unknown): boolean {
  if (!(e instanceof ApiError) || e.status !== 422 || errCodeOf(e) !== 1001) return false
  const d = e.data
  return typeof d === 'object' && d !== null && typeof (d as Record<string, unknown>)['account_id'] === 'string'
}

/** superseded：发出时的会话已经不是现在这个（切换了账户、重新登录、退出），结果被丢弃，不是失败也不是登出。 */
export type RefreshResult = ({ ok: true } & Granted) | { ok: false; denied: boolean; superseded?: boolean; error: ApiError }

let inflight: Promise<RefreshResult> | null = null

/**
 * 用刷新 cookie 换新的访问令牌，同一时刻只有一个在飞（并发的调用共用同一个结果）。
 * 2009 = 凭据没了（denied）；9003、网络错误、别的 5xx = 暂时不可知（不 denied，不登出）。
 * 成功就把新令牌放进内存里的会话（若已有会话）——前提是发出请求之后会话没有变过（sessionEpoch）。
 * 带了所选账户编号却被服务端拒成「所选账户不可用」：清掉所选编号、改不带编号再刷新一次，回到主账户，**不登出**
 * （用户 2026-11-17；docs/specs/trading-accounts.md 5.2）。页面刚加载（还没有会话）时直接用主账户的令牌；已经有会话时，
 * 通知界面带上主账户的令牌（fallback），由界面以它重新进入会话（各页取数与私有连接随之换成主账户，旧账户的数据不留）。
 */
export function refreshNow(): Promise<RefreshResult> {
  inflight ??= (async (): Promise<RefreshResult> => {
    const started = sessionEpoch()
    try {
      const account = accountSwitch?.enabled() === true ? getSelectedAccount() : null
      let g: Granted
      try {
        g = rust ? grant(await read('auth/refresh',bearer(),{})) : granted(await send('POST', REFRESH_PATH, account === null ? {} : { body: { account_id: account } }))
      } catch (e) {
        if (account === null || !isTargetRejected(e)) throw e
        setSelectedAccount(null)
        g = granted(await send('POST', REFRESH_PATH, {}))
        if (sessionEpoch() !== started) return { ok: false, denied: false, superseded: true, error: new ApiError(0, null, 'session changed during refresh') }
        const live = hasActiveSession()
        if (live) applyRefresh(g.token, g.accessExpiresAt, g.expiresInS)
        for (const l of droppedListeners) l(live ? g : null)
        return { ok: true, ...g }
      }
      if (sessionEpoch() !== started) return { ok: false, denied: false, superseded: true, error: new ApiError(0, null, 'session changed during refresh') }
      applyRefresh(g.token, g.accessExpiresAt, g.expiresInS)
      return { ok: true, ...g }
    } catch (e) {
      const error = e instanceof ApiError ? e : new ApiError(0, null, e instanceof Error ? e.message : String(e))
      return { ok: false, denied: e instanceof RustError ? e.status===401 : errCodeOf(error) === AUTH_LOST, error }
    }
  })().finally(() => { inflight = null })
  return inflight
}

setRefresher(async (): Promise<RefreshOutcome> => {
  const r = await refreshNow()
  return r.ok ? 'ok' : r.denied ? 'denied' : 'retry'
})

/**
 * 页面加载：用 cookie 换一个访问令牌。拿到返回令牌；凭据没了返回 null（登录页）；
 * 暂时不可知（9003、网络）就退避重试，直到 cancelled() 为真（返回 null 且不当成登出的结论，调用方应已不再关心）。
 */
export async function restoreSession(cancelled: () => boolean): Promise<Granted | null> {
  if (rust) return null
  for (let attempt = 0; !cancelled(); attempt++) {
    const r = await refreshNow()
    if (r.ok) return r
    if (r.denied || r.superseded === true) return null
    await new Promise((resolve) => setTimeout(resolve, backoffMs(attempt)))
  }
  return null
}

/**
 * 私有 WS 登录要一个活的访问令牌：快到期（30 s 内）或已过期就先刷新再登录。
 * 令牌新鲜时同步返回（连接不多等一拍）；凭据没了返回 null（登录失败，回登录页）；
 * 暂时不可知则 reject，调用方当作一次断线、退避重连，不登出。
 */
export function tokenForLogin(login: string): string | Promise<string | null> {
  if (!tokenExpiresWithin(login, 30_000)) return currentToken(login)
  return refreshNow().then((r) => {
    if (r.ok) return currentToken(login)
    if (r.denied) return null
    throw r.error
  })
}

/** 问一次令牌还认不认：取一条委托，结果不要。认就正常返回，不认抛 2009。 */
export async function checkSession(token: string): Promise<void> {
  await request('GET', `${V1}/orders?limit=1`, { token })
}
