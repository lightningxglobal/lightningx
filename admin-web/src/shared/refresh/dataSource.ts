import { getCurrentScope, onScopeDispose, readonly, ref, shallowRef, type Ref } from 'vue'
import { parseDurationMs } from './parseDuration.ts'
import { ApiError, BadResponseError, ERR_AUTH_FAILED, ERR_FORBIDDEN, UnreachableError } from '../../api/client.ts'

// 只读数据源的统一刷新框架（docs/specs/admin-web.md §6.1 规则 1–4、6、8、9）。
// 写请求绝不使用它：本框架会在失败后自动重试，写请求不可以。

export type SourceStatus = 'loading' | 'ok' | 'failed' | 'paused'
export type RefreshErrorKind = 'unreachable' | 'bad_response' | 'forbidden' | 'api' | 'unknown'
// 键集合只此一份（给 i18n 校验用）；Record 约束保证漏写或多写都编译不过。
export const SOURCE_STATUSES = Object.keys({ loading: 0, ok: 0, failed: 0, paused: 0 } satisfies Record<SourceStatus, 0>) as SourceStatus[]
export const REFRESH_ERROR_KINDS = Object.keys({ unreachable: 0, bad_response: 0, forbidden: 0, api: 0, unknown: 0 } satisfies Record<RefreshErrorKind, 0>) as RefreshErrorKind[]
export interface RefreshError {
  kind: RefreshErrorKind
  code?: number
  requestId?: string
}

export interface SourceOptions<T> {
  key: string
  fetch: (signal: AbortSignal) => Promise<T>
  defaultIntervalMs: number
  minIntervalMs: number
  backoffBaseMs?: number
  backoffMaxMs: number
  // 个别失败不走指数退避（如行情 9001 是部署问题，按低频固定间隔重试）：返回毫秒数即用它，返回 null 走默认退避。
  // 返回值已由调用方与 retryAfterMs 取较大者。
  failureDelay?: (e: unknown) => number | null
  // 页面重新可见时「立即补一次」的随机错开上限（规则 9），默认 500。
  visibleJitterMs?: number
  random?: () => number
  now?: () => number
  // 用户选择的间隔与暂停存 localStorage 的键（try/catch）；不给就不存。
  storageKey?: string
  // 收到 2013：调用方清会话；本框架同时停全部数据源。
  onAuthFailed?: (e: unknown) => void
}

export function classifyError(e: unknown): RefreshError {
  if (e instanceof ApiError) {
    if (e.errCode === ERR_FORBIDDEN) return { kind: 'forbidden', code: e.errCode, requestId: e.requestId }
    return { kind: 'api', code: e.errCode, requestId: e.requestId }
  }
  if (e instanceof UnreachableError) return { kind: 'unreachable' }
  if (e instanceof BadResponseError) return { kind: 'bad_response' }
  return { kind: 'unknown' }
}

export function retryAfterOf(e: unknown): number {
  if (!(e instanceof ApiError)) return 0
  return parseDurationMs(e.retryAfterMs) ?? 0 // 仅时长，不是价量金额
}

// 退避：指数＋抖动（0.5–1 倍），封顶；再与 retryAfterMs 取较大者。
export function backoffDelay(failures: number, base: number, max: number, retryAfterMs: number, rnd: number): number {
  const exp = Math.min(max, base * 2 ** Math.max(0, failures - 1))
  const jittered = Math.round(exp * (0.5 + rnd * 0.5))
  return Math.max(jittered, retryAfterMs)
}

export interface DataSource<T> {
  readonly key: string
  readonly data: Readonly<Ref<T | null>>
  readonly lastSuccessAt: Readonly<Ref<number | null>>
  readonly lastError: Readonly<Ref<RefreshError | null>>
  readonly status: Readonly<Ref<SourceStatus>>
  readonly refreshing: Readonly<Ref<boolean>>
  readonly intervalMs: Readonly<Ref<number>>
  readonly paused: Readonly<Ref<boolean>>
  readonly minIntervalMs: number
  refresh(reset?: 'query'): Promise<void>
  setIntervalMs(ms: number): void
  setPaused(p: boolean): void
  subscribe(): void
  unsubscribe(): void
  halt(): void
  destroy(): void
}

