import { describe, expect, it } from 'vitest'
import { amountToMinor, buildRisk, checkAmountInput, checkRisk, emptyRiskInputs, listPayload, minorToDecimal, parseRisk, riskCodes, riskInputsOf, smallInt, type RiskInputs } from './riskForm.ts'

const SECTION = {
  brackets: [
    { max_notional: '50000000000', im_bps: 50, mm_bps: 25 },
    { max_notional: '250000000000', im_bps: 100, mm_bps: 50 },
  ],
  maker_fee_bps: 2,
  taker_fee_bps: 5,
  protection_band_bps: 500,
  liquidation_fee_bps: 10,
  limit_band_bps: 5000,
  max_open_orders: 200,
  funding: { interval_ms: 28800000, interest: 10000, clamp_band: 50000, impact_margin_notional: '12500000' },
}
const good = (): RiskInputs => riskInputsOf(SECTION, 5, 5)
const codes = (r: RiskInputs, scale: number | null = 5): string[] => checkRisk(r, scale).map((p) => `${p.field}:${p.code}`)

describe('riskForm：金额换算（不经 Number）', () => {
  it('最小单位 ↔ 十进制金额：只做字符串移位，超过 2^53 也不丢精度', () => {
    expect(minorToDecimal('50000000000', 5)).toBe('500000')
    expect(minorToDecimal('123456', 5)).toBe('1.23456')
    expect(minorToDecimal('5', 5)).toBe('0.00005')
    expect(minorToDecimal('1200', 3)).toBe('1.2')
    expect(minorToDecimal('7', 0)).toBe('7')
    expect(minorToDecimal('7', null)).toBe('7')
    expect(amountToMinor('500000', 5)).toBe('50000000000')
    expect(amountToMinor('1.23456', 5)).toBe('123456')
    expect(amountToMinor('0.00005', 5)).toBe('5')
    expect(amountToMinor('0', 5)).toBe('0')
    expect(amountToMinor('1.234567', 5)).toBeNull()
    expect(amountToMinor('90071992547409.93001', 5)).toBe('9007199254740993001')
    expect(minorToDecimal('9007199254740993001', 5)).toBe('90071992547409.93001')
    // 读不到精度：输入本身就是最小单位
    expect(amountToMinor('123', null)).toBe('123')
    expect(amountToMinor('1.5', null)).toBeNull()
  })
  it('金额输入的问题码：必填、格式、精度、大于 0、int64 范围', () => {
    expect(checkAmountInput('', 5)).toBe('required')
    for (const bad of ['1e3', '-1', '+1', '01', '.5', '1,000', ' 1']) expect(checkAmountInput(bad, 5), bad).toBe('amount_format')
    expect(checkAmountInput('1.234567', 5)).toBe('amount_scale')
    expect(checkAmountInput('0.00000', 5)).toBe('amount_positive')
    expect(checkAmountInput('92233720368547.75807', 5)).toBeNull()
    expect(checkAmountInput('92233720368547.75808', 5)).toBe('amount_range')
    expect(checkAmountInput('1.5', null)).toBe('amount_minor')
    expect(checkAmountInput('0', null)).toBe('amount_positive')
    expect(checkAmountInput('15', null)).toBeNull()
  })
  it('小整数文本：至多 5 位、不带前导零', () => {
    expect(smallInt('0')).toBe(0)
    expect(smallInt('65535')).toBe(65535)
    for (const bad of ['', '01', '-1', '1.5', '100000', 'a']) expect(smallInt(bad), bad).toBeNull()
  })
})

