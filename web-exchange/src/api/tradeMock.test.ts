// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { balanceFromWire, positionsFromWire } from './accountRead'
import { ordersFromWire, fillsFromWire } from './fromWire'
import { riskParamsFromWire } from './riskParams'
import { installTradeMock, resetTradeMock } from './tradeMock'

let off: () => void
beforeEach(() => {
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 599 })))
  resetTradeMock()
  off = installTradeMock({ delayMs: 0 })
})
afterEach(() => { off(); vi.unstubAllGlobals() })

const call = async (method: string, path: string, body?: unknown, headers: Record<string, string> = {}) => {
  const init: RequestInit = { method, headers: { ...headers } }
  if (body !== undefined) init.body = JSON.stringify(body)
  const r = await fetch(path, init)
  return { status: r.status, body: (await r.json()) as Record<string, unknown> }
}
const balance = async () => balanceFromWire((await call('GET', '/api/v1/balance')).body)
const position = async (symbol: string) => positionsFromWire((await call('GET', '/api/v1/positions')).body).positions.find((p) => p.symbol === symbol)
const buy = (price: string, qty: string, extra: Record<string, unknown> = {}) =>
  call('POST', '/api/v1/orders', { client_order_id: `c-${price}-${qty}-${Object.keys(extra).join('')}`, symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price, qty, ...extra })

describe('trade mock: the read endpoints decode with the real decoders', () => {
  it('balance, positions and risk parameters are consistent with each other', async () => {
    const b = await balance()
    const r = b.risk[0]
    const p = await position('BTC_USDT')
    expect(p?.leverage).toBe(10)
    // 0.5 BTC @ 65100 mark = 32,550 名义额；10 倍 → 3,255 占用；10000 钱包 + 浮盈 0.5×(65100−65000)=50
    expect(r?.crossInitial.value).toBe(3255000000n)
    expect(r?.crossUpl.value).toBe(50000000n)
    expect(r?.crossEquity.value).toBe(10050000000n)
    expect(r?.free.value).toBe(10050000000n - 3255000000n)
    expect(r?.marginRatio?.value).toBeGreaterThan(0n)
    const rp = riskParamsFromWire((await call('GET', '/api/v1/risk-params?symbol=ETH_USDT')).body)
    expect(rp.items.map((i) => i.symbol)).toEqual(['ETH_USDT'])
    expect(rp.items[0]?.maxLeverage).toBe(100)
    expect((await call('GET', '/api/v1/risk-params?symbol=NOPE')).status).toBe(422)
    expect((await call('GET', '/api/v1/platform-status')).body).toEqual({ state: 'RUNNING' })
  })
  it('anything it does not know falls through to the real fetch', async () => {
    expect((await call('GET', '/api/v1/market/depth')).status).toBe(599)
  })
  it('returns a cursor for an exactly full page and reports invalid cursors', async () => {
    expect((await buy('65200.00', '0.1')).status).toBe(202)
    const path = '/api/v1/orders?status=closed&symbol=BTC_USDT&limit=1'
    const first = await fetch(path)
    const rows = ordersFromWire(await first.json())
    const cursor = first.headers.get('X-Next-Cursor')
    expect(rows).toHaveLength(1)
    expect(cursor).toBeTruthy()
    const older = await fetch(`${path}&cursor=${encodeURIComponent(cursor!)}`)
    expect(ordersFromWire(await older.json())).toEqual([])
    expect(older.headers.get('X-Next-Cursor')).toBeNull()
    const legacy = await call('GET', `${path}&before_id=${rows[0]!.exchOrderId}`)
    expect(ordersFromWire(legacy.body)).toEqual([])
    const invalid = await call('GET', `${path}&cursor=unknown`)
    expect(invalid).toMatchObject({ status: 409, body: { err_code: 6010, retry: 'RETRY_AFTER_OWN_ACTION' } })
  })
})

