import { it, expect } from 'vitest'
import { LiveOrders } from './live'
it('keeps local orders during projection lag and suppresses stale open rows after a terminal event', () => {
  const live = new LiveOrders()
  live.draft({
    clientOrderId: 'x',
    symbol: 'BTC_USDT',
    price: 10000n,
    qty: 1000000n,
    side: 'SIDE_SELL',
    type: 'ORDER_TYPE_LIMIT',
    tif: 'TIME_IN_FORCE_GTC',
    priceScale: 2,
    qtyScale: 6,
  })
  const event = { id: '7', client: 'x', filled: 0.4, status: 'partially_filled', reason: 0 }
  live.apply(event)
  const lag = live.merge([], 'BTC_USDT')
  expect(lag[0]?.remainingQty).toBe(600000n)
  expect(live.merge([], 'ETH_USDT')).toEqual([])
  live.apply({ ...event, status: 'canceled' })
  live.apply(event)
  expect(live.merge(lag)).toEqual([])
})