describe('riskForm：预填与请求体', () => {
  it('预填把金额换成十进制金额，提交时换回同样的最小单位整数；0 原样写出，不省略', () => {
    const inputs = good()
    expect(inputs.brackets[0]).toEqual({ max_notional: '500000', im_bps: '50', mm_bps: '25' })
    expect(inputs.max_order_notional).toBe('')
    expect(buildRisk({ risk: inputs, risk_scale: '5' })).toEqual(SECTION)
    const zero = { ...good(), maker_fee_bps: '0', taker_fee_bps: '0', liquidation_fee_bps: '0', limit_band_bps: '0', max_open_orders: '0', max_order_notional: '10.5' }
    expect(checkRisk(zero, 5)).toEqual([])
    expect(buildRisk({ risk: zero, risk_scale: '5' })).toMatchObject({ maker_fee_bps: 0, taker_fee_bps: 0, liquidation_fee_bps: 0, limit_band_bps: 0, max_open_orders: 0, max_order_notional: '1050000' })
  })
  it('读不到本合约的精度：原样照抄最小单位；本合约有精度而来源没有：金额留空', () => {
    expect(riskInputsOf(SECTION, 5, null).brackets[0]?.max_notional).toBe('50000000000')
    expect(riskInputsOf(SECTION, null, null).brackets[0]?.max_notional).toBe('50000000000')
    expect(riskInputsOf(SECTION, null, 5).brackets[0]?.max_notional).toBe('')
    expect(buildRisk({ risk: riskInputsOf(SECTION, 5, null), risk_scale: '' })).toEqual(SECTION)
  })
  it('打开对话框的 payload：有来源就预填并记下来源；没有来源是空表单（一档空行）', () => {
    const p = listPayload('NEW_USDT', 'USDT', 5, { symbol: 'BTC_USDT', risk: SECTION, scale: 5 })
    expect(p).toMatchObject({ symbol: 'NEW_USDT', risk_asset: 'USDT', risk_scale: '5', risk_source: 'BTC_USDT' })
    expect(riskCodes(p)).toEqual([])
    const e = listPayload('NEW_USDT', null, null, undefined)
    expect(e).toMatchObject({ risk_asset: '', risk_scale: '', risk_source: '', risk: emptyRiskInputs() })
    expect(riskCodes(e)).toContain('risk:brackets.0.max_notional:required')
    expect(riskCodes(e)).toContain('risk:limit_band_bps:required')
    expect(riskCodes(e)).not.toContain('risk:max_order_notional:required')
  })
  it('目录给出的 risk 逐项收窄：形状不对就当作没有', () => {
    expect(parseRisk(SECTION)).toEqual(SECTION)
    expect(parseRisk({ ...SECTION, max_order_notional: '1000' })?.max_order_notional).toBe('1000')
    for (const bad of [undefined, null, 7, {}, { ...SECTION, brackets: 'x' }, { ...SECTION, brackets: [{ max_notional: 5, im_bps: 1, mm_bps: 1 }] }, { ...SECTION, maker_fee_bps: '2' }, { ...SECTION, limit_band_bps: undefined }, { ...SECTION, max_order_notional: 9 }]) {
      expect(parseRisk(bad)).toBeUndefined()
    }
  })
})

