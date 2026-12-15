// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { SymbolInfo } from '../../api/types'
import { StreamsProvider } from '../../app/streams/Streams'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { channelsForTable, MAX_TABLE_CHANNELS, useRealMarketTable } from './useMarketTable'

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
const mk = (symbol: string): SymbolInfo => ({ symbol, tradingState: 'TRADING', priceScale: 5, qtyScale: 8, tickSize: 1n, stepSize: 1n, minQty: 1n })
const envelope = (code: number) => ({ err_code: code, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })
const ticker = (symbol: string, last: string) => ({ symbol, available: true, open: '100.00000', high: '105.00000', low: '90.00000', last, change: '-1.25000', change_pct: '-1.250000', volume: '1.50000000', quote_volume: '123.456789' })

let calls: string[]
let handler: () => Response
beforeEach(() => {
  Socket.all = []
  calls = []
  resetCapabilitiesForTest()
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', vi.fn(async (url: string) => { calls.push(url); return handler() }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

const symbols = [mk('BTC_USDT'), mk('ETH_USDT')]
function Probe() {
  const m = useRealMarketTable(symbols, true)
  return <p data-testid="o">{symbols.map((s) => `${s.symbol}=${m.get(s.symbol)?.ticker.status ?? '-'}:${m.get(s.symbol)?.mark.status ?? '-'}`).join(' ')}</p>
}
const mount = () => render(<StreamsProvider token={null} onAuthLost={() => undefined}><Probe /></StreamsProvider>)
const out = () => screen.getByTestId('o').textContent

describe('channelsForTable', () => {
  it('few contracts: ticker, mark and funding for each; many: only the first contracts\' tickers, never more than the cap', () => {
    expect(channelsForTable(symbols, true)).toEqual(['ticker.BTC_USDT', 'mark.BTC_USDT', 'funding.BTC_USDT', 'ticker.ETH_USDT', 'mark.ETH_USDT', 'funding.ETH_USDT'])
    const many = Array.from({ length: 100 }, (_, i) => mk(`C${i}_USDT`))
    const ch = channelsForTable(many, true)
    expect(ch).toHaveLength(MAX_TABLE_CHANNELS)
    expect(ch.every((c) => c.startsWith('ticker.'))).toBe(true)
    expect(ch.length).toBeLessThanOrEqual(64) // 每连接最多 64 个订阅
    expect(channelsForTable(symbols, false).some((c) => c.startsWith('ticker.'))).toBe(false)
  })
})

describe('useRealMarketTable', () => {
  it('takes one snapshot of every contract, then follows pushes', async () => {
    handler = () => new Response(JSON.stringify([ticker('BTC_USDT', '98.75000'), { symbol: 'ETH_USDT', available: false }]))
    mount()
    await waitFor(() => expect(out()).toBe('BTC_USDT=ok:loading ETH_USDT=stale:loading'))
    expect(calls).toHaveLength(1)
    expect(calls[0]).not.toContain('symbol=') // 不带 symbol：全部品种
    await act(async () => Socket.all[0]?.push({ channel: 'mark.BTC_USDT', type: 'mark', data: { symbol: 'BTC_USDT', mark_price: '98.76000', index_price: '98.77000', available: true } }))
    expect(out()).toBe('BTC_USDT=ok:ok ETH_USDT=stale:loading')
    await act(async () => Socket.all[0]?.push({ channel: 'ticker.ETH_USDT', type: 'ticker', data: ticker('ETH_USDT', '50.00000') }))
    expect(out()).toContain('ETH_USDT=ok')
  })

  it('without the public market gateway every contract is "off", quietly', async () => {
    handler = () => new Response(JSON.stringify(envelope(1017)), { status: 404 })
    mount()
    await waitFor(() => expect(out()).toBe('BTC_USDT=off:loading ETH_USDT=off:loading'))
  })

  it('every subscribe message carries at most 14 channels and the total stays within 64, however many contracts there are', async () => {
    handler = () => new Response(JSON.stringify([]))
    const many = Array.from({ length: 40 }, (_, i) => mk(`C${i}_USDT`))
    function Many() { useRealMarketTable(many, true); return null }
    render(<StreamsProvider token={null} onAuthLost={() => undefined}><Many /></StreamsProvider>)
    await waitFor(() => expect(Socket.all[0]).toBeDefined())
    await act(async () => Socket.all[0]?.onopen?.({}))
    const subs = Socket.all[0]!.sent.filter((m) => m.op === 'subscribe')
    expect(subs.length).toBeGreaterThan(1)
    for (const m of subs) expect(m.channels!.length).toBeLessThanOrEqual(14)
    expect(subs.flatMap((m) => m.channels!).length).toBeLessThanOrEqual(64)
  })

  it('a push for one contract does not throw away the snapshot of the others', async () => {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    vi.stubGlobal('fetch', vi.fn(async () => { await gate; return new Response(JSON.stringify([ticker('BTC_USDT', '98.75000'), ticker('ETH_USDT', '50.00000')])) }))
    mount()
    await act(async () => Socket.all[0]?.push({ channel: 'ticker.ETH_USDT', type: 'ticker', data: ticker('ETH_USDT', '51.00000') }))
    release()
    await waitFor(() => expect(out()).toContain('BTC_USDT=ok')) // BTC 的首屏快照照收
    expect(out()).toContain('ETH_USDT=ok')
  })
})

it('drops cached funding when the symbol count exceeds the subscription budget', async () => {
  handler = () => new Response(JSON.stringify([]))
  const all = Array.from({ length: 17 }, (_, i) => mk('C' + i))
  function List({ count }: { count: number }) {
    const table = useRealMarketTable(all.slice(0, count), true)
    return <p data-testid="o">{table.get('C0')?.funding.status}</p>
  }
  const show = (count: number) => <StreamsProvider token={null} onAuthLost={() => undefined}><List count={count} /></StreamsProvider>
  const { rerender } = render(show(16))
  await waitFor(() => expect(Socket.all[0]).toBeDefined())
  await act(async () => Socket.all[0]?.push({ channel: 'funding.C0', type: 'funding', data: { next_settlement_ns: '0', available: true, settled_rate: '0.01000000' } }))
  expect(out()).toBe('ok')
  rerender(show(17))
  expect(out()).not.toBe('ok')
})