describe('trade mock: leverage really takes effect', () => {
  it('changing leverage moves initial margin, free funds, the liquidation price and the largest cap', async () => {
    const before = await balance()
    const pBefore = await position('BTC_USDT')
    expect((await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 20 })).status).toBe(200)
    const after = await balance()
    const pAfter = await position('BTC_USDT')
    expect(pAfter?.leverage).toBe(20)
    expect(before.risk[0]?.crossInitial.value).toBe(3255000000n)
    expect(after.risk[0]?.crossInitial.value).toBe(1627500000n) // 32,550 ÷ 20
    expect((after.risk[0]?.free.value ?? 0n) > (before.risk[0]?.free.value ?? 0n)).toBe(true)
    // 杠杆越高强平价越接近开倉价（多头：强平价更高）
    expect((pAfter?.liquidationPrice?.value ?? 0n) > (pBefore?.liquidationPrice?.value ?? 0n)).toBe(true)
  })
  it('an untouched contract has no position row until its leverage is set; then it has one, with no exposure', async () => {
    expect(await position('ETH_USDT')).toBeUndefined()
    expect((await call('POST', '/api/v1/leverage', { symbol: 'ETH_USDT', leverage: 5 })).status).toBe(200)
    const p = await position('ETH_USDT')
    expect(p?.leverage).toBe(5)
    expect(p?.net.value).toBe(0n)
    expect(p?.entryPrice).toBeNull()
  })
  it('refuses what the contract refuses: bad input 422, a notional above the bracket 3008, a change with open orders 6004', async () => {
    expect((await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 0 })).status).toBe(422)
    expect((await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 101 })).status).toBe(422)
    expect((await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 2.5 })).status).toBe(422)
    expect((await call('POST', '/api/v1/leverage', { symbol: 'NOPE', leverage: 5 })).body['err_code']).toBe(1004)
    // 0.5 BTC ≈ 32,550：100 倍的档位上限 50,000 放得下，再加仓到超过 50,000 后改 100 倍得 3008
    expect((await buy('65200.00', '0.5')).status).toBe(202) // 买价高于标记价：立即成交，仓位变 1 BTC ≈ 65,100
    const over = await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 100 })
    expect(over.body['err_code']).toBe(3008)
    await buy('50000.00', '0.1') // 挂单（买价低于标记价）
    const blocked = await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 5 })
    expect(blocked.status).toBe(409)
    expect(blocked.body['err_code']).toBe(6004)
  })
  it('lowering leverage needs the extra initial margin to be covered by free funds, otherwise 3001 and nothing changes', async () => {
    const before = await position('BTC_USDT')
    const r = await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 1 }) // 32,550 的初始保证金 > 10,050 的权益
    expect(r.status).toBe(422)
    expect(r.body['err_code']).toBe(3001)
    expect((await position('BTC_USDT'))?.leverage).toBe(before?.leverage)
    expect((await call('POST', '/api/v1/leverage', { symbol: 'BTC_USDT', leverage: 5 })).status).toBe(200) // 6,510 放得下
  })
  it('margin mode: refused with a position or orders (6004), accepted on a flat contract', async () => {
    expect((await call('POST', '/api/v1/margin-mode', { symbol: 'BTC_USDT', mode: 'isolated' })).body['err_code']).toBe(6004)
    expect((await call('POST', '/api/v1/margin-mode', { symbol: 'ETH_USDT', mode: 'sideways' })).status).toBe(422)
    // 同一结算资产有挂单就拒，不管挂在哪个合约上（与改杠杆同一口径）
    await buy('50000.00', '0.1')
    expect((await call('POST', '/api/v1/margin-mode', { symbol: 'ETH_USDT', mode: 'isolated' })).body['err_code']).toBe(6004)
    await call('DELETE', '/api/v1/orders?symbol=BTC_USDT')
    expect((await call('POST', '/api/v1/margin-mode', { symbol: 'ETH_USDT', mode: 'isolated' })).status).toBe(200)
    expect((await position('ETH_USDT'))?.mode).toBe('isolated')
  })
  it('the same idempotency key replays the first answer marked duplicate, and does not apply twice', async () => {
    const h = { 'Idempotency-Key': 'k-1' }
    const first = await call('POST', '/api/v1/leverage', { symbol: 'ETH_USDT', leverage: 7 }, h)
    expect(first.body['duplicate']).toBe(false)
    const clash = await call('POST', '/api/v1/leverage', { symbol: 'ETH_USDT', leverage: 9 }, h) // 同一个键、不同内容：6002，不生效
    expect(clash.status).toBe(409)
    expect(clash.body['err_code']).toBe(6002)
    const again = await call('POST', '/api/v1/leverage', { symbol: 'ETH_USDT', leverage: 7 }, h)
    expect(again.body['duplicate']).toBe(true)
    expect((await position('ETH_USDT'))?.leverage).toBe(7) // 同一个键的第二份内容只得到重放，没有生效
  })
})

