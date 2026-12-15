import { useTranslation } from 'react-i18next'
import type { SymbolInfo } from '../../api/types'
import { formatFixed } from '../../shared/format/fixed'
import { formatTimeUtc, formatUtcDateTime } from '../../shared/format/time'
import { EmptyState, cx } from '../../shared/ui'
import { quoteOf } from './symbolNames'
import { useLiquidations } from './useLiquidations'

export function LiquidationsList({ sym }: { sym: SymbolInfo }) {
  const { t } = useTranslation('market')
  const view = useLiquidations(sym.symbol)
  return (
    <section className="panel trades" aria-label={t('liquidations.title')}>
      <div className="book-cols">
        <span>{t('book.price', { quote: quoteOf(sym) })}</span>
        <span>{t('book.qty')}</span>
        <span>{t('liquidations.time')}</span>
      </div>
      {view.status !== 'live' && <p className="trades-note" role="status">{t(`liquidations.${view.status}`)}</p>}
      {view.gap && <p className="trades-note" role="status">{t('liquidations.gap')}</p>}
      {view.status === 'live' && view.rows.length === 0 && <EmptyState>{t('liquidations.empty')}</EmptyState>}
      {view.rows.length > 0 && <ul className="trade-list">{view.rows.map((row) => {
        const buy = row.side === 'SIDE_BUY'
        const direction = buy ? 'buy-t' : 'sell-t'
        return (
          <li className="trade-row" key={row.eventId}>
            <span className="pxwrap">
              <span className={cx('side', direction)} role="img" aria-label={t(buy ? 'liquidations.buy' : 'liquidations.sell')}>{buy ? '▲' : '▼'}</span>
              <span className={cx('px', direction)}>{formatFixed(row.price.value, row.price.scale)}</span>
            </span>
            <span className="qty">{formatFixed(row.qty.value, row.qty.scale)}</span>
            <span className="tm" title={`${formatUtcDateTime(row.tsNs)} UTC`}>{formatTimeUtc(row.tsNs).slice(0, 12)}</span>
          </li>
        )
      })}</ul>}
    </section>
  )
}
