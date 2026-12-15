import { afterEach, describe, expect, it, vi } from 'vitest'
import { getRiskParams, riskParamsFromWire } from './riskParams'

type Json = Record<string, unknown>

function stubFetch(body: unknown) {
  const fn = vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status: 200 }))
  vi.stubGlobal('fetch', fn)
  return fn
}

afterEach(() => vi.unstubAllGlobals())

// docs/web-api/openapi.yaml:2929（GET /api/v1/risk-params 的 200 示例 ok）
const configured = (): Json => ({
  release_id: '5', params_hash_prefix: '9f3a1c2b7d44e0a8', account_limits: { max_open_orders: 200 },
  hard_max_open_orders_per_side: 65535,
  items: [{ symbol: 'BTC_USDT', limit_band_bps: 500, asset: 'USDT', asset_scale: 2, max_order_notional: '1000000.000000',
    max_open_orders: 50, default_leverage: 200, max_leverage: 200,
    brackets: [{ notional_up_to: '50000.000000', max_leverage: 200 }, { notional_up_to: '250000.000000', max_leverage: 100 },
      { notional_up_to: '1000000.000000', max_leverage: 50 }] }],
})

// docs/web-api/openapi.yaml:2932（200 示例 unlimited）
const unlimited = (): Json => ({
  release_id: '5', params_hash_prefix: '9f3a1c2b7d44e0a8', account_limits: null, hard_max_open_orders_per_side: 65535,
  items: [{ symbol: 'LOT_USDT', limit_band_bps: null, asset: 'USDT', asset_scale: 2, max_order_notional: null,
    max_open_orders: null, default_leverage: 100, max_leverage: 100,
    brackets: [{ notional_up_to: '1000000.000000', max_leverage: 100 }] }],
})

const item0 = (r: Json) => (r['items'] as Json[])[0] as Json
const bracket0 = (r: Json) => (item0(r)['brackets'] as Json[])[0] as Json

describe('riskParamsFromWire', () => {
  it('配置了上限的示例：精确解码', () => {
    expect(riskParamsFromWire(configured())).toEqual({
      releaseId: 5n, paramsHashPrefix: '9f3a1c2b7d44e0a8', accountLimits: { maxOpenOrders: 200 },
      hardMaxOpenOrdersPerSide: 65535,
      items: [{
        symbol: 'BTC_USDT', limitBandBps: 500, asset: 'USDT', assetScale: 2,
        maxOrderNotional: { value: 1000000000000n, scale: 6 }, maxOpenOrders: 50, defaultLeverage: 200, maxLeverage: 200,
        brackets: [
          { notionalUpTo: { value: 50000000000n, scale: 6 }, maxLeverage: 200 },
          { notionalUpTo: { value: 250000000000n, scale: 6 }, maxLeverage: 100 },
          { notionalUpTo: { value: 1000000000000n, scale: 6 }, maxLeverage: 50 },
        ],
      }],
    })
  })

  it('没有配置上限的示例：null 原样保留为 null', () => {
    const v = riskParamsFromWire(unlimited())
    expect(v.accountLimits).toBeNull()
    expect(v.items[0]).toMatchObject({ limitBandBps: null, maxOrderNotional: null, maxOpenOrders: null })
  })

  it('超过 2^53 的名义额与发布号不丢精度', () => {
    const raw = configured()
    raw['release_id'] = '9007199254740993'
    item0(raw)['max_order_notional'] = '9007199254740.993001'
    bracket0(raw)['notional_up_to'] = '9007199254740993.01'
    const v = riskParamsFromWire(raw)
    expect(v.releaseId).toBe(9007199254740993n)
    expect(v.items[0]?.maxOrderNotional).toEqual({ value: 9007199254740993001n, scale: 6 })
    expect(v.items[0]?.brackets[0]?.notionalUpTo).toEqual({ value: 900719925474099301n, scale: 2 })
  })

  it.each(['release_id', 'params_hash_prefix', 'account_limits', 'hard_max_open_orders_per_side', 'items'])(
    '顶层必填键 %s 缺失即抛', (key) => {
      const raw = configured()
      delete raw[key]
      expect(() => riskParamsFromWire(raw)).toThrow(`riskParams.${key} 缺失`)
    })

  // 可为 null 的项也是必填：缺键与 null 不是一回事
  it.each(['symbol', 'limit_band_bps', 'asset', 'asset_scale', 'max_order_notional', 'max_open_orders',
    'default_leverage', 'max_leverage', 'brackets'])('items[0].%s 缺失即抛', (key) => {
    const raw = configured()
    delete item0(raw)[key]
    expect(() => riskParamsFromWire(raw)).toThrow(`riskParams.items[0].${key} 缺失`)
  })

  it('brackets[0] 与 account_limits 的必填键缺失即抛', () => {
    for (const key of ['notional_up_to', 'max_leverage']) {
      const raw = configured()
      delete bracket0(raw)[key]
      expect(() => riskParamsFromWire(raw)).toThrow(`riskParams.items[0].brackets[0].${key} 缺失`)
    }
    expect(() => riskParamsFromWire({ ...configured(), account_limits: {} })).toThrow('riskParams.account_limits.max_open_orders 缺失')
  })

  it('类型不对即抛', () => {
    const cases: [(r: Json) => void, string][] = [
      [(r) => { r['release_id'] = 5 }, 'riskParams.release_id 应为字符串'],
      [(r) => { r['release_id'] = '5.0' }, 'riskParams.release_id'],
      [(r) => { r['account_limits'] = 200 }, 'riskParams.account_limits 应为对象'],
      [(r) => { r['hard_max_open_orders_per_side'] = '65535' }, 'riskParams.hard_max_open_orders_per_side 应为整数'],
      [(r) => { r['items'] = {} }, 'riskParams.items 应为数组'],
      [(r) => { item0(r)['limit_band_bps'] = '500' }, 'riskParams.items[0].limit_band_bps 应为整数'],
      [(r) => { item0(r)['max_order_notional'] = 1000000 }, 'riskParams.items[0].max_order_notional 应为字符串'],
      [(r) => { item0(r)['max_order_notional'] = '1e6' }, 'riskParams.items[0].max_order_notional'],
      [(r) => { item0(r)['max_leverage'] = null }, 'riskParams.items[0].max_leverage 应为整数'],
      [(r) => { item0(r)['max_open_orders'] = 1.5 }, 'riskParams.items[0].max_open_orders 应为整数'],
      [(r) => { bracket0(r)['notional_up_to'] = null }, 'riskParams.items[0].brackets[0].notional_up_to 应为字符串'],
    ]
    for (const [breakIt, message] of cases) {
      const raw = configured()
      breakIt(raw)
      expect(() => riskParamsFromWire(raw)).toThrow(message)
    }
  })
})

