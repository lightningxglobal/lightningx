// 修改已上币合约的资金费（docs/specs/edit-listed-risk-params.md 第 2.2、4.2 节）：表单内容、当前值到新值的差异、请求体、问题码。纯函数。
// 校验沿用 riskForm.checkRisk（规则不另写一套）；这里只取资金费一节的问题。金额换算只做字符串移位，不经 Number／parseFloat／parseInt／一元 +。
import type { InstrumentFundingSection, InstrumentRiskSection } from '../../api/generated/adminApi.ts'
import type { CatalogItem } from './catalogModel.ts'
import { amountToMinor, checkRisk, emptyFunding, FUNDING_FIELDS, needsFunding, riskInputsOf, riskOfPayload, scaleOfPayload, signedInt, wideInt, type FundingField, type FundingInputs, type Payload, type RiskSource } from './riskForm.ts'

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)

// 打开修改对话框时的 payload：risk 是整段当前参数（只有资金费一节可改）；funding_current 冻结打开时的资金费（没有则为 null）。
// 目录里还没有资金费（BTC_USDT、ETH_USDT 这类先于规则上市的合约）时，资金费预填自 source（同类永续），并记下来源。
export function riskEditPayload(a: { symbol: string; revision: string; product: string | undefined; asset: string | null; scale: number | null; risk: InstrumentRiskSection; source?: RiskSource }): Record<string, unknown> {
  const inputs = riskInputsOf(a.risk, a.scale, a.scale)
  const hasFunding = a.risk.funding !== undefined
  const borrowed = !hasFunding && a.source?.risk.funding !== undefined
  if (borrowed && a.source) inputs.funding = riskInputsOf(a.source.risk, a.source.scale, a.scale).funding
  return {
    symbol: a.symbol,
    revision: a.revision,
    risk_product: a.product ?? '',
    risk_asset: a.asset ?? '',
    risk_scale: a.scale === null ? '' : String(a.scale),
    risk_source: borrowed && a.source ? a.source.symbol : '',
    risk: inputs,
    funding_current: hasFunding ? { ...riskInputsOf(a.risk, a.scale, a.scale).funding } : null,
  }
}

// 打开时冻结的当前资金费（没有＝null）
export function fundingCurrentOf(p: Payload | undefined): FundingInputs | null {
  const c = p?.['funding_current']
  if (!isObj(c)) return null
  const out = emptyFunding()
  for (const k of FUNDING_FIELDS) out[k] = typeof c[k] === 'string' ? c[k] : ''
  return out
}
// 合约已有资金费规则：间隔不可改（后端以 funding_interval_fixed 拒绝）
export const fundingExists = (p: Payload | undefined): boolean => fundingCurrentOf(p) !== null

// 请求体里的 funding：校验不过的项以 0 占位（提交按钮已被挡住）
export function fundingSectionOf(f: FundingInputs, scale: number | null): InstrumentFundingSection {
  return { interval_ms: wideInt(f.interval_ms) ?? 0, interest: signedInt(f.interest) ?? 0, clamp_band: wideInt(f.clamp_band) ?? 0, impact_margin_notional: amountToMinor(f.impact_margin_notional, scale) ?? '0' }
}
export const buildFundingSection = (p: Payload | undefined): InstrumentFundingSection => fundingSectionOf(riskOfPayload(p).funding, scaleOfPayload(p))

// 当前值 → 新值：每项一行；from 为 null＝当前没有资金费
export interface FundingDiffRow {
  field: FundingField
  from: string | null
  to: string
  changed: boolean
}
export function fundingDiff(p: Payload | undefined): FundingDiffRow[] {
  const cur = fundingCurrentOf(p)
  const next = riskOfPayload(p).funding
  const scale = scaleOfPayload(p)
  // 按规范形式比较（金额 125 与 125.0 是同一个值）
  const a = cur === null ? null : fundingSectionOf(cur, scale)
  const b = fundingSectionOf(next, scale)
  return FUNDING_FIELDS.map((field) => ({ field, from: cur === null ? null : cur[field], to: next[field], changed: a === null || a[field] !== b[field] }))
}

// 提交问题码，交给 extraCheck：资金费各项的校验问题 'risk:funding.<项>:<码>'；全部通过却和当前值一样时 'risk_no_change'（后端也会以 no_change 拒绝）。
export function riskEditCodes(p: Payload | undefined): string[] {
  const product = typeof p?.['risk_product'] === 'string' ? (p['risk_product'] as string) : ''
  const problems = checkRisk(riskOfPayload(p), scaleOfPayload(p), product).filter((x) => x.field.startsWith('funding.'))
  if (problems.length > 0) return problems.map((x) => `risk:${x.field}:${x.code}`)
  return fundingExists(p) && !fundingDiff(p).some((r) => r.changed) ? ['risk_no_change'] : []
}

// 行上的「修改风险参数」入口：只有已上币（listed）的永续合约（目录没给出产品类型时按永续）显示；目录没给出修订号或没存风险参数时置灰（后端会以 no_risk_section 拒绝）。
export function riskEditable(item: CatalogItem): 'ok' | 'hidden' | 'missing' {
  if (item.status !== 'listed' || !needsFunding(item.product)) return 'hidden'
  return item.revision === undefined || item.risk === undefined ? 'missing' : 'ok'
}
