// @vitest-environment jsdom
// K 线的真数据：REST 历史快照 + kline.{symbol}.1m 推送；1 分钟以外周期的进行中一根由 1 分钟合成；4h／1d 不支持时的降级。
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { StreamsProvider } from '../../app/streams/Streams'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest, setPref } from '../../shared/prefs/prefs'
import type { KlineInterval } from './klineMath'
import { resetUnsupportedForTest, useKlineInterval, useRealKlines, useUnsupportedIntervals, type KlineView } from './useKlines'

class Socket {
  static all: Socket[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: { op: string; channels?: string[] }[] = []
  constructor(readonly url: string) { Socket.all.push(this) }
  send(s: string) { this.sent.push(JSON.parse(s) as { op: string; channels?: string[] }) }
  close() {}
  push(data: unknown) { this.onmessage?.({ data: JSON.stringify(data) }) }
}

const NS = 1_000_000_000n
const wire = (timeSec: bigint, o: string, h: string, l: string, c: string, v = '1.00000000') => ({ open_time_ns: (timeSec * NS).toString(), open: o, high: h, low: l, close: c, volume: v, quote_volume: '0.000000', trade_count: '1' })
// 推送帧的链：快照带 last_kline_*，更新帧带 prev_kline_* 与自己的键（klineSync.ts）；beforeEach 重置
let lastKey = { seq: '0', t: '0', closed: false }
let seqNo = 0
const snap = () => ({ channel: 'kline.BTC_USDT.1m', type: 'kline', data: { symbol: 'BTC_USDT', candle: null, closed: false, snapshot: true, kline_seq: lastKey.seq, last_kline_seq: lastKey.seq, last_kline_open_time_ns: lastKey.t, last_kline_closed: lastKey.closed } })
/** 更新帧：序号自动加一（sameSeq 时用同一个序号——一根蜡烛的更新帧与收盘帧）。 */
const frame = (candle: { open_time_ns: string }, opts: { closed?: boolean; sameSeq?: boolean } = {}) => {
  if (opts.sameSeq !== true) seqNo++
  const closed = opts.closed === true
  const key = { seq: String(seqNo), t: candle.open_time_ns, closed }
  const f = { channel: 'kline.BTC_USDT.1m', type: 'kline', data: { symbol: 'BTC_USDT', candle, closed, snapshot: false, kline_seq: key.seq, prev_kline_seq: lastKey.seq, prev_kline_open_time_ns: lastKey.t, prev_kline_closed: lastKey.closed } }
  lastKey = key
  return f
}
const envelope = (code: number) => ({ err_code: code, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })

let calls: string[]
let routes: (url: string) => Response | null
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })

