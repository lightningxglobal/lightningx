// 本包的显示与导出小工具：Dec（缩放整数 + 线上的小数位数）→ 文字。全程 bigint，不经过 number。
import type { Dec } from '../../api/accountRead'
import { formatFixed } from '../../shared/format/fixed'
import { formatAmount, truncateScale } from '../../shared/format/number'
import { usePref } from '../../shared/prefs/prefs'

/** 定宽、不加千分位：价格、数量，以及导出文件里的所有数字。 */
export const plain = (d: Dec): string => formatFixed(d.value, d.scale)

/** 金额：按它自带的位数显示并带千分位。 */
export const amount = (d: Dec): string => formatAmount(d.value, d.scale)

/** 价格 × 数量 = 成交额（位数是两者之和）；显示时向零截到 2 位。 */
export const notional = (price: Dec, qty: Dec): Dec => ({ value: price.value * qty.value, scale: price.scale + qty.scale })
export const amountAt = (d: Dec, scale: number): string => formatAmount(truncateScale(d.value, d.scale, scale), scale)

export const MASK = '••••••'

/** 「隐藏金额」偏好：开了之后总览页的金额都显示成圆点。 */
export function useAmountMask(): { hidden: boolean } {
  return { hidden: usePref('hideAmounts') === true }
}
