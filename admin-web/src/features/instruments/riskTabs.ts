// 上币与修改风险参数共用的四页签表单：哪个字段落在哪一页、每页的问题数。纯函数。
// 每个字段落在且仅落在一页（TAB_FIELDS 是唯一的清单）；页上的问题来自 riskForm.checkRisk（校验规则不在这里）。
import { BRACKET_FIELDS, FUNDING_FIELDS, needsFunding, RISK_INT_FIELDS, type RiskProblem } from './riskForm.ts'

export const RISK_TABS = ['basic', 'fees', 'risk', 'funding'] as const
export type RiskTab = (typeof RISK_TABS)[number]

// 每页上的字段（字段路径，同 RiskProblem.field）。basic 页的字段是只读展示（预填来源、目录里已登记的可交易参数），没有校验。
// 分档表的字段是 brackets 与 brackets.<行>.<列>，在 tabOfField 里按前缀归到风控页。
export const TAB_FIELDS: Readonly<Record<RiskTab, readonly string[]>> = {
  basic: ['risk_source', 'tick', 'price_band', 'tif', 'qty_rules'],
  fees: ['maker_fee_bps', 'taker_fee_bps', 'liquidation_fee_bps'],
  risk: ['protection_band_bps', 'limit_band_bps', 'max_open_orders', 'max_order_notional', 'brackets'],
  funding: FUNDING_FIELDS.map((k) => `funding.${k}`),
}

// 表单里每个可填的风险参数字段路径（含第 n 行分档的各列）：测试用它核对「每个字段落在且仅落在一页」。
export function allRiskFieldPaths(bracketRows = 1): string[] {
  const rows = Array.from({ length: bracketRows }, (_, n) => BRACKET_FIELDS.map((k) => `brackets.${n}.${k}`)).flat()
  return [...RISK_INT_FIELDS, 'max_order_notional', 'brackets', ...rows, ...FUNDING_FIELDS.map((k) => `funding.${k}`)]
}

// 字段路径 → 页。分档表的字段按前缀归到风控页；认不出的路径也归到风控页（不会静默丢掉一个问题；测试保证表单里的字段都认得出）。
export function tabOfField(field: string): RiskTab {
  if (field === 'brackets' || field.startsWith('brackets.')) return 'risk'
  for (const tab of RISK_TABS) if (TAB_FIELDS[tab].includes(field)) return tab
  return 'risk'
}

// 要显示的页：资金费页只有永续（或目录没给出产品类型）显示。
export const visibleTabs = (product: string | undefined | null): RiskTab[] => RISK_TABS.filter((t) => t !== 'funding' || needsFunding(product))

// 每页的问题数（不显示的页不计：资金费页对交割合约不显示，也不会有问题）。
export function problemCounts(problems: readonly RiskProblem[], product: string | undefined | null): Record<RiskTab, number> {
  const out: Record<RiskTab, number> = { basic: 0, fees: 0, risk: 0, funding: 0 }
  const shown = visibleTabs(product)
  for (const p of problems) {
    const tab = tabOfField(p.field)
    if (shown.includes(tab)) out[tab] += 1
  }
  return out
}
