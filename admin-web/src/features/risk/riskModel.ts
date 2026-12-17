// 保险基金权益：后端给的是「该资产精度下的原始整数」十进制字符串，要按 scale 插小数点（纯字符串，不经 Number）。
// 不是规范整数、或 scale 不是非负整数时返回 null（页面显示「—」，不猜）。
export function rawToDecimal(raw: unknown, scale: unknown): string | null {
  if (typeof raw !== 'string' || !/^-?\d+$/.test(raw)) return null
  if (typeof scale !== 'number' || !Number.isInteger(scale) || scale < 0) return null
  const neg = raw.startsWith('-')
  const digits = (neg ? raw.slice(1) : raw).replace(/^0+(?=\d)/, '')
  if (scale === 0) return `${neg && digits !== '0' ? '-' : ''}${digits}`
  const padded = digits.padStart(scale + 1, '0')
  const int = padded.slice(0, padded.length - scale)
  const frac = padded.slice(padded.length - scale)
  return `${neg && /[1-9]/.test(digits) ? '-' : ''}${int}.${frac}`
}
