// 「修改合约参数」表单的纯函数：白名单字段、当前值、输入、差异预览、校验、请求体。规则与后端 internal/adminapi/catalogpkg/update.go 一致（后端仍会再判一遍，这里只是预览）。
// 价量一律十进制字符串，比较用放大到 18 位小数的 BigInt（不经 Number／parseFloat）；TIF 掩码用查表换成整数（也不经 Number）。
// 错误码同时是后端的拒绝原因词（tick_not_refinement 等）或本地格式问题码；i18n 键：instruments.catalog.update.err.<码>。

import type { CatalogItem, QtyRule } from './catalogModel.ts'
import { checkDecimal } from './listForm.ts'

export const UPDATABLE_STATUSES = ['registered', 'listed'] as const

export type UpdateKey = 'tick_size' | 'min_price' | 'max_price' | 'limit_tifs' | 'market_tifs' | 'limit.step' | 'limit.min' | 'limit.max' | 'market.step' | 'market.min' | 'market.max'
type Rule = 'finer' | 'lower' | 'raise' | 'minQty' | 'any' | 'tif'

export interface UpdateFieldDef {
  key: UpdateKey
  rule: Rule
  scale: 'price' | 'qty' | 'tif'
  // TIF 掩码上限（limit 15、market 3）
  tifMax?: number
}

export const UPDATE_FIELDS: readonly UpdateFieldDef[] = [
  { key: 'tick_size', rule: 'finer', scale: 'price' },
  { key: 'min_price', rule: 'lower', scale: 'price' },
  { key: 'max_price', rule: 'raise', scale: 'price' },
  { key: 'limit_tifs', rule: 'tif', scale: 'tif', tifMax: 15 },
  { key: 'market_tifs', rule: 'tif', scale: 'tif', tifMax: 3 },
  { key: 'limit.step', rule: 'finer', scale: 'qty' },
  { key: 'limit.min', rule: 'minQty', scale: 'qty' },
  { key: 'limit.max', rule: 'any', scale: 'qty' },
  { key: 'market.step', rule: 'finer', scale: 'qty' },
  { key: 'market.min', rule: 'minQty', scale: 'qty' },
  { key: 'market.max', rule: 'any', scale: 'qty' },
]

// 打开对话框时冻结的「当前值」快照（来自目录行，对话框存活期间不变，base_revision 与它同源）。
export interface UpdateCurrent {
  symbol: string
  status: string
  revision: string
  priceScale: number
  qtyScale: number
  tick: string
  minPrice: string
  maxPrice: string
  limitTifs: number
  marketTifs: number
  limit: QtyRule
  market: QtyRule
}

// 修改按钮的状态：hidden＝状态不可改（只有 registered、listed 可改）；missing＝目录没给出修改所需的字段；ok。
export type UpdatableState = 'ok' | 'hidden' | 'missing'

export function updatableState(item: CatalogItem): UpdatableState {
  if (!(UPDATABLE_STATUSES as readonly string[]).includes(item.status)) return 'hidden'
  return currentOf(item) === null ? 'missing' : 'ok'
}

export function currentOf(item: CatalogItem): UpdateCurrent | null {
  if (item.revision === undefined || item.priceScale === undefined || item.qtyScale === undefined || item.tick === undefined) return null
  if (item.minPrice === undefined || item.maxPrice === undefined || item.limitTifs === undefined || item.marketTifs === undefined) return null
  if (item.limit === undefined || item.market === undefined) return null
  return {
    symbol: item.symbol,
    status: item.status,
    revision: item.revision,
    priceScale: item.priceScale,
    qtyScale: item.qtyScale,
    tick: item.tick,
    minPrice: item.minPrice,
    maxPrice: item.maxPrice,
    limitTifs: item.limitTifs,
    marketTifs: item.marketTifs,
    limit: { ...item.limit },
    market: { ...item.market },
  }
}

export function currentValue(c: UpdateCurrent, key: UpdateKey): string {
  switch (key) {
    case 'tick_size':
      return c.tick
    case 'min_price':
      return c.minPrice
    case 'max_price':
      return c.maxPrice
    case 'limit_tifs':
      return String(c.limitTifs)
    case 'market_tifs':
      return String(c.marketTifs)
    default: {
      const [side, f] = key.split('.') as ['limit' | 'market', 'step' | 'min' | 'max']
      return c[side][f]
    }
  }
}

// 放大到 18 位小数的整数（只接受 checkDecimal 已放行的格式）
function scaled(v: string): bigint {
  const [whole = '0', frac = ''] = v.split('.')
  return BigInt(whole + frac.padEnd(18, '0'))
}

