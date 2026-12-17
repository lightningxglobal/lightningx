import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, BadResponseError, UnreachableError } from '../../api/client.ts'
import {
  acquireSource,
  backoffDelay,
  classifyError,
  createDataSource,
  haltAll,
  releaseSource,
  resetSources,
  retryAfterOf,
  subscriberCount,
  type SourceOptions,
} from './dataSource.ts'

function apiErr(code: number, retryAfterMs = '0'): ApiError {
  return new ApiError({ status: 400, errCode: code, errMsg: 'x', retry: '', retryAfterMs, requestId: 'r1' })
}

function setHidden(h: boolean) {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (h ? 'hidden' : 'visible') })
  document.dispatchEvent(new Event('visibilitychange'))
}

function opts(fetch: SourceOptions<number>['fetch'], extra: Partial<SourceOptions<number>> = {}): SourceOptions<number> {
  return {
    key: 'k',
    fetch,
    defaultIntervalMs: 1000,
    minIntervalMs: 200,
    backoffBaseMs: 100,
    backoffMaxMs: 5000,
    visibleJitterMs: 0,
    random: () => 1, // 抖动取满：退避 = 指数值本身
    ...extra,
  }
}

beforeEach(() => {
  vi.useFakeTimers()
  setHidden(false)
  localStorage.clear()
})
afterEach(() => {
  resetSources()
  vi.useRealTimers()
})

describe('退避与错误分类', () => {
  it('指数＋抖动＋封顶，与 retryAfterMs 取较大者', () => {
    expect(backoffDelay(1, 100, 5000, 0, 1)).toBe(100)
    expect(backoffDelay(3, 100, 5000, 0, 1)).toBe(400)
    expect(backoffDelay(3, 100, 5000, 0, 0)).toBe(200)
    expect(backoffDelay(20, 100, 5000, 0, 1)).toBe(5000)
    expect(backoffDelay(1, 100, 5000, 9000, 1)).toBe(9000)
    expect(backoffDelay(10, 100, 5000, 1000, 1)).toBe(5000)
  })
  it('分类', () => {
    expect(classifyError(new UnreachableError())).toEqual({ kind: 'unreachable' })
    expect(classifyError(new BadResponseError(502, 'x')).kind).toBe('bad_response')
    expect(classifyError(apiErr(2014)).kind).toBe('forbidden')
    expect(classifyError(apiErr(3014))).toMatchObject({ kind: 'api', code: 3014, requestId: 'r1' })
    expect(classifyError(new Error('x')).kind).toBe('unknown')
    expect(retryAfterOf(apiErr(3014, '1500'))).toBe(1500)
    expect(retryAfterOf(apiErr(3014, 'abc'))).toBe(0)
    expect(retryAfterOf(new Error('x'))).toBe(0)
  })
})

