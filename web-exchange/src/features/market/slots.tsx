// 行情包在交易页里的三格：行情条、K 线、盘口与最近成交（规划 7.1）。交易页（app/trade/TradePage.tsx）从这里取；
// 行情包只替换这里的实现，不改布局。现在是现有界面原样搬来的内容，数据经过渡用的 useLegacyLive 取。
import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'
import { tradePath } from '../../app/paths'
import { toAggregatedLadder, type Book } from '../../api/book'
import { PAGE_LIMIT, queryFills } from '../../api/orders'
import type { SymbolInfo, TopOfBook } from '../../api/types'
import { useRemote } from '../../app/data/useRemote'
import { useAssetScale } from '../../app/data/useCurrencies'
import { DEFAULT_INDICATORS } from '../../shared/prefs/chartIndicators'
import { setPref, usePref } from '../../shared/prefs/prefs'
import { useLegacyLive } from '../../app/trade/LegacyLive'
import { useTradePage } from '../../app/trade/TradePageContext'
import { formatFixed } from '../../shared/format/fixed'
import { dateFromNs } from '../../shared/format/time'
import { Button, Icon, Select, Tabs, Tooltip } from '../../shared/ui'
import { Chart } from './Chart'
import { IndicatorControl } from './IndicatorControl'
import { quoteOf } from './symbolNames'
import { INTERVAL_SEC, KLINE_INTERVALS, type KlineInterval } from './klineMath'
import { getFundingHistory } from '../../api/market'
import { MOCK_MARKET, mockFundingHistory, useMockBook, useMockKlines, useMockLastPrice, useMockMarketStats, useMockTrades } from './marketMock'
import { LiquidationsList } from './LiquidationsList'
import { OrderBook } from './OrderBook'
import { TickerBar } from './TickerBar'
import { TradesList } from './TradesList'
import { useKlineInterval, useRealKlines, useUnsupportedIntervals, type KlineView } from './useKlines'
import { useRealMarketStats } from './useMarketStats'
import { useRealTrades, type TradesView } from './useTrades'
import './market.css'

/** 盘口买卖各显示的档数：1440×800 下不滚动整页就能看全（6.5）。 */
export const BOOK_LEVELS = 10

// 模拟行情只在开发服务器里存在：钩子在模块级选定（生产构建里 DEV 为假，模拟代码整段被摇掉；每次渲染调用的始终是同一个钩子）
const SIMULATED = import.meta.env.DEV && MOCK_MARKET
const useMockSource = (sym: SymbolInfo) => ({ ...useMockMarketStats(sym, true), previousClose: null })
const useRealSource = (sym: SymbolInfo) => useRealMarketStats(sym.symbol, true)
const useMarketSource = SIMULATED ? useMockSource : useRealSource
const useKlineSource: (sym: SymbolInfo, interval: KlineInterval) => KlineView = SIMULATED
  ? (sym, interval) => useMockKlines(sym, interval, true)
  : (sym, interval) => useRealKlines(sym.symbol, interval, true)
const useTradesSource: (sym: SymbolInfo) => TradesView = SIMULATED ? (sym) => useMockTrades(sym, true) : (sym) => useRealTrades(sym.symbol, true)
// 没打开模拟时，下面两个就是「什么都没有」的占位：生产构建里 SIMULATED 恒为假，模拟引擎因此整个摇掉
const useMockBookOrNull: (sym: SymbolInfo) => Book | null = SIMULATED ? (sym) => useMockBook(sym, true) : () => null
const useMockLast: (sym: SymbolInfo) => bigint | null = SIMULATED ? (sym) => useMockLastPrice(sym, true) : () => null

/** 最优买卖价（模拟盘口用：行情条的最优买卖价照真数据的样子给）。 */
function tobOf(sym: SymbolInfo, book: Book): TopOfBook {
  let bid = 0n
  let ask = 0n
  for (const p of book.bids.keys()) if (p > bid) bid = p
  for (const p of book.asks.keys()) if (ask === 0n || p < ask) ask = p
  return { symbol: sym.symbol, bidPrice: bid, bidQty: 0n, askPrice: ask, askQty: 0n, depthSeq: 0n, tsNs: 0n } as unknown as TopOfBook
}

/** 行情条：合约切换、最新价、24 小时行情、标记价、指数价、资金费率与结算倒计时（5.1）。 */
export function TickerSlot() {
  const { sym, symbols } = useTradePage()
  const live = useLegacyLive()
  const navigate = useNavigate()
  const stats = useMarketSource(sym)
  const mockBook = useMockBookOrNull(sym)
  const quoteScale = useAssetScale(quoteOf(sym)) // 币种目录：计价额按计价币的位数显示；目录读不到就用线上自带的位数
  return (
    <TickerBar
      sym={sym}
      symbols={symbols}
      onSelect={(s) => void navigate(tradePath(s))}
      livePrice={live.lastPrice}
      tob={mockBook === null ? live.tob : tobOf(sym, mockBook)}
      stats={stats}
      previousClose={stats.previousClose}
      fundingHistory={SIMULATED ? mockFundingHistory : getFundingHistory}
      quoteScale={quoteScale}
    />
  )
}

