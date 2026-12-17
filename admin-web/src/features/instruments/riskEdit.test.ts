import { describe, expect, it } from 'vitest'
import type { InstrumentRiskSection } from '../../api/generated/adminApi.ts'
import { parseItems } from './catalogModel.ts'
import { buildFundingSection, fundingCurrentOf, fundingDiff, fundingExists, riskEditable, riskEditCodes, riskEditPayload } from './riskEdit.ts'
import type { RiskSource } from './riskForm.ts'

const RISK: InstrumentRiskSection = {
  brackets: [{ max_notional: '50000000000', im_bps: 50, mm_bps: 25 }],
  maker_fee_bps: 2,
  taker_fee_bps: 5,
  protection_band_bps: 500,
  liquidation_fee_bps: 10,
  limit_band_bps: 5000,
  max_open_orders: 200,
  funding: { interval_ms: 28800000, interest: 10000, clamp_band: 50000, impact_margin_notional: '12500000' },
}
const NO_FUNDING: InstrumentRiskSection = { ...RISK }
delete NO_FUNDING.funding
const base = { symbol: 'BTC_USDT', revision: '7', product: 'PERPETUAL', asset: 'USDT', scale: 5 }
const payload = (risk: InstrumentRiskSection = RISK, source?: RiskSource) => riskEditPayload({ ...base, risk, ...(source ? { source } : {}) })
const set = (p: Record<string, unknown>, k: string, v: string) => ((p['risk'] as { funding: Record<string, string> }).funding[k] = v)

describe('riskEdit：打开时的 payload', () => {
  it('已有资金费：risk 是整段当前值（金额按精度显示为十进制），funding_current 冻结当前资金费', () => {
    const p = payload()
    expect(p).toMatchObject({ symbol: 'BTC_USDT', revision: '7', risk_product: 'PERPETUAL', risk_scale: '5', risk_source: '' })
    expect(buildFundingSection(p)).toEqual(RISK.funding)
    expect(fundingCurrentOf(p)).toEqual({ interval_ms: '28800000', interest: '10000', clamp_band: '50000', impact_margin_notional: '125' })
    expect(fundingExists(p)).toBe(true)
  })

  it('没有资金费、有同类永续来源：预填来源的资金费并记下来源；没有来源则是空表单', () => {
    const src: RiskSource = { symbol: 'ETH_USDT', risk: RISK, scale: 5 }
    const p = payload(NO_FUNDING, src)
    expect(fundingExists(p)).toBe(false)
    expect(p['risk_source']).toBe('ETH_USDT')
    expect(buildFundingSection(p)).toEqual(RISK.funding)
    const empty = payload(NO_FUNDING)
    expect(empty['risk_source']).toBe('')
    expect(riskEditCodes(empty).sort()).toEqual(['risk:funding.clamp_band:required', 'risk:funding.impact_margin_notional:required', 'risk:funding.interest:required', 'risk:funding.interval_ms:required'])
  })

  it('读不到精度：金额原样是最小单位', () => {
    const p = riskEditPayload({ ...base, scale: null, risk: RISK })
    expect(p['risk_scale']).toBe('')
    expect(buildFundingSection(p).impact_margin_notional).toBe('12500000')
  })
})

describe('riskEdit：差异预览与请求体', () => {
  it('没改：每项未变；改了的项带「当前值 → 新值」，请求体是四项齐全的 funding（金额换成最小单位）', () => {
    const p = payload()
    expect(fundingDiff(p).every((r) => !r.changed)).toBe(true)
    set(p, 'interest', '20000')
    set(p, 'impact_margin_notional', '150.5')
    const d = Object.fromEntries(fundingDiff(p).map((r) => [r.field, r]))
    expect(d['interest']).toEqual({ field: 'interest', from: '10000', to: '20000', changed: true })
    expect(d['impact_margin_notional']).toMatchObject({ from: '125', to: '150.5', changed: true })
    expect(d['interval_ms']).toMatchObject({ changed: false })
    expect(buildFundingSection(p)).toEqual({ interval_ms: 28800000, interest: 20000, clamp_band: 50000, impact_margin_notional: '15050000' })
  })

  it('同一个金额的不同写法（125 与 125.00）算未变', () => {
    const p = payload()
    set(p, 'impact_margin_notional', '125.00')
    expect(fundingDiff(p).find((r) => r.field === 'impact_margin_notional')?.changed).toBe(false)
    expect(riskEditCodes(p)).toEqual(['risk_no_change'])
  })

  it('当前没有资金费：当前值为 null（页面写「未设置」），每项都算已变', () => {
    const p = payload(NO_FUNDING, { symbol: 'ETH_USDT', risk: RISK, scale: 5 })
    expect(fundingDiff(p).every((r) => r.from === null && r.changed)).toBe(true)
    expect(riskEditCodes(p)).toEqual([])
  })
})

describe('riskEdit：问题码（只取资金费一节，规则就是 riskForm 的）', () => {
  it('越界与格式错误按项给码；其余风险参数的问题不进来', () => {
    const p = payload()
    set(p, 'interval_ms', '7000')
    set(p, 'interest', '1000001')
    set(p, 'clamp_band', '0')
    set(p, 'impact_margin_notional', '0')
    expect(riskEditCodes(p)).toEqual(['risk:funding.interval_ms:funding_interval', 'risk:funding.interest:funding_interest', 'risk:funding.clamp_band:funding_clamp', 'risk:funding.impact_margin_notional:amount_positive'])
    // 目录里的老费率不合现行规则也不挡：只看资金费
    const old = payload({ ...RISK, maker_fee_bps: 5000 })
    expect(riskEditCodes(old)).toEqual(['risk_no_change'])
  })

  it('已有资金费且新值与当前相同：risk_no_change；有变化则没有', () => {
    const p = payload()
    expect(riskEditCodes(p)).toEqual(['risk_no_change'])
    set(p, 'clamp_band', '60000')
    expect(riskEditCodes(p)).toEqual([])
  })
})

describe('riskEdit：行上的入口', () => {
  const row = (o: Record<string, unknown>) => parseItems([{ symbol: 'X_USDT', status: 'listed', product: 'PERPETUAL', revision: '3', risk: RISK, ...o }])[0]!
  it('只有已上币的永续显示；交割隐藏；没有修订号或没存风险参数时置灰；产品类型未知按永续', () => {
    expect(riskEditable(row({}))).toBe('ok')
    expect(riskEditable(row({ product: 'FUTURE' }))).toBe('hidden')
    expect(riskEditable(row({ status: 'registered' }))).toBe('hidden')
    expect(riskEditable(row({ status: 'delisting' }))).toBe('hidden')
    expect(riskEditable(row({ risk: undefined }))).toBe('missing')
    expect(riskEditable(row({ revision: undefined }))).toBe('missing')
    expect(riskEditable(row({ product: undefined }))).toBe('ok')
  })
})
