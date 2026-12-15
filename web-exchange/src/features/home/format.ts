// 首页的金额文字：按它自带的小数位显示并带千分位，不经过 number。
import type { Dec } from '../../api/accountRead'
import { formatAmount } from '../../shared/format/number'

export const amountText = (d: Dec): string => formatAmount(d.value, d.scale)