beforeEach(() => {
  Socket.all = []
  calls = []
  lastKey = { seq: '0', t: '0', closed: false }
  seqNo = 0
  resetCapabilitiesForTest()
  resetUnsupportedForTest()
  localStorage.clear()
  resetPrefsForTest()
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    calls.push(url)
    return routes(url) ?? json(envelope(1017), 404)
  }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

function Probe({ interval }: { interval: KlineInterval }) {
  const v = useRealKlines('BTC_USDT', interval, true)
  return <p data-testid="o">{`${v.status}|${v.stale}|${v.candles.map((c) => `${c.time}:${c.open}-${c.high}-${c.low}-${c.close}:${c.volume}`).join(',')}`}</p>
}
/** 订阅后的第一帧总是快照（零值＝还没有发布过帧）：渲染后先送它，之后的更新帧才接得上。 */
const prime = () => { act(() => ws().push(snap())) }
const mount = (interval: KlineInterval) => {
  const r = render(<StreamsProvider token={null} onAuthLost={() => undefined}><Probe interval={interval} /></StreamsProvider>)
  prime()
  return r
}
const out = () => screen.getByTestId('o').textContent
const ws = () => Socket.all[0] as Socket

describe('1-minute candles', () => {
  it('loads the history once, then applies pushes by open time: replace the live candle, append the next one', async () => {
    routes = () => json([wire(60n, '100.00000', '101.00000', '99.00000', '100.50000'), wire(120n, '100.50000', '100.50000', '100.50000', '100.50000')])
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    expect(calls).toHaveLength(1)
    expect(calls[0]).toContain('interval=1m')
    await act(async () => ws().push(frame(wire(120n, '100.50000', '102.00000', '100.50000', '101.50000', '2.00000000'))))
    expect(out()).toContain('120:10050000-10200000-10050000-10150000:200000000')
    await act(async () => ws().push(frame(wire(180n, '101.50000', '101.50000', '101.50000', '101.50000'))))
    expect(out()?.split(',')).toHaveLength(3)
    expect(calls).toHaveLength(1) // 不轮询
  })

  it('a push that arrives before the history is not lost', async () => {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    vi.stubGlobal('fetch', vi.fn(async () => { await gate; return json([wire(60n, '1.00000', '1.00000', '1.00000', '1.00000')]) }))
    mount('1m')
    await act(async () => ws().push(frame(wire(120n, '2.00000', '2.00000', '2.00000', '2.00000'))))
    release()
    await waitFor(() => expect(out()).toContain('ok|false'))
    expect(out()?.split(',').map((x) => x.split(':')[0])).toEqual(['ok|false|60', '120'])
  })

  it('a stale mark keeps the candles and flags it; the snapshot after it re-fetches the history', async () => {
    routes = () => json([wire(60n, '1.00000', '1.00000', '1.00000', '1.00000')])
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false'))
    await act(async () => ws().push({ channel: 'kline.BTC_USDT.1m', type: 'stale' }))
    expect(out()).toContain('ok|true|60:')
    await act(async () => ws().push(snap()))
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(out()).toContain('ok|false')
  })

  it('an empty history is ok with no candles (the slot shows the empty state)', async () => {
    routes = () => json([])
    mount('1m')
    await waitFor(() => expect(out()).toBe('ok|false|'))
  })

  it('a failed request is an error status, not a crash', async () => {
    routes = () => json(envelope(9003), 503)
    mount('1m')
    await waitFor(() => expect(out()).toMatch(/^error\|/))
  })
})

describe('other intervals', () => {
  // 周期 5 分钟，时钟固定在 600 秒（桶起点 600）
  beforeEach(() => { vi.spyOn(Date, 'now').mockReturnValue(610_000) })
  afterEach(() => { vi.restoreAllMocks() })

  it('closed candles come from the interval history; the in-progress one is built from 1-minute candles since the bucket start, plus pushes', async () => {
    routes = (url) => {
      if (url.includes('interval=5m')) return json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000', '10.00000000')])
      if (url.includes('interval=1m') && url.includes('start_time=600000')) return json([wire(600n, '11.00000', '13.00000', '11.00000', '12.00000', '1.00000000')])
      return null
    }
    mount('5m')
    await waitFor(() => expect(out()).toContain('ok|false|300:'))
    expect(calls.some((u) => u.includes('interval=1m') && u.includes('start_time=600000'))).toBe(true)
    expect(out()).toContain('600:1100000-1300000-1100000-1200000:100000000')
    await act(async () => ws().push(frame(wire(660n, '12.00000', '14.00000', '12.00000', '13.00000', '2.00000000'))))
    expect(out()).toContain('600:1100000-1400000-1100000-1300000:300000000') // 合成：开=首根开，高低取极值，收=末根收，量相加
    expect(out()).toContain('300:1000000-1200000-900000-1100000:1000000000') // 已收盘的不动
  })

  it('when the bucket rolls over, the closed candles are fetched again', async () => {
    routes = (url) => (url.includes('interval=5m') ? json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000')]) : json([wire(600n, '11.00000', '11.00000', '11.00000', '11.00000')]))
    mount('5m')
    await waitFor(() => expect(out()).toContain('ok|false'))
    await act(async () => ws().push(frame(wire(660n, '11.00000', '11.00000', '11.00000', '11.00000'))))
    const before = calls.filter((u) => u.includes('interval=5m')).length
    await act(async () => ws().push(frame(wire(900n, '11.00000', '11.00000', '11.00000', '11.00000'))))
    await waitFor(() => expect(calls.filter((u) => u.includes('interval=5m')).length).toBe(before + 1))
  })

  it('a deployment without time-range history (422/1001 on start_time): falls back to the latest 1-minute candles of the bucket', async () => {
    routes = (url) => {
      if (url.includes('interval=5m')) return json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000')])
      if (url.includes('start_time')) return json(envelope(1001), 422)
      if (url.includes('interval=1m')) return json([wire(540n, '1.00000', '1.00000', '1.00000', '1.00000'), wire(600n, '11.00000', '13.00000', '11.00000', '12.00000'), wire(660n, '12.00000', '14.00000', '12.00000', '13.00000')])
      return null
    }
    mount('5m')
    await waitFor(() => expect(out()).toContain('ok|false|300:'))
    expect(out()).toContain('600:1100000-1400000-1100000-1300000:200000000') // 540 那根属于上一个周期，不算
  })

  it('if the in-progress part cannot be fetched at all the closed candles are still shown, not an error', async () => {
    routes = (url) => (url.includes('interval=5m') ? json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000')]) : json(envelope(9001), 503))
    mount('5m')
    await waitFor(() => expect(out()).toMatch(/^ok\|false\|300:/))
  })

  it('4h and 1d: a 422/1001 means this deployment does not have them — marked unsupported, no error', async () => {
    routes = (url) => (url.includes('interval=4h') ? json(envelope(1001), 422) : json([]))
    function Both() {
      const v = useRealKlines('BTC_USDT', '4h', true)
      const off = useUnsupportedIntervals()
      return <p data-testid="o">{`${v.status}|${off.join(',')}`}</p>
    }
    render(<StreamsProvider token={null} onAuthLost={() => undefined}><Both /></StreamsProvider>)
    await waitFor(() => expect(out()).toBe('unsupported|4h'))
  })

  it('a 422/1001 on a different interval is a real error, not "unsupported"', async () => {
    routes = () => json(envelope(1001), 422)
    mount('5m')
    await waitFor(() => expect(out()).toMatch(/^error\|/))
    expect(out()).not.toContain('unsupported')
  })
})

describe('interval preference', () => {
  function Pick() {
    const [i, set] = useKlineInterval()
    return <button onClick={() => set('15m')}>{i}</button>
  }
  it('defaults to 1m, remembers the choice through the whitelisted preference, and falls back to 1h when the remembered one is unsupported', async () => {
    const { rerender } = render(<Pick />)
    expect(screen.getByRole('button').textContent).toBe('1m')
    act(() => screen.getByRole('button').click())
    expect(screen.getByRole('button').textContent).toBe('15m')
    expect(localStorage.getItem('matching.pref.klineInterval')).toBe('"15m"')
    act(() => { setPref('klineInterval', '4h') })
    expect(screen.getByRole('button').textContent).toBe('4h')
    const { markIntervalUnsupported } = await import('./useKlines')
    act(() => markIntervalUnsupported('4h'))
    rerender(<Pick />)
    expect(screen.getByRole('button').textContent).toBe('1h')
  })
})


describe('scrolling back through history (end_time paging)', () => {
  const latest: { v: KlineView } = { v: undefined as unknown as KlineView }
  function Back({ interval = '1m' as KlineInterval }) {
    latest.v = useRealKlines('BTC_USDT', interval, true)
    return <p data-testid="o">{`${latest.v.status}|${latest.v.loadingOlder}|${latest.v.exhausted}|${latest.v.candles.map((c) => c.time).join(',')}`}</p>
  }
  const mountBack = (interval: KlineInterval = '1m') => {
    const r = render(<StreamsProvider token={null} onAuthLost={() => undefined}><Back interval={interval} /></StreamsProvider>)
    prime()
    return r
  }
  const olderCalls = () => calls.filter((u) => u.includes('end_time'))
  const row = (t: bigint) => wire(t, '1.00000', '1.00000', '1.00000', '1.00000')
  const base = [row(6000n), row(6060n)]

  it('asks for the page ending at the earliest loaded candle, merges it without duplicates and in order, and never polls', async () => {
    routes = (u) => (u.includes('end_time') ? json([row(5880n), row(5940n), row(6000n)]) : json(base))
    mountBack()
    await waitFor(() => expect(out()).toContain('ok|false|false|6000,6060'))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(out()).toBe('ok|false|false|5880,5940,6000,6060'))
    expect(olderCalls()).toHaveLength(1)
    expect(olderCalls()[0]).toContain('end_time=6000000')
    expect(olderCalls()[0]).toContain('limit=500')
    expect(olderCalls()[0]).toContain('interval=1m')
    expect(olderCalls()[0]).not.toContain('start_time')
  })

  it('only one page is in flight at a time, and a loading flag shows while it is', async () => {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    vi.stubGlobal('fetch', vi.fn(async (u: string) => {
      calls.push(u)
      if (u.includes('end_time')) { await gate; return json([row(5940n)]) }
      return json(base)
    }))
    mountBack()
    await waitFor(() => expect(out()).toContain('ok|false'))
    act(() => { latest.v.loadOlder(); latest.v.loadOlder() })
    expect(out()).toContain('ok|true|false')
    act(() => latest.v.loadOlder())
    expect(olderCalls()).toHaveLength(1)
    release()
    await waitFor(() => expect(out()).toContain('ok|false|false|5940,6000,6060'))
  })

  it('consecutive empty pages end the history: no further requests; the empty windows move the end down each time', async () => {
    routes = (u) => (u.includes('end_time') ? json([]) : json([row(600_000n)]))
    mountBack()
    await waitFor(() => expect(out()).toContain('ok|false|false|600000'))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(out()).toContain('ok|false|true|'))
    expect(olderCalls().map((u) => /end_time=(\d+)/.exec(u)?.[1])).toEqual(['600000000', '570000000', '540000000'])
    act(() => latest.v.loadOlder())
    expect(olderCalls()).toHaveLength(3)
  })

  it('a page that arrives after the interval changed is dropped (no candles of another contract or interval)', async () => {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    vi.stubGlobal('fetch', vi.fn(async (u: string) => {
      calls.push(u)
      if (u.includes('interval=1m') && u.includes('end_time')) { await gate; return json([row(5000n)]) }
      if (u.includes('interval=5m')) return json([row(9000n)])
      if (u.includes('interval=1m') && u.includes('start_time')) return json([])
      return json(base)
    }))
    const { rerender } = mountBack('1m')
    await waitFor(() => expect(out()).toContain('ok|false'))
    act(() => latest.v.loadOlder())
    rerender(<StreamsProvider token={null} onAuthLost={() => undefined}><Back interval="5m" /></StreamsProvider>)
    await waitFor(() => expect(out()).toContain('9000'))
    release()
    await act(async () => { await Promise.resolve() })
    expect(out()).not.toContain('5000')
    expect(out()).toMatch(/^ok\|false\|false\|9000/)
  })

  it('a failed page is not the end: the flag clears and the next time at the left edge it is tried again', async () => {
    let fail = true
    routes = (u) => (u.includes('end_time') ? (fail ? json(envelope(9001), 503) : json([row(5940n)])) : json(base))
    mountBack()
    await waitFor(() => expect(out()).toContain('ok|false'))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(olderCalls()).toHaveLength(1))
    await waitFor(() => expect(out()).toContain('ok|false|false'))
    fail = false
    act(() => latest.v.loadOlder()) // 退避期内（至少 200 毫秒）：拖着也不重发
    expect(olderCalls()).toHaveLength(1)
    await new Promise((r) => setTimeout(r, 300))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(out()).toContain('5940,6000,6060'))
  })

  it('stops going back once the in-memory cap is reached, without asking', async () => {
    routes = () => json(Array.from({ length: 5000 }, (_, i) => row(BigInt(600_000 + i * 60))))
    mountBack()
    await waitFor(() => expect(latest.v.candles).toHaveLength(5000))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(latest.v.exhausted).toBe(true))
    expect(olderCalls()).toHaveLength(0)
  })

  it('other intervals page the same way, by their own interval', async () => {
    routes = (u) => (u.includes('end_time') ? json([row(8400n)]) : u.includes('interval=1m') ? json([]) : json([row(9000n)]))
    mountBack('5m')
    await waitFor(() => expect(out()).toContain('9000'))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(out()).toContain('8400,9000'))
    expect(olderCalls()[0]).toContain('interval=5m')
    expect(olderCalls()[0]).toContain('end_time=9000000')
  })
})