describe('getRiskParams', () => {
  it('省略 symbol：GET /api/v1/risk-params，带 Bearer 令牌', async () => {
    const f = stubFetch(configured())
    const v = await getRiskParams('tok-1')
    expect(v.items).toHaveLength(1)
    const [url, init] = f.mock.calls[0] ?? []
    expect(url).toBe('/api/v1/risk-params')
    expect(init?.method).toBe('GET')
    expect(init?.headers).toHaveProperty('Authorization', 'Bearer tok-1')
  })

  it('给了 symbol：作为查询参数并转义', async () => {
    const f = stubFetch(configured())
    await getRiskParams('tok-1', 'BTC_USDT')
    expect(f.mock.calls[0]?.[0]).toBe('/api/v1/risk-params?symbol=BTC_USDT')
    await getRiskParams('tok-1', 'A&B')
    expect(f.mock.calls[1]?.[0]).toBe('/api/v1/risk-params?symbol=A%26B')
  })
})

describe('market capability', () => {
  const enabled = { enabled: true, protection_band_bps: 150, min_qty: '0.005', max_qty: '0.500', qty_step: '0.005' }

  it('decodes market quantity rules as exact decimals', () => {
    const raw = configured()
    item0(raw)['market_order'] = enabled
    expect(riskParamsFromWire(raw).items[0]).toMatchObject({
      marketOrder: {
        protectionBandBps: 150, minQty: { value: 5n, scale: 3 },
        maxQty: { value: 500n, scale: 3 }, qtyStep: { value: 5n, scale: 3 },
      },
    })
  })

  it.each([
    null, { ...enabled, enabled: false }, { ...enabled, enabled: 'true' },
    { ...enabled, protection_band_bps: 10_000 }, { ...enabled, qty_step: 5 },
    { ...enabled, qty_step: '0.000' }, { ...enabled, min_qty: '0.003' },
    { ...enabled, max_qty: '0.001' }, { ...enabled, max_qty: '0.50' },
  ])('preserves normal limits and ignores unavailable or malformed market rules (%j)', (capability) => {
    const raw = configured()
    item0(raw)['market_order'] = capability
    expect(riskParamsFromWire(raw)).toEqual(riskParamsFromWire(configured()))
  })
})
