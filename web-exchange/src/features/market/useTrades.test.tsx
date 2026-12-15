// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { PublicTrade } from '../../api/market'
import { StreamsProvider } from '../../app/streams/Streams'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { mergeTrades, TRADES_SHOWN, useRealTrades } from './useTrades'

class Socket {
  static all: Socket[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  constructor(readonly url: string) { Socket.all.push(this) }
  send() {}
  close() {}
  push(data: unknown) { this.onmessage?.({ data: JSON.stringify(data) }) }
}
const envelope = (code: number) => ({ err_code: code, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })
const restRow = (id: string, price: string, side = 'SIDE_BUY') => ({ trade_id: id, price, qty: '0.50000000', taker_side: side, ts_ns: '1793500000000000000' })
const wsTrade = (id: string, price: string, side = 'SIDE_SELL') => ({ channel: 'trades.BTC_USDT', type: 'trade', data: { seq_no: '9', ts_ns: '1793500001000000000', symbol: 'BTC_USDT', trade: { trade_id: id, price, qty: '0.25000000', taker_side: side } } })

let calls: string[]
let handler: (url: string) => Response
beforeEach(() => {
  Socket.all = []
  calls = []
  resetCapabilitiesForTest()
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', vi.fn(async (url: string) => { calls.push(url); return handler(url) }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

function Probe() {
  const v = useRealTrades('BTC_USDT', true)
  return <p data-testid="o">{`${v.history}|${v.stale}|${v.trades.map((t) => `${t.tradeId}@${t.price}`).join(',')}`}</p>
}
const mount = () => render(<StreamsProvider token={null} onAuthLost={() => undefined}><Probe /></StreamsProvider>)
const out = () => screen.getByTestId('o').textContent
const ws = () => Socket.all[0] as Socket

describe('mergeTrades', () => {
  const t = (id: bigint): PublicTrade => ({ tradeId: id, price: id, qty: 1n, takerSide: 'SIDE_BUY', tsNs: 0n })
  it('de-duplicates by trade id, orders newest first, and caps the count', () => {
    expect(mergeTrades([t(3n), t(1n)], [t(2n), t(3n)]).map((x) => x.tradeId)).toEqual([3n, 2n, 1n])
    const many = Array.from({ length: TRADES_SHOWN + 10 }, (_, i) => t(BigInt(i)))
    expect(mergeTrades(many, [])).toHaveLength(TRADES_SHOWN)
    expect(mergeTrades(many, [])[0]?.tradeId).toBe(BigInt(TRADES_SHOWN + 9))
  })
})

describe('useRealTrades', () => {
  it('takes one history snapshot, then adds pushes without polling; a trade in both is shown once', async () => {
    handler = () => new Response(JSON.stringify([restRow('11', '100.00000'), restRow('10', '99.00000')]))
    mount()
    await waitFor(() => expect(out()).toBe('ok|false|11@10000000,10@9900000'))
    await act(async () => ws().push(wsTrade('12', '101.00000')))
    await act(async () => ws().push(wsTrade('11', '100.00000')))
    expect(out()).toBe('ok|false|12@10100000,11@10000000,10@9900000')
    expect(calls).toHaveLength(1)
  })

  it('without a history endpoint (404/1017) it says so and still shows pushed trades', async () => {
    handler = () => new Response(JSON.stringify(envelope(1017)), { status: 404 })
    mount()
    await waitFor(() => expect(out()).toMatch(/^off\|/))
    await act(async () => ws().push(wsTrade('5', '100.00000')))
    expect(out()).toBe('off|false|5@10000000')
  })

  it('stale marks the list; resumed clears it and re-fetches the history to fill any gap', async () => {
    handler = () => new Response(JSON.stringify([restRow('1', '100.00000')]))
    mount()
    await waitFor(() => expect(out()).toContain('ok|false'))
    await act(async () => ws().push({ channel: 'trades.BTC_USDT', type: 'stale' }))
    expect(out()).toContain('ok|true')
    handler = () => new Response(JSON.stringify([restRow('3', '102.00000'), restRow('2', '101.00000'), restRow('1', '100.00000')]))
    await act(async () => ws().push({ channel: 'trades.BTC_USDT', type: 'resumed' }))
    await waitFor(() => expect(out()).toBe('ok|false|3@10200000,2@10100000,1@10000000'))
    expect(calls).toHaveLength(2)
  })

  it('a failed history request is an error status, not an alert', async () => {
    handler = () => new Response(JSON.stringify(envelope(9001)), { status: 503 })
    mount()
    await waitFor(() => expect(out()).toMatch(/^error\|/))
  })

  it('a 9001 on the history backs off and retries by itself: the error state shows meanwhile, then the trades appear', async () => {
    let n = 0
    handler = () => { n++; return n === 1 ? new Response(JSON.stringify({ ...envelope(9001), retry: 'RETRY_BACKOFF', retry_after_ms: '200' }), { status: 503 }) : new Response(JSON.stringify([restRow('11', '100.00000')])) }
    mount()
    await waitFor(() => expect(out()).toMatch(/^error\|/))
    await waitFor(() => expect(out()).toBe('ok|false|11@10000000'), { timeout: 3000 })
    expect(n).toBe(2)
  })
})
