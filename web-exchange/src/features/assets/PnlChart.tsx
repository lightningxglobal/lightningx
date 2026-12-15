import { useEffect, useRef } from 'react'
import { ColorType, createChart, HistogramSeries, LineSeries } from 'lightweight-charts'
import type { Dec } from '../../api/accountRead'
import { toChartNumber } from '../../shared/format/chartNumber'
import { cssVar, useTheme, useUpDown } from '../../shared/theme/theme'

export function PnlChart({ label, points, bars = false }: {
  label: string
  points: readonly { date: string; value: Dec | null }[]
  bars?: boolean
}) {
  const container = useRef<HTMLDivElement>(null)
  const theme = useTheme()
  const upDown = useUpDown()

  useEffect(() => {
    const element = container.current
    if (element === null || typeof ResizeObserver === 'undefined') return
    const chart = createChart(element, {
      autoSize: true,
      layout: { background: { type: ColorType.Solid, color: cssVar('--bg-1') }, textColor: cssVar('--text-2'), attributionLogo: true },
      grid: { vertLines: { color: cssVar('--line') }, horzLines: { color: cssVar('--line') } },
    })
    const up = cssVar('--up')
    const down = cssVar('--down')
    const data = points.map(({ date, value }) => {
      if (value === null) return { time: date }
      const number = toChartNumber(value.value, value.scale)
      return Number.isFinite(number) ? { time: date, value: number, color: value.value < 0n ? down : up } : { time: date }
    })
    if (bars) {
      chart.addSeries(HistogramSeries, { lastValueVisible: false, priceLineVisible: false }).setData(data)
    } else {
      chart.addSeries(LineSeries, { color: cssVar('--accent'), lastValueVisible: false, priceLineVisible: false })
        .setData(data.map((point) => point.value === undefined ? { time: point.time } : { time: point.time, value: point.value }))
    }
    chart.timeScale().fitContent()
    return () => chart.remove()
  }, [bars, points, theme, upDown])

  return <div ref={container} className="as-analytics-chart" role="img" aria-label={label} />
}
