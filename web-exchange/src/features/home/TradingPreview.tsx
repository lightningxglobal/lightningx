import { useTranslation } from 'react-i18next'
import { applyBookDelta, emptyBook, toLadder } from '../../api/book'
import { getDepth } from '../../api/depth'
import { getKlines } from '../../api/market'
import type { Kline, PriceLevel, SymbolInfo } from '../../api/types'
import { useRemote } from '../../app/data/useRemote'
import { formatFixed } from '../../shared/format/fixed'

export const PREVIEW_SYMBOL = 'BTC_USDT'
const CANDLE_COUNT = 16

function candlePositions(candles: Kline[]) {
  const first = candles[0]
  if (!first) return []
  let low = first.low
  let high = first.high
  for (const candle of candles) {
    if (candle.low < low) low = candle.low
    if (candle.high > high) high = candle.high
  }
  const span = high - low
  const position = (price: bigint) => span === 0n ? 5000n : 800n + (price - low) * 8400n / span
  const box = (from: bigint, to: bigint) => {
    const bottom = position(from)
    const height = position(to) - bottom
    return { bottom: `${formatFixed(bottom, 2)}%`, height: `${formatFixed(height < 50n ? 50n : height, 2)}%` }
  }
  return candles.map((c) => {
    const falling = c.close < c.open
    return {
      key: c.openTimeNs.toString(),
      falling,
      wick: box(c.low, c.high),
      body: falling ? box(c.close, c.open) : box(c.open, c.close),
    }
  })
}

export function TradingPreview({ symbol, loading }: { symbol: SymbolInfo | undefined; loading: boolean }) {
  const { t } = useTranslation('home')
  const candles = useRemote(symbol ? () => getKlines(PREVIEW_SYMBOL, '1h', { limit: CANDLE_COUNT }) : null, [])
  const depth = useRemote(symbol ? async () => {
    const frame = await getDepth(PREVIEW_SYMBOL)
    if (frame.frameType !== 'snapshot' || frame.symbol !== PREVIEW_SYMBOL) throw new Error('Unexpected preview depth snapshot')
    return toLadder(applyBookDelta(emptyBook(), frame.delta), 3)
  } : null, [])
  const renderedCandles = candles.state.kind === 'ready' ? candlePositions(candles.data ?? []) : []
  const book = depth.state.kind === 'ready' ? depth.data : null
  const row = ({ price, qty }: PriceLevel, side: 'ask' | 'bid') => symbol && (
    <div className={`hm-preview-book-row hm-preview-${side}`} key={price.toString()}>
      <span>{formatFixed(price, symbol.priceScale)}</span>
      <span>{formatFixed(qty, symbol.qtyScale)}</span>
    </div>
  )
  return (
    <figure className="hm-preview" aria-label={t('preview.title')}>
      <figcaption className="hm-preview-head">
        <strong>{PREVIEW_SYMBOL.replace('_', '/')} <span>{t('preview.perpetual')}</span></strong>
        <span>{t('preview.snapshot')}</span>
      </figcaption>
      <div className="hm-preview-content">
        <div className="hm-preview-chart">
          <div className="hm-preview-chart-head">
            <span>{t('preview.chart')}</span>
            <span>{t('preview.interval')}</span>
          </div>
          <div className="hm-preview-plot" aria-label={t('preview.chart')}>
            {renderedCandles.length === 0 && (
              <p className="hm-preview-empty">
                {loading || candles.state.kind === 'loading' ? t('preview.loading') : candles.state.kind === 'ready' ? t('preview.noCandles') : t('preview.chartUnavailable')}
              </p>
            )}
            {renderedCandles.map((candle) => (
              <div className="hm-preview-candle" key={candle.key} data-falling={candle.falling} aria-hidden="true">
                <i style={candle.wick} />
                <b style={candle.body} />
              </div>
            ))}
          </div>
        </div>
        <div className="hm-preview-book num">
          <strong>{t('preview.book')}</strong>
          <div className="hm-preview-book-row hm-preview-book-label"><span>{t('preview.price')}</span><span>{t('preview.size')}</span></div>
          {book === null ? (
            <p className="hm-preview-empty">{loading || depth.state.kind === 'loading' ? t('preview.loading') : t('preview.bookUnavailable')}</p>
          ) : (
            <>
              {book.asks.length > 0 ? book.asks.map((level) => row(level, 'ask')) : <p className="hm-preview-empty">{t('preview.noAsks')}</p>}
              {book.bids.length > 0 ? book.bids.map((level) => row(level, 'bid')) : <p className="hm-preview-empty">{t('preview.noBids')}</p>}
            </>
          )}
        </div>
      </div>
    </figure>
  )
}
