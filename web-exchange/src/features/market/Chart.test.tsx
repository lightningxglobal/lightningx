// @vitest-environment jsdom
// lightweight-charts 需要真 canvas，jsdom 没有：这里换成记录调用的替身，验证适配层——
// 数据怎么喂给图表（整体 setData / 增量 update）、实例何时重建与销毁、十字光标读数取自 bigint 蜡烛。
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetPrefsForTest, setPref } from '../../shared/prefs/prefs'
import { DEFAULT_INDICATORS } from '../../shared/prefs/chartIndicators'
import type { Fill } from '../../api/types'
import type { Candle } from './candles'
import { MAX_CANDLES } from './klineMath'

interface FakeSeries { kind: string; pane: number | undefined; setData: ReturnType<typeof vi.fn>; update: ReturnType<typeof vi.fn> }
const h = vi.hoisted(() => ({ charts: [] as unknown[], setMarkers: vi.fn(), detach: vi.fn() }))
interface Range { from: number; to: number }
interface HoverEvent { time?: number; point?: { x: number; y: number }; hoveredInfo?: { objectKind: string; objectId: string } }
interface FakeChart {
  series: FakeSeries[]
  removed: boolean
  fit: ReturnType<typeof vi.fn>
  crosshair: ((p: HoverEvent) => void) | null
  click: ((p: HoverEvent) => void) | null
  options: Record<string, unknown>
  rangeCb: ((r: Range | null) => void) | null
  range: Range | null
  timeRange: { from: number; to: number } | null
  setTimeRange: ReturnType<typeof vi.fn>
  setRange: ReturnType<typeof vi.fn>
  removeSeries: ReturnType<typeof vi.fn>
  removePane: ReturnType<typeof vi.fn>
}

vi.mock('lightweight-charts', () => ({
  ColorType: { Solid: 'solid' },
  createSeriesMarkers: () => ({ setMarkers: h.setMarkers, detach: h.detach }),
  CandlestickSeries: 'candle',
  HistogramSeries: 'hist',
  LineSeries: 'line',
  LineStyle: { Solid: 0, Dashed: 2 },
  createChart: (_el: unknown, options: Record<string, unknown>) => {
    const panes = [0, 1].map((index) => ({ paneIndex: () => index, setStretchFactor: vi.fn() }))
    const c: FakeChart = { series: [], removed: false, fit: vi.fn(), crosshair: null, click: null, options, rangeCb: null, range: null, setRange: vi.fn(), timeRange: null, setTimeRange: vi.fn(), removeSeries: vi.fn(), removePane: vi.fn((i: number) => panes.splice(i, 1)) }
    h.charts.push(c)
    return {
      addSeries: (kind: string, _o: unknown, pane?: number) => {
        const s: FakeSeries = { kind, pane, setData: vi.fn(), update: vi.fn() }
        c.series.push(s)
        return s
      },
      panes: () => panes,
      addPane: () => {
        const index = panes.length
        const pane = { paneIndex: () => index, setStretchFactor: vi.fn() }
        panes.push(pane)
        return pane
      },
      removeSeries: c.removeSeries,
      removePane: c.removePane,
      subscribeCrosshairMove: (cb: (p: HoverEvent) => void) => { c.crosshair = cb },
      subscribeClick: (cb: (p: HoverEvent) => void) => { c.click = cb },
      timeScale: () => ({
        fitContent: c.fit,
        subscribeVisibleLogicalRangeChange: (cb: (r: Range | null) => void) => { c.rangeCb = cb },
        getVisibleLogicalRange: () => c.range,
        setVisibleLogicalRange: c.setRange,
        getVisibleRange: () => c.timeRange,
        setVisibleRange: c.setTimeRange,
      }),
      remove: () => { c.removed = true },
    }
  },
}))

import { Chart } from './Chart'

const charts = () => h.charts as FakeChart[]
const c = (time: bigint, o: bigint, hi: bigint, lo: bigint, cl: bigint, v = 5n): Candle => ({ time, open: o, high: hi, low: lo, close: cl, volume: v, demo: false })
const base = [c(60n, 10_000n, 10_100n, 9_900n, 10_050n), c(120n, 10_050n, 10_200n, 10_000n, 10_150n)]
const props = { priceScale: 2, qtyScale: 3, tickSize: 1n, datasetKey: 'BTC_USDT/1m' }

beforeEach(() => { h.charts.length = 0; localStorage.clear(); resetPrefsForTest() })
afterEach(() => { cleanup() })

