import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, BadResponseError, UnreachableError } from './client.ts'
import { ERR_RATE_LIMITED, ERR_STATS_NOT_DEPLOYED, createHttpMarketApi } from './market.ts'
import { MOCK_INSTRUMENTS, MOCK_TICKERS, createMockMarketApi } from './mock/market.ts'

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}
afterEach(() => vi.unstubAllGlobals())

describe('公共行情 http api', () => {
  it('ticker：省略 symbol（URL 不带任何 query）、不带 Authorization、no-store、不带 cookie', async () => {
    const f = vi.fn(async () => json(200, [{ symbol: 'BTC_USDT', last: 1, change: -2.5, quote_volume: null }]))
    vi.stubGlobal('fetch', f)
    const r = await createHttpMarketApi().ticker()
    expect(r).toEqual([{ symbol: 'BTC_USDT', available: true, last: '1', change_pct: '-2.5' }])
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pub/v1/tickers')
    expect(url).not.toContain('?')
    expect(url).not.toContain('symbol')
    expect((init.headers as Record<string, string>)['Authorization']).toBeUndefined()
    expect(init.cache).toBe('no-store')
    expect(init.credentials).toBe('omit')
  })

  const row = {
    symbol: 'ETH_USDT', instrument_id: 21, lifecycle: 'LISTED', trading_mode: 'OPEN',
    price_scale: 2, qty_scale: 3, rules: { tick_size: '0.01', limit_qty_step: '0.001', limit_min_qty: '0.002' },
  }
  it('读取 Rust 合约目录与交易规则', async () => {
    const f = vi.fn(async () => json(200, { version: 1, instruments: [row] }))
    vi.stubGlobal('fetch', f)
    expect(await createHttpMarketApi().instruments()).toEqual([{
      symbol: 'ETH_USDT', instrument: 21, trading_state: 'TRADING', price_scale: 2, qty_scale: 3,
      tick_size: '0.01', step_size: '0.001', min_qty: '0.002',
    }])
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pub/v1/instruments')
    expect((init.headers as Record<string, string>)['Authorization']).toBeUndefined()
  })

  it('缺失或无效的合约号不可用', async () => {
    for (const bad of [undefined, '21', 0, -1, 1.5, null]) {
      vi.stubGlobal('fetch', async () => json(200, { instruments: [{ ...row, instrument_id: bad }] }))
      await expect(createHttpMarketApi().instruments()).rejects.toBeInstanceOf(BadResponseError)
    }
  })

  it('没有成交时不补零', async () => {
    vi.stubGlobal('fetch', async () => json(200, [{ symbol: 'A_B', last: null }]))
    const [ticker] = await createHttpMarketApi().ticker()
    expect(ticker).toEqual({ symbol: 'A_B', available: false })
  })

  it('3014：ApiError，retryAfterMs 保持字符串', async () => {
    vi.stubGlobal('fetch', async () => json(429, { err_code: 3014, err_msg: 'x', retry: 'RETRY_AFTER_WAIT', retry_after_ms: '1000', request_id: 'r' }))
    const e = await createHttpMarketApi().ticker().catch((x: unknown) => x)
    expect(e).toBeInstanceOf(ApiError)
    expect(e).toMatchObject({ status: 429, errCode: ERR_RATE_LIMITED, retryAfterMs: '1000' })
  })

  it('9001：ApiError（页面据此显示「行情统计未部署」）', async () => {
    vi.stubGlobal('fetch', async () => json(503, { err_code: 9001, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '0', request_id: 'r' }))
    const e = await createHttpMarketApi().ticker().catch((x: unknown) => x)
    expect(e).toMatchObject({ errCode: ERR_STATS_NOT_DEPLOYED })
  })

  it('网络失败＝不可达；形状不对＝异常内容', async () => {
    vi.stubGlobal('fetch', async () => {
      throw new TypeError('x')
    })
    expect(await createHttpMarketApi().ticker().catch((x: unknown) => x)).toBeInstanceOf(UnreachableError)
    vi.stubGlobal('fetch', async () => json(200, { symbol: 'A_B', available: true })) // 给了 symbol 才会回对象；我们没给，回对象就是异常
    expect(await createHttpMarketApi().ticker().catch((x: unknown) => x)).toBeInstanceOf(BadResponseError)
    vi.stubGlobal('fetch', async () => json(200, [{ symbol: 'A_B' }]))
    expect(await createHttpMarketApi().ticker().catch((x: unknown) => x)).toBeInstanceOf(BadResponseError)
    vi.stubGlobal('fetch', async () => json(200, [{ symbol: 'A_B', trading_state: 'TRADING' }]))
    expect(await createHttpMarketApi().instruments().catch((x: unknown) => x)).toBeInstanceOf(BadResponseError)
  })
})

describe('公共行情 mock', () => {
  it('fixture：至少 12 个交易对、三种计价币、四种交易状态、含 available:false；默认成交额为真实量级', () => {
    expect(MOCK_TICKERS.length).toBeGreaterThanOrEqual(12)
    expect(new Set(MOCK_INSTRUMENTS.map((i) => i.quote_asset))).toEqual(new Set(['USDT', 'USDC', 'BTC']))
    expect(new Set(MOCK_INSTRUMENTS.map((i) => i.trading_state))).toEqual(new Set(['TRADING', 'CLOSE_ONLY', 'HALTED', 'NOT_LISTED']))
    expect(MOCK_TICKERS.filter((t) => !t.available).length).toBeGreaterThanOrEqual(2)
    for (const t of MOCK_TICKERS.filter((x) => !x.available)) expect(Object.keys(t).sort()).toEqual(['available', 'symbol'])
    expect(MOCK_TICKERS.every((t) => (t.quote_volume ?? '').length <= 20)).toBe(true) // 极端大数只在 market-huge 夹具里
    expect(new Set(MOCK_TICKERS.map((t) => t.symbol))).toEqual(new Set(MOCK_INSTRUMENTS.map((i) => i.symbol)))
  })
  it('场景', async () => {
    expect(await createMockMarketApi('market-empty').ticker()).toEqual([])
    expect(await createMockMarketApi('market-error').ticker().catch((x: unknown) => x)).toBeInstanceOf(UnreachableError)
    expect(await createMockMarketApi('market-9001').ticker().catch((x: unknown) => x)).toMatchObject({ errCode: 9001 })
    expect(await createMockMarketApi('market-3014').ticker().catch((x: unknown) => x)).toMatchObject({ errCode: 3014, retryAfterMs: '1000' })
    const flaky = createMockMarketApi('market-flaky')
    expect(await flaky.ticker()).toHaveLength(MOCK_TICKERS.length)
    expect(await flaky.ticker().catch((x: unknown) => x)).toBeInstanceOf(UnreachableError)
    expect((await createMockMarketApi(null).instruments()).length).toBe(MOCK_INSTRUMENTS.length)
    expect((await createMockMarketApi('market-huge').ticker()).some((t) => (t.quote_volume ?? '').length > 20)).toBe(true)
    const many = createMockMarketApi('market-many')
    expect((await many.ticker()).length).toBe(55)
    expect((await many.instruments()).length).toBe(55)
  })
  it('读 URL 的 scenario（只认 market-*）', async () => {
    window.history.replaceState(null, '', '/?scenario=market-empty')
    expect(await createMockMarketApi().ticker()).toEqual([])
    window.history.replaceState(null, '', '/?scenario=late')
    expect(await createMockMarketApi().ticker()).toHaveLength(MOCK_TICKERS.length)
    window.history.replaceState(null, '', '/')
  })
})
