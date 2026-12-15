export { toChartNumber } from '../../shared/format/chartNumber'

export function toChartTime(seconds: bigint): number {
  return Number(seconds)
}

// 时间轴标签按本地时区写（图表库默认是 UTC）。显示专用：秒数转 Date 只在这里做。
const p2 = (n: number): string => n.toString().padStart(2, '0')

/** 十字光标上的时间：本地「MM-DD HH:MM」。 */
export function chartTimeLabel(time: unknown): string {
  const d = new Date(timeKey(time) * 1000)
  return `${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}`
}

/** 时间轴刻度（lightweight-charts 的 TickMarkType：0 年、1 月、2 日、3 时分、4 时分秒），本地时区。 */
export function chartTickLabel(time: unknown, kind: number): string {
  const d = new Date(timeKey(time) * 1000)
  if (kind === 0) return d.getFullYear().toString()
  if (kind === 1) return p2(d.getMonth() + 1)
  if (kind === 2) return p2(d.getDate())
  return `${p2(d.getHours())}:${p2(d.getMinutes())}`
}

/** 图表库回调里的时间（Unix 秒的 number）作 Map 的键。时间不是价量。 */
export const timeKey = (time: unknown): number => Number(time)