/** K 线：周期切换、蜡烛＋成交量、十字光标读数。 */
export function ChartSlot({ accountFills }: { accountFills?: { token: string | null; activity: number } }) {
  const { t } = useTranslation(['market', 'common'])
  const { sym } = useTradePage()
  const [interval, setInterval] = useKlineInterval()
  const unavailable = useUnsupportedIntervals()
  const view = useKlineSource(sym, interval)
  const indicators = usePref('chartIndicators') ?? DEFAULT_INDICATORS
  const ready = view.status === 'ok'
  const token = accountFills?.token ?? null
  const enabled = usePref('chartTradeMarkers') ?? false
  const intervalSeconds = INTERVAL_SEC[interval]
  const firstTime = view.candles[0]?.time
  const lastTime = view.candles.at(-1)?.time
  const remote = useRemote(enabled && token !== null && firstTime !== undefined && lastTime !== undefined ? async (signal) => ({
    token,
    symbol: sym.symbol,
    rows: await queryFills(token, {
      symbol: sym.symbol,
      startTime: dateFromNs(firstTime * 1_000_000_000n).toISOString(),
      endTime: dateFromNs((lastTime + intervalSeconds) * 1_000_000_000n).toISOString(),
      limit: PAGE_LIMIT + 1,
    }, signal),
  }) : null, [token, sym.symbol, intervalSeconds, firstTime, lastTime, accountFills?.activity])
  const rows = enabled && token !== null && remote.data?.token === token && remote.data.symbol === sym.symbol ? remote.data.rows : undefined
  const fills = useMemo(() => rows?.slice(-PAGE_LIMIT), [rows])
  return (
    <section className="panel chart">
      <header className="panel-head">
        <h2>{sym.symbol.replace('_', '/')}</h2>
        <div className="chart-intervals">
          <Tabs<KlineInterval>
            label={t('chart.interval')}
            variant="segment"
            value={interval}
            onChange={setInterval}
            items={KLINE_INTERVALS.map((i) => ({ value: i, label: i, disabled: unavailable.includes(i) }))}
          />
          {unavailable.length > 0 && (
            <Tooltip content={t('chart.intervalUnavailable')}>
              <button type="button" className="tk-note" aria-label={t('chart.intervalUnavailable')}><Icon name="info" /></button>
            </Tooltip>
          )}
        </div>
        <div className="chart-actions">
          <IndicatorControl settings={indicators} onSave={(next) => setPref('chartIndicators', next)} />
          <Button size="sm" role="switch" aria-checked={token !== null && enabled} disabled={token === null}
            variant={enabled && token !== null ? 'primary' : 'default'} onClick={() => setPref('chartTradeMarkers', !enabled)}>
            {t('chart.myTrades')}
          </Button>
        </div>
      </header>
      {view.status === 'loading' && <p className="chart-empty" role="status">{t('chart.loading')}</p>}
      {view.status === 'error' && <p className="chart-empty" role="status">{t('chart.error')}</p>}
      {view.stale && <p className="chart-empty" role="status">{t('chart.stale')}</p>}
      {ready && view.candles.length === 0 && <p className="chart-empty">{t('chart.empty')}</p>}
      {enabled && token !== null && remote.state.kind === 'error' && (
        <p className="chart-empty" role="status">{t('chart.fillsError')} <Button size="sm" onClick={remote.state.onRetry}>{t('common:action.retry')}</Button></p>
      )}
      {rows !== undefined && rows.length > PAGE_LIMIT && <p className="chart-empty">{t('chart.fillsLimited', { count: PAGE_LIMIT })}</p>}
      <Chart fills={fills} key={sym.symbol} candles={view.candles} priceScale={sym.priceScale} qtyScale={sym.qtyScale} tickSize={sym.tickSize} datasetKey={`${sym.symbol}/${interval}`} onNeedOlder={view.loadOlder} loadingOlder={view.loadingOlder} indicatorSettings={indicators} intervalSeconds={intervalSeconds} />
    </section>
  )
}

type BookTab = 'book' | 'trades' | 'liquidations'

/** 聚合步长选项：最小变动价位的 1、10、100、1000 倍（字符串给 Select；值是整数倍数，不是价格）。 */
const STEP_MULTIPLES = ['1', '10', '100', '1000'] as const

function RecentTrades({ sym }: { sym: SymbolInfo }) {
  return <TradesList view={useTradesSource(sym)} sym={sym} />
}

/** 盘口与最近成交共用一格，用页签切换（6.5）。 */
export function BookSlot() {
  const { t } = useTranslation('market')
  const { t: tc } = useTranslation()
  const { sym, pickPrice } = useTradePage()
  const live = useLegacyLive()
  const mockBook = useMockBookOrNull(sym)
  const [tab, setTab] = useState<BookTab>('book')
  const [multiple, setMultiple] = useState<(typeof STEP_MULTIPLES)[number]>('1')
  const step = sym.tickSize * BigInt(multiple)
  const book = mockBook ?? live.depth.book
  const ladder = useMemo(() => toAggregatedLadder(book, step, BOOK_LEVELS), [book, step])
  const mockLast = useMockLast(sym)
  const lastPrice = mockBook === null ? live.lastPrice : mockLast
  return (
    <div className="book-slot">
      <Tabs<BookTab>
        label={tc('tradePage.slotBook')}
        value={tab}
        onChange={setTab}
        items={[
          { value: 'book', label: t('book.title') },
          { value: 'trades', label: t('trades.title') },
          ...(!SIMULATED ? [{ value: 'liquidations' as const, label: t('liquidations.title') }] : []),
        ]}
        extra={tab === 'book' ? (
          <Select
            label={t('book.stepAria')}
            hideLabel
            size="sm"
            value={multiple}
            onChange={setMultiple}
            options={STEP_MULTIPLES.map((m) => ({ value: m, label: formatFixed(sym.tickSize * BigInt(m), sym.priceScale) }))}
          />
        ) : undefined}
      />
      {tab === 'book' ? (
        <OrderBook ladder={ladder} sym={sym} lastPrice={lastPrice} onPick={pickPrice} />
      ) : tab === 'trades' ? (
        <RecentTrades sym={sym} />
      ) : (
        <LiquidationsList key={sym.symbol} sym={sym} />
      )}
    </div>
  )
}