export type FieldStatus = 'empty' | 'unchanged' | 'changed' | 'invalid'
export interface FieldState {
  key: UpdateKey
  current: string
  input: string
  status: FieldStatus
  // status 为 invalid 时的错误码
  error?: string
  // 只对 TIF：新掩码去掉了当前允许的某些 TIF（不影响已挂的委托，提示操作员）
  tifRemoved?: boolean
}

// TIF 掩码文本 '1'..'15' → 整数（查表，不经 Number）；其他 → null
const TIF_TEXTS = Array.from({ length: 16 }, (_, i) => String(i))
export function tifOf(text: string): number | null {
  const i = TIF_TEXTS.indexOf(text)
  return i < 1 ? null : i
}

function stateOf(c: UpdateCurrent, def: UpdateFieldDef, raw: string | undefined): FieldState {
  const input = (raw ?? '').trim()
  const current = currentValue(c, def.key)
  const base = { key: def.key, current, input }
  if (input === '') return { ...base, status: 'empty' }
  if (def.rule === 'tif') {
    const next = tifOf(input)
    if (next === null || next > (def.tifMax ?? 15)) return { ...base, status: 'invalid', error: 'tifs_range' }
    const cur = tifOf(current) ?? 0
    if (next === cur) return { ...base, status: 'unchanged' }
    return { ...base, status: 'changed', ...(cur & ~next ? { tifRemoved: true } : {}) }
  }
  const digits = def.scale === 'price' ? c.priceScale : c.qtyScale
  const code = checkDecimal('x', input, digits)
  if (code !== null) return { ...base, status: 'invalid', error: code.slice(2) }
  const next = scaled(input)
  const cur = scaled(current)
  if (next === cur) return { ...base, status: 'unchanged' }
  let bad: string | null = null
  switch (def.rule) {
    case 'finer':
      if (next > cur || cur % next !== 0n) bad = def.key === 'tick_size' ? 'tick_not_refinement' : 'step_not_refinement'
      break
    case 'lower':
      if (next > cur) bad = 'price_band_narrowed'
      break
    case 'raise':
      if (next < cur) bad = 'price_band_narrowed'
      break
    case 'minQty':
      if (next > cur && c.status !== 'registered') bad = 'min_qty_raised'
      break
    default:
      break
  }
  return bad === null ? { ...base, status: 'changed' } : { ...base, status: 'invalid', error: bad }
}

export function fieldStates(c: UpdateCurrent, inputs: Readonly<Record<string, string>>): FieldState[] {
  return UPDATE_FIELDS.map((d) => stateOf(c, d, inputs[d.key]))
}

export interface UpdateChanges {
  tick_size?: string
  min_price?: string
  max_price?: string
  limit_tifs?: number
  market_tifs?: number
  limit?: { step?: string; min?: string; max?: string }
  market?: { step?: string; min?: string; max?: string }
}

// 请求体里的 changes：只带「已变」的字段（空与未变不发；无效的也不发，提交按钮已被挡住）。
export function buildChanges(states: readonly FieldState[]): UpdateChanges {
  const out: UpdateChanges = {}
  for (const s of states) {
    if (s.status !== 'changed') continue
    const v = s.input
    switch (s.key) {
      case 'tick_size':
      case 'min_price':
      case 'max_price':
        out[s.key] = v
        break
      case 'limit_tifs':
      case 'market_tifs':
        out[s.key] = tifOf(v) ?? 0
        break
      default: {
        const [side, f] = s.key.split('.') as ['limit' | 'market', 'step' | 'min' | 'max']
        out[side] = { ...out[side], [f]: v }
      }
    }
  }
  return out
}

// 对话框存放表单的 payload 形状：symbol／revision 是字符串（confirmWord 与 base_revision 用），cur 是冻结的当前值，in 是各字段输入。
export function updatePayload(c: UpdateCurrent, trading: string | null): Record<string, unknown> {
  return { symbol: c.symbol, revision: c.revision, cur: c, in: {}, trading: trading ?? '' }
}

const isCur = (v: unknown): v is UpdateCurrent => typeof v === 'object' && v !== null && typeof (v as UpdateCurrent).symbol === 'string' && typeof (v as UpdateCurrent).limit === 'object'

export function statesOfPayload(p: Record<string, unknown>): FieldState[] {
  const cur = p['cur']
  if (!isCur(cur)) return []
  const inp = p['in']
  return fieldStates(cur, typeof inp === 'object' && inp !== null ? (inp as Record<string, string>) : {})
}

export function checkUpdatePayload(p: Record<string, unknown>): string[] {
  const st = statesOfPayload(p)
  if (st.length === 0) return ['update_no_change']
  const out: string[] = []
  if (st.some((s) => s.status === 'invalid')) out.push('update_field_errors')
  if (!st.some((s) => s.status === 'changed')) out.push('update_no_change')
  return out
}
