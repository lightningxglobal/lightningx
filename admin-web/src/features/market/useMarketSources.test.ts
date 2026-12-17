import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { ApiError, UnreachableError } from '../../api/client.ts'
import { setMarketApi } from '../../api/index.ts'
import type { MarketApi } from '../../api/market.ts'
import { acquireSource, releaseSource, resetSources } from '../../shared/refresh/dataSource.ts'
import { TICKER_KEY, marketProblem, useTickerSource } from './useMarketSources.ts'

function err(code: number, retryAfterMs = '0'): ApiError {
  return new ApiError({ status: 503, errCode: code, errMsg: 'x', retry: '', retryAfterMs, requestId: 'r' })
}
function setHidden(h: boolean) {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (h ? 'hidden' : 'visible') })
}

beforeEach(() => {
  vi.useFakeTimers()
  setHidden(false)
  localStorage.clear()
  setActivePinia(createPinia())
})
afterEach(() => {
  resetSources()
  vi.useRealTimers()
})

function withTicker(ticker: MarketApi['ticker']) {
  setMarketApi({ ticker, instruments: async () => [] })
  const s = useTickerSource()
  return s
}

describe('ticker 数据源', () => {
  it('默认 30 秒刷新；失败后保留旧数据', async () => {
    const f = vi.fn(async () => [{ symbol: 'A', available: true }])
    const s = withTicker(f)
    expect(s.intervalMs.value).toBe(30_000)
    await vi.advanceTimersByTimeAsync(10)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(29_000)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1_100)
    expect(f).toHaveBeenCalledTimes(2)
    releaseSource(TICKER_KEY)
  })

  it('9001：按低频固定间隔（2 分钟）重试，不指数退避', async () => {
    const f = vi.fn(async () => {
      throw err(9001)
    })
    withTicker(f)
    await vi.advanceTimersByTimeAsync(10)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(60_000) // 默认指数退避第一次只有约 1 秒；这里 1 分钟内不得再发
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(61_000)
    expect(f).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(120_100) // 第二次失败后仍是固定 2 分钟，不是翻倍
    expect(f).toHaveBeenCalledTimes(3)
  })

  it('9001 带更大的 retry_after_ms：取较大者', async () => {
    const f = vi.fn(async () => {
      throw err(9001, '300000')
    })
    withTicker(f)
    await vi.advanceTimersByTimeAsync(10)
    await vi.advanceTimersByTimeAsync(200_000)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(100_100)
    expect(f).toHaveBeenCalledTimes(2)
  })

  it('3014：按 retry_after_ms 退让（不早于它），走普通退避', async () => {
    const f = vi.fn(async () => {
      throw err(3014, '5000')
    })
    withTicker(f)
    await vi.advanceTimersByTimeAsync(10)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(4_000)
    expect(f).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1_200)
    expect(f).toHaveBeenCalledTimes(2)
  })

  it('其他错误走默认指数退避（秒级，不是 2 分钟）', async () => {
    const f = vi.fn(async () => {
      throw new UnreachableError()
    })
    withTicker(f)
    await vi.advanceTimersByTimeAsync(10)
    await vi.advanceTimersByTimeAsync(2_100)
    expect(f.mock.calls.length).toBeGreaterThanOrEqual(2)
  })

  it('页面不可见暂停、可见补一次；与其他数据源互不影响（独立 key）', async () => {
    const f = vi.fn(async () => [])
    withTicker(f)
    const other = acquireSource({ key: 'state', fetch: async () => 1, defaultIntervalMs: 10_000, minIntervalMs: 2_000, backoffMaxMs: 60_000 })
    await vi.advanceTimersByTimeAsync(10)
    expect(f).toHaveBeenCalledTimes(1)
    setHidden(true)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(120_000)
    expect(f).toHaveBeenCalledTimes(1)
    setHidden(false)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(600)
    expect(f).toHaveBeenCalledTimes(2)
    expect(other.key).toBe('state')
  })
})

describe('marketProblem', () => {
  it('分类', () => {
    expect(marketProblem(null)).toBeNull()
    expect(marketProblem({ kind: 'api', code: 9001 })).toBe('not_deployed')
    expect(marketProblem({ kind: 'api', code: 3014 })).toBe('rate_limited')
    expect(marketProblem({ kind: 'api', code: 1004 })).toBe('other')
    expect(marketProblem({ kind: 'unreachable' })).toBe('other')
    // 公共行情读口不要令牌：被转给管理接口得到 401／403（2013／2014）是路由问题，不是「后台报错」
    expect(marketProblem({ kind: 'forbidden', code: 2014 })).toBe('gateway_unavailable')
    expect(marketProblem({ kind: 'api', code: 2013 })).toBe('gateway_unavailable')
  })
})
