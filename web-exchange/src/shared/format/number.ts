// 数字的显示（规划 6.5、6.8、7.5）。全部在十进制字符串与 bigint 上算，不经过 number。
// 价格、数量、金额的数字格式不随语言变（小数点「.」、千分位「,」固定）；随语言变的只有大数的缩写单位。
import { i18n } from '../i18n'
import { formatFixed } from './fixed'

/** 给十进制字符串的整数部分加千分位：'-1234567.50' → '-1,234,567.50'。小数部分原样保留。 */
export function groupThousands(decimal: string): string {
  const neg = decimal.startsWith('-')
  const body = neg ? decimal.slice(1) : decimal
  const dot = body.indexOf('.')
  const int = dot < 0 ? body : body.slice(0, dot)
  const frac = dot < 0 ? '' : body.slice(dot)
  return `${neg ? '-' : ''}${int.replace(/\B(?=(\d{3})+(?!\d))/g, ',')}${frac}`
}

/** 金额：按资产的小数位显示并带千分位。 */
export function formatAmount(value: bigint, scale: number): string {
  return groupThousands(formatFixed(value, scale))
}

/** 把小数位从 from 截到 to（to ≤ from，向零截断，不四舍五入——余额宁可少显示也不多显示）。 */
export function truncateScale(value: bigint, from: number, to: number): bigint {
  if (to >= from) return value * 10n ** BigInt(to - from)
  return value / 10n ** BigInt(from - to)
}

/** 正数参考价只在显示时按合约价格精度四舍五入。 */
export function formatReferencePrice(price: { value: bigint; scale: number }, priceScale: number): string {
  const { value, scale } = price
  if (scale <= priceScale) return formatFixed(truncateScale(value, scale, priceScale), priceScale)
  const divisor = 10n ** BigInt(scale - priceScale)
  return formatFixed((value + divisor / 2n) / divisor, priceScale)
}

interface CompactUnit { power: bigint; suffix: string }

/** 语言包里的缩写单位：`10 的几次方:后缀`，从大到小（中文「8:億,4:萬」，英文「9:B,6:M,3:K」）。 */
export function parseCompactUnits(spec: string): CompactUnit[] {
  return spec.split(',').map((item) => {
    const [digits = '', suffix = ''] = item.split(':')
    if (!/^\d{1,2}$/.test(digits) || suffix === '') throw new Error(`bad compact unit: ${item}`)
    return { power: 10n ** BigInt(digits), suffix }
  })
}

/**
 * 大数缩写（成交量这类）：'1.23M'、'123.45萬'。保留 2 位小数，向零截断；不够最小单位的原样带千分位。
 * 缩写处要在悬停时给全值（Tooltip + formatAmount）。
 */
export function formatCompact(value: bigint, scale: number, unitsSpec: string = i18n.t('format.compactUnits')): string {
  const neg = value < 0n
  const abs = neg ? -value : value
  const one = 10n ** BigInt(scale)
  for (const u of parseCompactUnits(unitsSpec)) {
    if (abs >= u.power * one) {
      const hundredths = (abs * 100n) / (u.power * one)
      return `${neg ? '-' : ''}${groupThousands(formatFixed(hundredths, 2))}${u.suffix}`
    }
  }
  return groupThousands(formatFixed(truncateScale(value, scale, Math.min(scale, 2)), Math.min(scale, 2)))
}

/** 比例（如 0.0125）显示成百分数 '1.25%'：ratio 是按 scale 放大的整数；保留 digits 位小数，向零截断。 */
export function formatPercent(ratio: bigint, scale: number, digits = 2): string {
  return `${formatFixed(truncateScale(ratio * 100n, scale, digits), digits)}%`
}
