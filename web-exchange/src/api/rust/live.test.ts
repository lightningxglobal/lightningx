import { it, expect } from 'vitest'
import { LiveOrders } from './live'
it('keeps local orders during projection lag and suppresses stale open rows after a terminal event', () => {
  const live = new LiveOrders()
  const input = {
    clientOrderId: 'x',
    symbol: 'BTC_USDT',
    price: 10000n,
    qty: 1000000n,
    side: 'SIDE_SELL',
    type: 'ORDER_TYPE_LIMIT',
    tif: 'TIME_IN_FORCE_GTC',
    priceScale: 2,
    qtyScale: 6,
  } as const
  live.begin()
  live.finish({ ...input, marginMode: 'isolated' }, 7n)
  const event = { marginMode: 'isolated' as const, id: '7', client: 'x', filled: 0.4, status: 'partially_filled', reason: 0 }
  live.apply({ ...event, marginMode: undefined })
  expect(live.merge([])[0]?.marginMode).toBeUndefined()
  live.apply(event)
  const lag = live.merge([], 'BTC_USDT')
  expect(lag[0]?.marginMode).toBe('isolated')
  expect(lag[0]?.remainingQty).toBe(600000n)
  expect(live.merge([], 'ETH_USDT')).toEqual([])
  live.begin()
  live.apply({ ...event, id: '8' })
  live.finish({ ...input, qty: 2000000n }, 8n)
  expect(live.merge([])[1]?.marginMode).toBe('isolated')
  expect(live.merge([]).map(o => o.remainingQty)).toEqual([600000n, 1600000n])
  live.apply({ ...event, status: 'canceled' })
  live.apply(event)
  live.apply({ ...event, id: '8', filled: 0.5 })
  expect(live.merge(lag).map(o => [o.exchOrderId, o.remainingQty])).toEqual([[8n, 1500000n]])
})