interface Stored {
  intervalMs?: number
  paused?: boolean
}

export function createDataSource<T>(opts: SourceOptions<T>): DataSource<T> {
  const rnd = opts.random ?? Math.random
  const now = opts.now ?? Date.now
  const base = opts.backoffBaseMs ?? 1000
  const jitterVisible = opts.visibleJitterMs ?? 500

  const data = shallowRef<T | null>(null)
  const lastSuccessAt = ref<number | null>(null)
  const lastError = ref<RefreshError | null>(null)
  const status = ref<SourceStatus>('loading')
  const refreshing = ref(false)
  const intervalMs = ref(opts.defaultIntervalMs)
  const paused = ref(false)

  let subs = 0
  let hidden = typeof document !== 'undefined' && document.visibilityState === 'hidden'
  let halted = false // 2014：只停该数据源
  let failures = 0
  let retryUntil = 0 // 失败后最早允许自动重发的时刻（退避与 retryAfterMs 的结果）
  let timer: ReturnType<typeof setTimeout> | null = null
  type Inflight = { ctrl: AbortController; promise: Promise<void> }
  let inflight = null as Inflight | null

  // 用户选择（规则 5）
  try {
    if (opts.storageKey) {
      const raw = window.localStorage.getItem(opts.storageKey)
      const s = raw ? (JSON.parse(raw) as Stored) : {}
      if (typeof s.intervalMs === 'number' && s.intervalMs >= opts.minIntervalMs) intervalMs.value = s.intervalMs
      if (s.paused === true) {
        paused.value = true
        status.value = 'paused'
      }
    }
  } catch {
    // 存储不可用：只在本次页面生效
  }
  function persist() {
    if (!opts.storageKey) return
    try {
      window.localStorage.setItem(opts.storageKey, JSON.stringify({ intervalMs: intervalMs.value, paused: paused.value }))
    } catch {
      // 同上
    }
  }

  function active(): boolean {
    return subs > 0 && !paused.value && !hidden && !halted
  }
  function clearTimer() {
    if (timer !== null) clearTimeout(timer)
    timer = null
  }
  function schedule(delay: number) {
    clearTimer()
    if (!active()) return
    timer = setTimeout(() => {
      timer = null
      void run()
    }, delay)
  }
  // 自动路径（暂停恢复、改间隔、重新可见）不得越过退避与 retryAfter；只有「立即刷新」明确要求才越过。
  function wait(minDelay: number): number {
    return Math.max(minDelay, retryUntil - now())
  }
  function abortInflight() {
    if (!inflight) return
    inflight.ctrl.abort()
    inflight = null
    refreshing.value = false
  }

  function run(): Promise<void> {
    // 单飞：上一次未返回不发下一次。
    if (inflight) return inflight.promise
    clearTimer()
    const ctrl = new AbortController()
    refreshing.value = true
    const promise = (async () => {
      let next: number | null
      try {
        const d = await opts.fetch(ctrl.signal)
        if (ctrl.signal.aborted) return
        data.value = d
        lastSuccessAt.value = now()
        lastError.value = null
        failures = 0
        retryUntil = 0
        status.value = paused.value ? 'paused' : 'ok'
        next = intervalMs.value
      } catch (e) {
        if (ctrl.signal.aborted) return
        const err = classifyError(e)
        lastError.value = err
        status.value = 'failed'
        if (err.kind === 'api' && err.code === ERR_AUTH_FAILED) {
          haltAll()
          opts.onAuthFailed?.(e)
          return
        }
        if (err.kind === 'forbidden') {
          halted = true
          return
        }
        failures += 1
        next = opts.failureDelay?.(e) ?? backoffDelay(failures, base, opts.backoffMaxMs, retryAfterOf(e), rnd())
        retryUntil = now() + next
      } finally {
        if ((inflight as Inflight | null)?.ctrl === ctrl) {
          inflight = null
          refreshing.value = false
        }
      }
      if (next !== null) schedule(next)
    })()
    inflight = { ctrl, promise }
    return promise
  }

  function onVisibility() {
    hidden = document.visibilityState === 'hidden'
    if (hidden) {
      clearTimer()
      abortInflight()
      return
    }
    // 重新可见：立即补一次（按数据源错开）。
    if (active()) schedule(wait(Math.floor(rnd() * jitterVisible)))
  }

  const source: DataSource<T> = {
    key: opts.key,
    data: readonly(data) as Readonly<Ref<T | null>>,
    lastSuccessAt: readonly(lastSuccessAt),
    lastError: readonly(lastError),
    status: readonly(status),
    refreshing: readonly(refreshing),
    intervalMs: readonly(intervalMs),
    paused: readonly(paused),
    minIntervalMs: opts.minIntervalMs,
    refresh(reset) {
      if (reset === 'query') {
        abortInflight()
        data.value = null
        lastError.value = null
        lastSuccessAt.value = null
      }
      // 手动刷新：即使暂停或曾被 2014 停住也发一次；成功后不改变暂停状态。
      halted = false
      return run()
    },
    setIntervalMs(ms) {
      intervalMs.value = Math.max(opts.minIntervalMs, Math.trunc(ms))
      persist()
      if (active() && !inflight) schedule(wait(intervalMs.value))
    },
    setPaused(p) {
      paused.value = p
      persist()
      if (p) {
        clearTimer()
        status.value = 'paused'
      } else {
        status.value = lastError.value ? 'failed' : lastSuccessAt.value !== null ? 'ok' : 'loading'
        if (active()) schedule(wait(0))
      }
    },
    subscribe() {
      subs += 1
      if (subs === 1) {
        document.addEventListener('visibilitychange', onVisibility)
        hidden = document.visibilityState === 'hidden'
        if (active()) schedule(wait(0))
      }
    },
    unsubscribe() {
      if (subs === 0) return
      subs -= 1
      if (subs === 0) {
        document.removeEventListener('visibilitychange', onVisibility)
        clearTimer()
        abortInflight()
      }
    },
    halt() {
      clearTimer()
      abortInflight()
      halted = true
    },
    destroy() {
      source.halt()
      subs = 0
      document.removeEventListener('visibilitychange', onVisibility)
    },
  }
  return source
}

