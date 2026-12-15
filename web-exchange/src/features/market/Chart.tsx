// K 线图：lightweight-charts 封在这一个组件后面（对外只收「蜡烛、精度、数据集标识」），将来换 TradingView 只换它。
//  - 主图蜡烛、下方副图成交量；十字光标的读数（开高低收、涨跌、量）取自传进来的 bigint 蜡烛，不从图表库的 number 反读。
//  - 图表库只收 number：转换只在 chartValue.ts 里做、只用于显示，price/time 的原始值仍是 bigint（README-features 第 9 节登记）。
//  - 实例按主题、涨跌配色重建；实时尾部用 update，历史回补用 setData 并保留视口。
//  - 卸载销毁实例；尺寸跟随容器（autoSize）。
import { CandlestickSeries, ColorType, createChart, createSeriesMarkers, HistogramSeries, type AutoscaleInfo, type CandlestickData, type HistogramData, type IChartApi, type ISeriesApi, type ISeriesMarkersPluginApi, type MouseEventParams, type Time, type UTCTimestamp } from 'lightweight-charts'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { Fill } from '../../api/types'
import { DEFAULT_INDICATORS, type IndicatorSettings } from '../../shared/prefs/chartIndicators'
import { formatFixed } from '../../shared/format/fixed'
import { formatUtcDateTime } from '../../shared/format/time'
import { cssVar, useTheme, useUpDown } from '../../shared/theme/theme'
import { Button, cx, directionOf } from '../../shared/ui'
import { minVisibleRange, type Candle } from './candles'
import { chartTickLabel, chartTimeLabel, timeKey, toChartNumber, toChartTime } from './chartValue'
import { fillChartGaps, samePlottedCandle, type PlottedCandle } from './chartGaps'
import { bucketStart, candleChange, MAX_CANDLES } from './klineMath'
import { calculateIndicators } from './indicatorMath'
import { createIndicatorSeries, indicatorColor, indicatorPoint, removeIndicatorSeries } from './indicatorSeries'

export interface ChartProps {
  candles: Candle[]
  priceScale: number
  qtyScale: number
  tickSize: bigint
  /** 数据集标识（合约＋周期）：变了就整体重设数据并适配视野；不变只做增量更新。 */
  datasetKey: string
  /** 用户把可见范围拖／缩到左缘附近时调用（请求更早的一页）；调用方保证同时只有一个在飞、到头后不再请求。 */
  onNeedOlder?: () => void
  /** 正在取更早的一页：左缘显示轻量指示。 */
  loadingOlder?: boolean
  indicatorSettings?: IndicatorSettings
  intervalSeconds?: bigint
  fills?: Fill[] | undefined
}

/** 可见范围左侧剩余不足这么多根（逻辑索引，0 = 已载入的第一根）时，就去取更早的。 */
export const LEFT_EDGE_BARS = 30

const candleData = (c: PlottedCandle, scale: number, carryColor: string): CandlestickData<UTCTimestamp> => ({
  time: toChartTime(c.time) as UTCTimestamp,
  open: toChartNumber(c.open, scale),
  high: toChartNumber(c.high, scale),
  low: toChartNumber(c.low, scale),
  close: toChartNumber(c.close, scale),
  ...(c.carried === true ? { color: carryColor, borderColor: carryColor, wickColor: carryColor } : {}),
})

