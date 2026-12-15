// 最近成交：时间、价格（按吃单方向着色：主动买为涨色、主动卖为跌色）、数量。最新在前。
import { useTranslation } from 'react-i18next'
import type { PublicTrade } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { formatFixed } from '../../shared/format/fixed'
import { formatLocalDateTimeMs } from '../../shared/format/time'
import { EmptyState, cx } from '../../shared/ui'
import { quoteOf } from './symbolNames'
import type { TradesView } from './useTrades'

/** 本地时区的 HH:MM:SS.mmm（formatLocalDateTimeMs 是「日期 时间」定宽写法，取后半）。 */
export const timeOfDay = (tsNs: bigint): string => formatLocalDateTimeMs(tsNs).slice(11)

function Row({ t, sym }: { t: PublicTrade; sym: SymbolInfo }) {
  const { t: tr } = useTranslation('market')
  const buy = t.takerSide === 'SIDE_BUY'
  return (
    <li className="trade-row">
      {/* 方向不只靠颜色：价格前有 ▲（主动买）／▼（主动卖）与读屏文字 */}
      <span className="pxwrap">
        <span className={cx('side', buy ? 'buy-t' : 'sell-t')} role="img" aria-label={tr(buy ? 'trades.buy' : 'trades.sell')}>{buy ? '▲' : '▼'}</span>
        <span className={cx('px', buy ? 'buy-t' : 'sell-t')}>{formatFixed(t.price, sym.priceScale)}</span>
      </span>
      <span className="qty">{formatFixed(t.qty, sym.qtyScale)}</span>
      <span className="tm">{timeOfDay(t.tsNs)}</span>
    </li>
  )
}

export function TradesList({ view, sym }: { view: TradesView; sym: SymbolInfo }) {
  const { t } = useTranslation('market')
  return (
    <section className="panel trades" aria-label={t('trades.title')}>
      <div className="book-cols">
        <span>{t('book.price', { quote: quoteOf(sym) })}</span>
        <span>{t('book.qty')}</span>
        <span>{t('trades.time')}</span>
      </div>
      {view.stale && <p className="trades-note" role="status">{t('trades.stale')}</p>}
      {view.history === 'off' && view.trades.length > 0 && <p className="trades-note">{t('trades.noHistory')}</p>}
      {view.trades.length === 0 ? (
        view.history === 'error' ? (
          <p className="trades-note" role="status">{t('trades.error')}</p> // 取失败不能显示成「暂无成交」
        ) : (
          <EmptyState>{view.history === 'off' ? t('trades.emptyLive') : t('trades.empty')}</EmptyState>
        )
      ) : (
        <ul className="trade-list">{view.trades.map((r) => <Row key={r.tradeId.toString()} t={r} sym={sym} />)}</ul>
      )}
    </section>
  )
}
