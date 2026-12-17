import { describe, expect, it } from 'vitest'
import { ApiError } from '../client.ts'
import { createCatalogMock } from './catalog.ts'

const who = { operator: 'ivy', permissions: new Set(['state.read', 'instrument.register', 'instrument.list', 'instrument.delist']) }
const inst = (symbol: string) => ({ matcher_instance: 1, symbol, product: 'PERPETUAL' as const, payoff: 'LINEAR' as const, base_asset: 'NEW', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: 2, qty_scale: 3, qty_unit: 'BASE_ASSET' as const, tick_size: '0.01', step_size: '0.001', min_qty: '0.001', max_qty_limit: '1', max_qty_market: '1' })
const risk = { brackets: [{ max_notional: '5000000000', im_bps: 100, mm_bps: 50 }], maker_fee_bps: 2, taker_fee_bps: 5, protection_band_bps: 500, liquidation_fee_bps: 50, limit_band_bps: 0, max_open_orders: 0,
  funding: { interval_ms: 28800000, interest: 10000, clamp_band: 50000, impact_margin_notional: '12500000' } }
const mk = (scenario = 'normal', permissions = who.permissions) => createCatalogMock({ scenario, who: () => ({ operator: who.operator, permissions }) })
const code = async (p: Promise<unknown>) => ((await p.catch((e: unknown) => e)) as ApiError)
const reason = (e: ApiError) => [e.errCode, e.data]
const refusal = (r: string) => [6006, [{ name: 'reason', value: r }]]

