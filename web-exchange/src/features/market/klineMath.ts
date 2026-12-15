// K 线的周期与聚合（全程 bigint）。规划 7.2：1 分钟以外周期的 REST 只有已收盘的，进行中的那一根用 1 分钟 K 线本地合成。
import type { Kline } from '../../api/types'
import { KLINE_INTERVALS, type KlineInterval } from '../../shared/prefs/prefs'
import type { Candle } from './candles'

export { KLINE_INTERVALS, type KlineInterval }

export const INTERVAL_SEC: Record<KlineInterval, bigint> = { '1m': 60n, '5m': 300n, '15m': 900n, '1h': 3600n, '4h': 14_400n, '1d': 86_400n }

/** 周期起点（Unix 秒，按 UTC 对齐；1 天的日界按 UTC）。 */
export const bucketStart = (timeSec: bigint, intervalSec: bigint): bigint => timeSec - (timeSec % intervalSec)

export function candleFromKline(k: Kline): Candle {
  return { time: k.openTimeNs / 1_000_000_000n, open: k.open, high: k.high, low: k.low, close: k.close, volume: k.volume, demo: false }
}

/** 把按时间升序的小周期蜡烛合成大周期蜡烛（开=第一根的开，收=最后一根的收，高低取极值，量相加）。 */
export function aggregate(minutes: readonly Candle[], intervalSec: bigint): Candle[] {
  const out: Candle[] = []
  for (const m of minutes) {
    const t = bucketStart(m.time, intervalSec)
    const last = out.at(-1)
    if (last === undefined || last.time !== t) {
      out.push({ time: t, open: m.open, high: m.high, low: m.low, close: m.close, volume: m.volume, demo: m.demo })
    } else {
      if (m.high > last.high) last.high = m.high
      if (m.low < last.low) last.low = m.low
      last.close = m.close
      last.volume += m.volume
    }
  }
  return out
}

/** 内存里最多留多少根蜡烛（向左翻历史也不超过它，见 klinePaging）。 */
export const MAX_CANDLES = 6000

/** 同一开盘时间的蜡烛替换，更新的追加；结果按时间升序；最多留 max 根（丢最早的）。 */
export function upsertCandle(list: readonly Candle[], c: Candle, max = MAX_CANDLES): Candle[] {
  const next = list.slice()
  const last = next.at(-1)
  if (last === undefined || c.time > last.time) next.push(c)
  else {
    const i = next.findIndex((x) => x.time === c.time)
    if (i >= 0) next[i] = c
    else {
      next.push(c)
      next.sort((a, b) => (a.time < b.time ? -1 : a.time > b.time ? 1 : 0))
    }
  }
  return next.length > max ? next.slice(next.length - max) : next
}

/**
 * 已收盘的大周期蜡烛 + 进行中那一根（由当前周期内的 1 分钟蜡烛合成）：同起点的以合成的为准，其余不动。
 * minutes 必须只含当前这一个周期内的 1 分钟蜡烛（周期一滚动就丢掉旧的，免得拿残缺的聚合盖掉 REST 的完整一根）。
 */
export function withInProgress(closed: readonly Candle[], minutes: readonly Candle[], intervalSec: bigint): Candle[] {
  const live = aggregate(minutes, intervalSec)
  let out = closed.slice()
  for (const c of live) out = upsertCandle(out, c)
  return out
}

/** 涨跌（收-开）与涨跌幅（基点，向零截断）；开盘为 0 时幅度为 null。 */
export function candleChange(c: Candle): { change: bigint; bps: bigint | null } {
  const change = c.close - c.open
  return { change, bps: c.open === 0n ? null : (change * 10_000n) / c.open }
}

/** 合并两份蜡烛：按开盘时间去重（同一根以 b 为准）、升序。 */
export function mergeCandles(a: readonly Candle[], b: readonly Candle[]): Candle[] {
  const by = new Map<bigint, Candle>()
  for (const c of a) by.set(c.time, c)
  for (const c of b) by.set(c.time, c)
  return [...by.values()].sort((x, y) => (x.time < y.time ? -1 : x.time > y.time ? 1 : 0))
}