describe('Chart adapter', () => {
  it('marks only observed candles and shows each execution when hovering its B or S marker', () => {
    h.setMarkers.mockClear()
    const fill = (tradeId: bigint, ts: bigint, side: Fill['side'] = 'SIDE_BUY'): Fill => ({
      tradeId, exchOrderId: 9007199254740993n + tradeId, symbol: 'BTC_USDT',
      side, tsNs: ts * 1_000_000_000n, price: 10051n, qty: 321n, role: 'LIQUIDITY_MAKER',
    })
    const fills = [fill(2n, 62n), fill(3n, 63n, 'SIDE_SELL'), fill(1n, 61n), fill(4n, 125n)]
    const candles = [base[0]!, { ...base[1]!, time: 180n }]
    const { rerender } = render(<Chart candles={candles} {...props} fills={fills} />)
    const markers = h.setMarkers.mock.lastCall?.[0]
    expect(markers).toMatchObject([{ text: 'B', time: 60, position: 'belowBar' }, { text: 'S', time: 60, position: 'aboveBar' }])
    const move = charts()[0]!.crosshair!
    act(() => move({ time: 60, point: { x: 40, y: 50 }, hoveredInfo: { objectKind: 'series-marker', objectId: markers[0].id } }))
    const buy = screen.getByRole('tooltip')
    expect(buy.textContent).toContain('1970-01-01 00:01:01')
    expect(buy.textContent).toContain('9007199254740994')
    expect(buy.textContent).toContain('9007199254740995')
    expect(buy.textContent).toContain('100.51')
    expect(buy.textContent).toContain('0.321')
    act(() => move({ time: 60, point: { x: 40, y: 50 }, hoveredInfo: { objectKind: 'series-marker', objectId: markers[1].id } }))
    expect(screen.getByRole('tooltip').textContent).toContain('9007199254740996')
    act(() => move({ time: 60, point: { x: 40, y: 50 } }))
    expect(screen.queryByRole('tooltip')).toBeNull()
    act(() => charts()[0]!.click?.({ point: { x: 40, y: 50 }, hoveredInfo: { objectKind: 'series-marker', objectId: markers[0].id } }))
    expect(screen.getByRole('region', { name: 'Buy executions' })).toBeTruthy()
    act(() => move({ time: 60, point: { x: 40, y: 50 }, hoveredInfo: { objectKind: 'series-marker', objectId: markers[1].id } }))
    expect(screen.getByRole('tooltip', { name: 'Sell executions' })).toBeTruthy()
    rerender(<Chart candles={candles} {...props} />)
    expect(h.setMarkers).toHaveBeenLastCalledWith([])
    expect(charts()).toHaveLength(1)
  })

  it('displays a carried close with unavailable volume and indicators, then replaces it with an observed candle', () => {
    const indicatorSettings = { ...DEFAULT_INDICATORS, ma: { enabled: true, periods: [1] } }
    const before = base[0]!
    const after = { ...base[1]!, time: 240n }
    const { rerender } = render(<Chart candles={[before, after]} {...props} indicatorSettings={indicatorSettings} />)
    const [chart] = charts()
    const [price, volume, ma] = chart!.series
    expect(price?.setData.mock.calls[0]?.[0]).toMatchObject([
      { time: 60 }, { time: 120, open: 100.5, close: 100.5 }, { time: 180, open: 100.5, close: 100.5 }, { time: 240 },
    ])
    expect((volume?.setData.mock.calls[0]?.[0] as { time: number }[]).map((item) => item.time)).toEqual([60, 240])
    expect((ma?.setData.mock.calls[0]?.[0] as { time: number }[]).map((item) => item.time)).toEqual([60, 240])
    act(() => { chart!.crosshair?.({ time: 120 }) })
    expect(screen.getByTestId('chart-legend').textContent).toContain('C 100.50')
    expect(screen.getByTestId('chart-legend').textContent).toContain('Previous close carried forward')
    expect(screen.getByTestId('chart-legend').textContent).toContain('Vol —')
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('MA(1) —')
    chart!.timeRange = { from: 60, to: 240 }
    rerender(<Chart candles={[before, base[1]!, after]} {...props} indicatorSettings={indicatorSettings} />)
    expect(price?.setData.mock.calls.at(-1)?.[0]?.[2]).toMatchObject({ time: 180, close: 101.5 })
    expect(screen.getByTestId('chart-legend').textContent).toContain('Vol 0.005')
    expect(screen.getByTestId('chart-legend').textContent).not.toContain('Previous close carried forward')
    expect(chart!.setTimeRange).toHaveBeenCalledWith({ from: 60, to: 240 })
  })

  it('removes an evicted carried slot when the next gap arrives at the display cap', () => {
    const before = base[0]!
    const later = { ...base[1]!, time: before.time + BigInt(MAX_CANDLES + 1) * 60n }
    const { rerender } = render(<Chart candles={[before, later]} {...props} />)
    const [chart] = charts()
    const price = chart!.series[0]
    const oldTimes = (price?.setData.mock.calls[0]?.[0] as { time: number }[]).map((item) => item.time)
    expect(oldTimes[1]).toBe(120)
    chart!.timeRange = { from: 180, to: 600 }
    rerender(<Chart candles={[before, later, { ...base[1]!, time: later.time + 120n }]} {...props} />)
    const newTimes = (price?.setData.mock.calls.at(-1)?.[0] as { time: number }[]).map((item) => item.time)
    expect(price?.setData).toHaveBeenCalledTimes(2)
    expect(newTimes[1]).toBe(180)
    expect(newTimes).not.toContain(120)
    expect(chart!.setTimeRange).toHaveBeenCalledWith({ from: 180, to: 600 })
  })

  it('appends a live gap without resetting the viewport or adding volume to the carried slots', () => {
    const latest = c(300n, 10200n, 10200n, 10200n, 10200n)
    const { rerender } = render(<Chart candles={base} {...props} />)
    const [chart] = charts()
    const [price, volume] = chart!.series
    chart!.timeRange = { from: 60, to: 120 }
    rerender(<Chart candles={[...base, latest]} {...props} />)
    expect(price?.update.mock.calls.map(([point]) => point.time)).toEqual([120, 180, 240, 300])
    expect(volume?.update.mock.calls.map(([point]) => point.time)).toEqual([120, 300])
    expect(price?.setData).toHaveBeenCalledTimes(1)
    expect(chart!.setTimeRange).not.toHaveBeenCalled()
    expect(chart!.fit).toHaveBeenCalledTimes(1)
  })

  it('breaks a period-one MA at a real time gap and removes it without rebuilding the chart', () => {
    const indicatorSettings = { ...DEFAULT_INDICATORS, ma: { enabled: true, periods: [1] } }
    const withGap = [base[0]!, { ...base[1]!, time: 180n }, { ...base[1]!, time: 240n }]
    const { rerender } = render(<Chart candles={withGap} {...props} indicatorSettings={indicatorSettings} />)
    const [chart] = charts()
    const ma = chart!.series.find((s) => s.kind === 'line')
    expect(ma?.setData.mock.calls[0]?.[0]).toEqual([
      { time: 60, value: 100.5, color: 'transparent' },
      { time: 180, value: 101.5 },
      { time: 240, value: 101.5 },
    ])
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('MA(1)')
    rerender(<Chart candles={withGap} {...props} />)
    expect(chart!.removeSeries).toHaveBeenCalledWith(ma)
    expect(charts()).toHaveLength(1)
    expect(screen.queryByTestId('chart-indicator-legend')).toBeNull()
  })

  it('revises the open candle in the existing MA without resetting the viewport', () => {
    const indicatorSettings = { ...DEFAULT_INDICATORS, ma: { enabled: true, periods: [2] } }
    const { rerender } = render(<Chart candles={base} {...props} indicatorSettings={indicatorSettings} />)
    const [chart] = charts()
    const ma = chart!.series.find((s) => s.kind === 'line')
    rerender(<Chart candles={[base[0]!, { ...base[1]!, close: 10250n }]} {...props} indicatorSettings={indicatorSettings} />)
    expect(ma?.update).toHaveBeenLastCalledWith({ time: 120, value: 101.5 })
    expect(ma?.setData).toHaveBeenCalledTimes(1)
    expect(chart!.fit).toHaveBeenCalledTimes(1)
  })

  it('keeps the volume and oscillator panes separate and removes just the oscillator panes', () => {
    const indicatorSettings = {
      ...DEFAULT_INDICATORS,
      macd: { enabled: true, periods: [1, 2, 1] },
      kdj: { enabled: true, periods: [1, 3, 3] },
    }
    const { rerender } = render(<Chart candles={base} {...props} indicatorSettings={indicatorSettings} />)
    const [chart] = charts()
    expect(chart!.series.map(({ pane }) => pane)).toEqual([undefined, 1, 2, 2, 2, 3, 3, 3])
    expect(chart!.series[4]?.kind).toBe('hist')
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('MACD(1, 2, 1)')
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('KDJ(1, 3, 3)')
    const changed = { ...indicatorSettings, macd: { ...indicatorSettings.macd, periods: [2, 3, 1] } }
    rerender(<Chart candles={base} {...props} indicatorSettings={changed} />)
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('MACD(2, 3, 1)')
    expect(screen.getByTestId('chart-indicator-legend').textContent).not.toContain('MACD(1, 2, 1)')
    chart!.removePane.mockClear()
    chart!.removeSeries.mockClear()
    rerender(<Chart candles={base} {...props} />)
    expect(chart!.removePane.mock.calls).toEqual([[3], [2]])
    expect(chart!.removeSeries).toHaveBeenCalledTimes(6)
    expect(chart!.fit).toHaveBeenCalledTimes(1)
  })

  it('recalculates the indicator after backfill and does not carry the old hover across datasets', () => {
    const indicatorSettings = { ...DEFAULT_INDICATORS, ma: { enabled: true, periods: [2] } }
    const { rerender } = render(<Chart candles={base} {...props} indicatorSettings={indicatorSettings} />)
    const [chart] = charts()
    chart!.range = { from: 0, to: 2 }
    const earlier = c(0n, 9950n, 9950n, 9950n, 9950n)
    rerender(<Chart candles={[earlier, ...base]} {...props} indicatorSettings={indicatorSettings} />)
    expect(chart!.series[2]?.setData).toHaveBeenLastCalledWith([
      { time: 0 }, { time: 60, value: 100 }, { time: 120, value: 101 },
    ])
    expect(chart!.setRange).toHaveBeenCalledWith({ from: 1, to: 3 })
    act(() => { chart!.crosshair?.({ time: 60 }) })
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('100.00')
    rerender(<Chart candles={base.map((bar) => ({ ...bar, close: bar.close + 1000n }))} {...props} datasetKey="ETH_USDT/1m" indicatorSettings={indicatorSettings} />)
    expect(screen.getByTestId('chart-indicator-legend').textContent).toContain('111.00')
  })

  it('creates one chart with a candle series and a volume series in a second pane, feeds the data once and fits the view', () => {
    render(<Chart candles={base} {...props} />)
    expect(charts()).toHaveLength(1)
    const [candle, volume] = charts()[0]!.series
    expect(candle?.kind).toBe('candle')
    expect(volume?.kind).toBe('hist')
    expect(volume?.pane).toBe(1)
    expect(candle?.setData).toHaveBeenCalledTimes(1)
    const data = candle?.setData.mock.calls[0]?.[0] as { time: number; close: number }[]
    expect(data.map((d) => d.time)).toEqual([60, 120])
    expect(data[1]?.close).toBe(101.5)
    expect(charts()[0]!.fit).toHaveBeenCalledTimes(1)
  })

  it('a live update of the last candle, or one appended candle, is an incremental update: no reset of the view', () => {
    const { rerender } = render(<Chart candles={base} {...props} />)
    const [candle, volume] = charts()[0]!.series
    rerender(<Chart candles={[base[0]!, c(120n, 10_050n, 10_300n, 10_000n, 10_250n)]} {...props} />)
    expect(candle?.update).toHaveBeenCalledTimes(1)
    expect(volume?.update).toHaveBeenCalledTimes(1)
    rerender(<Chart candles={[...base.slice(0, 1), c(120n, 10_050n, 10_300n, 10_000n, 10_250n), c(180n, 10_250n, 10_260n, 10_240n, 10_250n)]} {...props} />)
    // 新追加一根：先把上一根（120）的最终值更新进去，再更新新的（180）
    expect(candle?.update).toHaveBeenCalledTimes(3)
    expect((candle?.update.mock.calls[1]?.[0] as { time: number }).time).toBe(120)
    expect((candle?.update.mock.calls[2]?.[0] as { time: number }).time).toBe(180)
    expect(candle?.setData).toHaveBeenCalledTimes(1)
    expect(charts()[0]!.fit).toHaveBeenCalledTimes(1)
    expect(charts()).toHaveLength(1)
  })

  it('a new dataset (another contract or interval) is set as a whole and fitted again', () => {
    const { rerender } = render(<Chart candles={base} {...props} />)
    rerender(<Chart candles={base.slice(0, 1)} {...props} datasetKey="BTC_USDT/5m" />)
    expect(charts()[0]!.series[0]?.setData).toHaveBeenCalledTimes(2)
    expect(charts()[0]!.fit).toHaveBeenCalledTimes(2)
  })

  it('fits the first nonempty history for an asynchronously loaded interval', () => {
    const { rerender } = render(<Chart candles={base} {...props} />)
    const chart = charts()[0]!
    const next = { ...props, datasetKey: 'BTC_USDT/1h', intervalSeconds: 3600n }
    chart.fit.mockClear()

    rerender(<Chart candles={[]} {...next} />)
    expect(chart.fit).not.toHaveBeenCalled()
    const hourly = c(3600n, 10000n, 10500n, 9990n, 10300n)
    rerender(<Chart candles={[hourly]} {...next} />)
    expect(chart.fit).toHaveBeenCalledTimes(1)
    expect(chart.options['timeScale']).toMatchObject({ fixLeftEdge: true, fixRightEdge: true, maxBarSpacing: 14 })

    rerender(<Chart candles={[{ ...hourly, close: 10301n }]} {...next} />)
    expect(chart.fit).toHaveBeenCalledTimes(1)
  })

  it('rebuilds the chart (and destroys the old one) when the up/down colour preference changes; destroys it on unmount', () => {
    render(<Chart candles={base} {...props} />)
    act(() => { setPref('upDown', 'red-up') })
    expect(charts()).toHaveLength(2)
    expect(charts()[0]!.removed).toBe(true)
    expect(charts()[1]!.series[0]?.setData).toHaveBeenCalledTimes(1) // 新实例拿到全部数据
    cleanup()
    expect(charts()[1]!.removed).toBe(true)
  })

  it('shows the last candle in the legend from the bigint values, and the hovered one under the crosshair', () => {
    render(<Chart candles={base} {...props} />)
    const legend = () => screen.getByTestId('chart-legend').textContent ?? ''
    expect(legend()).toContain('O 100.50')
    expect(legend()).toContain('C 101.50')
    expect(legend()).toContain('Chg +1.00 (+0.99%)')
    expect(legend()).toContain('Vol 0.005')
    act(() => { charts()[0]!.crosshair?.({ time: 60 }) })
    expect(legend()).toContain('O 100.00')
    expect(legend()).toContain('H 101.00')
    expect(legend()).toContain('L 99.00')
    act(() => { charts()[0]!.crosshair?.({}) })
    expect(legend()).toContain('O 100.50')
  })

  it('colours the change by direction and handles a down candle', () => {
    render(<Chart candles={[c(60n, 10_000n, 10_000n, 9_000n, 9_500n)]} {...props} />)
    expect(screen.getByText(/Chg -5\.00 \(-5\.00%\)/).className).toContain('down')
  })

  it('without candles there is no legend (the slot shows the empty state)', () => {
    render(<Chart candles={[]} {...props} />)
    expect(screen.queryByTestId('chart-legend')).toBeNull()
    expect(charts()[0]!.series[0]?.setData).toHaveBeenCalledWith([])
  })

  it('formats the time axis in local time', () => {
    render(<Chart candles={base} {...props} />)
    const tf = (charts()[0]!.options['localization'] as { timeFormatter: (t: number) => string }).timeFormatter
    expect(tf(0)).toMatch(/^\d{2}-\d{2} \d{2}:\d{2}$/)
  })
})