describe('riskForm：校验与后端 riskparams 的范围一致', () => {
  it('预填的一组值通过', () => {
    expect(codes(good())).toEqual([])
  })
  it('分档：1 到 8 档；0 < mm < im ≤ 10000；名义额递增、保证金率不降', () => {
    const r = good()
    r.brackets = []
    expect(codes(r)).toEqual(['brackets:brackets_count'])
    r.brackets = Array.from({ length: 9 }, (_, n) => ({ max_notional: String(n + 1), im_bps: '100', mm_bps: '50' }))
    expect(codes(r)).toEqual(['brackets:brackets_count'])
    const one = (b: Partial<RiskInputs['brackets'][number]>): string[] => codes({ ...good(), brackets: [{ max_notional: '1', im_bps: '100', mm_bps: '50', ...b }] })
    expect(one({ im_bps: '10001' })).toEqual(['brackets.0.im_bps:im_range'])
    expect(one({ im_bps: '10000', mm_bps: '9999' })).toEqual([])
    expect(one({ im_bps: '100000' })).toEqual(['brackets.0.im_bps:im_range'])
    expect(one({ im_bps: '1x' })).toEqual(['brackets.0.im_bps:int'])
    expect(one({ mm_bps: '0' })).toEqual(['brackets.0.mm_bps:mm_range'])
    expect(one({ mm_bps: '100' })).toEqual(['brackets.0.mm_bps:mm_below_im'])
    expect(one({ max_notional: '0' })).toEqual(['brackets.0.max_notional:amount_positive'])
    expect(one({ mm_bps: '' })).toEqual(['brackets.0.mm_bps:required'])
    const two = good()
    two.brackets[1] = { max_notional: '500000', im_bps: '40', mm_bps: '20' }
    expect(codes(two)).toEqual(['brackets.1.max_notional:bracket_order', 'brackets.1.im_bps:rate_fall', 'brackets.1.mm_bps:rate_fall'])
    // 保证金率与上一档相同是允许的（不降）
    two.brackets[1] = { max_notional: '500000.00001', im_bps: '50', mm_bps: '25' }
    expect(codes(two)).toEqual([])
  })
  it('费率与强平费 0–1000；保护带 1–9999；限价带 0 或从保护带到 9999；挂单上限 0–65535；单笔上限留空或大于 0', () => {
    const f = (patch: Partial<RiskInputs>): string[] => codes({ ...good(), ...patch })
    expect(f({ maker_fee_bps: '1001' })).toEqual(['maker_fee_bps:fee_range'])
    expect(f({ taker_fee_bps: '-1' })).toEqual(['taker_fee_bps:int'])
    expect(f({ liquidation_fee_bps: '1001' })).toEqual(['liquidation_fee_bps:fee_range'])
    expect(f({ liquidation_fee_bps: '1000' })).toEqual([])
    expect(f({ protection_band_bps: '0' })).toEqual(['protection_band_bps:protection_range'])
    expect(f({ protection_band_bps: '10000' })).toEqual(['protection_band_bps:protection_range'])
    expect(f({ limit_band_bps: '0' })).toEqual([])
    expect(f({ limit_band_bps: '499' })).toEqual(['limit_band_bps:limit_band_below_protection'])
    expect(f({ limit_band_bps: '500' })).toEqual([])
    expect(f({ limit_band_bps: '10000' })).toEqual(['limit_band_bps:limit_band_range'])
    expect(f({ max_open_orders: '65536' })).toEqual(['max_open_orders:open_orders_range'])
    expect(f({ max_open_orders: '65535' })).toEqual([])
    expect(f({ max_open_orders: '' })).toEqual(['max_open_orders:required'])
    expect(f({ max_order_notional: '0' })).toEqual(['max_order_notional:amount_positive'])
    expect(f({ max_order_notional: '' })).toEqual([])
  })
})

