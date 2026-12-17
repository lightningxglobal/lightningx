// 上币时填写的风险参数（docs/specs/listing-risk-params.md）：表单内容、预填、校验、请求体。纯函数。
// 金额（分档名义额、单笔名义额上限）在接口里是结算资产最小单位的整数字符串。可上币的合约结算资产＝计价资产（目录编译规则），
// 所以页面按计价资产的精度（资产目录给出）用十进制金额显示与输入，换算只做字符串移位，不经 Number／parseFloat／parseInt／一元 +；
// 读不到精度（scale 为 null）时原样用最小单位，标签如实写明。
// 取值范围与后端 internal/contract/riskparams 一致（后端仍会再判一遍）。
// 资金费（risk.funding）：产品类型为 PERPETUAL 的合约必填、FUTURE 不填不显示（后端同样拒绝反过来的提交）；目录没给出产品类型时按永续处理，
// 由后端裁决。资金费的整数项（间隔毫秒、利息、钳位带）按位累加，冲击保证金沿用金额换算。
import type { InstrumentFundingSection, InstrumentRiskSection } from '../../api/generated/adminApi.ts'

export const MAX_BRACKETS = 8
export const RISK_INT_FIELDS = ['maker_fee_bps', 'taker_fee_bps', 'protection_band_bps', 'liquidation_fee_bps', 'limit_band_bps', 'max_open_orders'] as const
export type RiskIntField = (typeof RISK_INT_FIELDS)[number]
export const BRACKET_FIELDS = ['max_notional', 'im_bps', 'mm_bps'] as const
export type BracketField = (typeof BRACKET_FIELDS)[number]
export const FUNDING_FIELDS = ['interval_ms', 'interest', 'clamp_band', 'impact_margin_notional'] as const
export type FundingField = (typeof FUNDING_FIELDS)[number]
export type FundingInputs = Record<FundingField, string>
// 资金费的取值范围（riskparams：最短间隔 5 秒、1 秒整数倍且整除一天；|interest| ≤ 1%；0 < clamp_band ≤ 10%，单位 10^-8）
export const MIN_FUNDING_INTERVAL_MS = 5000
export const DAY_MS = 86400000
export const MAX_FUNDING_RATE = 1000000
export const MAX_FUNDING_CLAMP = 10000000

export type BracketInput = Record<BracketField, string>
// 表单里的值都是字符串（输入框的原文）
export type RiskInputs = Record<RiskIntField, string> & { brackets: BracketInput[]; max_order_notional: string; funding: FundingInputs }

// 一条表单问题：field 是字段路径（brackets.<行>.<列>、brackets、或字段名），code 是 instruments.catalog.risk.err.<code>
export interface RiskProblem {
  field: string
  code: string
}

const INT = /^(0|[1-9][0-9]{0,4})$/
const SIGNED = /^-?(0|[1-9][0-9]{0,6})$/
const WIDE = /^(0|[1-9][0-9]{0,8})$/
const DIGITS = '0123456789'
const MINOR = /^(0|[1-9][0-9]*)$/
const DECIMAL = /^(0|[1-9][0-9]*)(\.[0-9]+)?$/
const INT64_MAX = 9223372036854775807n

// 至多 5 位的非负整数文本 → 整数；其他 → null（逐位累加，不经 Number）
export function smallInt(text: string): number | null {
  if (!INT.test(text)) return null
  let n = 0
  for (const ch of text) n = n * 10 + DIGITS.indexOf(ch)
  return n
}

// 最小单位整数字符串 → 十进制金额（去掉多余的尾零）；scale 为 null 或文本不是整数时原样返回
export function minorToDecimal(minor: string, scale: number | null): string {
  if (scale === null || scale === 0 || !MINOR.test(minor)) return minor
  const padded = minor.padStart(scale + 1, '0')
  const frac = padded.slice(padded.length - scale).replace(/0+$/, '')
  const whole = padded.slice(0, padded.length - scale)
  return frac === '' ? whole : `${whole}.${frac}`
}

// 输入的金额 → 最小单位整数字符串；格式不对、小数位超过精度返回 null。scale 为 null 时输入本身就是最小单位。
export function amountToMinor(text: string, scale: number | null): string | null {
  if (scale === null) return MINOR.test(text) ? text : null
  if (!DECIMAL.test(text)) return null
  const [whole = '', frac = ''] = text.split('.')
  if (frac.length > scale) return null
  return (whole + frac.padEnd(scale, '0')).replace(/^0+(?=[0-9])/, '')
}