describe('catalog mock', () => {
  it('登记后目录里是 registered（不是 listed）、新 release、adopted_by 为空；同键重放 replayed，同键异体 6002', async () => {
    const m = mk()
    const r = await m.registerInstrument({ ref: 'a', reason: 'b', instrument: inst('NEW_USDT') }, { idempotencyKey: 'k1' })
    expect(r).toMatchObject({ result: 'applied', published: true, adopted_by: [], release_id: 'rel-0042' })
    expect((await m.getInstrumentCatalog()).items).toContainEqual(expect.objectContaining({ symbol: 'NEW_USDT', status: 'registered' }))
    expect(await m.registerInstrument({ ref: 'a', reason: 'b', instrument: inst('NEW_USDT') }, { idempotencyKey: 'k1' })).toMatchObject({ replayed: true, release_id: 'rel-0042' })
    expect((await code(m.registerInstrument({ ref: 'a', reason: 'changed', instrument: inst('NEW_USDT') }, { idempotencyKey: 'k1' }))).errCode).toBe(6002)
  })
  it('状态机：登记→上币→listed；未登记上币 not_registered；重复上币 already_listed；重复登记 symbol_exists；不存在 symbol_not_found', async () => {
    const m = mk()
    await m.registerInstrument({ ref: 'a', reason: 'b', instrument: inst('NEW_USDT') }, { idempotencyKey: 'k1' })
    expect(await m.listInstrument('NEW_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'k2' })).toMatchObject({ applied: true, release_id: 'rel-0043' })
    expect((await m.getInstrumentCatalog()).items).toContainEqual(expect.objectContaining({ symbol: 'NEW_USDT', status: 'listed' }))
    expect(reason(await code(m.listInstrument('NEW_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'k3' })))).toEqual(refusal('already_listed'))
    expect(reason(await code(m.listInstrument('LINK_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'k4' })))).toEqual(refusal('not_registered'))
    expect(reason(await code(m.listInstrument('NOPE', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'k5' })))).toEqual(refusal('symbol_not_found'))
    expect(reason(await code(m.registerInstrument({ ref: 'a', reason: 'b', instrument: inst('BTC_USDT') }, { idempotencyKey: 'k6' })))).toEqual(refusal('symbol_exists'))
    // 种子里已登记未上币的合约可以直接上币
    await m.listInstrument('REG_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'k7' })
    expect((await m.getInstrumentCatalog()).items).toContainEqual(expect.objectContaining({ symbol: 'REG_USDT', status: 'listed' }))
  })
  it('风险参数：上币带的 risk 原样存下，读口只对已上币、下币登记中的合约给出', async () => {
    const m = mk()
    const of = async (symbol: string) => ((await m.getInstrumentCatalog()).items ?? []).find((i) => (i as { symbol: string }).symbol === symbol) as { risk?: unknown }
    expect((await of('BTC_USDT')).risk).toMatchObject({ limit_band_bps: 5000, max_open_orders: 200 })
    expect(await of('REG_USDT')).not.toHaveProperty('risk')
    expect(await of('LINK_USDT')).not.toHaveProperty('risk')
    await m.listInstrument('REG_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'r1' })
    expect((await of('REG_USDT')).risk).toEqual(risk)
    await m.delistInstrument('REG_USDT', { ref: 'a', reason: 'b', mode: 'delisting' }, { idempotencyKey: 'r2' })
    expect((await of('REG_USDT')).risk).toEqual(risk)
    await m.delistInstrument('REG_USDT', { ref: 'a', reason: 'b', mode: 'delisted' }, { idempotencyKey: 'r3' })
    expect(await of('REG_USDT')).not.toHaveProperty('risk')
  })
  it('资金费：永续上币必须带 risk.funding，交割不许带（422/1001，与后端 FundingRule 一致）；目录行带 product', async () => {
    const m = mk()
    const { funding, ...bare } = risk
    await m.registerInstrument({ ref: 'a', reason: 'b', instrument: inst('PERP_USDT') }, { idempotencyKey: 'f1' })
    await m.registerInstrument({ ref: 'a', reason: 'b', instrument: { ...inst('FUT_USDT'), product: 'FUTURE' as const } }, { idempotencyKey: 'f2' })
    const products = Object.fromEntries(((await m.getInstrumentCatalog()).items ?? []).map((i) => [(i as { symbol: string }).symbol, (i as { product: string }).product]))
    expect(products).toMatchObject({ PERP_USDT: 'PERPETUAL', FUT_USDT: 'FUTURE', BTC_USDT: 'PERPETUAL' })
    const missing = await code(m.listInstrument('PERP_USDT', { ref: 'a', reason: 'b', risk: bare }, { idempotencyKey: 'f3' }))
    expect([missing.status, missing.errCode, missing.message]).toEqual([422, 1001, expect.stringContaining('risk.funding is required')])
    const extra = await code(m.listInstrument('FUT_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'f4' }))
    expect([extra.status, extra.errCode, extra.message]).toEqual([422, 1001, expect.stringContaining('risk.funding must be left out')])
    await m.listInstrument('FUT_USDT', { ref: 'a', reason: 'b', risk: bare }, { idempotencyKey: 'f5' })
    await m.listInstrument('PERP_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'f6' })
    expect(((await m.getInstrumentCatalog()).items ?? []).find((i) => (i as { symbol: string }).symbol === 'PERP_USDT')).toMatchObject({ risk: { funding } })
  })
  it('下币两步：listed -delisting→ delisting -delisted→ delisted；不存在 → 6006 symbol_not_found', async () => {
    const m = mk()
    await m.delistInstrument('BTC_USDT', { ref: 'a', reason: 'b', mode: 'delisting' }, { idempotencyKey: 'k2' })
    expect((await m.getInstrumentCatalog()).items).toContainEqual(expect.objectContaining({ symbol: 'BTC_USDT', status: 'delisting' }))
    await m.delistInstrument('BTC_USDT', { ref: 'a', reason: 'b', mode: 'delisted' }, { idempotencyKey: 'k2b' })
    expect((await m.getInstrumentCatalog()).items).toContainEqual(expect.objectContaining({ symbol: 'BTC_USDT', status: 'delisted' }))
    const e = await code(m.delistInstrument('NOPE', { ref: 'a', reason: 'b', mode: 'delisting' }, { idempotencyKey: 'k3' }))
    expect(reason(e)).toEqual(refusal('symbol_not_found'))
  })
  it('下币的状态机与后端 catalogpkg 一致：每个拒绝原因词都走到', async () => {
    const m = mk()
    let n = 0
    const d = async (symbol: string, mode: string) => reason(await code(m.delistInstrument(symbol, { ref: 'a', reason: 'b', mode }, { idempotencyKey: `t${(n += 1)}` })))
    expect(await d('BTC_USDT', 'delist')).toEqual(refusal('invalid_mode')) // 封闭集合，其他词都拒绝（mode 先于合约判断）
    expect(await d('NOPE', 'close_only')).toEqual(refusal('invalid_mode'))
    expect(await d('REG_USDT', 'delisting')).toEqual(refusal('not_listed')) // 只登记过
    expect(await d('REG_USDT', 'delisted')).toEqual(refusal('not_listed'))
    expect(await d('BTC_USDT', 'delisted')).toEqual(refusal('not_delisting')) // 没经过 delisting 不能直接 delisted
    expect(await d('OLD_USDT', 'delisting')).toEqual(refusal('already_delisting')) // 种子：下币中
    expect(await d('LINK_USDT', 'delisting')).toEqual(refusal('already_delisted')) // 种子：已摘牌
    expect(await d('LINK_USDT', 'delisted')).toEqual(refusal('already_delisted'))
    await m.delistInstrument('OLD_USDT', { ref: 'a', reason: 'b', mode: 'delisted' }, { idempotencyKey: 'ok1' })
    expect((await m.getInstrumentCatalog()).items).toContainEqual(expect.objectContaining({ symbol: 'OLD_USDT', status: 'delisted' }))
    expect(await d('OLD_USDT', 'delisted')).toEqual(refusal('already_delisted'))
    // 登记的资产不存在（mock 里用资产代码 NOASSET 演示）
    expect(reason(await code(m.registerInstrument({ ref: 'a', reason: 'b', instrument: { ...inst('X_USDT'), base_asset: 'NOASSET' } }, { idempotencyKey: 'ua' })))).toEqual(refusal('unknown_asset'))
  })
  it('FLAKY_USDT 登记第一次 9001 catalog_unknown，同键重试收口；没有权限 403', async () => {
    const m = mk()
    const body = { ref: 'a', reason: 'b', instrument: inst('FLAKY_USDT') }
    const e = await code(m.registerInstrument(body, { idempotencyKey: 'k5' }))
    expect([e.errCode, e.reason]).toEqual([9001, 'catalog_unknown'])
    expect(await m.registerInstrument(body, { idempotencyKey: 'k5' })).toMatchObject({ replayed: true, applied: true })
    const ro = mk('normal', new Set(['state.read']))
    expect((await code(ro.delistInstrument('BTC_USDT', { ref: 'a', reason: 'b', mode: 'delisting' }, { idempotencyKey: 'k6' }))).status).toBe(403)
    expect((await code(ro.listInstrument('REG_USDT', { ref: 'a', reason: 'b', risk }, { idempotencyKey: 'k7' }))).status).toBe(403)
  })
})