describe('scrolling back through history', () => {
  const older = [c(0n, 9_900n, 10_000n, 9_800n, 9_950n), c(30n, 9_950n, 10_000n, 9_900n, 10_000n)]

  it('asks for older candles when the visible range reaches the left edge after the user moved the chart — not right after the initial fit', () => {
    const need = vi.fn()
    const { container } = render(<Chart candles={base} {...props} onNeedOlder={need} />)
    act(() => { charts()[0]!.rangeCb?.({ from: -2, to: 40 }) })
    expect(need).not.toHaveBeenCalled() // fitContent 之后本来就顶着左缘：没人动过图就不算
    fireEvent.pointerDown(container.querySelector('.chart-canvas') as Element)
    act(() => { charts()[0]!.rangeCb?.({ from: 200, to: 240 }) })
    expect(need).not.toHaveBeenCalled() // 离左缘还远
    act(() => { charts()[0]!.rangeCb?.({ from: 12, to: 52 }) })
    expect(need).toHaveBeenCalledTimes(1)
  })

  it('wheel and touch count as moving the chart too', () => {
    const need = vi.fn()
    const { container } = render(<Chart candles={base} {...props} onNeedOlder={need} />)
    fireEvent.wheel(container.querySelector('.chart-canvas') as Element)
    act(() => { charts()[0]!.rangeCb?.({ from: 5, to: 45 }) })
    expect(need).toHaveBeenCalledTimes(1)
  })

  it('older candles are prepended with setData and the viewport is shifted by the number added, so it does not jump; no refit', () => {
    const { rerender } = render(<Chart candles={base} {...props} />)
    const ch = charts()[0]!
    ch.range = { from: 3, to: 43 }
    rerender(<Chart candles={[...older, ...base]} {...props} />)
    expect(ch.series[0]?.setData).toHaveBeenCalledTimes(2)
    const data = ch.series[0]?.setData.mock.calls[1]?.[0] as { time: number }[]
    expect(data.map((d) => d.time)).toEqual([0, 30, 60, 120])
    expect(ch.setRange).toHaveBeenCalledWith({ from: 5, to: 45 }) // 前面多了 2 根
    expect(ch.fit).toHaveBeenCalledTimes(1)
    expect(ch.series[1]?.setData).toHaveBeenCalledTimes(2) // 成交量副图同步
  })

  it('if the shifted viewport still sits at the left edge after a page arrives, the next page is requested without another drag', () => {
    const need = vi.fn()
    const { container, rerender } = render(<Chart candles={base} {...props} onNeedOlder={need} />)
    fireEvent.pointerDown(container.querySelector('.chart-canvas') as Element)
    charts()[0]!.range = { from: -400, to: -360 } // 拖进了空白区
    rerender(<Chart candles={[...older, ...base]} {...props} onNeedOlder={need} />)
    expect(need).toHaveBeenCalledTimes(1) // -400 + 2 仍在左缘
    charts()[0]!.range = { from: 100, to: 140 }
    rerender(<Chart candles={[c(-60n, 1n, 1n, 1n, 1n), ...older, ...base]} {...props} onNeedOlder={need} />)
    expect(need).toHaveBeenCalledTimes(1) // 离左缘远了就不再取
  })

  it('switching to another interval resets: whole setData, a fresh fit, and no stale viewport shift', () => {
    const { rerender } = render(<Chart candles={[...older, ...base]} {...props} />)
    const ch = charts()[0]!
    ch.range = { from: 0, to: 10 }
    rerender(<Chart candles={base} {...props} datasetKey="BTC_USDT/5m" />)
    expect(ch.setRange).not.toHaveBeenCalled()
    expect(ch.fit).toHaveBeenCalledTimes(2)
  })

  it('shows a light indicator at the left edge while an older page is loading', () => {
    const { rerender } = render(<Chart candles={base} {...props} />)
    expect(screen.queryByText('Loading earlier candles…')).toBeNull()
    rerender(<Chart candles={base} {...props} loadingOlder />)
    expect(screen.getByRole('status').textContent).toBe('Loading earlier candles…')
  })
})

