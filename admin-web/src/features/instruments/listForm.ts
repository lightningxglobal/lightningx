// 登记（原上币表单）／下币表单的纯函数：字段清单、默认值、校验。价量字段一律是十进制字符串，不经 Number／parseFloat／parseInt／一元 +；
// scale 用查表（'0'..'18' → 整数）换成请求体里的整数，也不经 Number。规则与后端 internal/adminapi/catalog.go 一致（后端仍会再判一遍）。
// 返回的码是 i18n 键的后缀（writeForm.errors.<码>）。

export const PRODUCTS = ['PERPETUAL', 'FUTURE'] as const
export const PAYOFFS = ['LINEAR', 'INVERSE'] as const
export const QTY_UNITS = ['BASE_ASSET', 'CONTRACT'] as const
export const ASSET_FIELDS = ['base_asset', 'quote_asset', 'settle_asset'] as const
// 下币步骤：封闭集合（与后端 catalogpkg 一致）。delisting＝下币登记（只对已上币），delisted＝完成摘牌（只对下币中）。
export const DELIST_MODES = ['delisting', 'delisted'] as const
export type DelistMode = (typeof DELIST_MODES)[number]
// 价量字段：名字 → 用哪个 scale 限小数位（contract_size 固定 18）
export const DECIMAL_FIELDS = [
  { name: 'tick_size', scale: 'price_scale' },
  { name: 'step_size', scale: 'qty_scale' },
  { name: 'min_qty', scale: 'qty_scale' },
  { name: 'max_qty_limit', scale: 'qty_scale' },
  { name: 'max_qty_market', scale: 'qty_scale' },
] as const

const SCALE_TEXTS = Array.from({ length: 19 }, (_, i) => String(i))
// 与合约目录的规则一致（internal/contract/instrument symbolCode）：大写字母开头，仅大写字母、数字、下划线、连字符，最长 64。
const SYMBOL = /^[A-Z][A-Z0-9_-]{0,63}$/
const ASSET = /^[A-Z0-9][A-Z0-9_]{0,15}$/
const DECIMAL = /^(0|[1-9][0-9]{0,29})(\.[0-9]{1,18})?$/

export type Payload = Record<string, unknown>
const s = (p: Payload, k: string): string => (typeof p[k] === 'string' ? (p[k] as string) : '')

// '0'..'18' → 整数；其他 → null（不经 Number）
export function scaleOf(text: string): number | null {
  const i = SCALE_TEXTS.indexOf(text)
  return i < 0 ? null : i
}

// 撮合实例号：1–65535 的十进制整数（不带前导零）。不经 Number／parseInt：文本逐位累加，只用于这一个小整数。
const INSTANCE = /^[1-9][0-9]{0,4}$/
const DIGITS = '0123456789'
export function instanceOf(text: string): number | null {
  if (!INSTANCE.test(text)) return null
  let n = 0
  for (const ch of text) n = n * 10 + DIGITS.indexOf(ch)
  return n <= 65535 ? n : null
}

export function emptyListPayload(): Payload {
  return { matcher_instance: '', symbol: '', product: 'PERPETUAL', payoff: 'LINEAR', base_asset: '', quote_asset: '', settle_asset: '', price_scale: '', qty_scale: '', qty_unit: 'BASE_ASSET', tick_size: '', step_size: '', min_qty: '', max_qty_limit: '', max_qty_market: '', contract_size: '' }
}

// 十进制字符串：必填、格式、大于 0、小数位不超过 scale（scale 为 null 时只判格式，scale 本身另报）。
export function checkDecimal(name: string, v: string, scale: number | null): string | null {
  if (v === '') return `${name}_required`
  if (!DECIMAL.test(v)) return `${name}_invalid`
  const [whole = '', frac = ''] = v.split('.')
  if (!/[1-9]/.test(whole + frac)) return `${name}_positive`
  if (scale !== null && frac.length > scale) return `${name}_scale`
  return null
}

export function checkSymbol(v: string): string | null {
  if (v === '') return 'symbol_required'
  return SYMBOL.test(v) ? null : 'symbol_invalid'
}

export function checkListPayload(p: Payload, assetCodes?: readonly string[]): string[] {
  const out: string[] = []
  const push = (c: string | null) => {
    if (c) out.push(c)
  }
  push(checkSymbol(s(p, 'symbol')))
  push(s(p, 'matcher_instance') === '' ? 'matcher_instance_required' : instanceOf(s(p, 'matcher_instance')) === null ? 'matcher_instance_invalid' : null)
  for (const k of ASSET_FIELDS) {
    const code = s(p, k)
    if (code === '') out.push(`${k}_required`)
    else if (!ASSET.test(code)) out.push(`${k}_invalid`)
    else if (assetCodes && !assetCodes.includes(code)) out.push(`${k}_unregistered`)
  }
  const ps = scaleOf(s(p, 'price_scale'))
  const qs = scaleOf(s(p, 'qty_scale'))
  for (const k of ['price_scale', 'qty_scale']) push(s(p, k) === '' ? `${k}_required` : scaleOf(s(p, k)) === null ? `${k}_invalid` : null)
  for (const f of DECIMAL_FIELDS) push(checkDecimal(f.name, s(p, f.name), f.scale === 'price_scale' ? ps : qs))
  if (s(p, 'qty_unit') === 'CONTRACT') push(checkDecimal('contract_size', s(p, 'contract_size'), 18))
  return out
}

// 请求体里的 instrument；校验不过时 scale 以 0 占位（提交按钮已被挡住）。
export function buildInstrument(p: Payload): Record<string, unknown> {
  const unit = s(p, 'qty_unit')
  return {
    matcher_instance: instanceOf(s(p, 'matcher_instance')) ?? 0,
    symbol: s(p, 'symbol'),
    product: s(p, 'product'),
    payoff: s(p, 'payoff'),
    base_asset: s(p, 'base_asset'),
    quote_asset: s(p, 'quote_asset'),
    settle_asset: s(p, 'settle_asset'),
    price_scale: scaleOf(s(p, 'price_scale')) ?? 0,
    qty_scale: scaleOf(s(p, 'qty_scale')) ?? 0,
    qty_unit: unit,
    tick_size: s(p, 'tick_size'),
    step_size: s(p, 'step_size'),
    min_qty: s(p, 'min_qty'),
    max_qty_limit: s(p, 'max_qty_limit'),
    max_qty_market: s(p, 'max_qty_market'),
    ...(unit === 'CONTRACT' ? { contract_size: s(p, 'contract_size') } : {}),
  }
}

export function checkDelistPayload(p: Payload): string[] {
  const out: string[] = []
  const sym = checkSymbol(s(p, 'symbol'))
  if (sym) out.push(sym)
  const m = s(p, 'mode')
  if (m === '') out.push('mode_required')
  else if (!(DELIST_MODES as readonly string[]).includes(m)) out.push('mode_invalid')
  return out
}
