import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { ApiError, BadResponseError, UnreachableError, type AdminApi } from '../api/client.ts'
import { setApi, useApi } from '../api/index.ts'
import type { StateResponse } from '../api/types.ts'
import { createDataSource } from '../shared/refresh/dataSource.ts'
import { createMockApi } from '../api/mock/index.ts'
import { whoamiFor } from '../api/mock/fixtures.ts'
import { DEFAULT_IDLE_MS, useSessionStore } from './session.ts'
import { baseApi } from '../test-utils.ts'

const TOKEN = 'mock:emergency-stopper'

const created: ReturnType<typeof useSessionStore>[] = []

function setup(api?: AdminApi) {
  setActivePinia(createPinia())
  const s = useSessionStore()
  created.push(s)
  setApi(api ?? createMockApi(() => s.loginName))
  return s
}

function stubApi(err: unknown): AdminApi {
  return {
    ...baseApi,
    whoami: () => Promise.reject(err),
    state: () => Promise.reject(err),
  }
}

describe('session store', () => {
  beforeEach(() => vi.useFakeTimers())
  afterEach(() => {
    // 摘掉各用例遗留的 window 监听，避免串用例。
    for (const s of created.splice(0)) s.logout()
    vi.useRealTimers()
  })

  it('login 成功：调 whoami，权限来自 whoami', async () => {
    const s = setup()
    expect(await s.login(TOKEN, 'demo-password')).toBe(true)
    expect(s.authenticated).toBe(true)
    expect(s.has('trading.halt')).toBe(true)
    expect(s.has('trading.resume')).toBe(false)
    expect(s.hasAny([])).toBe(true)
    expect(s.hasAny(['x', 'state.read'])).toBe(true)
  })

  it('2013 是认证失败，且不会被当成「不可达」或「来源不允许」', async () => {
    const s = setup()
    expect(await s.login('mock:2013', 'demo-password')).toBe(false)
    expect(s.error).toEqual({ kind: 'auth_failed' })
    expect(s.authenticated).toBe(false)
    expect(s.loginName).toBeNull()
  })

  it.each([
    ['网络不通', new UnreachableError()],
    ['非信封体（如代理 502）', new BadResponseError(502, 'not JSON')],
    ['未知异常', new Error('boom')],
  ])('%s → 后台不可达', async (_n, err) => {
    const s = setup(stubApi(err))
    expect(await s.login('t', 'demo-password')).toBe(false)
    expect(s.error).toEqual({ kind: 'unreachable' })
  })

  it('其他错误码 → 意外错误并带码与请求号', async () => {
    const e = new ApiError({ status: 500, errCode: 9999, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'r1' })
    const s = setup(stubApi(e))
    await s.login('t', 'demo-password')
    expect(s.error).toEqual({ kind: 'unexpected', code: 9999, requestId: 'r1' })
  })

  it('登录中重复提交被忽略', async () => {
    const s = setup()
    const p = s.login(TOKEN, 'demo-password')
    expect(s.loggingIn).toBe(true)
    expect(await s.login(TOKEN, 'demo-password')).toBe(false)
    expect(await p).toBe(true)
  })

  it('令牌从不进 localStorage／sessionStorage／IndexedDB／cookie／URL', async () => {
    const secret = 'mock:adjuster'
    const idbOpen = vi.fn()
    vi.stubGlobal('indexedDB', { open: idbOpen })
    const setItem = vi.spyOn(Storage.prototype, 'setItem')
    const log = vi.spyOn(console, 'log')
    const err = vi.spyOn(console, 'error')
    const s = setup()
    await s.login(secret, 'demo-password')
    await s.login('mock:2013', 'demo-password')
    await s.logout()
    await s.login(secret, 'demo-password')
    const dump = JSON.stringify([{ ...localStorage }, { ...sessionStorage }, document.cookie, location.href, setItem.mock.calls])
    expect(dump).not.toContain('adjuster')
    expect(idbOpen).not.toHaveBeenCalled()
    expect(log).not.toHaveBeenCalled()
    expect(err).not.toHaveBeenCalled()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('恢复已有会话；退出失败会锁定，下一次加载先重试退出', async () => {
    const signOut = vi.fn().mockRejectedValueOnce(new UnreachableError()).mockResolvedValue(undefined)
    const whoami = vi.fn(async () => whoamiFor(['auditor']))
    const api = { ...baseApi, whoami, signOut }
    const first = setup(api)
    await first.restore()
    expect(first.authenticated).toBe(true)
    await first.logout()
    expect(first.logoutPending).toBe(true)
    expect(first.authenticated).toBe(false)
    const reloaded = setup(api)
    await reloaded.restore()
    expect(signOut).toHaveBeenCalledTimes(2)
    expect(whoami).toHaveBeenCalledTimes(1)
    expect(reloaded.logoutPending).toBe(false)
    expect(reloaded.authenticated).toBe(false)
  })

  it('其他标签更换身份后，权限刷新不能替换当前操作人', async () => {
    let operator = 'alice'
    const session = setup({ ...baseApi, signIn: async () => 'alice', whoami: async () => ({ ...whoamiFor(['auditor']), operator }) })
    expect(await session.login('alice', 'demo-password')).toBe(true)
    operator = 'bob'
    await session.refreshWhoami()
    expect(session.authenticated).toBe(false)
    expect(await session.login('alice', 'demo-password')).toBe(false)
  })

  it('logout 清全部状态', async () => {
    const s = setup()
    await s.login('mock:adjuster', 'demo-password')
    await s.logout()
    expect(s.loginName).toBeNull()
    expect(s.whoami).toBeNull()
    expect(s.error).toBeNull()
    expect(s.authenticated).toBe(false)
    expect(s.endedReason).toBe('logout')
    expect(s.has('ledger.adjust')).toBe(false)
  })

  it('空闲 15 分钟自动清会话（默认值可配置）', async () => {
    const s = setup()
    expect(s.idleMs).toBe(DEFAULT_IDLE_MS)
    expect(DEFAULT_IDLE_MS).toBe(15 * 60 * 1000)
    await s.login(TOKEN, 'demo-password')
    vi.advanceTimersByTime(DEFAULT_IDLE_MS - 1)
    expect(s.authenticated).toBe(true)
    vi.advanceTimersByTime(1)
    expect(s.authenticated).toBe(false)
    expect(s.endedReason).toBe('idle')
  })

  it('刷新回路运行时：每次自动刷新（真实数据源回路）都不重置空闲计时，到点照样退出', async () => {
    const s = setup()
    s.setIdleMs(1000)
    await s.login(TOKEN, 'demo-password')
    const calls = vi.fn()
    const src = createDataSource<StateResponse>({
      key: 'idle-test',
      fetch: (sig) => (calls(), useApi().state(sig)),
      defaultIntervalMs: 100,
      minIntervalMs: 50,
      backoffMaxMs: 1000,
    })
    src.subscribe()
    await vi.advanceTimersByTimeAsync(999)
    expect(calls.mock.calls.length).toBeGreaterThanOrEqual(10)
    expect(s.authenticated).toBe(true)
    await vi.advanceTimersByTimeAsync(1)
    expect(s.authenticated).toBe(false) // 刷新了十几次，空闲计时仍按登录时起算
    expect(s.endedReason).toBe('idle')
    src.unsubscribe()
  })

  it('用户输入重置空闲计时', async () => {
    const s = setup()
    s.setIdleMs(1000)
    await s.login(TOKEN, 'demo-password')
    vi.advanceTimersByTime(900)
    window.dispatchEvent(new Event('keydown'))
    vi.advanceTimersByTime(900)
    expect(s.authenticated).toBe(true) // 输入把计时推迟了
    vi.advanceTimersByTime(100)
    expect(s.authenticated).toBe(false)
  })

  it('已退出后输入事件不会重新开计时；setIdleMs 在未登录时只改值', async () => {
    const s = setup()
    s.setIdleMs(500)
    await s.login(TOKEN, 'demo-password')
    await s.logout()
    window.dispatchEvent(new Event('keydown'))
    expect(vi.getTimerCount()).toBe(0)
    s.setIdleMs(700)
    expect(vi.getTimerCount()).toBe(0)
    expect(s.idleMs).toBe(700)
  })

  it('已登录后收到 2013 清会话；其他错误不动', async () => {
    const s = setup()
    await s.login(TOKEN, 'demo-password')
    const other = new ApiError({ status: 403, errCode: 2014, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: '' })
    expect(s.handleApiError(other)).toBe(false)
    expect(s.handleApiError(new Error('x'))).toBe(false)
    expect(s.authenticated).toBe(true)
    const auth = new ApiError({ status: 401, errCode: 2013, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: '' })
    expect(s.handleApiError(auth)).toBe(true)
    expect(s.authenticated).toBe(false)
    expect(s.endedReason).toBe('auth')
  })

  it('features：档位直接来自 whoami；tierOf／canRead／canWrite；未知功能项＝none', async () => {
    const s = setup()
    expect(s.tierOf('trade.stop')).toBe('none') // 未登录
    await s.login('mock:emergency-stopper,risk-reader', 'demo-password')
    expect(s.tierOf('trade.stop')).toBe('write')
    expect(s.tierOf('risk.view')).toBe('read')
    expect(s.tierOf('funds.adjust')).toBe('none')
    expect(s.tierOf('no.such.feature')).toBe('none')
    expect([s.canRead('trade.stop'), s.canWrite('trade.stop')]).toEqual([true, true])
    expect([s.canRead('risk.view'), s.canWrite('risk.view')]).toEqual([true, false])
    expect([s.canRead('funds.adjust'), s.canWrite('funds.adjust')]).toEqual([false, false])
    expect([s.canRead('nope'), s.canWrite('nope')]).toEqual([false, false])
  })

  it('档位不用权限集合反推：权限有 trading.halt 但 features 说 none 就是 none', async () => {
    const api: AdminApi = { ...baseApi, whoami: async () => ({ ...whoamiFor(['emergency-stopper']), features: [{ id: 'trade.stop', tier: 'none' }] }) }
    const s = setup(api)
    await s.login('x', 'demo-password')
    expect(s.has('trading.halt')).toBe(true)
    expect(s.tierOf('trade.stop')).toBe('none')
  })

  it('退出与重新登录都清空 features', async () => {
    const s = setup()
    await s.login('mock:emergency-stopper', 'demo-password')
    expect(s.canWrite('trade.stop')).toBe(true)
    await s.logout()
    expect(s.tierOf('trade.stop')).toBe('none')
    await s.login('mock:risk-reader', 'demo-password')
    expect(s.tierOf('trade.stop')).toBe('none')
    expect(s.tierOf('risk.view')).toBe('read')
  })

  it('2014：重新拉取 whoami 刷新 features（仍返回 false）；2013 清会话', async () => {
    let roles = ['emergency-stopper']
    const api: AdminApi = { ...baseApi, whoami: async () => ({ ...whoamiFor(roles), operator: 'same-user' }) }
    const s = setup(api)
    await s.login('x', 'demo-password')
    expect(s.canWrite('trade.stop')).toBe(true)
    roles = ['risk-reader'] // 会话中权限被改
    const forbidden = new ApiError({ status: 403, errCode: 2014, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: '' })
    expect(s.handleApiError(forbidden)).toBe(false)
    await vi.advanceTimersByTimeAsync(0) // 只靠 2014 触发的重新拉取，不显式调 refreshWhoami
    expect(s.canWrite('trade.stop')).toBe(false)
    expect(s.tierOf('risk.view')).toBe('read')
    expect(s.authenticated).toBe(true)
    api.whoami = () => Promise.reject(new ApiError({ status: 401, errCode: 2013, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: '' }))
    await s.refreshWhoami()
    expect(s.authenticated).toBe(false)
    expect(s.endedReason).toBe('auth')
  })

  it('refreshWhoami：未登录不调用；并发合并成一次；失败（不可达）保持原档位', async () => {
    let calls = 0
    const api: AdminApi = {
      ...baseApi,
      whoami: async () => {
        calls += 1
        return calls === 1 ? whoamiFor(['resumer']) : Promise.reject(new UnreachableError())
      },
    }
    const s = setup(api)
    await s.refreshWhoami()
    expect(calls).toBe(0)
    await s.login('x', 'demo-password')
    await Promise.all([s.refreshWhoami(), s.refreshWhoami()])
    expect(calls).toBe(2) // 登录 1 次 + 并发刷新合并为 1 次（失败）
    expect(s.canWrite('trade.resume')).toBe(true)
  })

  it('途中退出又用别的令牌登录：旧 whoami 响应（成功或 2013）不覆盖新会话', async () => {
    let release: (w: ReturnType<typeof whoamiFor>) => void = () => undefined
    let fail: (e: unknown) => void = () => undefined
    let mode: 'login' | 'hang-ok' | 'hang-fail' = 'login'
    const api: AdminApi = {
      ...baseApi,
      whoami: () =>
        mode === 'hang-ok'
          ? new Promise((res) => (release = res))
          : mode === 'hang-fail'
            ? new Promise((_, rej) => (fail = rej))
            : Promise.resolve(whoamiFor(['risk-reader'])),
    }
    const s = setup(api)
    await s.login('a', 'demo-password')
    // 成功响应迟到
    mode = 'hang-ok'
    const p1 = s.refreshWhoami()
    await s.logout()
    mode = 'login'
    await s.login('b', 'demo-password') // 新会话：risk-reader
    release(whoamiFor(['emergency-stopper']))
    await p1
    expect(s.tierOf('trade.stop')).toBe('none')
    expect(s.tierOf('risk.view')).toBe('read')
    // 2013 失败迟到：不许清掉新会话
    mode = 'hang-fail'
    const p2 = s.refreshWhoami()
    await s.logout()
    mode = 'login'
    await s.login('c', 'demo-password')
    fail(new ApiError({ status: 401, errCode: 2013, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: '' }))
    await p2
    expect(s.authenticated).toBe(true)
    // 新会话的刷新不会被旧的在途请求吞掉
    mode = 'login'
    await s.refreshWhoami()
    expect(s.authenticated).toBe(true)
  })

  it('whoamiFor 对全部角色可选，权限并集去重', () => {
    expect(whoamiFor(['adjuster', 'risk-reader']).permissions).toContain('risk.read')
  })
})
