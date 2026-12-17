import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { en } from '../../shared/i18n/locales/en.ts'
import { zhCN } from '../../shared/i18n/locales/zh-CN.ts'
import { adoptionFacts, GATE_REFUSALS, KNOWN_REFUSALS, parseItems } from './catalogModel.ts'
import { buildInstrument, checkDecimal, checkDelistPayload, checkListPayload, checkSymbol, DELIST_MODES, emptyListPayload, instanceOf, scaleOf } from './listForm.ts'

describe('listForm', () => {
  it('十进制字符串：格式、大于 0、小数位不超过 scale（不经 Number）', () => {
    expect(checkDecimal('tick_size', '0.01', 2)).toBeNull()
    expect(checkDecimal('tick_size', '', 2)).toBe('tick_size_required')
    for (const bad of ['1e3', '+1', '-1', '.5', '01', '1,000', '0x1', ' 1']) expect(checkDecimal('tick_size', bad, 2), bad).toBe('tick_size_invalid')
    expect(checkDecimal('tick_size', '0.00', 2)).toBe('tick_size_positive')
    expect(checkDecimal('tick_size', '0.001', 2)).toBe('tick_size_scale')
    expect(checkDecimal('tick_size', '123456789012345678901234567890.5', 2)).toBeNull() // 超过 2^53 也不丢精度
  })
  it('scale 只认 0..18 的整数文本', () => {
    expect(scaleOf('0')).toBe(0)
    expect(scaleOf('18')).toBe(18)
    for (const bad of ['', '19', '-1', '1.5', '01', 'a']) expect(scaleOf(bad), bad).toBeNull()
  })
  it('CONTRACT 才要 contract_size，请求体同步带上；BASE_ASSET 不带', () => {
    const p = { ...emptyListPayload(), matcher_instance: '1', symbol: 'X_USDT', base_asset: 'X', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: '2', qty_scale: '0', tick_size: '0.01', step_size: '1', min_qty: '1', max_qty_limit: '9', max_qty_market: '9' }
    expect(checkListPayload(p)).toEqual([])
    expect(checkListPayload(p, ['X', 'USDT'])).toEqual([])
    expect(checkListPayload(p, ['USDT'])).toEqual(['base_asset_unregistered'])
    expect(checkListPayload(p, [])).toEqual(['base_asset_unregistered', 'quote_asset_unregistered', 'settle_asset_unregistered'])
    expect(buildInstrument(p)).not.toHaveProperty('contract_size')
    const c = { ...p, qty_unit: 'CONTRACT' }
    expect(checkListPayload(c)).toEqual(['contract_size_required'])
    expect(buildInstrument({ ...c, contract_size: '0.001' })).toMatchObject({ contract_size: '0.001', qty_unit: 'CONTRACT' })
  })
})

describe('合约名规则与合约目录一致', () => {
  it('大写字母开头，仅大写字母、数字、下划线、连字符，最长 64；小写、点、数字开头、空格、65 个字符都不过', () => {
    for (const ok of ['BTC_USDT', 'A', 'ETH-PERP', `A${'B'.repeat(63)}`]) expect(checkSymbol(ok), ok).toBeNull()
    for (const bad of ['btc_usdt', 'BTC.USDT', '1BTC', 'BTC USDT', '-BTC', '_BTC', `A${'B'.repeat(64)}`]) expect(checkSymbol(bad), bad).toBe('symbol_invalid')
    expect(checkSymbol('')).toBe('symbol_required')
  })
})

describe('下币步骤校验', () => {
  it('mode 只认封闭集合 {delisting, delisted}：其他词（哪怕合法的小写词）都不过', () => {
    expect([...DELIST_MODES]).toEqual(['delisting', 'delisted'])
    for (const m of DELIST_MODES) expect(checkDelistPayload({ symbol: 'BTC_USDT', mode: m })).toEqual([])
    for (const bad of ['delist', 'close_only', 'Delisting', 'delisting ', 'x']) expect(checkDelistPayload({ symbol: 'BTC_USDT', mode: bad }), bad).toEqual(['mode_invalid'])
    expect(checkDelistPayload({ symbol: 'BTC_USDT', mode: '' })).toEqual(['mode_required'])
    expect(checkDelistPayload({ symbol: 'bad sym', mode: 'delisting' })).toEqual(['symbol_invalid'])
  })
})

