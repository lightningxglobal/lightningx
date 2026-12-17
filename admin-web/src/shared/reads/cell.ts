import { groupDigits } from '../../features/overview/decimal.ts'
import { rawToDecimal } from '../../features/risk/riskModel.ts'

// 读口的行是下游原样的 JSON：单元格一律按字符串展示，不做数值运算（不经 Number）。
export type Row = Record<string, unknown>

export function cellText(v: unknown): string {
  if (v === undefined || v === null || v === '') return '—'
  if (typeof v === 'string') return v
  if (typeof v === 'boolean') return v ? 'true' : 'false'
  if (typeof v === 'number') return String(v)
  return JSON.stringify(v)
}

// 整数串＋精度 → 小数串（再加千分位）；精度缺失、不是整数串（已经是小数）时原样显示，不猜。
export function scaledText(raw: unknown, scale: unknown): string {
  const plain = cellText(raw)
  if (typeof raw !== 'string') return plain
  const s = typeof scale === 'string' && /^\d{1,2}$/.test(scale) ? scaleOf(scale) : scale
  const d = rawToDecimal(raw, s)
  return d === null ? plain : (groupDigits(d) ?? d)
}

// 1–2 位十进制串 → 数（精度是小数位个数，不是价量）。
function scaleOf(s: string): number {
  let n = 0
  for (const ch of s) n = n * 10 + (ch.charCodeAt(0) - 48)
  return n
}

// 契约里「合约 0＝全仓池」。
export const isCrossPool = (v: unknown): boolean => v === '0' || v === 0