describe('trade mock: isolated margin', () => {
  /** ETH 切成逐仓并开一个多仓：1 ETH @ 3250.5000 标记价（买价高于标记价，立即成交），10 倍。 */
  const openIsolatedEth = async () => {
    expect((await call('POST', '/api/v1/margin-mode', { symbol: 'ETH_USDT', mode: 'isolated' })).status).toBe(200)
    await call('POST', '/api/v1/leverage', { symbol: 'ETH_USDT', leverage: 10 })
    const r = await call('POST', '/api/v1/orders', { client_order_id: 'eth-open', symbol: 'ETH_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '3300.0000', qty: '1.000000' })
    expect(r.status).toBe(202)
  }
  const margin = async () => (await position('ETH_USDT'))?.isolatedMargin.value
  const adjust = (amount: unknown, key?: string) => call('POST', '/api/v1/isolated-margin', { symbol: 'ETH_USDT', amount }, key === undefined ? {} : { 'Idempotency-Key': key })

  it('adding raises the isolated margin and lowers free funds; removing does the opposite; the amounts are exact', async () => {
    await openIsolatedEth()
    expect(await margin()).toBe(325050000n) // 3,250.5 ÷ 10
    const free0 = (await balance()).risk[0]?.free.value ?? 0n
    expect((await adjust('100.5')).body['duplicate']).toBe(false)
    expect(await margin()).toBe(425550000n)
    expect((await balance()).risk[0]?.free.value).toBe(free0 - 100500000n)
    expect((await adjust('-0.000001')).status).toBe(200)
    expect(await margin()).toBe(425549999n)
  })

  it('refuses what the contract refuses: zero, too many decimals, not a number, no isolated position (1001); unknown contract (1004)', async () => {
    expect((await adjust('1')).body['err_code']).toBe(1001) // ETH 还不是逐仓、没有持仓
    await openIsolatedEth()
    for (const bad of ['0', '-0.0', '1.0000001', 'abc', '', 5, null]) expect((await adjust(bad)).body['err_code'], String(bad)).toBe(1001)
    expect((await call('POST', '/api/v1/isolated-margin', { symbol: 'NOPE', amount: '1' })).body['err_code']).toBe(1004)
    expect((await call('POST', '/api/v1/isolated-margin', { symbol: 'ETH_USDT', amount: '1', extra: 1 })).status).toBe(422)
    expect((await call('POST', '/api/v1/isolated-margin', { symbol: 'BTC_USDT', amount: '1' })).body['err_code']).toBe(1001) // BTC 是全仓
  })

  it('3001: adding more than the free funds, and removing so much that the margin cannot keep the position', async () => {
    await openIsolatedEth()
    expect((await adjust('99999999')).body['err_code']).toBe(3001)
    expect((await adjust('-325.05')).body['err_code']).toBe(3001) // 全取出：低于维持保证金
    expect(await margin()).toBe(325050000n) // 被拒时什么都没变
    expect((await adjust('-300')).status).toBe(200) // 25.05 剩下：高于 0.5% 维持保证金 16.25
  })

  it('the same key replays (duplicate: true, applied once); the same key with other content is 6002', async () => {
    await openIsolatedEth()
    expect((await adjust('10', 'k-iso')).body['duplicate']).toBe(false)
    expect((await adjust('10', 'k-iso')).body['duplicate']).toBe(true)
    expect(await margin()).toBe(335050000n)
    const clash = await adjust('20', 'k-iso')
    expect(clash.status).toBe(409)
    expect(clash.body['err_code']).toBe(6002)
  })
})

describe('trade mock: order quota', () => {
  it('counts orders, cancels and cancel-alls; reading it counts nothing; the windows follow the contract shape', async () => {
    const q0 = await call('GET', '/api/v1/order-quota')
    expect(q0.body['tier']).toBe(1)
    expect((q0.body['windows'] as { window_ms: number; used: number; remaining: number }[]).map((w) => [w.window_ms, w.used])).toEqual([[10000, 0], [60000, 0]])
    await call('GET', '/api/v1/order-quota')
    await buy('50000.00', '0.1')
    await buy('49000.00', '0.1')
    const id = ordersFromWire((await call('GET', '/api/v1/orders?status=open')).body)[0]?.exchOrderId.toString() ?? ''
    await call('DELETE', `/api/v1/order?order_id=${id}`)
    await call('DELETE', '/api/v1/orders?symbol=BTC_USDT')
    const w = (await call('GET', '/api/v1/order-quota')).body['windows'] as { used: number; remaining: number; limit: number; reset_ms: number }[]
    expect(w[0]).toMatchObject({ used: 4, remaining: 6, limit: 10 })
    expect(w[0]?.reset_ms).toBeGreaterThan(0)
    expect(w[1]).toMatchObject({ used: 4, remaining: 96, limit: 100 })
  })
  it('when a window is used up the next order, cancel and cancel-all get 429/3014 with the wait, and are not carried out', async () => {
    for (let i = 0; i < 10; i++) expect((await buy(`${40000 + i}.00`, '0.01')).status).toBe(202)
    const refused = await buy('30000.00', '0.01')
    expect(refused.status).toBe(429)
    expect(refused.body['err_code']).toBe(3014)
    expect(BigInt(refused.body['retry_after_ms'] as string) > 0n).toBe(true)
    expect(ordersFromWire((await call('GET', '/api/v1/orders?status=open')).body)).toHaveLength(10)
    expect((await call('DELETE', '/api/v1/orders?symbol=BTC_USDT')).status).toBe(429)
    const q = (await call('GET', '/api/v1/order-quota')).body['windows'] as { remaining: number }[]
    expect(q[0]?.remaining).toBe(0)
  })
})

describe('trade mock: orders', () => {
  it('a resting order reserves margin and shows in the open list; cancel releases it; the closed list and fills follow', async () => {
    const free0 = (await balance()).risk[0]?.free.value ?? 0n
    const placed = await buy('50000.00', '0.1')
    expect(placed.status).toBe(202)
    const open = ordersFromWire((await call('GET', '/api/v1/orders?status=open&symbol=BTC_USDT&limit=50')).body)
    expect(open).toHaveLength(1)
    expect(open[0]).toMatchObject({ status: 'ORDER_STATUS_NEW', price: 5000000000n, qty: 10000000n })
    expect((await balance()).risk[0]?.free.value).toBe(free0 - 500000000n) // 5,000 ÷ 10 倍
    const id = open[0]?.exchOrderId.toString() ?? ''
    expect((await call('DELETE', `/api/v1/order?order_id=${id}`)).status).toBe(202)
    expect((await call('DELETE', `/api/v1/order?order_id=${id}`)).status).toBe(404)
    expect((await balance()).risk[0]?.free.value).toBe(free0)
    const closed = ordersFromWire((await call('GET', '/api/v1/orders?status=closed')).body)
    expect(closed.map((o) => o.status)).toEqual(['ORDER_STATUS_CANCELED'])
  })
  it('a crossing order fills at the mark price, changes the position, and is listed as a fill', async () => {
    await buy('66000.00', '0.5')
    const p = await position('BTC_USDT')
    expect(p?.net.value).toBe(100000000n)
    expect(p?.entryPrice?.value).toBe(6505000000n) // (65000×0.5 + 65100×0.5) ÷ 1
    const fills = fillsFromWire((await call('GET', '/api/v1/fills?symbol=BTC_USDT&limit=10')).body)
    expect(fills).toHaveLength(1)
    expect(fills[0]?.price).toBe(6510000000n)
  })
  it('an order that would need more initial margin than the free funds is refused with 3001; reduce-only does not need margin', async () => {
    const big = await buy('50000.00', '1.5') // 75,000 ÷ 10 = 7,500 > 6,795
    expect(big.status).toBe(422)
    expect(big.body['err_code']).toBe(3001)
    expect((await buy('50000.00', '0.6')).status).toBe(202) // 3,000
    const sell = await call('POST', '/api/v1/orders', { client_order_id: 'r1', symbol: 'BTC_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '70000.00', qty: '0.5', reduce_only: true })
    expect(sell.status).toBe(202)
  })
  it('validation uses the contract codes; a client_order_id is idempotent; reduce-only needs a position on the other side', async () => {
    expect((await buy('50000.001', '0.1')).body['err_code']).toBe(1013)
    expect((await buy('50000.00', '0.001')).body['err_code']).toBe(1020)
    expect((await call('POST', '/api/v1/orders', { symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', qty: '0.1' })).status).toBe(422)
    expect((await buy('50000.00', '0.1', { reduce_only: true })).body['err_code']).toBe(4007) // 多头上再买，不是减仓
    const a = await buy('50000.00', '0.1')
    const b = await buy('50000.00', '0.1')
    expect(b.body['exch_order_id']).toBe(a.body['exch_order_id'])
    expect(ordersFromWire((await call('GET', '/api/v1/orders?status=open')).body)).toHaveLength(1)
  })
  it('post-only that would cross is rejected with the reason in the closed list; cancel-all takes this contract only', async () => {
    await buy('66000.00', '0.1', { tif: 'TIME_IN_FORCE_POST_ONLY' })
    const closed = ordersFromWire((await call('GET', '/api/v1/orders?status=closed')).body)
    expect(closed[0]).toMatchObject({ status: 'ORDER_STATUS_REJECTED', errCode: 4005 })
    await buy('50000.00', '0.1')
    await buy('49000.00', '0.1')
    const all = await call('DELETE', '/api/v1/orders?symbol=BTC_USDT')
    expect(all.body).toEqual({ accepted: '2', skipped: '0', failed: '0', more: false })
    expect((await call('DELETE', '/api/v1/orders')).status).toBe(422)
  })
})

describe('trade mock: the private connection stand-in', () => {
  it('is only installed when asked, and removing the mock restores the original constructor', () => {
    off()
    const Original = vi.fn()
    vi.stubGlobal('WebSocket', Original)
    off = installTradeMock({ delayMs: 0, privateSocket: false })
    expect(window.WebSocket).toBe(Original as unknown as typeof WebSocket)
    off()
    off = installTradeMock({ delayMs: 0 })
    expect(window.WebSocket).not.toBe(Original as unknown as typeof WebSocket)
    off()
    expect(window.WebSocket).toBe(Original as unknown as typeof WebSocket)
    off = () => undefined
  })
  it('logs in, accepts subscriptions with a subscribed frame per channel, and leaves other sockets to the real WebSocket', async () => {
    const Real = vi.fn()
    vi.stubGlobal('WebSocket', Real)
    off()
    off = installTradeMock({ delayMs: 0 })
    const sock = new WebSocket('ws://localhost/api/v1/ws') as unknown as { onopen: (e: unknown) => void; onmessage: (e: { data: string }) => void; send: (s: string) => void }
    const got: unknown[] = []
    await new Promise<void>((resolve) => { sock.onopen = () => resolve() })
    sock.onmessage = (e) => got.push(JSON.parse(e.data))
    sock.send(JSON.stringify({ op: 'login', req_id: 'login', token: 'mock-token' }))
    sock.send(JSON.stringify({ op: 'subscribe', channels: ['orders', 'fills'] }))
    await new Promise((r) => setTimeout(r, 20))
    expect(got[0]).toMatchObject({ type: 'ack', op: 'login', req_id: 'login', data: { account: '57755' } })
    expect(got.slice(1)).toEqual([{ channel: 'orders', type: 'subscribed' }, { channel: 'fills', type: 'subscribed' }])
    new WebSocket('ws://localhost/api/v1/market/ws')
    expect(Real).toHaveBeenCalledTimes(1)
  })
})
