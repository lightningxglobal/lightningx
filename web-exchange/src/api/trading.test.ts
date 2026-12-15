import { afterEach, describe, expect, it, vi } from 'vitest'
import { cancelAllOrders, placeOrder, setLeverage, setMarginMode } from './trading'
import { queryFills, queryOrders } from './orders'

interface Sent { method: string; url: string; headers: Record<string, string>; body: unknown }
function stubFetch(body: unknown, status = 200) {
  const sent: Sent[] = []
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    sent.push({ method: init?.method ?? 'GET', url, headers: (init?.headers ?? {}) as Record<string, string>, body: typeof init?.body === 'string' ? (JSON.parse(init.body) as unknown) : undefined })
    return new Response(JSON.stringify(body), { status })
  }))
  return sent
}
afterEach(() => vi.unstubAllGlobals())

const order = { clientOrderId: 'web-1', symbol: 'BTC_USDT', side: 'SIDE_BUY' as const, type: 'ORDER_TYPE_LIMIT' as const, tif: 'TIME_IN_FORCE_GTC' as const, price: 6512550000n, qty: 120000000n, priceScale: 5, qtyScale: 8 }

describe('placeOrder', () => {
  it('sends decimal strings at the contract precision, and no reduce_only unless asked', async () => {
    const sent = stubFetch({ exch_order_id: '7', client_order_id: 'web-1' }, 202)
    const r = await placeOrder('tok', order)
    expect(r).toEqual({ exchOrderId: 7n, clientOrderId: 'web-1' })
    expect(sent[0]?.body).toEqual({ client_order_id: 'web-1', symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', qty: '1.20000000', price: '65125.50000' })
    await placeOrder('tok', { ...order, reduceOnly: false })
    expect(sent[1]?.body).not.toHaveProperty('reduce_only')
  })

  it('reduce-only is sent as a JSON boolean', async () => {
    const sent = stubFetch({ exch_order_id: '8', client_order_id: 'web-1' }, 202)
    await placeOrder('tok', { ...order, reduceOnly: true })
    expect(sent[0]?.body).toMatchObject({ reduce_only: true })
  })

  it('omits price for a protected market IOC and sends the reduce-only flag unchanged', async () => {
    const sent = stubFetch({ exch_order_id: '9', client_order_id: 'web-1' }, 202)
    await placeOrder('tok', { ...order, side: 'SIDE_SELL', type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: null, qty: 500000n, reduceOnly: true })
    expect(sent[0]?.body).toEqual({
      client_order_id: 'web-1', symbol: 'BTC_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_MARKET',
      tif: 'TIME_IN_FORCE_IOC', qty: '0.00500000', reduce_only: true,
    })
  })

  it('a price above 2^53 stays exact on the wire', async () => {
    const sent = stubFetch({ exch_order_id: '9007199254740993', client_order_id: 'web-1' }, 202)
    const r = await placeOrder('tok', { ...order, price: 9007199254740993n, priceScale: 0 })
    expect((sent[0]?.body as { price: string }).price).toBe('9007199254740993')
    expect(r.exchOrderId).toBe(9007199254740993n)
  })
})

describe('cancelAllOrders', () => {
  it('cancels one contract only (symbol, never all=true) and decodes the counts', async () => {
    const sent = stubFetch({ accepted: '3', skipped: '1', failed: '0', more: true })
    const r = await cancelAllOrders('tok', 'BTC_USDT')
    expect(sent[0]).toMatchObject({ method: 'DELETE', url: '/api/v1/orders?symbol=BTC_USDT' })
    expect(r).toEqual({ accepted: 3n, skipped: 1n, failed: 0n, more: true, firstErrorCode: null, unconfirmed: [] })
  })
  it('decodes the first failure reason when some cancels failed', async () => {
    stubFetch({ accepted: '7', skipped: '1', failed: '1', more: true, first_error: { err_code: 9003, err_msg: '稍后重试' } })
    expect((await cancelAllOrders('tok', 'BTC_USDT')).firstErrorCode).toBe(9003)
  })
  it('keeps unconfirmed exchange order IDs without rounding', async () => {
    stubFetch({ accepted: '1', skipped: '0', failed: '2', more: true, unconfirmed: ['9007199254740993'] })
    expect((await cancelAllOrders('tok', 'BTC_USDT')).unconfirmed).toEqual([9007199254740993n])
  })
  it('refuses a response without a boolean "more": it decides whether to run again', async () => {
    stubFetch({ accepted: '3', skipped: '1', failed: '0' })
    await expect(cancelAllOrders('tok', 'BTC_USDT')).rejects.toThrow(/more/)
  })
})

describe('leverage and margin mode', () => {
  it('leverage goes out as a JSON integer with the idempotency key; bad input never leaves the page', async () => {
    const sent = stubFetch({ sequence: '1', duplicate: false, acct_seq: '2' })
    await setLeverage('tok', 'BTC_USDT', '20', 'key-1')
    expect(sent[0]?.body).toEqual({ symbol: 'BTC_USDT', leverage: 20 })
    expect(sent[0]?.headers).toHaveProperty('Idempotency-Key', 'key-1')
    for (const bad of ['0', '-1', '1.5', '', '100000', '1e3', ' 5']) await expect(setLeverage('tok', 'BTC_USDT', bad, 'k')).rejects.toThrow(/leverage/)
    expect(sent).toHaveLength(1)
  })
  it('margin mode is cross or isolated, with the idempotency key', async () => {
    const sent = stubFetch({ sequence: '1', duplicate: false, acct_seq: '2' })
    await setMarginMode('tok', 'BTC_USDT', 'isolated', 'key-2')
    expect(sent[0]).toMatchObject({ method: 'POST', url: '/api/v1/margin-mode', body: { symbol: 'BTC_USDT', mode: 'isolated' } })
    expect(sent[0]?.headers).toHaveProperty('Idempotency-Key', 'key-2')
  })
})

describe('order and fill queries', () => {
  it('always carry an explicit page size, plus the filters and cursor asked for', async () => {
    const sent = stubFetch([])
    await queryOrders('tok', { status: 'closed', symbol: 'BTC_USDT', beforeId: 51n, limit: 50 })
    await queryOrders('tok')
    await queryFills('tok', { symbol: 'BTC_USDT', limit: 100 })
    await queryFills('tok')
    expect(sent.map((s) => s.url)).toEqual([
      '/api/v1/orders?status=closed&symbol=BTC_USDT&before_id=51&limit=50',
      '/api/v1/orders?limit=500',
      '/api/v1/fills?symbol=BTC_USDT&limit=100',
      '/api/v1/fills?limit=500',
    ])
  })
})
