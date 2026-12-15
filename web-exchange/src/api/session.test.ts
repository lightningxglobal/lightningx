// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  applyRefresh, clearSession, currentToken, isLogoutPending, markLogoutPending, onSessionLost, renewToken, resetSessionForTest,
  saveSession, setRefresher, storedHint, tokenExpiresWithin, type RefreshOutcome,
} from './session'

beforeEach(() => { vi.useFakeTimers() })
afterEach(() => {
  resetSessionForTest()
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
  sessionStorage.clear()
})

describe('session：令牌只在内存，存储里只有非凭据信息', () => {
  it('存取与清除：存储里只有用户名，没有令牌', () => {
    expect(storedHint()).toBeNull()
    saveSession({ token: 't1', username: 'alpha' })
    expect(storedHint()).toEqual({ username: 'alpha', logoutPending: false })
    expect(JSON.stringify({ ...sessionStorage })).not.toContain('t1')
    expect(Object.keys(localStorage).filter((k) => !k.startsWith('matching.pref.'))).toEqual([]) // localStorage 里只许有偏好（规划 6.7）
    clearSession()
    expect(storedHint()).toBeNull()
    expect(currentToken('t1')).toBe('t1') // 退出后不再套用任何续期
  })
  it('内容损坏就当没有', () => {
    sessionStorage.setItem('matching.user', '{坏的')
    expect(storedHint()).toBeNull()
    sessionStorage.setItem('matching.user', JSON.stringify({ username: 5 }))
    expect(storedHint()).toBeNull()
    sessionStorage.setItem('matching.session', JSON.stringify({ token: 'old', username: 'a' })) // 旧格式不再读
    sessionStorage.removeItem('matching.user')
    expect(storedHint()).toBeNull()
  })
  it('续期就地换令牌：登录时的令牌映射到最新续期，不写存储', () => {
    saveSession({ token: 'login', username: 'alpha' })
    expect(currentToken('login')).toBe('login')
    renewToken('login', 'r1', '2026-10-17T10:15:00Z')
    expect(currentToken('login')).toBe('r1')
    expect(JSON.stringify({ ...sessionStorage })).not.toContain('r1')
  })
  it('乱序到达的续期只留到期最晚的那个', () => {
    saveSession({ token: 'login', username: 'alpha' })
    renewToken('login', 'later', '2026-10-17T10:30:00Z')
    renewToken('login', 'earlier', '2026-10-17T10:20:00Z')
    expect(currentToken('login')).toBe('later')
    renewToken('login', '', '2026-10-17T11:00:00Z')
    renewToken('login', 'bad-date', 'not a date')
    expect(currentToken('login')).toBe('later')
  })
  it('上一次登录迟到的续期不覆盖这一次登录（A 退出、B 登录之后 A 的响应才回来）', () => {
    saveSession({ token: 'login-a', username: 'alice' })
    clearSession()
    saveSession({ token: 'login-b', username: 'bobby' })
    renewToken('login-a', 'renewed-a', '2026-10-17T10:15:00Z')
    expect(currentToken('login-b')).toBe('login-b')
    renewToken('login-b', 'renewed-b', '2026-10-17T10:15:00Z')
    expect(currentToken('login-b')).toBe('renewed-b')
  })
  it('别的登录、退出之后不套用续期', () => {
    saveSession({ token: 'login', username: 'alpha' })
    renewToken('login', 'r1', '2026-10-17T10:15:00Z')
    expect(currentToken('other')).toBe('other')
    clearSession()
    expect(currentToken('login')).toBe('login')
    renewToken('login', 'r2', '2026-10-17T10:45:00Z')
    expect(currentToken('login')).toBe('login')
  })
  it('sessionStorage 抛错（隐私模式）时不崩', () => {
    vi.stubGlobal('sessionStorage', {
      getItem: () => { throw new Error('denied') },
      setItem: () => { throw new Error('denied') },
      removeItem: () => { throw new Error('denied') },
    })
    expect(storedHint()).toBeNull()
    expect(() => saveSession({ token: 't', username: 'u' })).not.toThrow()
    expect(() => markLogoutPending()).not.toThrow()
    expect(() => clearSession()).not.toThrow()
  })
})

