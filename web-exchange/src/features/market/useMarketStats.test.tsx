// @vitest-environment jsdom
// 行情条的数据：首屏取一次快照、之后只听推送、没开的环境不报错、陈旧帧显示「—」。
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { StreamsProvider } from '../../app/streams/Streams'
import { useRealMarketStats } from './useMarketStats'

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

const envelope = (code: number) => ({ err_code: code, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })
const tickerData = { symbol: 'BTC_USDT', available: true, open: '100.00000', high: '105.00000', low: '90.00000', last: '98.75000', change: '-1.25000', change_pct: '-1.250000', volume: '1.50000000', quote_volume: '123.456789' }
const fundingData = { symbol: 'BTC_USDT', round_id: '7', settled_rate: '0.00010000', settled_at_ns: '1', coverage: '1000', available: true, predicted_round_id: '8', predicted_rate: '0.00012000', next_settlement_ns: '5000000000', predicted_as_of_ns: '1', predicted_coverage: '1000', predicted_available: true, projection_seq: '1' }

let routes: Record<string, () => Response>
let calls: string[]

beforeEach(() => {
  Socket.all = []
  calls = []
  resetCapabilitiesForTest()
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    calls.push(url)
    const key = Object.keys(routes).find((k) => url.includes(k))
    return key === undefined ? new Response(JSON.stringify(envelope(1017)), { status: 404 }) : (routes[key] as () => Response)()
  }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.useRealTimers() })

const json = (body: unknown, status = 200) => () => new Response(JSON.stringify(body), { status })

function Probe({ symbol = 'BTC_USDT' }: { symbol?: string }) {
  const s = useRealMarketStats(symbol, true)
  const show = (p: { status: string; value?: unknown }) => (p.status === 'ok' ? 'ok' : p.status)
  return <><output data-testid="previous-close">{s.previousClose?.toString() ?? '—'}</output><p data-testid="out">{`ticker=${show(s.ticker)} index=${show(s.index)} funding=${show(s.funding)} mark=${show(s.mark)} last=${s.ticker.status === 'ok' ? s.ticker.value.last.value.toString() : '-'}`}</p></>
}
const out = () => screen.getByTestId('out').textContent
const wsOf = () => Socket.all[0] as Socket
const tree = (symbol?: string) => <StreamsProvider token={null} onAuthLost={() => undefined}><Probe symbol={symbol} /></StreamsProvider>
const mount = () => render(tree())