describe('riskForm：资金费', () => {
  const fcodes = (patch: Partial<RiskInputs['funding']>, product = 'PERPETUAL'): string[] =>
    checkRisk({ ...good(), funding: { ...good().funding, ...patch } }, 5, product).map((p) => `${p.field}:${p.code}`)

  it('预填换算：冲击保证金按精度显示为金额，提交时换回最小单位；其余整数项原样', () => {
    const f = good().funding
    expect(f).toEqual({ interval_ms: '28800000', interest: '10000', clamp_band: '50000', impact_margin_notional: '125' })
    expect(buildRisk({ risk: good(), risk_scale: '5' }).funding).toEqual(SECTION.funding)
    expect(riskInputsOf({ ...SECTION, funding: undefined }, 5, 5).funding).toEqual({ interval_ms: '', interest: '', clamp_band: '', impact_margin_notional: '' })
  })
  it('永续（和没给出产品类型）：四项必填；交割（FUTURE）：不检查也不进请求体', () => {
    const empty = { interval_ms: '', interest: '', clamp_band: '', impact_margin_notional: '' }
    expect(fcodes(empty)).toEqual(['funding.interval_ms:required', 'funding.interest:required', 'funding.clamp_band:required', 'funding.impact_margin_notional:required'])
    expect(fcodes(empty, '')).toHaveLength(4)
    expect(fcodes(empty, 'FUTURE')).toEqual([])
    const p = { risk: { ...good(), funding: empty }, risk_scale: '5', risk_product: 'FUTURE' }
    expect(buildRisk(p)).not.toHaveProperty('funding')
    expect(riskCodes(p)).toEqual([])
    expect(buildRisk({ risk: good(), risk_scale: '5', risk_product: 'PERPETUAL' })).toHaveProperty('funding')
    expect(riskCodes({ risk: { ...good(), funding: empty }, risk_scale: '5', risk_product: 'PERPETUAL' })).toContain('risk:funding.interval_ms:required')
    // 旧的 payload（没有 funding 项）按空值处理，不抛错
    const old = { ...good() } as Partial<RiskInputs>
    delete old.funding
    expect(riskCodes({ risk: old, risk_scale: '5', risk_product: 'PERPETUAL' })).toContain('risk:funding.clamp_band:required')
    // 读取不改 payload（防回归：曾经在读的时候往入参里塞 funding）
    const legacy = { risk: old, risk_scale: '5', risk_product: 'PERPETUAL' }
    riskCodes(legacy)
    buildRisk(legacy)
    expect(legacy.risk).not.toHaveProperty('funding')
    expect(Object.keys(old)).not.toContain('funding')
    // 表单建出来的 payload 一定带 funding（输入框直接写进它）
    expect(listPayload('NEW_USDT', 'USDT', 5, undefined, 'PERPETUAL')['risk']).toHaveProperty('funding')
  })
  it('取值范围同 riskparams：间隔 ≥ 5000、1000 的整数倍、整除一天；|利息| ≤ 1000000；钳位带 1..10000000；冲击保证金 > 0', () => {
    expect(fcodes({ interval_ms: '5000' })).toEqual([])
    expect(fcodes({ interval_ms: '86400000' })).toEqual([])
    expect(fcodes({ interval_ms: '4000' })).toEqual(['funding.interval_ms:funding_interval'])
    expect(fcodes({ interval_ms: '5500' })).toEqual(['funding.interval_ms:funding_interval'])
    expect(fcodes({ interval_ms: '7000' })).toEqual(['funding.interval_ms:funding_interval'])
    expect(fcodes({ interval_ms: '172800000' })).toEqual(['funding.interval_ms:funding_interval'])
    expect(fcodes({ interval_ms: '1e3' })).toEqual(['funding.interval_ms:int'])
    expect(fcodes({ interest: '-1000000' })).toEqual([])
    expect(fcodes({ interest: '1000001' })).toEqual(['funding.interest:funding_interest'])
    expect(fcodes({ interest: '-1000001' })).toEqual(['funding.interest:funding_interest'])
    expect(fcodes({ interest: '1.5' })).toEqual(['funding.interest:signed_int'])
    expect(fcodes({ interest: '01' })).toEqual(['funding.interest:signed_int'])
    expect(fcodes({ clamp_band: '1' })).toEqual([])
    expect(fcodes({ clamp_band: '10000000' })).toEqual([])
    expect(fcodes({ clamp_band: '0' })).toEqual(['funding.clamp_band:funding_clamp'])
    expect(fcodes({ clamp_band: '10000001' })).toEqual(['funding.clamp_band:funding_clamp'])
    expect(fcodes({ impact_margin_notional: '0' })).toEqual(['funding.impact_margin_notional:amount_positive'])
    expect(fcodes({ impact_margin_notional: '1.000001' })).toEqual(['funding.impact_margin_notional:amount_scale'])
  })
  it('目录读口的 funding 逐项收窄：形状不对整段 risk 当作没有；listPayload 记下产品类型', () => {
    expect(parseRisk(SECTION)).toEqual(SECTION)
    expect(parseRisk({ ...SECTION, funding: { interval_ms: 28800000, interest: -5, clamp_band: 50000, impact_margin_notional: '1' } })?.funding?.interest).toBe(-5)
    for (const bad of [{ interval_ms: '28800000', interest: 1, clamp_band: 1, impact_margin_notional: '1' }, { interval_ms: 1, interest: 1, clamp_band: 1 }, { interval_ms: 1, interest: 1.5, clamp_band: 1, impact_margin_notional: '1' }, 'x']) {
      expect(parseRisk({ ...SECTION, funding: bad })).toBeUndefined()
    }
    const src = { symbol: 'BTC_USDT', risk: SECTION, scale: 5 }
    expect(listPayload('NEW_USDT', 'USDT', 5, src, 'FUTURE')).toMatchObject({ risk_product: 'FUTURE' })
    expect(listPayload('NEW_USDT', 'USDT', 5, src)).toMatchObject({ risk_product: '' })
  })
})