describe('keeping the user\'s view', () => {
  it('at the in-memory cap, dropping the oldest candle while a new one arrives is an incremental update: no reset, no refit', () => {
    const many = Array.from({ length: 6000 }, (_, i) => c(BigInt(i) * 60n, 10_000n, 10_100n, 9_900n, 10_050n))
    const { rerender } = render(<Chart candles={many} {...props} />)
    const ch = charts()[0]!
    const shifted = [...many.slice(1), c(6000n * 60n, 10_050n, 10_100n, 10_000n, 10_060n)]
    rerender(<Chart candles={shifted} {...props} />)
    expect(ch.series[0]?.setData).toHaveBeenCalledTimes(1)
    expect(ch.fit).toHaveBeenCalledTimes(1)
    expect(ch.series[0]?.update).toHaveBeenCalledTimes(2) // 上一根的最终值与新的一根
  })

  it('a gap filled after a reconnect (same dataset, several candles at once) re-sets the data but restores the visible range without refitting', () => {
    const { rerender } = render(<Chart candles={base} {...props} />)
    const ch = charts()[0]!
    ch.timeRange = { from: 60, to: 120 }
    rerender(<Chart candles={[...base, c(180n, 1n, 2n, 1n, 2n), c(240n, 2n, 3n, 2n, 3n), c(300n, 3n, 4n, 3n, 4n)]} {...props} />)
    expect(ch.series[0]?.setData).toHaveBeenCalledTimes(2)
    expect(ch.setTimeRange).toHaveBeenCalledWith({ from: 60, to: 120 })
    expect(ch.fit).toHaveBeenCalledTimes(1)
  })
})