describe('useRealMarketStats', () => {
  it('takes one HTTP snapshot per kind, then follows pushes; it never polls', async () => {
    routes = { 'market/ticker': json(tickerData), 'market/index': json({ available: true, index_price: '65000.00000' }), 'market/funding': json(fundingData) }
    mount()
    await waitFor(() => expect(out()).toBe('ticker=ok index=ok funding=ok mark=loading last=9875000'))
    expect(calls).toHaveLength(4)
    await act(async () => wsOf().push({ channel: 'ticker.BTC_USDT', type: 'ticker', data: { ...tickerData, last: '99.00000' } }))
    expect(out()).toContain('last=9900000')
    await act(async () => wsOf().push({ channel: 'mark.BTC_USDT', type: 'mark', data: { symbol: 'BTC_USDT', mark_price: '1.00000', index_price: '1.00000', available: true } }))
    expect(out()).toContain('mark=ok')
    expect(calls).toHaveLength(4)
  })

  it('invalidates yesterday’s reference at UTC midnight and retries a delayed daily close once', async () => {
    vi.useFakeTimers()
    const midnight = Date.UTC(2026, 11, 10)
    const dayMs = 86_400_000
    vi.setSystemTime(midnight - 10)
    const candle = (openMs: number, close: string) => ({
      open_time_ns: (BigInt(openMs) * 1_000_000n).toString(), open: close, high: close, low: close, close,
      volume: '1.00000000', quote_volume: '1.000000', trade_count: '1',
    })
    let published = false
    routes = {
      [`end_time=${midnight - dayMs}&limit=1`]: json([candle(midnight - 2 * dayMs, '49000.00000')]),
      [`end_time=${midnight}&limit=1`]: () => (published ? json([candle(midnight - dayMs, '50427.21000')])() : json([])()),
      'market/ticker': json(tickerData),
    }
    await act(async () => { mount() })
    expect(screen.getByTestId('previous-close').textContent).toBe('4900000000')

    await act(async () => { await vi.advanceTimersByTimeAsync(10) })
    expect(screen.getByTestId('previous-close').textContent).toBe('—')
    published = true
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000) })
    expect(screen.getByTestId('previous-close').textContent).toBe('5042721000')
    expect(calls.filter((url) => url.includes(`end_time=${midnight}&limit=1`))).toHaveLength(2)
  })

  it('subscribes to the four channels of the current symbol', async () => {
    routes = { 'market/ticker': json(tickerData) }
    mount()
    await waitFor(() => expect(wsOf()).toBeDefined())
    await act(async () => wsOf().onopen?.({}))
    expect(wsOf().sent[0]?.channels).toEqual(['ticker.BTC_USDT', 'mark.BTC_USDT', 'index.BTC_USDT', 'funding.BTC_USDT'])
  })

  it('does not subscribe to ticker once the environment is known not to have it', async () => {
    routes = {}
    mount()
    await waitFor(() => expect(out()).toContain('ticker=off'))
    await act(async () => wsOf().onopen?.({}))
    expect(wsOf().sent.flatMap((m) => m.channels ?? [])).not.toContain('ticker.BTC_USDT')
  })

  it('a deployment without the public market gateway degrades quietly: ticker is off, the rest still work, no error', async () => {
    routes = { 'market/index': json({ available: false, index_price: '0.00000' }), 'market/funding': json(fundingData) }
    mount()
    await waitFor(() => expect(out()).toBe('ticker=off index=stale funding=ok mark=loading last=-'))
  })

  it('a 1004 error frame on a channel turns that part off', async () => {
    routes = { 'market/ticker': json(tickerData), 'market/index': json({ available: true, index_price: '1.00000' }), 'market/funding': json(fundingData) }
    mount()
    await waitFor(() => expect(out()).toContain('ticker=ok'))
    await act(async () => wsOf().push({ type: 'error', channel: 'ticker.BTC_USDT', ...envelope(1004) }))
    expect(out()).toContain('ticker=off')
  })

  it('a stale frame shows no value until data comes back; an available:false snapshot never shows zeros', async () => {
    routes = { 'market/ticker': json({ symbol: 'BTC_USDT', available: false }), 'market/index': json(envelope(9001), 503), 'market/funding': json(fundingData) }
    mount()
    await waitFor(() => expect(out()).toBe('ticker=stale index=stale funding=ok mark=loading last=-'))
    await act(async () => wsOf().push({ channel: 'ticker.BTC_USDT', type: 'ticker', data: tickerData }))
    expect(out()).toContain('ticker=ok')
    await act(async () => wsOf().push({ channel: 'ticker.BTC_USDT', type: 'stale' }))
    expect(out()).toContain('ticker=stale')
  })

  it('a snapshot that arrives after a push does not overwrite it', async () => {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    routes = { 'market/index': json({ available: true, index_price: '1.00000' }), 'market/funding': json(fundingData) }
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (url.includes('market/ticker')) { await gate; return new Response(JSON.stringify({ ...tickerData, last: '1.00000' })) }
      return (Object.entries(routes).find(([k]) => url.includes(k))?.[1] as () => Response)()
    }))
    mount()
    await act(async () => wsOf().push({ channel: 'ticker.BTC_USDT', type: 'ticker', data: tickerData }))
    release()
    await new Promise((r) => setTimeout(r, 20))
    expect(out()).toContain('last=9875000')
  })

  it('switching contract shows nothing of the old one while the new snapshots are pending', async () => {
    routes = { 'market/ticker': json(tickerData), 'market/index': json({ available: true, index_price: '1.00000' }), 'market/funding': json(fundingData) }
    const { rerender } = mount()
    await waitFor(() => expect(out()).toBe('ticker=ok index=ok funding=ok mark=loading last=9875000'))
    await act(async () => wsOf().push({ channel: 'mark.BTC_USDT', type: 'mark', data: { symbol: 'BTC_USDT', mark_price: '1.00000', index_price: '1.00000', available: true } }))
    expect(out()).toContain('mark=ok')
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => undefined))) // 新合约的快照一直不回来
    rerender(tree('ETH_USDT'))
    expect(out()).toBe('ticker=loading index=loading funding=loading mark=loading last=-')
  })

  it('a 9001 on a channel makes it stale at once, then re-subscribes it once after the backoff', async () => {
    routes = { 'market/ticker': json(tickerData), 'market/index': json({ available: true, index_price: '1.00000' }), 'market/funding': json(fundingData) }
    mount()
    await waitFor(() => expect(out()).toContain('funding=ok'))
    await act(async () => wsOf().onopen?.({}))
    await act(async () => wsOf().push({ type: 'error', channel: 'funding.BTC_USDT', ...envelope(9001), retry: 'RETRY_BACKOFF', retry_after_ms: '200' }))
    expect(out()).toContain('funding=stale')
    await waitFor(() => expect(wsOf().sent.filter((m) => m.op === 'subscribe' && m.channels?.includes('funding.BTC_USDT'))).toHaveLength(2))
    expect(wsOf().sent.some((m) => m.op === 'unsubscribe' && m.channels?.includes('funding.BTC_USDT'))).toBe(true)
  })

  it('any other error on a stats channel (rate limit) also shows "—" instead of freezing on the snapshot', async () => {
    routes = { 'market/ticker': json(tickerData), 'market/index': json({ available: true, index_price: '1.00000' }), 'market/funding': json(fundingData) }
    mount()
    await waitFor(() => expect(out()).toContain('ticker=ok'))
    await act(async () => wsOf().push({ type: 'error', channel: 'ticker.BTC_USDT', ...envelope(3014) }))
    expect(out()).toContain('ticker=stale')
  })
})
