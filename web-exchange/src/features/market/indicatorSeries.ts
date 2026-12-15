import { HistogramSeries, LineSeries, LineStyle, type IChartApi, type ISeriesApi, type IPaneApi, type Time, type UTCTimestamp } from 'lightweight-charts'
import { cssVar } from '../../shared/theme/theme'
import type { Candle } from './candles'
import { toChartTime } from './chartValue'
import type { IndicatorLine } from './indicatorMath'

const COLORS = ['--warn', '--accent', '--text-2'] as const
export const indicatorColor = (line: IndicatorLine) => cssVar(COLORS[line.index]!)

interface SeriesGroup {
  lines: Array<ISeriesApi<'Line'> | ISeriesApi<'Histogram'>>
  panes: Array<IPaneApi<Time>>
}

export function createIndicatorSeries(chart: IChartApi, lines: IndicatorLine[], priceScale: number): SeriesGroup {
  const panes: SeriesGroup['panes'] = []
  const indexes: Partial<Record<'macd' | 'kdj', number>> = {}
  return {
    panes,
    lines: lines.map((line) => {
      let pane = 0
      if (line.kind === 'macd' || line.kind === 'kdj') {
        if (indexes[line.kind] === undefined) {
          const added = chart.addPane(true)
          added.setStretchFactor(1)
          panes.push(added)
          indexes[line.kind] = added.paneIndex()
        }
        pane = indexes[line.kind]!
      }
      const precision = line.kind === 'kdj' ? 2 : Math.max(priceScale, 2)
      const options = { priceLineVisible: false, lastValueVisible: false, priceFormat: { type: 'price' as const, precision, minMove: 10 ** -precision } }
      if (line.id === 'histogram') return chart.addSeries(HistogramSeries, options, pane)
      return chart.addSeries(LineSeries, {
        ...options, color: indicatorColor(line), lineWidth: 1, crosshairMarkerVisible: false,
        lineStyle: line.kind === 'ema' ? LineStyle.Dashed : LineStyle.Solid,
      }, pane)
    }),
  }
}

export function removeIndicatorSeries(chart: IChartApi, group: SeriesGroup) {
  for (const series of group.lines) chart.removeSeries(series)
  for (const pane of [...group.panes].reverse()) chart.removePane(pane.paneIndex())
}

export function indicatorPoint(line: IndicatorLine, candles: readonly Candle[], index: number, interval: bigint, up: string, down: string) {
  const candle = candles[index]!
  const time = toChartTime(candle.time) as UTCTimestamp
  const value = line.values[index]
  if (value == null) return { time }
  if (line.id === 'histogram') return { time, value, color: value >= 0 ? up : down }
  const next = candles[index + 1]
  // In a simple lightweight-charts line the current point owns the outgoing stroke.
  const breakAfter = next !== undefined && (next.time - candle.time !== interval || line.values[index + 1] === null)
  return breakAfter ? { time, value, color: 'transparent' } : { time, value }
}
