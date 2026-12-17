import type { SymbolRow } from '../../api/types.ts'
import { compareDecimal, signOf } from '../overview/decimal.ts'
import { hasControl } from './validate.ts'

// 价格与结算、资金、系统账户三页的表单校验（纯函数）。价量金额一律是字符串，不经 Number／parseFloat／parseInt／一元 +。
// 返回的码是 i18n 键的后缀（writeForm.errors.<码>）；null＝通过。精度以合约表为准，查不到时只做格式校验，精度交后端判。

const UNSIGNED = /^(0|[1-9][0-9]*)(?:\.([0-9]+))?$/
const SIGNED = /^-?(0|[1-9][0-9]*)(?:\.([0-9]+))?$/

function fracLen(s: string): number {
  const i = s.indexOf('.')
  return i < 0 ? 0 : s.length - i - 1
}

// 价格：正数、无符号、无前导零；小数位不超过合约价格精度（scale 为 null＝不知道精度）。
export function checkPrice(s: string, scale: number | null): string | null {
  if (s === '') return 'price_required'
  if (!UNSIGNED.test(s)) return 'amount_format'
  if (signOf(s) === 0) return 'price_positive'
  if (scale !== null && fracLen(s) > scale) return 'amount_scale'
  return null
}

// 金额：signed 时允许负号（调账、保险基金可正可负）；一律非零；小数位不超过资产精度（不知道则不判）。
export function checkAmount(s: string, scale: number | null, signed: boolean): string | null {
  if (s === '') return 'amount_required'
  if (!(signed ? SIGNED : UNSIGNED).test(s)) return signed ? 'amount_format' : 'amount_format_unsigned'
  if (signOf(s) === 0) return 'amount_nonzero'
  if (scale !== null && fracLen(s) > scale) return 'amount_scale'
  return null
}

// 手工平仓的合约号：十进制 ID（u32，不是符号），不得为 0。
export function checkCloseInstrument(s: string): string | null {
  if (s === '') return 'close_instrument_required'
  return /^[1-9][0-9]{0,9}$/.test(s) && BigInt(s) <= 4294967295n ? null : 'close_instrument_invalid'
}

export function positionMagnitude(held: string): string {
  return held.startsWith('-') ? held.slice(1) : held
}

// 手工平仓的数量："all" 或正的十进制。held 是读到的持仓数量（读不到为 null）：
// 有持仓时，精度取持仓数量的小数位、不得超过持仓；读不到就只做格式校验，精度与上限交风控判。
export function checkCloseQty(s: string, held: string | null): string | null {
  if (s === '') return 'close_qty_required'
  if (s === 'all') return null
  if (!UNSIGNED.test(s)) return 'close_qty_format'
  if (signOf(s) === 0) return 'close_qty_positive'
  if (held !== null) {
    if (fracLen(s) > fracLen(held)) return 'close_qty_scale'
    if (compareDecimal(s, positionMagnitude(held)) === 1) return 'close_qty_exceeds'
  }
  return null
}

export function checkAsset(s: string): string | null {
  if (s === '') return 'asset_required'
  return /^[A-Za-z0-9_]{1,16}$/.test(s) ? null : 'asset_format'
}

// 合约的价格精度；合约表读不到或没有这个合约时为 null。
export function priceScaleOf(instruments: readonly SymbolRow[], symbol: string): number | null {
  return instruments.find((i) => i.symbol === symbol)?.price_scale ?? null
}

// 资产精度：合约表只给出计价资产的精度；其余资产不猜，交后端判。
export function assetScaleOf(instruments: readonly SymbolRow[], asset: string): number | null {
  for (const i of instruments) if (i.quote_asset === asset && typeof i.quote_asset_scale === 'number') return i.quote_asset_scale
  return null
}

export function knownAssets(instruments: readonly SymbolRow[]): string[] {
  const set = new Set<string>()
  for (const i of instruments) {
    if (i.base_asset) set.add(i.base_asset)
    if (i.quote_asset) set.add(i.quote_asset)
  }
  return [...set].sort()
}

export function checkRequestId(s: string): string | null {
  if (s === '') return 'request_required'
  return Array.from(s).length > 128 || hasControl(s) ? 'request_invalid' : null
}

// 可选的账户号（资金请求结案）：空＝不限定；否则十进制正整数。
export function checkOptionalAccount(s: string): string | null {
  if (s === '') return null
  return /^[1-9][0-9]{0,18}$/.test(s) ? null : 'account_invalid'
}

// ---- 系统账户 ----
export const SYSACCT_KINDS = ['internal', 'insurance_fund', 'system'] as const

export interface SysAcctFields {
  kind: string
  purpose: string
  riskGroup: string
  label: string
  seq: string
}

export function checkSysAcct(f: SysAcctFields): string[] {
  const out: string[] = []
  if (!(SYSACCT_KINDS as readonly string[]).includes(f.kind)) out.push('kind_required')
  const p = f.purpose.trim()
  if (p === '') out.push('purpose_required')
  else if (p.length > 32) out.push('purpose_long')
  if (f.riskGroup === '') out.push('risk_group_required')
  else if (!/^[1-9][0-9]{0,4}$/.test(f.riskGroup) || BigInt(f.riskGroup) > 65535n) out.push('risk_group_invalid')
  const l = f.label.trim()
  if (l === '') out.push('label_required')
  else if (l.length > 64) out.push('label_long')
  if (!/^[1-9][0-9]{0,5}$/.test(f.seq)) out.push('seq_invalid')
  return out
}

// 128 位非密码学摘要（cyrb128）：只为生成确定性的幂等键前缀，不做安全用途。
function hash128(text: string): string {
  let h1 = 1779033703
  let h2 = 3144134277
  let h3 = 1013904242
  let h4 = 2773480762
  for (const b of new TextEncoder().encode(text)) {
    h1 = h2 ^ Math.imul(h1 ^ b, 597399067)
    h2 = h3 ^ Math.imul(h2 ^ b, 2869860233)
    h3 = h4 ^ Math.imul(h3 ^ b, 951274213)
    h4 = h1 ^ Math.imul(h4 ^ b, 2716044179)
  }
  h1 = Math.imul(h3 ^ (h1 >>> 18), 597399067)
  h2 = Math.imul(h4 ^ (h2 >>> 22), 2869860233)
  h3 = Math.imul(h1 ^ (h3 >>> 17), 951274213)
  h4 = Math.imul(h2 ^ (h4 >>> 19), 2716044179)
  h1 ^= h2 ^ h3 ^ h4
  h2 ^= h1
  h3 ^= h1
  h4 ^= h1
  return [h1, h2, h3, h4].map((x) => (x >>> 0).toString(16).padStart(8, '0')).join('')
}

// 确定性幂等键（admin-web.md §9）：hash(kind, purpose, risk_group, label) 的前缀＋显式序号。
// 刷新、换浏览器、重发都落在同一个开户操作号；只有操作员明确要「再开一个相同字段的账户」才递增序号。总长不超过 64 字节。
export function sysAcctKey(f: SysAcctFields): string {
  const h = hash128([f.kind, f.purpose.trim(), f.riskGroup, f.label.trim()].join('\u0000'))
  return `sysacct-${h}-${f.seq}`
}