describe('数据源', () => {
  it('订阅后立即取一次，按间隔重复；成功记录时间并保持 ok', async () => {
    let n = 0
    const f = vi.fn(async () => ++n)
    const s = createDataSource(opts(f, { now: () => 42 }))
    expect(s.status.value).toBe('loading')
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    expect(f).toHaveBeenCalledTimes(1)
    expect(s.data.value).toBe(1)
    expect(s.status.value).toBe('ok')
    expect(s.lastSuccessAt.value).toBe(42)
    await vi.advanceTimersByTimeAsync(1000)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('页面不可见暂停（并取消在途），重新可见立即补一次', async () => {
    const f = vi.fn(async () => 1)
    const s = createDataSource(opts(f))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    setHidden(true)
    await vi.advanceTimersByTimeAsync(10_000)
    expect(f).toHaveBeenCalledTimes(1)
    setHidden(false)
    await vi.advanceTimersByTimeAsync(0)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('不可见时在途请求被取消，其结果不覆盖数据', async () => {
    let signal: AbortSignal | undefined
    let resolve: (v: number) => void = () => undefined
    const s = createDataSource(
      opts((sig) => {
        signal = sig
        return new Promise<number>((r) => (resolve = r))
      }),
    )
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    expect(s.refreshing.value).toBe(true)
    setHidden(true)
    expect(signal?.aborted).toBe(true)
    expect(s.refreshing.value).toBe(false)
    resolve(99)
    await vi.advanceTimersByTimeAsync(0)
    expect(s.data.value).toBeNull()
    s.unsubscribe()
  })

  it('重新可见的补取按随机错开（规则 9）', async () => {
    const f = vi.fn(async () => 1)
    const s = createDataSource(opts(f, { visibleJitterMs: 500, random: () => 0.5 }))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    setHidden(true)
    setHidden(false)
    await vi.advanceTimersByTimeAsync(249)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('单飞：上一次未返回不发下一次，手动刷新共用同一个在途请求', async () => {
    let resolve: (v: number) => void = () => undefined
    const f = vi.fn(() => new Promise<number>((r) => (resolve = r)))
    const s = createDataSource(opts(f))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    void s.refresh()
    void s.refresh()
    await vi.advanceTimersByTimeAsync(5000)
    expect(f).toHaveBeenCalledTimes(1)
    resolve(7)
    await vi.advanceTimersByTimeAsync(0)
    expect(s.data.value).toBe(7)
    s.unsubscribe()
  })

  it('失败：保留旧数据、状态 failed、指数退避；成功即复位', async () => {
    let mode: 'ok' | 'fail' = 'ok'
    const f = vi.fn(async () => {
      if (mode === 'fail') throw new UnreachableError()
      return 5
    })
    const s = createDataSource(opts(f))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    mode = 'fail'
    await vi.advanceTimersByTimeAsync(1000) // 第 2 次：失败 → 退避 100
    expect(s.data.value).toBe(5)
    expect(s.status.value).toBe('failed')
    expect(s.lastError.value).toEqual({ kind: 'unreachable' })
    expect(f).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(99)
    expect(f).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1) // 第 3 次失败 → 退避 200
    expect(f).toHaveBeenCalledTimes(3)
    await vi.advanceTimersByTimeAsync(199)
    expect(f).toHaveBeenCalledTimes(3)
    mode = 'ok'
    await vi.advanceTimersByTimeAsync(1)
    expect(f).toHaveBeenCalledTimes(4)
    expect(s.status.value).toBe('ok')
    expect(s.lastError.value).toBeNull()
    await vi.advanceTimersByTimeAsync(1000) // 复位后回到正常间隔
    expect(f).toHaveBeenCalledTimes(5)
    s.unsubscribe()
  })

  it('退避遵守 retryAfterMs（取较大者）', async () => {
    const f = vi.fn(async () => {
      throw apiErr(3014, '3000')
    })
    const s = createDataSource(opts(f))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    expect(s.lastError.value).toMatchObject({ kind: 'api', code: 3014 })
    await vi.advanceTimersByTimeAsync(2999)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('2014 只停该数据源；手动刷新可再试', async () => {
    const f = vi.fn(async () => {
      throw apiErr(2014)
    })
    const g = vi.fn(async () => 1)
    const a = acquireSource(opts(f, { key: 'a' }))
    const b = acquireSource(opts(g, { key: 'b' }))
    await vi.advanceTimersByTimeAsync(0)
    expect(a.lastError.value?.kind).toBe('forbidden')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(f).toHaveBeenCalledTimes(1)
    expect(g.mock.calls.length).toBeGreaterThan(1) // 另一个源照常
    expect(b.status.value).toBe('ok')
    await a.refresh()
    expect(f).toHaveBeenCalledTimes(2)
    releaseSource('a')
    releaseSource('b')
  })

  it('2013 停全部定时器并通知 session', async () => {
    const onAuth = vi.fn()
    const f = vi.fn(async () => {
      throw apiErr(2013)
    })
    const g = vi.fn(async () => 1)
    acquireSource(opts(f, { key: 'a', onAuthFailed: onAuth }))
    acquireSource(opts(g, { key: 'b' }))
    await vi.advanceTimersByTimeAsync(0)
    expect(onAuth).toHaveBeenCalledTimes(1)
    const before = g.mock.calls.length
    await vi.advanceTimersByTimeAsync(60_000)
    expect(f).toHaveBeenCalledTimes(1)
    expect(g.mock.calls.length).toBe(before)
    expect(vi.getTimerCount()).toBe(0)
    releaseSource('a')
    releaseSource('b')
  })

  it('退订取消定时器与在途请求', async () => {
    let signal: AbortSignal | undefined
    const s = createDataSource(
      opts((sig) => {
        signal = sig
        return new Promise<number>(() => undefined)
      }),
    )
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    s.unsubscribe()
    expect(signal?.aborted).toBe(true)
    expect(vi.getTimerCount()).toBe(0)
    s.unsubscribe() // 多退订不出错
  })

  it('暂停：状态 paused、不再自动取；恢复后立即取；手动刷新暂停中仍可用', async () => {
    const f = vi.fn(async () => 1)
    const s = createDataSource(opts(f))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    s.setPaused(true)
    expect(s.status.value).toBe('paused')
    await vi.advanceTimersByTimeAsync(5000)
    expect(f).toHaveBeenCalledTimes(1)
    await s.refresh()
    expect(f).toHaveBeenCalledTimes(2)
    expect(s.status.value).toBe('paused')
    await vi.advanceTimersByTimeAsync(5000)
    expect(f).toHaveBeenCalledTimes(2)
    s.setPaused(false)
    await vi.advanceTimersByTimeAsync(0)
    expect(f).toHaveBeenCalledTimes(3)
    expect(s.status.value).toBe('ok')
    s.unsubscribe()
  })

  it('间隔不低于最小值；选择存 localStorage，重建后读回；存储抛错不崩', async () => {
    const f = vi.fn(async () => 1)
    const s = createDataSource(opts(f, { storageKey: 'sk' }))
    s.setIntervalMs(10)
    expect(s.intervalMs.value).toBe(200)
    s.setIntervalMs(3000)
    s.setPaused(true)
    const s2 = createDataSource(opts(f, { storageKey: 'sk' }))
    expect(s2.intervalMs.value).toBe(3000)
    expect(s2.paused.value).toBe(true)
    expect(s2.status.value).toBe('paused')
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('x')
    })
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('x')
    })
    const s3 = createDataSource(opts(f, { storageKey: 'sk' }))
    expect(() => s3.setIntervalMs(500)).not.toThrow()
    vi.restoreAllMocks()
  })

  it('改间隔后下一次按新间隔；未订阅时不安排定时器', async () => {
    const f = vi.fn(async () => 1)
    const s = createDataSource(opts(f))
    s.setIntervalMs(400)
    expect(vi.getTimerCount()).toBe(0)
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0)
    s.setIntervalMs(300)
    await vi.advanceTimersByTimeAsync(300)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })
})

describe('订阅计数共享（规则 6）', () => {
  it('同 key 共用一个数据源与一个请求回路，最后一个退订才停并丢弃旧数据', async () => {
    const f = vi.fn(async () => 1)
    const a = acquireSource(opts(f))
    const b = acquireSource(opts(f))
    expect(a).toBe(b)
    expect(subscriberCount('k')).toBe(2)
    await vi.advanceTimersByTimeAsync(0)
    expect(f).toHaveBeenCalledTimes(1)
    releaseSource('k')
    await vi.advanceTimersByTimeAsync(1000)
    expect(f).toHaveBeenCalledTimes(2) // 还有一个订阅者，继续
    releaseSource('k')
    expect(subscriberCount('k')).toBe(0)
    await vi.advanceTimersByTimeAsync(5000)
    expect(f).toHaveBeenCalledTimes(2)
    expect(acquireSource(opts(f)).data.value).toBeNull() // 新源，没有上一位的旧数据
    releaseSource('k')
    releaseSource('nope') // 未登记不出错
  })

  it('haltAll 停全部', async () => {
    const f = vi.fn(async () => 1)
    acquireSource(opts(f))
    await vi.advanceTimersByTimeAsync(0)
    haltAll()
    await vi.advanceTimersByTimeAsync(5000)
    expect(f).toHaveBeenCalledTimes(1)
  })
})

describe('用户操作与退避（N5）', () => {
  async function failing() {
    const f = vi.fn(async () => {
      throw apiErr(3014, '3000')
    })
    const s = createDataSource(opts(f))
    s.subscribe()
    await vi.advanceTimersByTimeAsync(0) // 第 1 次失败，3000ms 内不得自动重发
    expect(f).toHaveBeenCalledTimes(1)
    return { f, s }
  }

  it('暂停→恢复不越过 retryAfter；到点才发', async () => {
    const { f, s } = await failing()
    await vi.advanceTimersByTimeAsync(500)
    s.setPaused(true)
    s.setPaused(false)
    await vi.advanceTimersByTimeAsync(0)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(2499)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('改间隔不越过 retryAfter', async () => {
    const { f, s } = await failing()
    s.setIntervalMs(200)
    await vi.advanceTimersByTimeAsync(2999)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('重新可见的补取也不越过 retryAfter', async () => {
    const { f, s } = await failing()
    setHidden(true)
    setHidden(false)
    await vi.advanceTimersByTimeAsync(2999)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })

  it('用户点「立即刷新」明确要求时才越过，并保持单飞', async () => {
    const { f, s } = await failing()
    void s.refresh()
    void s.refresh()
    await vi.advanceTimersByTimeAsync(0)
    expect(f).toHaveBeenCalledTimes(2)
    s.unsubscribe()
  })
})

describe('resetSources 摘掉 visibilitychange 监听（N6④）', () => {
  it('reset 后移除监听，且不再有定时器', async () => {
    const spy = vi.spyOn(document, 'removeEventListener')
    acquireSource(opts(async () => 1))
    await vi.advanceTimersByTimeAsync(0)
    resetSources()
    expect(spy.mock.calls.some(([t]) => t === 'visibilitychange')).toBe(true)
    expect(vi.getTimerCount()).toBe(0)
    spy.mockRestore()
  })
})
