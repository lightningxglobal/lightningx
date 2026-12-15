import type { Candle } from './candles'
import { MAX_CANDLES } from './klineMath'

export type PlottedCandle = Candle & { carried?: true }

/** Only fill interior slots. The budget applies to carries, so real history is never displaced. */
export function fillChartGaps(candles: readonly Candle[], interval: bigint): readonly PlottedCandle[] {
  if (interval <= 0n || candles.length < 2) return candles
  const plotted: PlottedCandle[] = []
  let remaining = MAX_CANDLES
  // Walk back from the newest data so long gaps cannot consume the budget of newer gaps.
  for (let i = candles.length - 1; i >= 0; i--) {
    const current = candles[i]!
    plotted.push(current)
    const previous = candles[i - 1]
    if (remaining === 0 || previous === undefined) continue
    const span = current.time - previous.time
    if (span <= interval || previous.time % interval !== 0n || current.time % interval !== 0n) continue
    const price = previous.close
    for (let time = current.time - interval; remaining > 0 && time > previous.time; time -= interval, remaining--) {
      plotted.push({ time, open: price, high: price, low: price, close: price, volume: 0n, demo: previous.demo, carried: true })
    }
  }
  return plotted.length === candles.length ? candles : plotted.reverse()
}

export function samePlottedCandle(a: PlottedCandle, b: PlottedCandle | undefined): boolean {
  return a === b || (a.carried === true && b?.carried === true && a.time === b.time && a.close === b.close)
}