describe('backends that do not push kline.{symbol}.1m (single-process matchd)', () => {
  const trade = (id: string) => ({ channel: 'trades.BTC_USDT', type: 'trade', data: { seq_no: '9', ts_ns: '1793500001000000000', symbol: 'BTC_USDT', trade: { trade_id: id, price: '100.00000', qty: '1.00000000', taker_side: 'SIDE_BUY' } } })
  const wireOne = (t: bigint) => wire(t, '100.00000', '100.00000', '100.00000', '100.00000', '1.00000000')

  it('a trade frame with no kline push after it makes one debounced snapshot re-fetch, and the new candle appears without a reload', async () => {
    let n = 0
    routes = () => { n++; return json(n === 1 ? [] : [wireOne(120n)]) }
    mount('1m')
    await waitFor(() => expect(out()).toBe('ok|false|'))
    await act(async () => { ws().push(trade('1')); ws().push(trade('2')); ws().push(trade('3')) }) // 连着几笔：合成一次重取（去抖）
    await waitFor(() => expect(out()).toContain('120:'), { timeout: 2000 })
    expect(calls).toHaveLength(2)
  })

  it('works the same for other intervals: the in-progress candle is built from the re-fetched minutes', async () => {
    vi.spyOn(Date, 'now').mockReturnValue(610_000)
    routes = (url) => {
      if (url.includes('interval=5m')) return json([])
      if (url.includes('start_time')) return json([])
      return json([wireOne(600n)]) // 无时间参数的 1 分钟：最新 500 根
    }
    mount('5m')
    await waitFor(() => expect(out()).toBe('ok|false|'))
    await act(async () => ws().push(trade('1')))
    await waitFor(() => expect(out()).toContain('600:'), { timeout: 2000 })
    vi.restoreAllMocks()
  })

  it('when the kline push does arrive (the public gateway), no re-fetch is made — the push is the update', async () => {
    routes = () => json([wireOne(60n)])
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    await act(async () => { ws().push(trade('1')); ws().push(frame(wire(60n, '100.00000', '101.00000', '100.00000', '101.00000', '2.00000000'))) })
    await new Promise((r) => setTimeout(r, 500))
    expect(calls).toHaveLength(1)
    expect(out()).toContain('60:10000000-10100000-10000000-10100000')
  })

  it('a failing fallback re-fetch marks the chart as possibly not current (stale), and the next successful one clears it', async () => {
    let n = 0
    routes = () => { n++; return n === 1 ? json([wireOne(60n)]) : n === 2 ? json(envelope(9003), 503) : json([wireOne(120n)]) }
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    await act(async () => ws().push(trade('1')))
    await waitFor(() => expect(out()).toContain('ok|true|60:'), { timeout: 2000 })
    await act(async () => ws().push(trade('2')))
    await waitFor(() => expect(out()).toContain('ok|false|60:'), { timeout: 3000 })
    expect(out()).toContain('120:')
  })

  it('a re-fetch that comes back after the contract changed is dropped', async () => {
    // 切合约后 key 变了，晚到的重取结果不能写进新合约的图
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    let n = 0
    vi.stubGlobal('fetch', vi.fn(async () => { n++; if (n === 2) { await gate; return json([wireOne(999n)]) } return json([]) }))
    function Two({ symbol }: { symbol: string }) {
      const v = useRealKlines(symbol, '1m', true)
      return <p data-testid="o">{`${v.status}|${v.candles.map((c) => c.time).join(',')}`}</p>
    }
    const { rerender } = render(<StreamsProvider token={null} onAuthLost={() => undefined}><Two symbol="BTC_USDT" /></StreamsProvider>)
    await waitFor(() => expect(out()).toBe('ok|'))
    await act(async () => ws().push(trade('1')))
    await waitFor(() => expect(n).toBe(2))
    rerender(<StreamsProvider token={null} onAuthLost={() => undefined}><Two symbol="ETH_USDT" /></StreamsProvider>)
    release()
    await new Promise((r) => setTimeout(r, 100))
    expect(out()).not.toContain('999')
  })
})

