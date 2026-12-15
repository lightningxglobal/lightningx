import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { getPositionHistory, type HistoricalPosition, type PositionHistoryPage } from '../../api/futuresAnalytics'
import { useCursorPages } from '../../app/data/useCursorPages'
import { loginPath, tradePath } from '../../app/paths'
import { DataTable, Num, Pagination, Tag, type Column } from '../../shared/ui'
import { codeOf } from '../../shared/errors/errors'
import { formatAmount } from '../../shared/format/number'
import { AnalyticsFilters, CoverageNotice, recentBounds } from '../../shared/ui/AnalyticsFilters'

const NUMERIC = ['quantity', 'entry', 'exit', 'realized', 'fees', 'funding', 'net'] as const
const CLOSE_KINDS = { trade: 'closeTrade', liquidation: 'closeLiquidation', adl: 'closeAdl', mixed: 'closeMixed' } as const

export function PositionHistoryPanel({ token, symbol, currentSymbol }: { token: string; symbol: string | undefined; currentSymbol: string }) {
  const { t } = useTranslation()
  const [bounds, setBounds] = useState(() => recentBounds(30))
  if (token === '') return <Link className="ui-btn ui-btn-default ui-btn-md" to={loginPath(tradePath(currentSymbol))}>{t('nav.login')}</Link>
  return (
    <div className="ui-analytics-results">
      <AnalyticsFilters bounds={bounds} onChange={setBounds} />
      <HistoryResults key={JSON.stringify([token, symbol, bounds])} token={token} symbol={symbol} bounds={bounds} />
    </div>
  )
}

function HistoryResults({ token, symbol, bounds }: { token: string; symbol: string | undefined; bounds: ReturnType<typeof recentBounds> }) {
  const { t } = useTranslation('assets')
  const pages = useCursorPages<HistoricalPosition, string, PositionHistoryPage>((cursor, signal) => getPositionHistory(token, symbol, bounds, cursor, signal), [token, symbol, bounds], {
    capability: 'position-history',
    resetOnError: (error) => codeOf(error) === 6010,
  })
  const coverage = pages.data?.coverage
  const columns: Column<HistoricalPosition>[] = [
    { key: 'symbol', header: t('common.filterSymbol'), render: (row) => row.symbol },
    { key: 'side', header: t('common.filterSide'), render: (row) => <Tag tone={row.side === 'LONG' ? 'buy' : 'sell'}>{t(row.side === 'LONG' ? 'analytics.long' : 'analytics.short')}</Tag> },
    { key: 'opened', header: t('analytics.opened'), render: (row) => <Num value={row.openedAt} /> },
    { key: 'closed', header: t('analytics.closed'), render: (row) => row.closedAt },
    ...NUMERIC.map((key) => ({
      key,
      header: t(`analytics.${key}`),
      numeric: true,
      render: (row: HistoricalPosition) => {
        const value = row[key]
        return <Num value={value === null ? null : formatAmount(value.value, value.scale)} suffix={key === 'quantity' ? undefined : ` ${row.asset}`} />
      },
    })),
    { key: 'closeKind', header: t('analytics.closeKind'), render: (row) => {
      const kind = Object.hasOwn(CLOSE_KINDS, row.closeKind) ? CLOSE_KINDS[row.closeKind as keyof typeof CLOSE_KINDS] : undefined
      return <>{kind === undefined ? row.closeKind : t(`analytics.${kind}`)}{row.partial && <> <Tag tone="warn">{t('analytics.partialPosition')}</Tag></>}</>
    } },
  ]
  return (
    <>
      {pages.state.kind === 'ready' && coverage !== undefined && <CoverageNotice coverage={coverage} label={t('analytics.positions')} />}
      <DataTable label={t('analytics.positions')} columns={columns} rows={pages.rows} rowKey={(row) => row.id} state={pages.state}
        emptyMessage={t(coverage?.state === 'complete' ? 'analytics.noPositions' : 'analytics.unknownPositions')} />
      {(pages.hasPrev || pages.hasNext) && <Pagination page={pages.page} hasPrev={pages.hasPrev} hasNext={pages.hasNext} onPrev={pages.prev} onNext={pages.next} disabled={pages.state.kind === 'loading'} />}
    </>
  )
}