// 订阅计数共享（规则 6）：同一个 key 只有一个数据源、一个请求回路；最后一个退订才停并丢弃（含旧数据，
// 避免换账号后看到上一位操作员的陈旧内容）。
const registry = new Map<string, { source: DataSource<unknown>; count: number }>()

export function acquireSource<T>(opts: SourceOptions<T>): DataSource<T> {
  let entry = registry.get(opts.key)
  if (!entry) {
    entry = { source: createDataSource(opts) as DataSource<unknown>, count: 0 }
    registry.set(opts.key, entry)
  }
  entry.count += 1
  entry.source.subscribe()
  return entry.source as DataSource<T>
}

export function releaseSource(key: string): void {
  const entry = registry.get(key)
  if (!entry) return
  entry.count -= 1
  entry.source.unsubscribe()
  if (entry.count <= 0) registry.delete(key)
}

// 规则 8：2013 停全部定时器。
export function haltAll(): void {
  for (const e of registry.values()) e.source.halt()
}

export function subscriberCount(key: string): number {
  return registry.get(key)?.count ?? 0
}

// 组件内使用：随组件作用域退订（离开页面取消定时器与在途请求）。
export function useDataSource<T>(opts: SourceOptions<T>): DataSource<T> {
  const s = acquireSource(opts)
  // 无作用域时由调用方自己 releaseSource。
  if (getCurrentScope()) onScopeDispose(() => releaseSource(opts.key))
  return s
}

// 测试用：停掉并清空全部数据源（组件没卸载就换了用例时用）。
export function resetSources(): void {
  for (const e of registry.values()) e.source.destroy()
  registry.clear()
}