describe('robustness of the live updates', () => {
  const trade = (id: string) => ({ channel: 'trades.BTC_USDT', type: 'trade', data: { seq_no: '9', ts_ns: '1793500001000000000', symbol: 'BTC_USDT', trade: { trade_id: id, price: '100.00000', qty: '1.00000000', taker_side: 'SIDE_BUY' } } })
  const one = (t: bigint, c = '100.00000') => wire(t, '100.00000', c, '100.00000', c)

  it('every kline snapshot after the first one re-fetches the closed candles (queue overflow re-subscribes without a stale mark)', async () => {
    routes = () => json([one(60n)])
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    // 订阅后的第一帧快照（mount 已送）：照常，不重取
    await new Promise((r) => setTimeout(r, 100))
    expect(calls).toHaveLength(1)
    await act(async () => ws().push(snap())) // 之后的：补缺口
    await waitFor(() => expect(calls).toHaveLength(2))
    await act(async () => ws().push(snap()))
    await waitFor(() => expect(calls).toHaveLength(3))
  })

  it('a kline update frame that arrives BEFORE any trade turns the trade fallback off for good', async () => {
    routes = () => json([one(60n)])
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    await act(async () => ws().push(frame(wire(60n, '100.00000', '102.00000', '100.00000', '102.00000'))))
    await act(async () => ws().push(trade('1')))
    await act(async () => ws().push(trade('2')))
    await new Promise((r) => setTimeout(r, 600))
    expect(calls).toHaveLength(1)
  })

  it('trades arriving faster than the debounce still trigger the fallback, throttled to about one per second, one in flight at a time', async () => {
    let release: () => void = () => undefined
    let slow = false
    let inflight = 0
    let maxInflight = 0
    vi.stubGlobal('fetch', vi.fn(async (u: string) => {
      calls.push(u)
      if (!slow) return json([one(60n)])
      inflight++; maxInflight = Math.max(maxInflight, inflight)
      await new Promise<void>((r) => { release = r })
      inflight--
      return json([one(60n)])
    }))
    mount('1m')
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    slow = true
    // 每 100 毫秒一笔成交，持续 1.6 秒：去抖每次都被重置的话一次也不会触发
    for (let i = 0; i < 16; i++) { await act(async () => ws().push(trade(String(i)))); await new Promise((r) => setTimeout(r, 100)) }
    expect(calls.length).toBeGreaterThanOrEqual(2) // 触发了
    expect(calls.length).toBeLessThanOrEqual(3) // 节流：1.6 秒里不会每笔一次
    release()
    expect(maxInflight).toBe(1)
  })

  it('a non-1m interval that rolls over keeps the old bucket on the chart (aggregated) until the history re-fetch returns', async () => {
    vi.spyOn(Date, 'now').mockReturnValue(610_000)
    let gate: (() => void) | null = null
    let held = false
    vi.stubGlobal('fetch', vi.fn(async (u: string) => {
      calls.push(u)
      if (u.includes('interval=5m') && held) await new Promise<void>((r) => { gate = r })
      if (u.includes('interval=5m')) return json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000')])
      return json([wire(600n, '11.00000', '11.00000', '11.00000', '11.00000')])
    }))
    mount('5m')
    await waitFor(() => expect(out()).toContain('600:'))
    held = true
    await act(async () => ws().push(frame(wire(900n, '12.00000', '12.00000', '12.00000', '12.00000'))))
    // 历史重取还没回来：600 这一根（上一个周期）仍在图上
    expect(out()).toContain('600:')
    expect(out()).toContain('900:')
    held = false
    ;(gate as (() => void) | null)?.()
    vi.restoreAllMocks()
  })

  it('the bucket is known as soon as the load finishes: a first frame already in the next bucket re-fetches', async () => {
    vi.spyOn(Date, 'now').mockReturnValue(610_000)
    routes = (u) => (u.includes('interval=5m') ? json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000')]) : json([wire(600n, '11.00000', '11.00000', '11.00000', '11.00000')]))
    mount('5m')
    await waitFor(() => expect(out()).toContain('600:'))
    const before = calls.filter((u) => u.includes('interval=5m')).length
    await act(async () => ws().push(frame(wire(900n, '12.00000', '12.00000', '12.00000', '12.00000')))) // 载入后第一帧就在新周期
    await waitFor(() => expect(calls.filter((u) => u.includes('interval=5m')).length).toBe(before + 1))
    vi.restoreAllMocks()
  })

  it('the in-progress period starts from the latest candle time, not the browser clock', async () => {
    vi.spyOn(Date, 'now').mockReturnValue(5_000_000_000) // 浏览器时钟远远偏离
    routes = (u) => (u.includes('interval=5m') ? json([wire(300n, '10.00000', '12.00000', '9.00000', '11.00000')]) : json([]))
    mount('5m')
    await waitFor(() => expect(out()).toContain('ok|false|300:'))
    expect(calls.find((u) => u.includes('start_time'))).toContain('start_time=600000') // 最后一根已收盘的 300 的下一个周期
    vi.restoreAllMocks()
  })
})

describe('9001 and unsupported time ranges', () => {
  const latest: { v: KlineView } = { v: undefined as unknown as KlineView }
  function P({ interval = '1m' as KlineInterval }) {
    latest.v = useRealKlines('BTC_USDT', interval, true)
    return <p data-testid="o">{`${latest.v.status}|${latest.v.exhausted}|${latest.v.candles.length}`}</p>
  }
  const mountP = () => {
    const r = render(<StreamsProvider token={null} onAuthLost={() => undefined}><P /></StreamsProvider>)
    prime()
    return r
  }
  const e9001 = (ms: string) => json({ ...envelope(9001), retry: 'RETRY_BACKOFF', retry_after_ms: ms }, 503)
  const hist = [wire(6000n, '1.00000', '1.00000', '1.00000', '1.00000')]
  const olderCalls = () => calls.filter((u) => u.includes('end_time'))

  it('the first load gets 9001: it backs off and retries by itself instead of stopping on an error', async () => {
    let n = 0
    routes = () => { n++; return n <= 2 ? e9001('200') : json(hist) }
    mountP()
    expect(out()).toMatch(/^loading/)
    await waitFor(() => expect(out()).toBe('ok|false|1'), { timeout: 3000 })
    expect(n).toBe(3)
  })

  it('a 9001 that never goes away ends as an error after the retries, not an endless loop', async () => {
    routes = () => e9001('0')
    vi.useFakeTimers({ shouldAdvanceTime: true })
    mountP()
    for (let i = 0; i < 30; i++) await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(out()).toMatch(/^error/)
    expect(calls.length).toBe(6) // 首次 + 5 次重试
    vi.useRealTimers()
  })

  it('scrolling back: 422/1001 on end_time means this environment has no time ranges — exhausted, never asked again (even on other intervals)', async () => {
    routes = (u) => (u.includes('end_time') ? json(envelope(1001), 422) : json(hist))
    mountP()
    await waitFor(() => expect(out()).toBe('ok|false|1'))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(out()).toBe('ok|true|1'))
    act(() => latest.v.loadOlder()); act(() => latest.v.loadOlder())
    expect(olderCalls()).toHaveLength(1)
  })

  it('scrolling back: 9001 backs off by retry_after_ms; repeated drags at the left edge do not resend meanwhile', async () => {
    routes = (u) => (u.includes('end_time') ? e9001('1000') : json(hist))
    mountP()
    await waitFor(() => expect(out()).toBe('ok|false|1'))
    act(() => latest.v.loadOlder())
    await waitFor(() => expect(olderCalls()).toHaveLength(1))
    await waitFor(() => expect(latest.v.loadingOlder).toBe(false))
    for (let i = 0; i < 5; i++) act(() => latest.v.loadOlder())
    expect(olderCalls()).toHaveLength(1)
    expect(out()).toBe('ok|false|1') // 没判到头
  })
})