// 金额输入的问题码：null＝通过
export function checkAmountInput(text: string, scale: number | null): string | null {
  if (text === '') return 'required'
  if (scale === null) {
    if (!MINOR.test(text)) return 'amount_minor'
  } else {
    if (!DECIMAL.test(text)) return 'amount_format'
    if ((text.split('.')[1] ?? '').length > scale) return 'amount_scale'
  }
  const minor = amountToMinor(text, scale) ?? '0'
  if (minor === '0') return 'amount_positive'
  return BigInt(minor) > INT64_MAX ? 'amount_range' : null
}

// 至多 9 位的非负整数文本 → 整数（逐位累加，不经 Number）；其他 → null
export function wideInt(text: string): number | null {
  if (!WIDE.test(text)) return null
  let n = 0
  for (const ch of text) n = n * 10 + DIGITS.indexOf(ch)
  return n
}
// 至多 7 位的带符号整数文本 → 整数；其他 → null
export function signedInt(text: string): number | null {
  if (!SIGNED.test(text)) return null
  const neg = text.startsWith('-')
  let n = 0
  for (const ch of neg ? text.slice(1) : text) n = n * 10 + DIGITS.indexOf(ch)
  return neg ? -n : n
}

export const emptyBracket = (): BracketInput => ({ max_notional: '', im_bps: '', mm_bps: '' })
export const emptyFunding = (): FundingInputs => ({ interval_ms: '', interest: '', clamp_band: '', impact_margin_notional: '' })
// 合约要不要填资金费：交割（FUTURE）不填，其余（永续，或目录没给出产品类型）要填
export const needsFunding = (product: string | undefined | null): boolean => product !== 'FUTURE'

export function emptyRiskInputs(): RiskInputs {
  return { brackets: [emptyBracket()], maker_fee_bps: '', taker_fee_bps: '', protection_band_bps: '', liquidation_fee_bps: '', limit_band_bps: '', max_open_orders: '', max_order_notional: '', funding: emptyFunding() }
}

// 预填：把一个已上市合约的参数换成表单内容。金额按来源合约的精度换成十进制金额；本合约读不到精度（表单用最小单位）时原样照抄最小单位
// （今天能上币的合约结算资产都是 USDT，两边是同一种资产）；本合约有精度而来源没有时换算不了，金额留空由操作员填。
export function riskInputsOf(risk: InstrumentRiskSection, sourceScale: number | null, targetScale: number | null): RiskInputs {
  const amt = (minor: string): string => (targetScale === null ? minor : sourceScale === null ? '' : minorToDecimal(minor, sourceScale))
  return {
    brackets: risk.brackets.map((b) => ({ max_notional: amt(b.max_notional), im_bps: String(b.im_bps), mm_bps: String(b.mm_bps) })),
    maker_fee_bps: String(risk.maker_fee_bps),
    taker_fee_bps: String(risk.taker_fee_bps),
    protection_band_bps: String(risk.protection_band_bps),
    liquidation_fee_bps: String(risk.liquidation_fee_bps),
    limit_band_bps: String(risk.limit_band_bps),
    max_open_orders: String(risk.max_open_orders),
    max_order_notional: risk.max_order_notional === undefined ? '' : amt(risk.max_order_notional),
    funding: risk.funding
      ? { interval_ms: String(risk.funding.interval_ms), interest: String(risk.funding.interest), clamp_band: String(risk.funding.clamp_band), impact_margin_notional: amt(risk.funding.impact_margin_notional) }
      : emptyFunding(),
  }
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)
const wireInt = (v: unknown): v is number => typeof v === 'number' && Number.isInteger(v) && v >= 0
const wireAmount = (v: unknown): v is string => typeof v === 'string' && MINOR.test(v)

// 目录读口给出的 risk：逐项收窄，认不出就是 undefined（页面当作没有）
export function parseRisk(v: unknown): InstrumentRiskSection | undefined {
  if (!isObj(v) || !Array.isArray(v['brackets'])) return undefined
  const brackets: InstrumentRiskSection['brackets'] = []
  for (const b of v['brackets'] as unknown[]) {
    if (!isObj(b) || !wireAmount(b['max_notional']) || !wireInt(b['im_bps']) || !wireInt(b['mm_bps'])) return undefined
    brackets.push({ max_notional: b['max_notional'], im_bps: b['im_bps'], mm_bps: b['mm_bps'] })
  }
  const ints = {} as Record<RiskIntField, number>
  for (const k of RISK_INT_FIELDS) {
    const n = v[k]
    if (!wireInt(n)) return undefined
    ints[k] = n
  }
  const cap = v['max_order_notional']
  if (cap !== undefined && !wireAmount(cap)) return undefined
  const f = v['funding']
  let funding: InstrumentFundingSection | undefined
  if (f !== undefined) {
    if (!isObj(f) || !wireInt(f['interval_ms']) || typeof f['interest'] !== 'number' || !Number.isInteger(f['interest']) || !wireInt(f['clamp_band']) || !wireAmount(f['impact_margin_notional'])) return undefined
    funding = { interval_ms: f['interval_ms'], interest: f['interest'], clamp_band: f['clamp_band'], impact_margin_notional: f['impact_margin_notional'] }
  }
  return { brackets, ...ints, ...(cap === undefined ? {} : { max_order_notional: cap }), ...(funding === undefined ? {} : { funding }) }
}

