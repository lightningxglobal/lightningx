import { formatFixed, parseDecimalInput, type DecimalError } from '../../shared/format/fixed'
import type { MarketOrderRules } from '../../api/riskParams'
import type { OrderType, Side, SymbolInfo, TimeInForce } from '../../api/types'

/** 校验通过后的下单内容：价量已是按合约精度放大的整数。 */
export interface OrderSpec {
  side: Side
  type: OrderType
  tif: TimeInForce
  price: bigint | null
  qty: bigint
}

export interface OrderForm {
  side: Side
  type: OrderType
  tif: TimeInForce
  price: string
  qty: string
}

/** 一条校验错误：trade 命名空间里的文案键加插值参数，显示时再取词（界面语言可切换）。 */
export type FieldError =
  | { key: 'validate.priceEmpty' | 'validate.priceFormat' | 'validate.priceTooLarge' | 'validate.pricePositive' | 'validate.qtyEmpty' | 'validate.qtyFormat' | 'validate.qtyTooLarge' }
  | { key: 'validate.priceDecimals' | 'validate.qtyDecimals'; scale: string }
  | { key: 'validate.priceTick'; tick: string }
  | { key: 'validate.qtyMin'; min: string }
  | { key: 'validate.qtyMax'; max: string }
  | { key: 'validate.marketUnavailable' }
  | { key: 'validate.qtyStep'; step: string }

export interface FormErrors {
  price?: FieldError
  qty?: FieldError
}

export type ValidationResult =
  | { ok: true; spec: OrderSpec }
  | { ok: false; errors: FormErrors }

const decimalError = (field: 'price' | 'qty', scale: number, e: DecimalError): FieldError => {
  switch (e) {
    case 'EMPTY':
      return { key: `validate.${field}Empty` }
    case 'FORMAT':
      return { key: `validate.${field}Format` }
    case 'TOO_MANY_DECIMALS':
      return { key: `validate.${field}Decimals`, scale: String(scale) }
    case 'TOO_LARGE':
      return { key: `validate.${field}TooLarge` }
  }
}

/** 按所选委托类型的合约价格和数量档位校验；全部在整数域内比较，不碰浮点。 */
export function validateOrder(form: OrderForm, sym: SymbolInfo, marketRules?: MarketOrderRules, depthProtected = false): ValidationResult {
  if (form.type === 'ORDER_TYPE_MARKET' && marketRules === undefined && !depthProtected) {
    return { ok: false, errors: { qty: { key: 'validate.marketUnavailable' } } }
  }
  const errors: FormErrors = {}
  let price: bigint | null = null
  let qty = 0n

  if (form.type === 'ORDER_TYPE_LIMIT') {
    const p = parseDecimalInput(form.price, sym.priceScale)
    if (!p.ok) errors.price = decimalError('price', sym.priceScale, p.error)
    else if (p.value <= 0n) errors.price = { key: 'validate.pricePositive' }
    else if (p.value % sym.tickSize !== 0n)
      errors.price = { key: 'validate.priceTick', tick: formatFixed(sym.tickSize, sym.priceScale) }
    else price = p.value
  }

  const min = marketRules?.minQty.value ?? sym.minQty
  const step = marketRules?.qtyStep.value ?? sym.stepSize
  const max = marketRules?.maxQty.value
  const q = parseDecimalInput(form.qty, sym.qtyScale)
  if (!q.ok) errors.qty = decimalError('qty', sym.qtyScale, q.error)
  else if (q.value < min) errors.qty = { key: 'validate.qtyMin', min: formatFixed(min, sym.qtyScale) }
  else if (max !== undefined && q.value > max) errors.qty = { key: 'validate.qtyMax', max: formatFixed(max, sym.qtyScale) }
  else if (q.value % step !== 0n)
    errors.qty = { key: 'validate.qtyStep', step: formatFixed(step, sym.qtyScale) }
  else qty = q.value

  if (errors.price !== undefined || errors.qty !== undefined) return { ok: false, errors }
  return { ok: true, spec: { side: form.side, type: form.type, tif: form.type === 'ORDER_TYPE_MARKET' ? 'TIME_IN_FORCE_IOC' : form.tif, price, qty } }
}