describe('kline chain: prev_kline_* / last_kline_* (websocket-public.md, kline client rule 1)', () => {
  const cw = (t: bigint, c: string, v = '1.00000000') => wire(t, '100.00000', c, '100.00000', c, v)
  const klineOps = () => ws().sent.filter((m) => m.channels?.includes('kline.BTC_USDT.1m')).map((m) => m.op)
  const openAndMount = async () => {
    routes = () => json([cw(60n, '100.00000')])
    const r = render(<StreamsProvider token={null} onAuthLost={() => undefined}><Probe interval="1m" /></StreamsProvider>)
    await act(async () => ws().onopen?.({})) // 连上（onOpen 重置接链状态），然后才是订阅后的第一帧快照
    prime()
    await waitFor(() => expect(out()).toContain('ok|false|60:'))
    return r
  }
  const lastOf = (data: Record<string, unknown>, over: Record<string, unknown>) => ({ channel: 'kline.BTC_USDT.1m', type: 'kline', data: { symbol: 'BTC_USDT', closed: false, snapshot: false, ...data, ...over } })

  it('an update and the closing frame of the same candle (same kline_seq) both apply, in order', async () => {
    await openAndMount()
    await act(async () => ws().push(frame(cw(120n, '101.00000', '1.00000000'))))
    expect(out()).toContain('120:10000000-10100000-10000000-10100000:100000000')
    await act(async () => ws().push(frame(cw(120n, '103.00000', '2.00000000'), { closed: true, sameSeq: true })))
    expect(out()).toContain('120:10000000-10300000-10000000-10300000:200000000')
    expect(klineOps()).toEqual(['subscribe']) // 没有重订阅
    expect(out()).toContain('ok|false|') // 不陈旧
  })

  it('the chain continues from the snapshot\'s last key, not from the sequence of the snapshot frame (a late subscriber)', async () => {
    await openAndMount()
    // 晚订阅者：快照帧自己的序号（100）大于最后发布帧的序号（90）
    const late = { channel: 'kline.BTC_USDT.1m', type: 'kline', data: { symbol: 'BTC_USDT', candle: null, closed: false, snapshot: true, kline_seq: '100', last_kline_seq: '90', last_kline_open_time_ns: String(120n * NS), last_kline_closed: false } }
    await act(async () => ws().push(late))
    await act(async () => ws().push(lastOf({ kline_seq: '91', candle: cw(120n, '104.00000'), prev_kline_seq: '90', prev_kline_open_time_ns: String(120n * NS), prev_kline_closed: false }, {})))
    expect(out()).toContain('120:10000000-10400000-10000000-10400000')
    expect(klineOps()).toEqual(['subscribe'])
    // 以快照水位 100 当前驱的帧接不上
    await act(async () => ws().push(lastOf({ kline_seq: '101', candle: cw(120n, '105.00000'), prev_kline_seq: '100', prev_kline_open_time_ns: String(120n * NS), prev_kline_closed: false }, {})))
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe'])
  })

  it('a lost frame: the state is discarded and the channel is re-subscribed; the stale mark shows until the new snapshot, which also re-fetches the history', async () => {
    await openAndMount()
    await act(async () => ws().push(frame(cw(120n, '101.00000'))))
    frame(cw(120n, '102.00000')) // 这一帧「丢了」：生成但不送
    await act(async () => ws().push(frame(cw(120n, '103.00000'))))
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe'])
    expect(out()).toContain('ok|true|') // 陈旧：不把旧蜡烛当当前
    expect(out()).toContain('10100000') // 漏帧之后的那一帧没有被用上
    await waitFor(() => expect(klineOps()).toEqual(['subscribe', 'unsubscribe', 'subscribe']))
    const before = calls.length
    await act(async () => ws().push(snap())) // 新订阅的快照
    await waitFor(() => expect(calls.length).toBe(before + 1)) // 补查已收盘蜡烛
    await act(async () => ws().push(frame(cw(180n, '110.00000'))))
    expect(out()).toContain('180:')
    expect(out()).toContain('ok|false|')
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe', 'subscribe']) // 接上了，没有再重订阅
  })

  it.each([
    ['no prev_kline_seq', { prev_kline_seq: undefined }],
    ['null prev_kline_open_time_ns', { prev_kline_open_time_ns: null }],
    ['no prev_kline_closed', { prev_kline_closed: undefined }],
    ['prev_kline_closed not a boolean', { prev_kline_closed: 'false' }],
  ])('an update with %s is malformed: dropped, state discarded, re-subscribed (never applied)', async (_name, over) => {
    await openAndMount()
    const good = frame(cw(120n, '101.00000'))
    await act(async () => ws().push(lastOf(good.data as Record<string, unknown>, over)))
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe'])
    expect(out()).not.toContain('120:')
  })

  it('an update without its own kline_seq, or without a candle, is malformed too', async () => {
    await openAndMount()
    await act(async () => ws().push(lastOf(frame(cw(120n, '101.00000')).data as Record<string, unknown>, { kline_seq: undefined })))
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe'])
    expect(out()).not.toContain('120:')
  })

  it('frames still in flight from the old subscription are ignored until the new snapshot arrives', async () => {
    await openAndMount()
    frame(cw(120n, '101.00000')) // 丢了
    await act(async () => ws().push(frame(cw(120n, '102.00000')))) // 接不上 → 重订阅
    await act(async () => ws().push(frame(cw(180n, '103.00000')))) // 旧订阅里还在路上的帧
    expect(out()).not.toContain('180:')
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe']) // 不会为它们再来一次重订阅
  })

  it('duplicate or out-of-date frames are dropped quietly', async () => {
    await openAndMount()
    const f = frame(cw(120n, '101.00000'))
    await act(async () => ws().push(f))
    await act(async () => ws().push(f))
    expect(klineOps()).toEqual(['subscribe'])
    expect(out()).toContain('120:10000000-10100000')
  })

  it('a stale mark clears the chain: updates before the next snapshot are not trusted', async () => {
    await openAndMount()
    await act(async () => ws().push({ channel: 'kline.BTC_USDT.1m', type: 'stale' }))
    await act(async () => ws().push(frame(cw(120n, '101.00000'))))
    expect(out()).not.toContain('120:')
    await act(async () => ws().push(snap()))
    await act(async () => ws().push(frame(cw(180n, '102.00000'))))
    expect(out()).toContain('180:')
  })

  it('it gives up re-subscribing after three tries in a row that never chain (an old instance without prev keys) and keeps the stale mark', async () => {
    await openAndMount()
    for (let i = 0; i < 5; i++) {
      await act(async () => ws().push(lastOf({ kline_seq: String(100 + i), candle: cw(120n, '101.00000') }, {}))) // 没有前驱键
      await act(async () => { await new Promise((r) => setTimeout(r, 90)) })
      if (i < 4) await act(async () => ws().push(snap()))
    }
    expect(klineOps().filter((o) => o === 'unsubscribe')).toHaveLength(3)
    expect(out()).toContain('ok|true|')
  })
})

