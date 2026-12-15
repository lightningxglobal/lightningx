// 下单区的估算：全部在 bigint 定点域里算，不经过 number（规划 7.5）。口径见规划 6.7「快捷档与预估」。
import type { Dec } from '../../api/accountRead'
import type { RiskBracket } from '../../api/riskParams'

const pow10 = (n: number): bigint => 10n ** BigInt(n)

/** 订单价值 = 价格 × 数量，结果落在价格的小数位上（向下取整）。 */
export function orderValue(price: bigint, qty: bigint, qtyScale: number): bigint {
  return (price * qty) / pow10(qtyScale)
}

/** 预估占用保证金 = 订单价值 ÷ 杠杆，向上取整（宁可多估）。 */
export function estimateMargin(value: bigint, leverage: bigint): bigint {
  return (value + leverage - 1n) / leverage
}

/** 把线上的十进制数换成指定小数位的整数（向零截断）。 */
export function rescale(d: Dec, scale: number): bigint {
  return scale >= d.scale ? d.value * pow10(scale - d.scale) : d.value / pow10(d.scale - scale)
}

/** 所选杠杆下允许的名义额上限：杠杆不高于该档最高杠杆的各档里，名义额上限最大的那一档。没有这样的档返回 null（跳过这项上限）。 */
export function bracketCap(brackets: readonly RiskBracket[], leverage: bigint): Dec | null {
  let best: Dec | null = null
  for (const b of brackets) {
    if (BigInt(b.maxLeverage) < leverage) continue
    if (best === null || rescale(b.notionalUpTo, Math.max(best.scale, b.notionalUpTo.scale)) > rescale(best, Math.max(best.scale, b.notionalUpTo.scale))) best = b.notionalUpTo
  }
  return best
}

/** 名义额上限折成最多能下的数量（向下取整）：limit ÷ price。 */
function qtyForNotional(limit: Dec, price: bigint, priceScale: number, qtyScale: number): bigint {
  return (limit.value * pow10(priceScale + qtyScale)) / (price * pow10(limit.scale))
}

const floorToStep = (qty: bigint, step: bigint): bigint => qty - (qty % step)

export interface QuickQtyInput {
  /** 可用（risk[].free）。 */
  free: Dec
  leverage: bigint
  /** 25、50、75、100。 */
  pct: bigint
  price: bigint
  priceScale: number
  qtyScale: number
  step: bigint
  /** 单笔名义额上限；null 没有这项上限。 */
  maxOrderNotional: Dec | null
  /** 杠杆档位上限（bracketCap 的结果）；null 没有这项上限。 */
  leverageCap: Dec | null
  /** 合约的单笔数量上限（max_qty_limit，数量精度下的整数）；null 或 0 没有这项上限。 */
  maxQty: bigint | null
}

/** 数量 = 可用 × 杠杆 × 百分比 ÷ 委托价，按步长向下取整，并不超过单笔数量上限、单笔名义额与杠杆档位上限。 */
export function quickQty(i: QuickQtyInput): bigint {
  if (i.price <= 0n || i.step <= 0n || i.leverage <= 0n) return 0n
  let qty = (i.free.value * i.leverage * i.pct * pow10(i.priceScale + i.qtyScale)) / (100n * i.price * pow10(i.free.scale))
  for (const cap of [i.maxOrderNotional, i.leverageCap]) {
    if (cap !== null) {
      const limit = qtyForNotional(cap, i.price, i.priceScale, i.qtyScale)
      if (limit < qty) qty = limit
    }
  }
  if (i.maxQty !== null && i.maxQty > 0n && i.maxQty < qty) qty = i.maxQty
  const out = floorToStep(qty, i.step)
  return out > 0n ? out : 0n
}

/** 只减仓时：按持仓数量（绝对值）的百分比，按步长向下取整。 */
export function reduceOnlyQty(net: Dec, pct: bigint, qtyScale: number, step: bigint): bigint {
  const size = rescale({ value: net.value < 0n ? -net.value : net.value, scale: net.scale }, qtyScale)
  const out = floorToStep((size * pct) / 100n, step)
  return out > 0n ? out : 0n
}
