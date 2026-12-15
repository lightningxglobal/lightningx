import type { TradeRow } from '../../api/types'

export interface Candle {
  /** 分钟起点，Unix 秒。 */
  time: bigint
  open: bigint
  high: bigint
  low: bigint
  close: bigint
  volume: bigint
  /** 合成的演示 K 线；false 表示由 fixture 的 trade 事件聚合而来。 */
  demo: boolean
}

const NS_PER_MINUTE = 60_000_000_000n

/** 把 trade 事件按 1 分钟聚合成 K 线，全程 bigint。 */
export function aggregateCandles(trades: TradeRow[]): Candle[] {
  const sorted = [...trades].sort((a, b) => (a.seqNo < b.seqNo ? -1 : a.seqNo > b.seqNo ? 1 : 0))
  const out = new Map<bigint, Candle>()
  for (const t of sorted) {
    const time = (t.tsNs / NS_PER_MINUTE) * 60n
    const c = out.get(time)
    if (!c) {
      out.set(time, { time, open: t.price, high: t.price, low: t.price, close: t.price, volume: t.qty, demo: false })
    } else {
      c.high = t.price > c.high ? t.price : c.high
      c.low = t.price < c.low ? t.price : c.low
      c.close = t.price
      c.volume += t.qty
    }
  }
  return [...out.values()].sort((a, b) => (a.time < b.time ? -1 : 1))
}

/**
 * 合成演示历史：以 anchor 为最后一根的收盘，往回走 count 分钟，最后一根止于 endTime 之前一分钟。
 * 纯确定性（无随机数），保证刷新后图形稳定；步长取 tick 的整数倍，所以价格天然落在价位上。
 */
export function demoHistory(anchor: bigint, tick: bigint, endTime: bigint, count: number): Candle[] {
  const out: Candle[] = []
  let close = anchor
  for (let i = 0; i < count; i++) {
    const swing = BigInt(((i * 7919 + 13) % 21) - 10) // -10..10
    const open = close - swing * tick * 40n
    const wick = BigInt((i * 31) % 7 + 1) * tick * 15n
    const hi = (open > close ? open : close) + wick
    const lo = (open < close ? open : close) - wick
    out.push({
      time: endTime - BigInt(i + 1) * 60n,
      open,
      high: hi,
      low: lo > tick ? lo : tick,
      close,
      volume: BigInt(((i * 53) % 40) + 10),
      demo: true,
    })
    close = open
  }
  return out.reverse()
}

/**
 * 价格轴的最小可见区间。K 线全挤在一个价位上（如只有一根开=高=低=收的 K 线）时，
 * 图表默认会把价格轴压成几乎零宽，蜡烛看不见。这里只给缩放范围，不造任何 K 线：
 * 区间以 (最高+最低)/2 为中心，半宽取 max(10 个 tick, 0.1%)；数据本身已经够宽就返回 null，交给图表自己缩放。
 */
export function minVisibleRange(candles: Candle[], tick: bigint): { low: bigint; high: bigint } | null {
  const first = candles[0]
  if (!first) return null
  let hi = first.high
  let lo = first.low
  for (const c of candles) {
    if (c.high > hi) hi = c.high
    if (c.low < lo) lo = c.low
  }
  const mid = (hi + lo) / 2n
  const tenTicks = tick * 10n
  const tenth = mid / 1000n
  const half = tenTicks > tenth ? tenTicks : tenth
  if (hi - lo >= half * 2n) return null
  return { low: mid - half, high: mid + half }
}
