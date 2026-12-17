import { describe, expect, it } from 'vitest'
import { checkRisk, emptyRiskInputs, type RiskInputs } from './riskForm.ts'
import { allRiskFieldPaths, problemCounts, RISK_TABS, TAB_FIELDS, tabOfField, visibleTabs } from './riskTabs.ts'

// 四页签：每个字段落在且仅落在一页、每页的问题数、资金费页只对永续显示。
describe('riskTabs：字段到页的映射', () => {
  it('四页顺序固定：基本与可交易参数／费率／风控／资金费', () => {
    expect([...RISK_TABS]).toEqual(['basic', 'fees', 'risk', 'funding'])
  })

  it('页上的字段清单互不重叠（同一个字段不会出现在两页）', () => {
    const all = RISK_TABS.flatMap((t) => TAB_FIELDS[t])
    expect(new Set(all).size).toBe(all.length)
  })

  it('表单里每个风险参数字段都落在且仅落在一页：费率三项在费率页，保护带／限价带／挂单上限／单笔上限／分档在风控页，资金费四项在资金费页', () => {
    for (const f of allRiskFieldPaths(3)) {
      const tabs = RISK_TABS.filter((t) => t === tabOfField(f))
      expect(tabs, f).toHaveLength(1)
    }
    expect(['maker_fee_bps', 'taker_fee_bps', 'liquidation_fee_bps'].map(tabOfField)).toEqual(['fees', 'fees', 'fees'])
    expect(['protection_band_bps', 'limit_band_bps', 'max_open_orders', 'max_order_notional', 'brackets', 'brackets.0.im_bps', 'brackets.2.max_notional'].map(tabOfField)).toEqual(Array(7).fill('risk'))
    expect(['funding.interval_ms', 'funding.interest', 'funding.clamp_band', 'funding.impact_margin_notional'].map(tabOfField)).toEqual(Array(4).fill('funding'))
    expect(['risk_source', 'tick', 'price_band', 'tif', 'qty_rules'].map(tabOfField)).toEqual(Array(5).fill('basic'))
  })

  it('checkRisk 能报出的每个字段路径都在映射里（把整张表单弄坏，逐个问题核对）', () => {
    const bad: RiskInputs = { ...emptyRiskInputs(), brackets: [{ max_notional: 'x', im_bps: 'x', mm_bps: 'x' }, { max_notional: 'x', im_bps: 'x', mm_bps: 'x' }] }
    const problems = checkRisk(bad, 2, 'PERPETUAL')
    expect(problems.length).toBeGreaterThan(10)
    const known = new Set(allRiskFieldPaths(2))
    for (const p of problems) expect(known.has(p.field), p.field).toBe(true)
  })

  it('资金费页只对永续显示：交割（FUTURE）没有，产品类型未知按永续', () => {
    expect(visibleTabs('PERPETUAL')).toEqual(['basic', 'fees', 'risk', 'funding'])
    expect(visibleTabs('FUTURE')).toEqual(['basic', 'fees', 'risk'])
    expect(visibleTabs('')).toContain('funding')
    expect(visibleTabs(undefined)).toContain('funding')
  })
})

describe('riskTabs：每页的问题数', () => {
  it('按页累计；基本页没有校验字段恒为 0', () => {
    const p = checkRisk(emptyRiskInputs(), 2, 'PERPETUAL')
    const c = problemCounts(p, 'PERPETUAL')
    // 空表单：费率 3（maker、taker、强平）；风控 = 一档的 3 项 + 保护带 + 限价带 + 挂单上限；资金费 4
    expect(c).toEqual({ basic: 0, fees: 3, risk: 6, funding: 4 })
    expect(c.fees + c.risk + c.funding).toBe(p.length)
  })

  it('改好一页，只有这一页的数字消失', () => {
    const r = emptyRiskInputs()
    r.maker_fee_bps = '2'
    r.taker_fee_bps = '5'
    r.liquidation_fee_bps = '10'
    expect(problemCounts(checkRisk(r, 2, 'PERPETUAL'), 'PERPETUAL')).toEqual({ basic: 0, fees: 0, risk: 6, funding: 4 })
  })

  it('交割合约没有资金费页：不检查也不计数', () => {
    const p = checkRisk(emptyRiskInputs(), 2, 'FUTURE')
    expect(problemCounts(p, 'FUTURE').funding).toBe(0)
    // 即便有人把资金费问题交进来，不显示的页也不计
    expect(problemCounts([{ field: 'funding.interval_ms', code: 'required' }], 'FUTURE').funding).toBe(0)
  })
})
