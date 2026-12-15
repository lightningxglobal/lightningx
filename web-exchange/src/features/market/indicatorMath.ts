import type { IndicatorSettings } from '../../shared/prefs/chartIndicators'
import type { Candle } from './candles'
import { toChartNumber } from './chartValue'

type Values = Array<number | null>
const MACD_LINES = ['macd', 'signal', 'histogram'] as const
const KDJ_LINES = ['k', 'd', 'j'] as const
type OscillatorLine = (typeof MACD_LINES)[number] | (typeof KDJ_LINES)[number]
export type IndicatorLine = { index: number; values: Values } & (
  | { id: string; kind: 'ma' | 'ema'; period: number }
  | { id: OscillatorLine; kind: 'macd' | 'kdj'; period?: never }
)

function sma(input: number[], period: number): Values {
  let sum = 0
  return input.map((value, i) => {
    sum += value
    if (i >= period) sum -= input[i - period]!
    return i < period - 1 ? null : sum / period
  })
}

function ema(input: readonly (number | null)[], period: number): Values {
  let seed = 0
  let count = 0
  let previous: number | null = null
  const weight = 2 / (period + 1)
  return input.map((value) => {
    if (value === null) return null
    if (previous === null) {
      seed += value
      if (++count === period) previous = seed / period
    } else {
      previous += weight * (value - previous)
    }
    return previous
  })
}

// Keep the extremes as exact tick values, including when consecutive prices round to the same chart number.
function kdj(candles: Candle[], window: number, kPeriod: number, dPeriod: number): Values[] {
  const highs: number[] = []
  const lows: number[] = []
  let hiStart = 0
  let lowStart = 0
  let k = 50
  let d = 50
  const ks: Values = []
  const ds: Values = []
  const js: Values = []
  for (const [i, candle] of candles.entries()) {
    if (highs[hiStart] === i - window) hiStart++
    if (lows[lowStart] === i - window) lowStart++
    while (highs.length > hiStart && candles[highs.at(-1)!]!.high <= candle.high) highs.pop()
    while (lows.length > lowStart && candles[lows.at(-1)!]!.low >= candle.low) lows.pop()
    highs.push(i)
    lows.push(i)
    if (i + 1 < window) {
      ks.push(null); ds.push(null); js.push(null)
      continue
    }
    const hi = candles[highs[hiStart]!]!.high
    const low = candles[lows[lowStart]!]!.low
    const rsv = hi === low ? 50 : toChartNumber((candle.close - low) * 100_000_000n / (hi - low), 6)
    k += (rsv - k) / kPeriod
    d += (k - d) / dPeriod
    ks.push(k); ds.push(d); js.push(3 * k - 2 * d)
  }
  return [ks, ds, js]
}

export function calculateIndicators(candles: readonly Candle[], settings: IndicatorSettings, priceScale: number, interval: bigint): IndicatorLine[] {
  const lines: IndicatorLine[] = []
  for (const kind of ['ma', 'ema'] as const) {
    if (settings[kind].enabled) settings[kind].periods.forEach((period, index) => lines.push({ id: `${kind}-${period}`, kind, period, index, values: [] }))
  }
  if (settings.macd.enabled) MACD_LINES.forEach((id, index) => lines.push({ id, kind: 'macd', index, values: [] }))
  if (settings.kdj.enabled) KDJ_LINES.forEach((id, index) => lines.push({ id, kind: 'kdj', index, values: [] }))
  if (lines.length === 0) return lines

  for (let start = 0; start < candles.length;) {
    let end = start + 1
    while (end < candles.length && candles[end]!.time - candles[end - 1]!.time === interval) end++
    const chunk = candles.slice(start, end)
    const origin = chunk[0]!.close
    const offset = toChartNumber(origin, priceScale)
    const closes = chunk.map((c) => toChartNumber(c.close - origin, priceScale))
    const valuesById = new Map<string, Values>()
    if (settings.macd.enabled) {
      const [fast, slow, signal] = settings.macd.periods as readonly [number, number, number]
      const a = ema(closes, fast)
      const b = ema(closes, slow)
      const diff = a.map((v, i) => v === null || b[i] == null ? null : v - b[i]!)
      const average = ema(diff, signal)
      valuesById.set('macd', diff)
      valuesById.set('signal', average)
      valuesById.set('histogram', diff.map((v, i) => v === null || average[i] == null ? null : 2 * (v - average[i]!)))
    }
    if (settings.kdj.enabled) {
      const [window, k, d] = settings.kdj.periods as readonly [number, number, number]
      kdj(chunk, window, k, d).forEach((values, i) => valuesById.set(KDJ_LINES[i]!, values))
    }
    for (const line of lines) {
      if (line.period !== undefined) {
        const values = (line.kind === 'ma' ? sma : ema)(closes, line.period)
        for (const value of values) line.values.push(value === null ? null : offset + value)
      } else {
        for (const value of valuesById.get(line.id)!) line.values.push(value)
      }
    }
    start = end
  }
  return lines
}