describe('catalogModel', () => {
  it('采用事实：逐个子系统，子系统名取自项本身，release_id 对得上才算采用', () => {
    expect(adoptionFacts([], 'r1')).toEqual([])
    expect(adoptionFacts(undefined, 'r1')).toEqual([])
    const two = [{ subsystem: 'riskd', release_id: 'r1' }, { subsystem: 'x5', release_id: 'r0' }, 7, { release_id: 'r1' }]
    expect(adoptionFacts(two, 'r1')).toEqual([{ subsystem: 'riskd', adopted: true, release: 'r1' }, { subsystem: 'x5', adopted: false, release: 'r0' }])
  })
  it('release_id 为空（缺失、空串）一律未采用，空串项不会被算作采用', () => {
    const items = [{ subsystem: 'riskd', release_id: '' }, { subsystem: 'mdsd' }]
    expect(adoptionFacts(items, undefined).map((f) => f.adopted)).toEqual([false, false])
    expect(adoptionFacts(items, '').map((f) => f.adopted)).toEqual([false, false])
    expect(adoptionFacts(items, null).map((f) => f.adopted)).toEqual([false, false])
  })
  it('trading_mode：取自 Go 的 catalogpkg.Item 真实序列化（不是手写）；认不出的值丢弃', () => {
    // 由 catalogpkg.Item 经 encoding/json 序列化得到（2026-11-25，已登记的 SOL_USDT）。
    const real = JSON.parse('{"symbol":"SOL_USDT","status":"registered","trading_mode":"HALTED","base":"SOL","quote":"USDT","tick":"0.01","step":"0.001","revision":"1","price_scale":2,"qty_scale":3,"min_price":"0.01","max_price":"1000000","limit_tifs":15,"market_tifs":3,"limit":{"step":"0.001","min":"0.001","max":"100"},"market":{"step":"0.001","min":"0.001","max":"100"}}') as unknown
    expect(parseItems([real])[0]?.tradingMode).toBe('HALTED')
    for (const mode of ['OPEN', 'CLOSE_ONLY']) expect(parseItems([{ ...(real as object), trading_mode: mode }])[0]?.tradingMode).toBe(mode)
    for (const bad of ['open', 'TRADING', '', 7, null]) expect(parseItems([{ ...(real as object), trading_mode: bad }])[0]?.tradingMode, String(bad)).toBeUndefined()
    expect(parseItems([{ symbol: 'A', status: 'listed' }])[0]?.tradingMode).toBeUndefined()
  })
  it('目录 items 逐项收窄，认不出的丢弃', () => {
    expect(parseItems([{ symbol: 'B', status: 'trading' }, 7, { status: 'x' }, { symbol: 'A' }]).map((i) => [i.symbol, i.status])).toEqual([['A', 'unknown'], ['B', 'trading']])
  })
})

describe('撮合实例（matcher_instance）', () => {
  const base = { ...emptyListPayload(), symbol: 'X_USDT', base_asset: 'X', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: '2', qty_scale: '0', tick_size: '0.01', step_size: '1', min_qty: '1', max_qty_limit: '9', max_qty_market: '9' }
  it('1–65535 的整数（不带前导零）才有效；没填、0、前导零、越界、小数、字母都有具名错误码', () => {
    expect(instanceOf('1')).toBe(1)
    expect(instanceOf('65535')).toBe(65535)
    for (const bad of ['', '0', '01', '65536', '99999', '100000', '1.5', 'a', '-1']) expect(instanceOf(bad), bad).toBeNull()
    expect(checkListPayload({ ...base, matcher_instance: '' })).toEqual(['matcher_instance_required'])
    for (const bad of ['0', '01', '65536', 'x']) expect(checkListPayload({ ...base, matcher_instance: bad }), bad).toEqual(['matcher_instance_invalid'])
    expect(checkListPayload({ ...base, matcher_instance: '2' })).toEqual([])
  })
  it('请求体里是整数，不是字符串', () => {
    expect(buildInstrument({ ...base, matcher_instance: '2' })).toMatchObject({ matcher_instance: 2 })
  })
})

describe('拒绝原因词与契约一致', () => {
  // 契约：services/admin/contracts/admin-openapi.json 里「进程内目录的完整原因集合：…」一句（与后端 catalogpkg 的 Reason* 同源）
  const spec = JSON.parse(readFileSync(resolve(__dirname, '../../../../services/admin/contracts/admin-openapi.json'), 'utf8')) as { paths: Record<string, { post?: { description?: string } }> }
  const contract = (path: string): string[] => {
    const d = spec.paths[path]?.post?.description ?? ''
    const m = /进程内目录的完整原因集合：([a-z_、]+)/.exec(d)
    return m && m[1] ? m[1].split('、') : []
  }
  it('OpenAPI 里登记／上币／下币三个写接口描述的 15 个词是同一集合，且都在 KNOWN_REFUSALS 里', () => {
    const reg = contract('/api/pri/v1/admin/instruments/register')
    expect(reg).toHaveLength(15)
    expect(contract('/api/pri/v1/admin/instruments/{symbol}/delist').sort()).toEqual([...reg].sort())
    for (const w of reg) expect(KNOWN_REFUSALS as readonly string[]).toContain(w)
  })
  it('KNOWN_REFUSALS 就是后端 catalogpkg 的 Reason* 常量全集（30 个，包括资产登记新增的 2 个和修改资金费新增的 2 个）', () => {
    const words = (spec as unknown as Record<string, string[]>)['x-catalog-refusals'] ?? []
    expect(words).toHaveLength(30)
    expect([...KNOWN_REFUSALS].sort()).toEqual([...words].sort())
  })
  it('GATE_REFUSALS 就是 adminapid 自己的发布闸门词（catalog_pkg.go 的 Reason* 常量全集）', () => {
    const words = (spec as unknown as Record<string, string[]>)['x-gate-refusals'] ?? []
    expect([...GATE_REFUSALS].sort()).toEqual([...words].sort())
  })
  it('中文与英文各有这 24 个目录词加闸门词的专门文案，且两边键一致（另加兜底 other）', () => {
    const zh = Object.keys(zhCN.instruments.catalog.refusedReason).sort()
    const us = Object.keys(en.instruments.catalog.refusedReason).sort()
    expect(zh).toEqual(us)
    expect(zh).toEqual([...KNOWN_REFUSALS, ...GATE_REFUSALS, 'other'].sort())
  })
})