export type Payload = Readonly<Record<string, unknown>>

// 表单内容在 form.payload：risk（RiskInputs）、risk_scale（'' ＝读不到精度，否则 '0'..'18'）、risk_source（预填来源的合约名，'' ＝没有预填）、risk_asset（结算资产代码，只用于显示）
export function riskOfPayload(p: Payload | undefined): RiskInputs {
  const r = p?.['risk']
  if (!isObj(r) || !Array.isArray(r['brackets'])) return emptyRiskInputs()
  // 读取不改入参：表单自己建的 payload（listPayload、换来源）一定带 funding；缺的（旧 payload）按空值读，返回副本
  if (!isObj(r['funding'])) return { ...r, funding: emptyFunding() } as unknown as RiskInputs
  return r as unknown as RiskInputs
}
// 表单所对合约的产品类型（risk_product，'' ＝ 目录没给出）
export const productOfPayload = (p: Payload | undefined): string => (typeof p?.['risk_product'] === 'string' ? (p['risk_product'] as string) : '')
export function scaleOfPayload(p: Payload | undefined): number | null {
  const s = p?.['risk_scale']
  return typeof s === 'string' && s !== '' ? smallInt(s) : null
}

function checkInt(out: RiskProblem[], field: string, text: string, min: number, max: number, code: string): number | null {
  if (text === '') {
    out.push({ field, code: 'required' })
    return null
  }
  const n = smallInt(text)
  if (n === null) {
    // 位数太多也是超出范围；其余是格式不对
    out.push({ field, code: /^[1-9][0-9]*$/.test(text) ? code : 'int' })
    return null
  }
  if (n < min || n > max) {
    out.push({ field, code })
    return null
  }
  return n
}

// 资金费的问题：间隔不小于 5000 毫秒、是 1000 的整数倍且整除一天；利息绝对值不超过 1000000；钳位带 1 到 10000000；冲击保证金是大于 0 的金额。
function checkFunding(out: RiskProblem[], f: FundingInputs, scale: number | null): void {
  const at = (k: FundingField): string => `funding.${k}`
  if (f.interval_ms === '') out.push({ field: at('interval_ms'), code: 'required' })
  else {
    const n = wideInt(f.interval_ms)
    if (n === null) out.push({ field: at('interval_ms'), code: /^[1-9][0-9]*$/.test(f.interval_ms) ? 'funding_interval' : 'int' })
    else if (n < MIN_FUNDING_INTERVAL_MS || n % 1000 !== 0 || DAY_MS % n !== 0) out.push({ field: at('interval_ms'), code: 'funding_interval' })
  }
  if (f.interest === '') out.push({ field: at('interest'), code: 'required' })
  else {
    const n = signedInt(f.interest)
    if (n === null) out.push({ field: at('interest'), code: SIGNED.test(f.interest) || !/^-?(0|[1-9][0-9]*)$/.test(f.interest) ? 'signed_int' : 'funding_interest' })
    else if (n < -MAX_FUNDING_RATE || n > MAX_FUNDING_RATE) out.push({ field: at('interest'), code: 'funding_interest' })
  }
  if (f.clamp_band === '') out.push({ field: at('clamp_band'), code: 'required' })
  else {
    const n = wideInt(f.clamp_band)
    if (n === null) out.push({ field: at('clamp_band'), code: /^[1-9][0-9]*$/.test(f.clamp_band) ? 'funding_clamp' : 'int' })
    else if (n < 1 || n > MAX_FUNDING_CLAMP) out.push({ field: at('clamp_band'), code: 'funding_clamp' })
  }
  const c = checkAmountInput(f.impact_margin_notional, scale)
  if (c) out.push({ field: at('impact_margin_notional'), code: c })
}