describe('switching interval or contract while the kline subscription is live', () => {
  const cw = (t: bigint, c: string) => wire(t, '100.00000', c, '100.00000', c)
  const klineOps = (ch = 'kline.BTC_USDT.1m') => ws().sent.filter((m) => m.channels?.includes(ch)).map((m) => m.op)
  function Sw({ symbol, interval }: { symbol: string; interval: KlineInterval }) {
    const v = useRealKlines(symbol, interval, true)
    return <p data-testid="o">{`${v.status}|${v.stale}|${v.candles.map((c) => c.time).join(',')}`}</p>
  }
  const tree = (symbol: string, interval: KlineInterval) => <StreamsProvider token={null} onAuthLost={() => undefined}><Sw symbol={symbol} interval={interval} /></StreamsProvider>
  const asEth = <T extends { channel: string }>(f: T): T => ({ ...f, channel: f.channel.replace('BTC_USDT', 'ETH_USDT') })

  it('same contract, other interval: the subscription (and its chain) is unchanged, so later pushes still apply — no re-subscribe, no stale', async () => {
    routes = () => json([cw(60n, '100.00000')])
    const { rerender } = render(tree('BTC_USDT', '1m'))
    await act(async () => ws().onopen?.({}))
    act(() => ws().push(snap()))
    await waitFor(() => expect(out()).toContain('ok|false|60'))
    await act(async () => ws().push(frame(cw(120n, '101.00000'))))
    rerender(tree('BTC_USDT', '5m'))
    await waitFor(() => expect(out()).toMatch(/^ok\|false\|/))
    // 网关不会因为换周期再发快照；链接着上一帧继续
    await act(async () => ws().push(frame(cw(300n, '102.00000'))))
    expect(out()).toContain('300')
    expect(out()).toMatch(/^ok\|false\|/)
    expect(klineOps()).toEqual(['subscribe'])
  })

  it('and back again to a third interval: still applied', async () => {
    routes = () => json([cw(60n, '100.00000')])
    const { rerender } = render(tree('BTC_USDT', '1m'))
    await act(async () => ws().onopen?.({}))
    act(() => ws().push(snap()))
    await waitFor(() => expect(out()).toContain('ok|false|60'))
    rerender(tree('BTC_USDT', '15m'))
    await waitFor(() => expect(out()).toMatch(/^ok\|false\|/))
    rerender(tree('BTC_USDT', '1m'))
    await waitFor(() => expect(out()).toMatch(/^ok\|false\|60/))
    await act(async () => ws().push(frame(cw(120n, '103.00000'))))
    expect(out()).toContain('120')
    expect(klineOps()).toEqual(['subscribe'])
  })

  it('another contract starts a fresh chain: the new channel\'s snapshot is the base', async () => {
    routes = () => json([cw(60n, '100.00000')])
    const { rerender } = render(tree('BTC_USDT', '1m'))
    await act(async () => ws().onopen?.({}))
    act(() => ws().push(snap()))
    await waitFor(() => expect(out()).toContain('ok|false|60'))
    await act(async () => ws().push(frame(cw(120n, '101.00000'))))
    rerender(tree('ETH_USDT', '1m'))
    await waitFor(() => expect(klineOps('kline.ETH_USDT.1m')).toEqual(['subscribe']))
    // 新合约的快照 + 接着的更新帧；旧合约的帧不理
    lastKey = { seq: '0', t: '0', closed: false }
    seqNo = 0
    await act(async () => ws().push(asEth(snap())))
    await act(async () => ws().push(asEth(frame(cw(180n, '104.00000')))))
    await waitFor(() => expect(out()).toContain('180'))
  })

  it('a contract change inside the 60 ms re-subscribe window does not leave the channel unsubscribed for good', async () => {
    routes = () => json([cw(60n, '100.00000')])
    const { rerender } = render(tree('BTC_USDT', '1m'))
    await act(async () => ws().onopen?.({}))
    act(() => ws().push(snap()))
    await waitFor(() => expect(out()).toContain('ok|false|60'))
    frame(cw(120n, '101.00000')) // 丢了
    await act(async () => ws().push(frame(cw(120n, '102.00000')))) // 接不上 → 重订阅（kline 频道退订，60 毫秒后再订）
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe'])
    rerender(tree('ETH_USDT', '1m')) // 窗口里换合约
    await waitFor(() => expect(klineOps('kline.ETH_USDT.1m')).toEqual(['subscribe']))
    // 之后新合约上的漏帧照样能触发重订阅（定时器没有卡住）
    lastKey = { seq: '0', t: '0', closed: false }
    seqNo = 0
    await act(async () => ws().push(asEth(snap())))
    frame(cw(60n, '100.00000'))
    await act(async () => ws().push(asEth(frame(cw(120n, '101.00000')))))
    await waitFor(() => expect(klineOps('kline.ETH_USDT.1m')).toEqual(['subscribe', 'unsubscribe']))
    await waitFor(() => expect(klineOps('kline.ETH_USDT.1m')).toEqual(['subscribe', 'unsubscribe', 'subscribe']))
  })

  it('an interval change inside the re-subscribe window re-subscribes at once instead of waiting', async () => {
    routes = () => json([cw(60n, '100.00000')])
    const { rerender } = render(tree('BTC_USDT', '1m'))
    await act(async () => ws().onopen?.({}))
    act(() => ws().push(snap()))
    await waitFor(() => expect(out()).toContain('ok|false|60'))
    frame(cw(120n, '101.00000'))
    await act(async () => ws().push(frame(cw(120n, '102.00000'))))
    // 立刻：act 只冲刷已排队的渲染与副作用，不会等 60 ms 的定时器；所以这里不用 waitFor，定时器走完才订上的实现会在这一行红
    await act(async () => { rerender(tree('BTC_USDT', '5m')) })
    expect(klineOps()).toEqual(['subscribe', 'unsubscribe', 'subscribe'])
  })
})
