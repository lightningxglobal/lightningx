import { afterEach, describe, expect, it, vi } from 'vitest'
import { getFuturesPnl, getPositionHistory } from './futuresAnalytics'

const coverage = { state: 'partial', from: '2026-12-01T00:00:00Z', through: '2026-12-08T12:00:00Z' }
const bounds = { start: '2026-12-07T00:00:00Z', end: '2026-12-09T00:00:00Z' }

const unavailable = { state: 'unavailable', from: null, through: null }
const fact = (date: string, symbol: string | null, realized: string | null = '1', fees: string | null = '0') => ({ date, symbol, realized_pnl: realized, fees })
const page = (entries: ReturnType<typeof fact>[], next: string | null = null, version = 'snapshot-1') => Response.json({
  asset: 'USDT', as_of: { version, posting_through: coverage.through },
  coverage: { booked: coverage, equity: unavailable, cash_flows: unavailable },
  entries, next_cursor: next,
})
const deferredResponse = () => {
  let resolve!: (value: Response) => void
  const promise = new Promise<Response>((done) => { resolve = done })
  return { promise, resolve }
}
const failure = (status: number, errCode: number) => Response.json({
  err_code: errCode, err_msg: '服务端错误', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req',
}, { status })

afterEach(() => {
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe('futures analytics reads', () => {
  it('keeps exact amounts, unknown funding and an opaque position cursor', async () => {
    const fetcher = vi.fn(async () => Response.json({
      coverage,
      next_cursor: '+/=next',
      entries: [{
        position_id: 'risk-group-1:46', symbol: 'BTC_USDT', settle_asset: 'USDT',
        side: 'LONG', opened_at: null, closed_at: '2026-12-08T11:00:00Z',
        quantity: '0.001', entry_price: null, exit_price: '45000.10',
        realized_pnl: '900719925474099301.01', fees: '0.02', funding_pnl: null, net_pnl: null,
        close_kind: 'liquidation', partial: true,
      }],
    }))
    vi.stubGlobal('fetch', fetcher)
    const result = await getPositionHistory('account-token', 'BTC_USDT', bounds, '+/=old')
    const [path, options] = fetcher.mock.calls[0]! as unknown as [string, RequestInit]
    const url = new URL(path, 'https://exchange.test')
    expect(url.pathname).toBe('/api/v1/positions/history')
    expect(url.searchParams.get('cursor')).toBe('+/=old')
    expect(url.searchParams.get('start_time')).toBe(bounds.start)
    expect(new Headers(options.headers).get('Authorization')).toBe('Bearer account-token')
    expect(result.next).toBe('+/=next')
    expect(result.rows[0]?.realized?.value).toBe(90071992547409930101n)
    expect(result.rows[0]?.funding).toBeNull()
    expect(result.rows[0]?.net).toBeNull()
    expect(result.rows[0]?.closeKind).toBe('liquidation')
  })

  it('sums exact daily and contract amounts only after all pages arrive', async () => {
    const deferred = deferredResponse()
    const fetcher = vi.fn()
      .mockResolvedValueOnce(page([fact('2026-12-07', 'BTC_USDT', '900719925474099301.01', '0.02')], 'next+/='))
      .mockReturnValueOnce(deferred.promise)
    vi.stubGlobal('fetch', fetcher)
    const read = getFuturesPnl('account-token', 'USDT', bounds)
    await vi.waitFor(() => expect(fetcher).toHaveBeenCalledTimes(2))
    expect(fetcher.mock.calls[1]?.[0]).toContain('cursor=next%2B%2F%3D')
    deferred.resolve(page([
      fact('2026-12-07', 'ETH_USDT', '-900719925474099301.010', null),
      fact('2026-12-08', 'BTC_USDT', '-1.25', '0.001'),
      fact('2026-12-08', 'SOL_USDT', null, '0.10'),
    ]))
    const result = await read
    expect(result.coverage.booked.state).toBe('partial')
    expect(result.coverage.equity.state).toBe('unavailable')
    expect(result.totals).toEqual({ realized: { value: -1250n, scale: 3 }, fees: { value: 121n, scale: 3 }, net: null, funding: null })
    expect(result.days.map((day) => day.date)).toEqual(['2026-12-07', '2026-12-08'])
    expect(result.days[0]?.observedRealized).toEqual({ value: 0n, scale: 3 })
    expect(result.days[0]?.observedCumulativeRealized).toEqual({ value: 0n, scale: 3 })
    expect(result.days[1]?.observedRealized).toEqual({ value: -125n, scale: 2 })
    expect(result.days[1]?.observedCumulativeRealized).toEqual({ value: -1250n, scale: 3 })
    expect(result.days[1]?.net).toBeNull()
    expect(result.symbols).toEqual([
      { symbol: 'BTC_USDT', realized: { value: 90071992547409929976n, scale: 2 }, fees: { value: 21n, scale: 3 }, funding: null, net: null },
      { symbol: 'ETH_USDT', realized: { value: -900719925474099301010n, scale: 3 }, fees: null, funding: null, net: null },
      { symbol: 'SOL_USDT', realized: null, fees: { value: 10n, scale: 2 }, funding: null, net: null },
    ])
  })

  it('sums booked funding and net without replacing unknown amounts with zero', async () => {
    const booked = (date: string, symbol: string, funding: string, net: string) => ({
      ...fact(date, symbol), funding_pnl: funding, net_pnl: net,
    })
    vi.stubGlobal('fetch', vi.fn(async () => page([
      booked('2026-12-07', 'BTC_USDT', '-0.50', '2.25'),
      booked('2026-12-07', 'ETH_USDT', '0.50', '-2.25'),
      booked('2026-12-08', 'BTC_USDT', '0.00', '1.00'),
      fact('2026-12-08', 'ETH_USDT'),
    ])))
    const result = await getFuturesPnl('account-token', 'USDT', bounds)
    expect(result.totals.funding).toBeNull()
    expect(result.totals.net).toBeNull()
    expect(result.days[0]).toMatchObject({
      funding: { value: 0n, scale: 2 }, net: { value: 0n, scale: 2 }, cumulative: { value: 0n, scale: 2 },
    })
    expect(result.days[1]).toMatchObject({ funding: null, net: null, cumulative: null })
    expect(result.symbols).toMatchObject([
      { symbol: 'BTC_USDT', funding: { value: -50n, scale: 2 }, net: { value: 325n, scale: 2 } },
      { symbol: 'ETH_USDT', funding: null, net: null },
    ])
  })

  it('leaves unobserved days and unavailable amounts empty', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => page([fact('2026-12-08', 'BTC_USDT', null, '0.00')])))
    const result = await getFuturesPnl('account-token', 'USDT', bounds)
    expect(result.totals.realized).toBeNull()
    expect(result.totals.fees).toEqual({ value: 0n, scale: 2 })
    expect(result.days.map((day) => [day.date, day.observedRealized, day.observedCumulativeRealized])).toEqual([
      ['2026-12-08', null, null],
    ])
  })

  it('includes account-level settlements in a separate unattributed group', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => page([
      fact('2026-12-07', null, '-2.00', '0.25'),
      fact('2026-12-07', 'BTC_USDT', '1.00', '0.01'),
    ])))
    const result = await getFuturesPnl('account-token', 'USDT', bounds)
    expect(result.totals.realized).toEqual({ value: -100n, scale: 2 })
    expect(result.symbols).toHaveLength(2)
    expect(result.symbols[0]).toMatchObject({ symbol: null, realized: { value: -200n, scale: 2 } })
  })

  it.each([
    ['a changed snapshot', () => page([], null, 'other-version'), 'expired'],
    ['an expired cursor', () => failure(409, 6010), 'expired'],
    ['a failed page', () => failure(503, 9001), 'incomplete'],
    ['a round-trip duplicate row', () => page([fact('2026-12-07', 'BTC_USDT')]), 'incomplete'],
    ['a repeated cursor', () => page([], 'next'), 'incomplete'],
  ])('rejects %s without exposing a partial total', async (_label, reply, reason) => {
    vi.stubGlobal('fetch', vi.fn()
      .mockResolvedValueOnce(page([fact('2026-12-07', 'BTC_USDT')], 'next'))
      .mockImplementationOnce(async () => reply()))
    await expect(getFuturesPnl('account-token', 'USDT', bounds)).rejects.toMatchObject({ reason })
  })

  it('retries a rate-limited page with the same cursor before summarizing', async () => {
    const fetcher = vi.fn()
      .mockResolvedValueOnce(page([fact('2026-12-07', 'BTC_USDT')], 'next'))
      .mockResolvedValueOnce(Response.json({
        err_code: 3014, err_msg: '超过读取上限', retry: 'RETRY_AFTER_WAIT', retry_after_ms: '1', request_id: 'req',
      }, { status: 429 }))
      .mockResolvedValueOnce(page([fact('2026-12-08', 'BTC_USDT')]))
    vi.stubGlobal('fetch', fetcher)
    const result = await getFuturesPnl('account-token', 'USDT', bounds)
    expect(result.totals.realized).toEqual({ value: 2n, scale: 0 })
    expect(fetcher.mock.calls[1]?.[0]).toBe(fetcher.mock.calls[2]?.[0])
  })

  it.each([true, false])('uses exactly the page limit when terminal=%s', async (terminal) => {
    let index = 0
    const fetcher = vi.fn(async () => {
      index++
      return page([fact('2026-12-07', `SYMBOL_${index}`)], terminal && index === 120 ? null : String(index))
    })
    vi.stubGlobal('fetch', fetcher)
    const result = getFuturesPnl('account-token', 'USDT', bounds)
    if (terminal) await expect(result).resolves.toMatchObject({ totals: { realized: { value: 120n, scale: 0 } } })
    else await expect(result).rejects.toMatchObject({ reason: 'incomplete' })
    expect(fetcher).toHaveBeenCalledTimes(120)
  })

  it.each([true, false])('uses exactly the row limit when terminal=%s', async (terminal) => {
    let index = 0
    const fetcher = vi.fn(async () => {
      index++
      return page(Array.from({ length: 200 }, (_, row) => fact('2026-12-07', `SYMBOL_${index}_${row}`)), terminal && index === 100 ? null : String(index))
    })
    vi.stubGlobal('fetch', fetcher)
    const result = getFuturesPnl('account-token', 'USDT', bounds)
    if (terminal) await expect(result).resolves.toMatchObject({ totals: { realized: { value: 20000n, scale: 0 } } })
    else await expect(result).rejects.toMatchObject({ reason: 'incomplete' })
    expect(fetcher).toHaveBeenCalledTimes(100)
  })

  it('aborts the transport and does not fetch a later page after cancellation', async () => {
    const cancellation = new AbortController()
    const deferred = deferredResponse()
    const fetcher = vi.fn<(path: string, options: RequestInit) => Promise<Response>>(() => deferred.promise)
    vi.stubGlobal('fetch', fetcher)
    const read = getFuturesPnl('account-token', 'USDT', bounds, cancellation.signal)
    const signal = fetcher.mock.calls[0]?.[1].signal
    expect(signal?.aborted).toBe(false)
    cancellation.abort()
    expect(signal?.aborted).toBe(true)
    deferred.resolve(page([fact('2026-12-07', 'BTC_USDT')], 'next'))
    await expect(read).rejects.toMatchObject({ name: 'AbortError' })
    expect(fetcher).toHaveBeenCalledTimes(1)
  })

  it('uses a single deadline for the entire page chain', async () => {
    const deadline = new AbortController()
    const timeout = vi.spyOn(AbortSignal, 'timeout').mockReturnValue(deadline.signal)
    const deferred = deferredResponse()
    const fetcher = vi.fn()
      .mockResolvedValueOnce(page([fact('2026-12-07', 'BTC_USDT')], 'next'))
      .mockReturnValueOnce(deferred.promise)
    vi.stubGlobal('fetch', fetcher)
    const read = getFuturesPnl('account-token', 'USDT', bounds)
    await vi.waitFor(() => expect(fetcher).toHaveBeenCalledTimes(2))
    expect(timeout).toHaveBeenCalledExactlyOnceWith(30_000)
    deadline.abort()
    deferred.resolve(page([fact('2026-12-08', 'BTC_USDT')]))
    await expect(read).rejects.toMatchObject({ reason: 'incomplete' })
  })
})