describe('主动刷新计时器', () => {
  const setup = (outcomes: RefreshOutcome[]) => {
    const calls: number[] = []
    setRefresher(async () => {
      calls.push(Date.now())
      const o = outcomes.shift() ?? 'ok'
      if (o === 'ok') applyRefresh('refreshed', '2030-01-01T00:00:00Z', 180)
      return o
    })
    return calls
  }

  it('访问期（expires_in_s 的相对时长）约 70% 处刷新：3 分钟 ≈ 到期前 45–65 s，且与本机时钟偏移无关', async () => {
    const calls = setup([])
    const start = Date.now()
    saveSession({ token: 'login', username: 'alpha' }, 180)
    await vi.advanceTimersByTimeAsync(180_000 * 0.7 * 0.9 - 1000)
    expect(calls).toHaveLength(0)
    await vi.advanceTimersByTimeAsync(180_000 * 0.7 * 0.2 + 2000)
    expect(calls).toHaveLength(1)
    const lead = 180_000 - (calls[0]! - start)
    expect(lead).toBeGreaterThanOrEqual(41_000) // 70% 处，抖动 ±10%：到期前约 41–67 s（居中 54 s）
    expect(lead).toBeLessThanOrEqual(67_000)
    expect(currentToken('login')).toBe('refreshed')
    // 刷新成功后按新的相对时长再排一次
    await vi.advanceTimersByTimeAsync(180_000)
    expect(calls.length).toBeGreaterThanOrEqual(2)
  })

  it('带内续期重排计时器：续期之后不会按旧的时刻去刷新', async () => {
    const calls = setup([])
    saveSession({ token: 'login', username: 'alpha' }, 180)
    await vi.advanceTimersByTimeAsync(100_000)
    renewToken('login', 'renewed', '2026-10-17T10:15:00Z')
    await vi.advanceTimersByTimeAsync(40_000) // 旧计时器本该在 113–139 s 之间触发
    expect(calls).toHaveLength(0)
    await vi.advanceTimersByTimeAsync(100_000)
    expect(calls).toHaveLength(1)
  })

  it('暂时不可知（retry）退避重试且不登出；凭据没了（denied）通知回登录页', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0.5) // 抖动居中：126 s 处刷新，退避 750 ms、1500 ms
    const calls = setup(['retry', 'retry', 'denied'])
    const lost = vi.fn()
    onSessionLost(lost)
    saveSession({ token: 'login', username: 'alpha' }, 180)
    await vi.advanceTimersByTimeAsync(126_001)
    expect(calls).toHaveLength(1)
    expect(lost).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(800) // 第一次退避
    expect(calls).toHaveLength(2)
    expect(lost).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1_500) // 第二次退避
    expect(calls).toHaveLength(3)
    expect(lost).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(60_000)
    expect(calls).toHaveLength(3) // denied 之后不再刷新
  })

  it('退出途中不刷新', async () => {
    const calls = setup([])
    saveSession({ token: 'login', username: 'alpha' }, 180)
    markLogoutPending()
    expect(isLogoutPending()).toBe(true)
    expect(storedHint()).toEqual({ username: 'alpha', logoutPending: true })
    await vi.advanceTimersByTimeAsync(400_000)
    expect(calls).toHaveLength(0)
    clearSession()
    expect(isLogoutPending()).toBe(false)
  })

  it('唤醒（visibilitychange）：令牌快到期或已过期就随机延迟 0–1 s 后刷新一次；还远着就不动', async () => {
    const calls = setup([])
    saveSession({ token: 'login', username: 'alpha' }, 180)
    expect(tokenExpiresWithin('login', 30_000)).toBe(false)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(1100)
    expect(calls).toHaveLength(0)
    // 计时器被冻结的休眠：时钟往前走了 10 分钟，但计时器一个都没触发
    const now = Date.now()
    vi.setSystemTime(now + 600_000)
    expect(tokenExpiresWithin('login', 30_000)).toBe(true)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(0)
    expect(calls).toHaveLength(0) // 有 0–1 s 的抖动
    await vi.advanceTimersByTimeAsync(1100)
    expect(calls).toHaveLength(1)
  })
})
