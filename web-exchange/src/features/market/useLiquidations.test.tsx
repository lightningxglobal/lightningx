// @vitest-environment jsdom
import { act, renderHook } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { StreamListener } from '../../app/streams/hub'
import { useLiquidations } from './useLiquidations'

const { stream, subscription } = vi.hoisted(() => ({
  stream: { status: 'connected', subscribe: vi.fn() },
  subscription: { channels: [] as readonly string[], listener: undefined as StreamListener | undefined },
}))
vi.mock('../../app/streams/Streams', async (load) => ({
  ...await load<typeof import('../../app/streams/Streams')>(),
  usePublicStream: () => stream,
}))
stream.subscribe.mockImplementation((channels: readonly string[], listener: StreamListener) => {
  subscription.channels = channels
  subscription.listener = listener
  return { setChannels: (next: readonly string[]) => { subscription.channels = next }, close: () => { subscription.channels = [] } }
})

const channel = 'liquidations.BTC_USDT'
const tick = (id: string, overrides = {}) => ({
  channel, type: 'liquidation',
  data: { event_id: id, symbol: 'BTC_USDT', side: 'SIDE_SELL', qty: '0.0100', price: '48500.10', ts_ns: '1796809872123456789', ...overrides },
})
const push = (frame: unknown) => act(() => subscription.listener?.onRaw?.(frame))

describe('public liquidation subscription', () => {
  it('uses its own topic, validates fields, preserves fixed-point precision and deduplicates fills', () => {
    const { result } = renderHook(() => useLiquidations('BTC_USDT'))
    expect(subscription.channels).toEqual([channel])
    push({ ...tick('outside'), channel: 'trades.BTC_USDT' })
    push(tick('bad', { account_id: '123' }))
    push(tick('wrong-symbol', { symbol: 'ETH_USDT' }))
    push(tick('wrong-side', { side: 'SIDE_UNSPECIFIED' }))
    push(tick('wrong-qty', { qty: '0' }))
    push(tick('leading-zero', { qty: '00.10' }))
    push(tick('overflow', { qty: '9223372036854775808' }))
    push(tick('first'))
    push(tick('second', { side: 'SIDE_BUY', price: '48501.20' }))
    push(tick('first'))
    expect(result.current.rows).toEqual([
      { eventId: 'second', side: 'SIDE_BUY', qty: { value: 100n, scale: 4 }, price: { value: 4850120n, scale: 2 }, tsNs: 1796809872123456789n },
      { eventId: 'first', side: 'SIDE_SELL', qty: { value: 100n, scale: 4 }, price: { value: 4850010n, scale: 2 }, tsNs: 1796809872123456789n },
    ])
  })

  it('separates source availability and a known gap, including after reconnect', () => {
    const { result } = renderHook(() => useLiquidations('BTC_USDT'))
    expect(result.current.status).toBe('loading')
    push({ channel, type: 'resumed' })
    expect(result.current.status).toBe('live')
    push({ channel, type: 'stale' })
    expect(result.current.status).toBe('stale')
    expect(result.current.gap).toBe(false)
    push({ channel, type: 'gap', data: { reason: 'coverage_lost' } })
    push({ channel, type: 'resumed' })
    expect(result.current).toMatchObject({ status: 'live', gap: true })
    act(() => subscription.listener?.onOpen?.({ reconnect: true }))
    expect(result.current).toMatchObject({ status: 'stale', gap: true })
    push(tick('after'))
    expect(result.current).toMatchObject({ status: 'live', gap: true })
  })

  it('starts anew across symbols and bounds the list to 25 rows', () => {
    const { result, rerender, unmount } = renderHook(({ symbol }) => useLiquidations(symbol), { initialProps: { symbol: 'BTC_USDT' } })
    for (let i = 0; i < 27; i++) push(tick(String(i)))
    expect(result.current.rows.map((row) => row.eventId)).toHaveLength(25)
    expect(result.current.rows[0]?.eventId).toBe('26')
    rerender({ symbol: 'ETH_USDT' })
    push(tick('late'))
    expect(subscription.channels).toEqual(['liquidations.ETH_USDT'])
    expect(result.current).toMatchObject({ rows: [], gap: false })
    unmount()
    expect(subscription.channels).toEqual([])
  })
})
