// 时间显示一律用 Intl 按当前语言；不是时间的字符串（序号、编号）不要经过这里。

export function formatClock(ms: number, locale: string): string {
  return new Intl.DateTimeFormat(locale, { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' }).format(new Date(ms))
}

// 后台给的 RFC 3339 时刻；解析不了就原样返回，不编造。
export function formatInstant(iso: string, locale: string): string {
  const t = Date.parse(iso)
  if (!Number.isFinite(t)) return iso
  return new Intl.DateTimeFormat(locale, {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hourCycle: 'h23',
  }).format(new Date(t))
}

// 运维探测和下载取证统一使用明确的 UTC 日期与时间。
export function formatUtcInstant(value: string | number | null | undefined): string | null {
  if (value == null) return null
  if (typeof value === 'string' && !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/.test(value)) return null
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return null
  return date.toISOString().slice(0, 19).replace('T', ' ') + ' UTC'
}

// datetime-local 的值（本地时间）→ RFC 3339 UTC 毫秒串；全程是字符串，不转数。
export function localTimeToIso(v: string): string | null | undefined {
  if (v === '') return undefined
  const d = new Date(v)
  return Number.isNaN(d.getTime()) ? null : d.toISOString()
}
