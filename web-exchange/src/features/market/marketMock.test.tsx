// @vitest-environment jsdom
import { act, cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { toAggregatedLadder } from '../../api/book'
import type { SymbolInfo } from '../../api/types'
import { aggregate } from './klineMath'
import { engineFor, mockCurrencies, mockFundingHistory, MOCK_MARKET, MockEngine, mockKlinePage, resetMockEnginesForTest, useMockKlines, useMockTickers } from './marketMock'
import type { KlineView } from './useKlines'

const sym: SymbolInfo = { symbol: 'BTC_USDT', tradingState: 'TRADING', priceScale: 5, qtyScale: 8, tickSize: 50n, stepSize: 1000n, minQty: 1000n }
const NOW = 1_793_500_000n
afterEach(() => { cleanup(); vi.useRealTimers(); resetMockEnginesForTest() })

describe('simulated market is off unless asked for', () => {
  it('is off in tests and production', () => { expect(MOCK_MARKET).toBe(false) })
})

describe('MockEngine', () => {
  it('builds two days of aligned, well-formed 1-minute candles ending at the current minute', () => {
    const e = new MockEngine(sym, NOW)
    expect(e.minutes).toHaveLength(2880)
    expect(e.minutes.at(-1)?.time).toBe(NOW - (NOW % 60n))
    for (let i = 0; i < e.minutes.length; i++) {
      const c = e.minutes[i]!
      expect(c.time % 60n).toBe(0n)
      expect(c.high >= c.open && c.high >= c.close && c.low <= c.open && c.low <= c.close).toBe(true)
      expect(c.low > 0n && c.volume > 0n).toBe(true)
      expect(c.close % sym.tickSize).toBe(0n)
      if (i > 0) expect(c.time - e.minutes[i - 1]!.time).toBe(60n)
    }
  })

  it('is deterministic for a symbol and time', () => {
    expect(new MockEngine(sym, NOW).minutes).toEqual(new MockEngine(sym, NOW).minutes)
  })

  it('keeps the price near its base so days of walking do not drift away', () => {
    const e = new MockEngine(sym, NOW)
    const base = 65_000n * 10n ** 5n
    for (const c of e.minutes) expect(c.close > base / 2n && c.close < base * 2n).toBe(true)
  })

  it('steps: rolls a new minute when time passes, fills gaps, and trades/book follow the price', () => {
    const e = new MockEngine(sym, NOW)
    const len = e.minutes.length
    e.step(NOW + 1n)
    expect(e.trades.length).toBeGreaterThan(0)
    expect(e.minutes.at(-1)?.close).toBe(e.price)
    e.step(NOW + 185n) // 三分钟后（标签页被挂起）：中间的分钟补齐
    const times = e.minutes.map((c) => c.time)
    expect(times.at(-1)! - times.at(-2)!).toBe(60n)
    expect(e.minutes.length).toBeGreaterThan(len)
    expect(e.version).toBe(2)
    for (const tr of e.trades) expect(tr.price % sym.tickSize).toBe(0n)
    for (let i = 1; i < e.trades.length; i++) expect(e.trades[i - 1]!.tradeId > e.trades[i]!.tradeId).toBe(true)
  })

  it('the book is deep, never crossed, and on the tick grid', () => {
    const e = new MockEngine(sym, NOW)
    for (let i = 1n; i < 20n; i++) {
      e.step(NOW + i)
      const l = toAggregatedLadder(e.book, 1n, 100)
      expect(l.bids.length).toBeGreaterThanOrEqual(30)
      expect(l.asks.length).toBeGreaterThanOrEqual(30)
      expect(l.bids[0]!.price < l.asks.at(-1)!.price).toBe(true)
      for (const lv of [...l.bids, ...l.asks]) expect(lv.price % sym.tickSize).toBe(0n)
    }
  })

  it('24h stats agree with the candles', () => {
    const e = new MockEngine(sym, NOW)
    const s = e.stats()
    if (s.ticker.status !== 'ok') throw new Error('expected ok')
    const day = e.minutes.slice(-1440)
    expect(s.ticker.value.open?.value).toBe(day[0]!.open)
    expect(s.ticker.value.last.value).toBe(e.price)
    expect(s.ticker.value.high.value).toBe(day.reduce((m, c) => (c.high > m ? c.high : m), 0n))
    expect(s.ticker.value.change?.value).toBe(e.price - day[0]!.open)
    expect(s.funding.status).toBe('ok')
  })
})

describe('mock hooks', () => {
  it('klines follow the engine and aggregate per interval; ticks every second while someone watches', () => {
    vi.useFakeTimers()
    function Probe() {
      const v = useMockKlines(sym, '1h', true)
      return <p data-testid="o">{`${v.candles.length}:${v.status}`}</p>
    }
    render(<Probe />)
    const e = engineFor(sym)
    // 最近一页已收盘的 500 根，加引擎合成的进行中一根
    expect(screen.getByTestId('o').textContent).toBe('501:ok')
    expect(aggregate(e.minutes, 3600n).length).toBeGreaterThan(40)
    const v0 = e.version
    act(() => { vi.advanceTimersByTime(3000) })
    expect(e.version).toBe(v0 + 3)
    cleanup()
    const v1 = e.version
    vi.advanceTimersByTime(5000)
    expect(e.version).toBe(v1) // 没人看就不走
  })

  it('tickers cover every contract', () => {
    function Probe() {
      const m = useMockTickers([sym, { ...sym, symbol: 'ETH_USDT' }], true)
      return <p data-testid="o">{[...m.keys()].join(',')}</p>
    }
    render(<Probe />)
    expect(screen.getByTestId('o').textContent).toBe('BTC_USDT,ETH_USDT')
  })
})

describe('mockKlinePage (the same end_time semantics as GET market/klines)', () => {
  const END = (NOW - (NOW % 3600n)) * 1000n

  it('returns the window [end - limit*period, end): ascending, aligned, the last candle ends exactly at end (exclusive)', () => {
    const page = mockKlinePage(sym, '1h', END, 100, NOW)
    expect(page).toHaveLength(100)
    expect(page.at(-1)?.time).toBe(END / 1000n - 3600n)
    expect(page[0]?.time).toBe(END / 1000n - 100n * 3600n)
    for (let i = 1; i < page.length; i++) expect(page[i]!.time - page[i - 1]!.time).toBe(3600n)
  })

  it('rounds end down to the interval boundary', () => {
    const a = mockKlinePage(sym, '1h', END + 1_234_567n, 10, NOW) // 多出的 1234 秒不够一个周期：向下取整回 END
    expect(a.at(-1)?.time).toBe(END / 1000n - 3600n)
  })

  it('candles are well-formed and the same inputs always give the same candles (stable across reloads)', () => {
    const page = mockKlinePage(sym, '15m', END, 200, NOW)
    for (const c of page) {
      expect(c.high >= c.open && c.high >= c.close && c.low <= c.open && c.low <= c.close).toBe(true)
      expect(c.low > 0n && c.volume > 0n).toBe(true)
    }
    expect(mockKlinePage(sym, '15m', END, 200, NOW)).toEqual(page)
  })

  it('joins the engine history without a gap or a jump: the page ending where the engine starts continues its prices', () => {
    const e = new MockEngine(sym, NOW)
    const first = e.minutes[0]!
    const page = mockKlinePage(sym, '1m', first.time * 1000n, 50, NOW)
    expect(page.at(-1)?.time).toBe(first.time - 60n)
    expect(page.at(-1)?.close).toBe(first.open) // 上一根的收盘就是下一根的开盘（同一个价格函数）
  })

  it('larger intervals agree with the minutes they cover: same open, and the close is the next bucket open', () => {
    const hour = mockKlinePage(sym, '1h', END, 3, NOW)
    const minutes = mockKlinePage(sym, '1m', (hour[0]!.time + 3600n) * 1000n, 60, NOW)
    expect(hour[0]!.open).toBe(minutes[0]!.open)
    expect(hour[0]!.close).toBe(hour[1]!.open)
  })

  it('1-minute history goes back about 50,000 candles; other intervals about three years; beyond that the page is empty (the end)', () => {
    const oldestMinute = mockKlinePage(sym, '1m', (NOW - 50_000n * 60n + 3_600n) * 1000n, 500, NOW)
    expect(oldestMinute.length).toBeGreaterThan(0)
    expect(mockKlinePage(sym, '1m', (NOW - 50_000n * 60n - 600n) * 1000n, 500, NOW)).toEqual([])
    expect(mockKlinePage(sym, '1d', (NOW - 2n * 365n * 86_400n) * 1000n, 500, NOW).length).toBeGreaterThan(300)
    expect(mockKlinePage(sym, '1d', (NOW - 4n * 365n * 86_400n) * 1000n, 500, NOW)).toEqual([])
  })

  it('never returns candles before time zero', () => {
    const early = mockKlinePage(sym, '1d', 86_400_000n * 5n, 500, 10_000n)
    expect(early.map((c) => c.time)).toEqual([0n, 86_400n, 172_800n, 259_200n, 345_600n]) // 从 0 开始，没有负的时间
  })
})

describe('useMockKlines scrolling back', () => {
  const latest: { v: KlineView } = { v: undefined as unknown as KlineView }
  function Probe({ interval }: { interval: '1m' | '1h' | '1d' }) {
    latest.v = useMockKlines(sym, interval, true)
    return <p data-testid="o">{`${latest.v.candles.length}|${latest.v.loadingOlder}|${latest.v.exhausted}`}</p>
  }
  const out = () => screen.getByTestId('o').textContent!

  it('loadOlder prepends a page after a short delay, without duplicates, ascending; only one request at a time', async () => {
    vi.useFakeTimers()
    render(<Probe interval="1h" />)
    const before = latest.v.candles.length
    act(() => { latest.v.loadOlder(); latest.v.loadOlder(); latest.v.loadOlder() })
    expect(out()).toBe(`${before}|true|false`)
    await act(async () => { await vi.advanceTimersByTimeAsync(200) })
    expect(latest.v.candles.length).toBe(before + 500)
    const times = latest.v.candles.map((c) => c.time)
    expect(new Set(times).size).toBe(times.length)
    expect([...times].sort((a, b) => (a < b ? -1 : 1))).toEqual(times)
    expect(out().split('|')[1]).toBe('false')
  })

  it('keeps going back page after page until the history runs out, then reports exhausted and stops requesting', async () => {
    vi.useFakeTimers()
    render(<Probe interval="1d" />)
    for (let i = 0; i < 6 && !latest.v.exhausted; i++) {
      act(() => latest.v.loadOlder())
      await act(async () => { await vi.advanceTimersByTimeAsync(200) })
    }
    expect(latest.v.exhausted).toBe(true)
    const n = latest.v.candles.length
    expect(n).toBeGreaterThan(900) // 三年的日 K
    act(() => latest.v.loadOlder())
    expect(out().split('|')[1]).toBe('false') // 不再请求
    expect(latest.v.candles).toHaveLength(n)
  })

  it('a page in flight is dropped when the interval changes (nothing from the old interval leaks in)', async () => {
    vi.useFakeTimers()
    const { rerender } = render(<Probe interval="1h" />)
    act(() => latest.v.loadOlder())
    rerender(<Probe interval="1d" />)
    await act(async () => { await vi.advanceTimersByTimeAsync(400) })
    expect(latest.v.loadingOlder).toBe(false)
    const day = 86_400n
    expect(latest.v.candles.every((c) => c.time % day === 0n)).toBe(true) // 全是日 K，没有 1 小时的
    expect(latest.v.candles.length).toBeLessThanOrEqual(501)
  })

  it('stops loading once the in-memory cap is reached', async () => {
    vi.useFakeTimers()
    render(<Probe interval="1m" />)
    for (let i = 0; i < 12; i++) {
      act(() => latest.v.loadOlder())
      await act(async () => { await vi.advanceTimersByTimeAsync(200) })
    }
    expect(latest.v.candles.length).toBeLessThanOrEqual(5500)
    expect(latest.v.exhausted).toBe(true)
  })

  it('after the current period rolls over, the closed page is refreshed (the period that just ended is on the chart as closed)', () => {
    const t0 = 1_793_501_999n // 距离整点（1_793_502_000）还有 1 秒
    vi.useFakeTimers({ now: 1_793_501_999_000 })
    render(<Probe interval="1h" />)
    const e = engineFor(sym)
    const lastClosedBefore = latest.v.candles.at(-2)?.time
    act(() => { e.step(t0 + 2n) }) // 跨过整点
    const times = latest.v.candles.map((c) => c.time)
    expect(times.at(-1)).toBe(((t0 + 2n) / 3600n) * 3600n)
    expect(times).toContain(times.at(-1)! - 3600n)
    expect(lastClosedBefore).toBeDefined()
    expect(new Set(times).size).toBe(times.length)
  })
})


describe('mockFundingHistory (same semantics as GET market/funding/history)', () => {
  const ROUND = 8n * 3600n * 1_000_000_000n
  afterEach(() => vi.useRealTimers())

  it('limit=1 with no range gives the log range: ~120 days back to the last settled 8-hour round', async () => {
    vi.useFakeTimers({ now: 1_793_500_000_000 })
    const p = mockFundingHistory('BTC_USDT', { limit: 1 })
    await vi.advanceTimersByTimeAsync(200)
    const page = await p
    expect(page.rounds).toHaveLength(1)
    expect(page.loggedThroughNs % ROUND).toBe(0n)
    expect(page.loggedThroughNs).toBeLessThanOrEqual(1_793_500_000n * 1_000_000_000n)
    expect(page.loggedThroughNs - page.retainedFromNs).toBe(360n * ROUND)
    expect(page.nextCursor).not.toBeNull()
  })

  it('(from exclusive, until inclusive] windows tile exactly; ascending; rates are 8-decimal signed bigints; same input same rounds', async () => {
    vi.useFakeTimers({ now: 1_793_500_000_000 })
    const get = async (q: Parameters<typeof mockFundingHistory>[1]) => { const p = mockFundingHistory('BTC_USDT', q); await vi.advanceTimersByTimeAsync(200); return p }
    const head = await get({ limit: 1 })
    const until = head.loggedThroughNs
    const w1 = await get({ fromNs: until - 30n * 3n * ROUND, untilNs: until, limit: 256 })
    const w2 = await get({ fromNs: until - 60n * 3n * ROUND, untilNs: until - 30n * 3n * ROUND, limit: 256 })
    expect(w1.rounds).toHaveLength(90)
    expect(w2.rounds).toHaveLength(90)
    expect(w1.rounds.at(-1)?.settledAtNs).toBe(until) // 上界含
    expect(w1.rounds[0]?.settledAtNs).toBe(until - 89n * ROUND) // 下界不含
    expect(w2.rounds.at(-1)?.settledAtNs).toBe(w1.rounds[0]!.settledAtNs - ROUND) // 首尾相接，不重叠不留缝
    for (const r of w1.rounds) { expect(r.settledRate.scale).toBe(8); expect(r.coverage !== null && r.coverage >= 0n && r.coverage <= 1000n).toBe(true) }
    for (let i = 1; i < w1.rounds.length; i++) expect(w1.rounds[i]!.settledAtNs > w1.rounds[i - 1]!.settledAtNs).toBe(true)
    expect((await get({ fromNs: until - 30n * 3n * ROUND, untilNs: until, limit: 256 })).rounds).toEqual(w1.rounds)
  })

  it('pages by an opaque cursor when the window is bigger than the limit, and ends with no cursor', async () => {
    vi.useFakeTimers({ now: 1_793_500_000_000 })
    const get = async (q: Parameters<typeof mockFundingHistory>[1]) => { const p = mockFundingHistory('ETH_USDT', q); await vi.advanceTimersByTimeAsync(200); return p }
    const a = await get({ limit: 200 })
    expect(a.rounds).toHaveLength(200)
    expect(a.nextCursor).not.toBeNull()
    const b = await get({ cursor: a.nextCursor!, limit: 200 })
    expect(b.rounds).toHaveLength(161) // 360 + 1 轮
    expect(b.nextCursor).toBeNull()
    expect(b.rounds[0]!.settledAtNs - a.rounds.at(-1)!.settledAtNs).toBe(ROUND)
  })

  it('round data is a few flagged rounds, deterministic per contract', async () => {
    vi.useFakeTimers({ now: 1_793_500_000_000 })
    const get = async (s: string) => { const p = mockFundingHistory(s, { limit: 256 }); await vi.advanceTimersByTimeAsync(200); return p }
    const a = await get('BTC_USDT')
    expect(a.rounds.some((r) => r.degraded || r.unpriced || r.fallback)).toBe(true)
    expect(a.rounds.every((r) => r.roundId >= 1n)).toBe(true)
    expect((await get('BTC_USDT')).rounds).toEqual(a.rounds)
    expect((await get('ETH_USDT')).rounds).not.toEqual(a.rounds)
  })

  it('the simulated currency catalog has code, scale and minimum unit', async () => {
    const list = await mockCurrencies()
    expect(list.map((c) => [c.code, c.scale, c.minUnit])).toEqual([['USDT', 6, '0.000001'], ['BTC', 8, '0.00000001'], ['ETH', 8, '0.00000001']])
  })
})