// 表单问题，按字段。规则同 riskparams：1 到 8 档、0 < mm < im ≤ 10000、名义额逐档递增且保证金率不降；费率与强平费 0–1000；
// 保护带 1–9999；限价带 0 或从保护带到 9999；挂单上限 0–65535；单笔名义额上限留空或大于 0。
export function checkRisk(r: RiskInputs, scale: number | null, product: string = ''): RiskProblem[] {
  const out: RiskProblem[] = []
  if (r.brackets.length === 0 || r.brackets.length > MAX_BRACKETS) out.push({ field: 'brackets', code: 'brackets_count' })
  let prev: { notional: bigint; im: number; mm: number } | null = null
  r.brackets.forEach((b, n) => {
    const at = (k: BracketField): string => `brackets.${n}.${k}`
    const amountCode = checkAmountInput(b.max_notional, scale)
    if (amountCode) out.push({ field: at('max_notional'), code: amountCode })
    const notional = amountCode ? null : BigInt(amountToMinor(b.max_notional, scale) ?? '0')
    const im = checkInt(out, at('im_bps'), b.im_bps, 2, 10000, 'im_range')
    const mm = checkInt(out, at('mm_bps'), b.mm_bps, 1, 9999, 'mm_range')
    if (im !== null && mm !== null && mm >= im) out.push({ field: at('mm_bps'), code: 'mm_below_im' })
    if (prev !== null) {
      if (notional !== null && notional <= prev.notional) out.push({ field: at('max_notional'), code: 'bracket_order' })
      if (im !== null && im < prev.im) out.push({ field: at('im_bps'), code: 'rate_fall' })
      if (mm !== null && mm < prev.mm) out.push({ field: at('mm_bps'), code: 'rate_fall' })
    }
    // 上一档有读不出的值时不拿它比较（它自己已经报错）
    prev = notional !== null && im !== null && mm !== null ? { notional, im, mm } : null
  })
  checkInt(out, 'maker_fee_bps', r.maker_fee_bps, 0, 1000, 'fee_range')
  checkInt(out, 'taker_fee_bps', r.taker_fee_bps, 0, 1000, 'fee_range')
  const band = checkInt(out, 'protection_band_bps', r.protection_band_bps, 1, 9999, 'protection_range')
  checkInt(out, 'liquidation_fee_bps', r.liquidation_fee_bps, 0, 1000, 'fee_range')
  const limit = checkInt(out, 'limit_band_bps', r.limit_band_bps, 0, 9999, 'limit_band_range')
  if (limit !== null && limit !== 0 && band !== null && limit < band) out.push({ field: 'limit_band_bps', code: 'limit_band_below_protection' })
  checkInt(out, 'max_open_orders', r.max_open_orders, 0, 65535, 'open_orders_range')
  if (r.max_order_notional !== '') {
    const c = checkAmountInput(r.max_order_notional, scale)
    if (c) out.push({ field: 'max_order_notional', code: c })
  }
  if (needsFunding(product)) checkFunding(out, r.funding, scale)
  return out
}

// 交给 extraCheck 的问题码（字符串）：'risk:<字段路径>:<码>'；ListFields 按字段路径取回
export const riskCodes = (p: Payload | undefined): string[] => checkRisk(riskOfPayload(p), scaleOfPayload(p), productOfPayload(p)).map((x) => `risk:${x.field}:${x.code}`)

// 请求体里的 risk；校验不过的项以 0 占位（提交按钮已被挡住）。
export function buildRisk(p: Payload | undefined): InstrumentRiskSection {
  const r = riskOfPayload(p)
  const scale = scaleOfPayload(p)
  const int = (text: string): number => smallInt(text) ?? 0
  const cap = r.max_order_notional === '' ? null : amountToMinor(r.max_order_notional, scale)
  return {
    brackets: r.brackets.map((b) => ({ max_notional: amountToMinor(b.max_notional, scale) ?? '0', im_bps: int(b.im_bps), mm_bps: int(b.mm_bps) })),
    maker_fee_bps: int(r.maker_fee_bps),
    taker_fee_bps: int(r.taker_fee_bps),
    protection_band_bps: int(r.protection_band_bps),
    liquidation_fee_bps: int(r.liquidation_fee_bps),
    limit_band_bps: int(r.limit_band_bps),
    max_open_orders: int(r.max_open_orders),
    ...(cap === null ? {} : { max_order_notional: cap }),
    ...(needsFunding(productOfPayload(p))
      ? { funding: { interval_ms: wideInt(r.funding.interval_ms) ?? 0, interest: signedInt(r.funding.interest) ?? 0, clamp_band: wideInt(r.funding.clamp_band) ?? 0, impact_margin_notional: amountToMinor(r.funding.impact_margin_notional, scale) ?? '0' } }
      : {}),
  }
}

// 一个可作预填来源的已上市合约
export interface RiskSource {
  symbol: string
  risk: InstrumentRiskSection
  // 它的结算资产精度（读不到为 null）
  scale: number | null
}

// 打开上币对话框时的 payload：按来源预填（没有来源就是空表单）。
export function listPayload(symbol: string, asset: string | null, targetScale: number | null, source: RiskSource | undefined, product: string | undefined = undefined): Record<string, unknown> {
  return {
    symbol,
    risk_product: product ?? '',
    risk_asset: asset ?? '',
    risk_scale: targetScale === null ? '' : String(targetScale),
    risk_source: source?.symbol ?? '',
    risk: source ? riskInputsOf(source.risk, source.scale, targetScale) : emptyRiskInputs(),
  }
}
