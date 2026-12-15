// 时间的显示（规划 6.7）：按用户本地时区显示并标明时区，悬停给出 UTC 时间。
//
// 这个文件是 eslint「禁止 Number()」守卫的第二处豁免（另一处是图表的 chartValue.ts）：纪元毫秒不是价量，
// 一定小于 2^53，而 Date 只收 number。豁免只在这一个文件；价格、数量、金额仍然不许经过 number。

const pad = (n: bigint | number, w: number) => n.toString().padStart(w, '0')

/** 纳秒时间戳 -> "HH:MM:SS.ffffff"（UTC）。纯 bigint 运算。 */
export function formatTimeUtc(tsNs: bigint): string {
  const secs = tsNs / 1_000_000_000n
  const micros = (tsNs % 1_000_000_000n) / 1000n
  return `${pad((secs / 3600n) % 24n, 2)}:${pad((secs / 60n) % 60n, 2)}:${pad(secs % 60n, 2)}.${pad(micros, 6)}`
}

/** 纳秒时间戳 -> Date（毫秒以下截掉）。 */
export function dateFromNs(tsNs: bigint): Date {
  return new Date(Number(tsNs / 1_000_000n))
}

/** "YYYY-MM-DD HH:MM:SS"：数字写法固定、定宽（表格里同列对齐），两种语言下相同。 */
function stamp(y: number, mo: number, d: number, h: number, mi: number, s: number): string {
  return `${pad(y, 4)}-${pad(mo, 2)}-${pad(d, 2)} ${pad(h, 2)}:${pad(mi, 2)}:${pad(s, 2)}`
}

/** 本地时区的日期时间。 */
export function formatLocalDateTime(tsNs: bigint): string {
  const d = dateFromNs(tsNs)
  return stamp(d.getFullYear(), d.getMonth() + 1, d.getDate(), d.getHours(), d.getMinutes(), d.getSeconds())
}

/** 毫秒精度的本地日期时间 "YYYY-MM-DD HH:MM:SS.mmm"：毫秒以下截断（向下取整，不四舍五入；如 1_999_999 ns 显示 .001），纯整数运算。 */
export function formatLocalDateTimeMs(tsNs: bigint): string {
  return `${formatLocalDateTime(tsNs)}.${pad(dateFromNs(tsNs).getMilliseconds(), 3)}`
}

/** UTC 的日期时间（悬停时显示）。 */
export function formatUtcDateTime(tsNs: bigint): string {
  const d = dateFromNs(tsNs)
  return stamp(d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds())
}

/** 时区标注："UTC+8"、"UTC-3:30"、"UTC"。offsetMinutes 是 Date.getTimezoneOffset() 的值（东区为负）。 */
export function zoneLabel(offsetMinutes: number = new Date().getTimezoneOffset()): string {
  if (offsetMinutes === 0) return 'UTC'
  const east = -offsetMinutes
  const abs = Math.abs(east)
  const minutes = abs % 60
  return `UTC${east > 0 ? '+' : '-'}${Math.floor(abs / 60)}${minutes === 0 ? '' : `:${pad(minutes, 2)}`}`
}

/** 较长的日期写法，随语言变（"2026年11月14日"／"14 Nov 2026"）：用在标题、说明里，不用在表格列里。 */
export function formatLongDate(tsNs: bigint, language: string): string {
  return new Intl.DateTimeFormat(language === 'en' ? 'en-GB' : language, { dateStyle: 'medium' }).format(dateFromNs(tsNs))
}