/** 成交量柱的颜色：与涨跌同色、带透明度（图表库只认 #rrggbb 加两位透明度之类的写法，认不出就原样用）。 */
const translucent = (color: string): string => (/^#[0-9a-f]{6}$/i.test(color) ? `${color}80` : color)

interface Built {
  chart: IChartApi
  candle: ISeriesApi<'Candlestick'>
  volume: ISeriesApi<'Histogram'>
  up: string
  down: string
  carryColor: string
  fillMarkers?: ISeriesMarkersPluginApi<Time>
  indicatorGroup?: { settings: IndicatorSettings; series: ReturnType<typeof createIndicatorSeries>; candles: Candle[]; key: string }
}

type FillGroup = { id: string; time: UTCTimestamp; buy: boolean; fills: Fill[] }

function groupFills(candles: Candle[], fills: Fill[] | undefined, intervalSeconds: bigint): Map<string, FillGroup> {
  const groups = new Map<string, FillGroup>()
  if (!fills?.length) return groups
  const candleTimes = new Set(candles.filter((c) => !c.demo).map((c) => c.time))
  for (const fill of fills) {
    const time = bucketStart(fill.tsNs / 1_000_000_000n, intervalSeconds)
    if (!candleTimes.has(time)) continue
    const buy = fill.side === 'SIDE_BUY'
    const id = `${time}/${fill.side}`
    let group = groups.get(id)
    if (group === undefined) {
      group = { id, time: toChartTime(time) as UTCTimestamp, buy, fills: [] }
      groups.set(id, group)
    }
    group.fills.push(fill)
  }
  return groups
}

type FillHit = { key: string; id: string; left: boolean }

export function Chart({ candles, priceScale, qtyScale, tickSize, datasetKey, onNeedOlder, loadingOlder = false, indicatorSettings = DEFAULT_INDICATORS, intervalSeconds = 60n, fills }: ChartProps) {
  const { t } = useTranslation(['market', 'common', 'trade'])
  const ref = useRef<HTMLDivElement>(null)
  const built = useRef<Built | null>(null)
  const shown = useRef<{ key: string; plotted: readonly PlottedCandle[]; observed: Candle[] } | null>(null)
  // 用户动过图（拖、缩、滚）之后，才把「可见范围到了左缘」当作要更早的历史；刚 fitContent 完不算（数据少时它本来就顶着左缘）
  const interacted = useRef(false)
  const needOlder = useRef(onNeedOlder)
  needOlder.current = onNeedOlder
  const candlesRef = useRef(candles)
  candlesRef.current = candles
  const [gen, setGen] = useState(0)
  const [hover, setHover] = useState<{ key: string; time: number } | null>(null)
  const [fillHover, setFillHover] = useState<FillHit | null>(null)
  const [fillPinned, setFillPinned] = useState<FillHit | null>(null)
  const fillGroups = useMemo(() => groupFills(candles, fills, intervalSeconds), [candles, fills, intervalSeconds])
  const theme = useTheme()
  const upDown = useUpDown()
  const plotted = useMemo(() => fillChartGaps(candles, intervalSeconds), [candles, intervalSeconds])
  // 十字光标按时间找蜡烛：键是秒数（时间，不是价量）
  const byTime = useMemo(() => new Map(candles.map((c, index) => [toChartTime(c.time), index])), [candles])
  const carriedByTime = useMemo(() => new Map(plotted.filter((c) => c.carried).map((c) => [toChartTime(c.time), c])), [plotted])
  const keyRef = useRef(datasetKey)
  keyRef.current = datasetKey
  const indicators = useMemo(() => calculateIndicators(candles, indicatorSettings, priceScale, intervalSeconds), [candles, indicatorSettings, priceScale, intervalSeconds])

  useEffect(() => {
    const el = ref.current
    if (!el) return
    const up = cssVar('--up')
    const down = cssVar('--down')
    const line = cssVar('--line')
    const chart = createChart(el, {
      autoSize: true,
      layout: { background: { type: ColorType.Solid, color: cssVar('--bg-1') }, textColor: cssVar('--text-2'), panes: { separatorColor: line } },
      grid: { vertLines: { color: line }, horzLines: { color: line } },
      rightPriceScale: { borderColor: line },
      // 两侧限制保留历史左缘，并让稀疏数据在达到最大柱宽后仍以最新一根对齐右侧。
      timeScale: { borderColor: line, timeVisible: true, secondsVisible: false, maxBarSpacing: 14, fixLeftEdge: true, fixRightEdge: true, tickMarkFormatter: (time: unknown, kind: number) => chartTickLabel(time, kind) },
      localization: { timeFormatter: (time: unknown) => chartTimeLabel(time) },
    })
    const candle = chart.addSeries(CandlestickSeries, {
      upColor: up, downColor: down, borderUpColor: up, borderDownColor: down, wickUpColor: up, wickDownColor: down,
      priceFormat: { type: 'price', precision: priceScale, minMove: 1 / 10 ** priceScale },
      // 数据太稀疏（如只有一根平价 K 线）时给一个最小可见区间，只改缩放，不造数据
      autoscaleInfoProvider: (original: () => AutoscaleInfo | null) => {
        const r = minVisibleRange(candlesRef.current, tickSize)
        if (r === null) return original()
        return { priceRange: { minValue: toChartNumber(r.low, priceScale), maxValue: toChartNumber(r.high, priceScale) } }
      },
    })
    const volume = chart.addSeries(HistogramSeries, { priceFormat: { type: 'volume' }, priceLineVisible: false, lastValueVisible: false }, 1)
    const panes = chart.panes()
    panes[0]?.setStretchFactor(4)
    panes[1]?.setStretchFactor(1)
    chart.timeScale().subscribeVisibleLogicalRangeChange((r) => {
      if (r !== null && interacted.current && r.from < LEFT_EDGE_BARS) needOlder.current?.()
    })
    const fillHit = (p: MouseEventParams): FillHit | null => {
      const hit = p.hoveredInfo
      if (hit?.objectKind !== 'series-marker' || typeof hit.objectId !== 'string' || p.point === undefined) return null
      return { key: keyRef.current, id: hit.objectId, left: p.point.x > el.clientWidth / 2 }
    }
    chart.subscribeCrosshairMove((p) => {
      setHover(p.time === undefined ? null : { key: keyRef.current, time: timeKey(p.time) })
      setFillHover(fillHit(p))
    })
    chart.subscribeClick((p) => {
      const hit = fillHit(p)
      setFillPinned(hit)
      setFillHover(null)
    })
    const instance: Built = { chart, candle, volume, up, down, carryColor: cssVar('--text-3') }
    built.current = instance
    shown.current = null
    setGen((g) => g + 1)
    return () => {
      built.current = null
      instance.fillMarkers?.detach()
      chart.remove()
    }
    // 实例随主题、涨跌配色重建；精度与最小变动价位换合约时随 datasetKey 一起变，由 key 重建（见 ChartSlot）
  }, [theme, upDown, priceScale, tickSize])

  useEffect(() => {
    const b = built.current
    if (b === null || gen === 0) return // 实例建好（gen 加一）之后才喂数据，免得首次喂两遍
    const vol = (c: Candle): HistogramData<UTCTimestamp> => ({ time: toChartTime(c.time) as UTCTimestamp, value: toChartNumber(c.volume, qtyScale), color: translucent(c.close >= c.open ? b.up : b.down) })
    const price = (c: PlottedCandle) => candleData(c, priceScale, b.carryColor)
    const prev = shown.current
    const last = plotted.at(-1)
    const first = plotted[0]?.time
    const sameSet = prev !== null && prev.key === datasetKey && prev.plotted.length > 0 && last !== undefined
    const prevFirst = prev?.plotted[0]?.time
    const prevLast = prev?.plotted.at(-1)?.time
    const tailAdvanced = sameSet && prevLast !== undefined && last.time > prevLast
    const replacedTail = sameSet && plotted.length === prev.plotted.length && last.time === prevLast
    const previousTail = prev === null ? undefined : plotted[prev.plotted.length - 1]
    const appendedTail = tailAdvanced && candles.length === prev.observed.length + 1 && plotted.length > prev.plotted.length &&
      previousTail !== undefined && previousTail.carried !== true && previousTail.time === prevLast
    // When rolling at the observed-history cap, only keep the previous fast path if neither frame contains carries.
    const shifted = tailAdvanced && plotted === candles && prev.plotted === prev.observed && candles.length >= MAX_CANDLES &&
      plotted.length === prev.plotted.length && plotted.at(-2)?.time === prevLast &&
      prev.plotted.every((c, i) => i === 0 || i === prev.plotted.length - 1 || samePlottedCandle(c, plotted[i - 1]))
    const incremental = shifted || ((appendedTail || replacedTail) &&
      prev.plotted.every((c, i) => i === prev.plotted.length - 1 || samePlottedCandle(c, plotted[i])))
    if (incremental) {
      // 先更新上一根的最终值，再追加后续时间槽。成交量只使用行情蜡烛。
      const start = shifted ? plotted.length - 2 : prev.plotted.length - 1
      for (let i = start; i < plotted.length; i++) {
        const c = plotted[i]!
        b.candle.update(price(c))
        if (c.carried !== true) b.volume.update(vol(c))
      }
    } else if (sameSet && prevFirst !== undefined && first !== undefined && first < prevFirst) {
      // 向左翻出了更早的蜡烛：整体重设数据，并把视口按新增的根数平移回去，用户看到的位置不跳
      const added = plotted.findIndex((c) => c.time >= prevFirst)
      const range = b.chart.timeScale().getVisibleLogicalRange()
      b.candle.setData(plotted.map(price))
      b.volume.setData(candles.map(vol))
      if (range !== null && added > 0) {
        b.chart.timeScale().setVisibleLogicalRange({ from: range.from + added, to: range.to + added })
        // 翻出一页之后视口可能仍贴着（新的）左缘：不用等用户再动一下，接着取
        if (interacted.current && range.from + added < LEFT_EDGE_BARS) needOlder.current?.()
      }
    } else if (sameSet) {
      // 同一个数据集里的整体变化（重连后补了缺口、周期滚动后重取已收盘的）：重设数据，但保持用户的缩放与位置，不重新适配视野
      const range = b.chart.timeScale().getVisibleRange()
      b.candle.setData(plotted.map(price))
      b.volume.setData(candles.map(vol))
      if (range !== null) b.chart.timeScale().setVisibleRange(range)
    } else {
      b.candle.setData(plotted.map(price))
      b.volume.setData(candles.map(vol))
      interacted.current = false
      if (last !== undefined) b.chart.timeScale().fitContent()
    }
    shown.current = { key: datasetKey, plotted, observed: candles }
  }, [candles, plotted, datasetKey, gen, priceScale, qtyScale])

  useEffect(() => {
    const b = built.current
    if (b === null || gen === 0) return
    let group = b.indicatorGroup
    if (group?.settings !== indicatorSettings) {
      if (group) removeIndicatorSeries(b.chart, group.series)
      group = { settings: indicatorSettings, series: createIndicatorSeries(b.chart, indicators, priceScale), candles: [], key: '' }
      b.indicatorGroup = group
    }
    if (indicators.length === 0) return

    const prev = group.candles
    const last = candles.at(-1)
    const appended = candles.length === prev.length + 1
    const replaceFrom = candles.length - (appended ? 2 : 1)
    const incremental = group.key === datasetKey && !!last && prev.length > 0 &&
      (appended ? candles.at(-2)?.time === prev.at(-1)?.time : candles.length === prev.length && last.time === prev.at(-1)?.time) &&
      prev.every((c, i) => i >= replaceFrom || c === candles[i])
    indicators.forEach((line, i) => {
      const series = group.series.lines[i]!
      const point = (index: number) => indicatorPoint(line, candles, index, intervalSeconds, b.up, b.down)
      if (incremental) {
        if (appended) series.update(point(candles.length - 2))
        series.update(point(candles.length - 1))
      } else {
        series.setData(candles.map((_, index) => point(index)))
      }
    })
    group.candles = candles
    group.key = datasetKey
  }, [candles, datasetKey, gen, indicators, intervalSeconds, indicatorSettings, priceScale])

  useEffect(() => {
    const b = built.current
    if (b === null || gen === 0) return
    if (fillGroups.size > 0 && b.fillMarkers === undefined) {
      b.fillMarkers = createSeriesMarkers(b.candle, [], { autoScale: false })
    }
    b.fillMarkers?.setMarkers([...fillGroups.values()].sort((a, b) => a.time - b.time || (a.buy === b.buy ? 0 : a.buy ? -1 : 1)).map((group) => ({
      id: group.id, time: group.time, text: group.buy ? 'B' : 'S',
      position: group.buy ? 'belowBar' : 'aboveBar', shape: 'circle', size: 0,
      color: group.buy ? b.up : b.down,
    })))
  }, [fillGroups, gen])

  useEffect(() => {
    setFillHover(null)
    setFillPinned(null)
  }, [datasetKey, fills === undefined])

  const activeHit = fillHover ?? fillPinned
  const pinned = activeHit !== null && activeHit.id === fillPinned?.id && activeHit.key === fillPinned.key
  const activeFills = activeHit?.key === datasetKey ? fillGroups.get(activeHit.id) : undefined
  const carry = hover?.key === datasetKey ? carriedByTime.get(hover.time) : undefined
  const visibleIndex = carry !== undefined ? -1 : (hover?.key === datasetKey ? byTime.get(hover.time) : undefined) ?? candles.length - 1
  const c = carry ?? candles[visibleIndex] ?? null
  const ch = c === null || carry !== undefined ? null : candleChange(c)
  const dir = ch === null ? undefined : directionOf(ch.change.toString())
  return (
    <div className="chart-wrap">
      {c !== null && (
        <div className="chart-legend num" data-testid="chart-legend" aria-live="off">
          {carry !== undefined && <span>{t('chart.carriedClose')}</span>}
          <span>{t('chart.open')} {formatFixed(c.open, priceScale)}</span>
          <span>{t('chart.high')} {formatFixed(c.high, priceScale)}</span>
          <span>{t('chart.low')} {formatFixed(c.low, priceScale)}</span>
          <span>{t('chart.close')} {formatFixed(c.close, priceScale)}</span>
          {ch !== null && (
            <span className={cx(dir === 'up' && 'up', dir === 'down' && 'down')}>
              {t('chart.change')} {ch.change > 0n ? '+' : ''}{formatFixed(ch.change, priceScale)}
              {ch.bps !== null && ` (${ch.bps > 0n ? '+' : ''}${formatFixed(ch.bps, 2)}%)`}
            </span>
          )}
          <span>{t('chart.volume')} {carry !== undefined ? '—' : formatFixed(c.volume, qtyScale)}</span>
          {indicators.length > 0 && (
            <div className="chart-indicator-legend" data-testid="chart-indicator-legend">
              {indicatorSettings.macd.enabled && <span>{t('indicators.oscillator.macd', { periods: indicatorSettings.macd.periods.join(', ') })}</span>}
              {indicatorSettings.kdj.enabled && <span>{t('indicators.oscillator.kdj', { periods: indicatorSettings.kdj.periods.join(', ') })}</span>}
              {indicators.map((line) => {
                const value = line.values[visibleIndex]
                const digits = line.kind === 'kdj' ? 2 : Math.max(priceScale, 2)
                const label = line.period === undefined ? t(`indicators.series.${line.id}`) : t(`indicators.line.${line.kind}`, { period: line.period })
                return <span key={line.id} style={{ color: indicatorColor(line) }}>{label} {value == null ? '—' : value.toFixed(digits)}</span>
              })}
            </div>
          )}
        </div>
      )}
      {activeFills !== undefined && (
        <div role={pinned ? 'region' : 'tooltip'} aria-label={t(activeFills.buy ? 'chart.buyFills' : 'chart.sellFills')}
          className="chart-fill-detail" data-left={activeHit?.left} data-pinned={pinned}>
          <header>
            <strong>{t(activeFills.buy ? 'chart.buyFills' : 'chart.sellFills')}</strong>
            {pinned && <Button size="sm" variant="ghost" onClick={() => { setFillPinned(null); setFillHover(null) }}>{t('common:action.close')}</Button>}
          </header>
          <table className="num">
            <thead><tr><th>{t('chart.fillTime', { label: t('trade:col.time') })}</th><th>{t('trade:col.orderId')}</th><th>{t('trade:col.price')}</th><th>{t('trade:col.qty')}</th></tr></thead>
            <tbody>{activeFills.fills.map((fill) => (
              <tr key={`${fill.tradeId}/${fill.exchOrderId}`}>
                <td>{formatUtcDateTime(fill.tsNs)}</td><td>{fill.exchOrderId.toString()}</td>
                <td>{formatFixed(fill.price, priceScale)}</td><td>{formatFixed(fill.qty, qtyScale)}</td>
              </tr>
            ))}</tbody>
          </table>
        </div>
      )}
      {loadingOlder && <span className="chart-older" role="status">{t('chart.loadingOlder')}</span>}
      <div
        ref={ref}
        className="chart-canvas"
        onPointerDown={() => { interacted.current = true }}
        onWheel={() => { interacted.current = true }}
        onTouchStart={() => { interacted.current = true }}
      />
    </div>
  )
}
