// @vitest-environment jsdom
// 资金费率历史的请求怎么拼：范围、limit、游标的序列化；游标与范围不能同用（接口规定）。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { getFundingHistory } from './market'

let urls: string[]
beforeEach(() => {
  urls = []
  vi.stubGlobal('fetch', vi.fn(async (u: string) => {
    urls.push(u)
    return new Response(JSON.stringify({ symbol: 'BTC_USDT', data: [], next_cursor: '', retained_from_ns: '0', logged_through_ns: '0' }))
  }))
})
afterEach(() => vi.unstubAllGlobals())

describe('getFundingHistory request', () => {
  it('serialises the window as from_ns (exclusive) and until_ns (inclusive) integers in nanoseconds, bigint exact, plus limit', async () => {
    await getFundingHistory('BTC_USDT', { fromNs: 1_793_500_000_000_000_001n, untilNs: 9_007_199_254_740_993n, limit: 256 })
    const q = new URL(urls[0]!, 'http://x').searchParams
    expect(q.get('symbol')).toBe('BTC_USDT')
    expect(q.get('from_ns')).toBe('1793500000000000001')
    expect(q.get('until_ns')).toBe('9007199254740993') // 2^53 以上不丢精度
    expect(q.get('limit')).toBe('256')
    expect(q.has('cursor')).toBe(false)
    expect(urls[0]).toContain('/api/v1/market/funding/history?')
  })

  it('a cursor is sent alone, percent-encoded as given, never with the range', async () => {
    await getFundingHistory('BTC_USDT', { cursor: 'eyJ2IjoxfQ==+/', limit: 256 })
    const q = new URL(urls[0]!, 'http://x').searchParams
    expect(q.get('cursor')).toBe('eyJ2IjoxfQ==+/')
    expect(q.has('from_ns')).toBe(false)
    expect(q.has('until_ns')).toBe(false)
    await expect(getFundingHistory('BTC_USDT', { cursor: 'abc', untilNs: 1n })).rejects.toThrow()
    await expect(getFundingHistory('BTC_USDT', { cursor: 'abc', fromNs: 1n })).rejects.toThrow()
    expect(urls).toHaveLength(1) // 拒绝的请求没有发出去
  })

  it('with no options only the symbol is sent, and the contract name is encoded', async () => {
    await getFundingHistory('A B')
    expect(urls[0]).toMatch(/funding\/history\?symbol=A%20B$/)
  })
})
