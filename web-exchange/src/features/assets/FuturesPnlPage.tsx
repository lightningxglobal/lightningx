import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { getBalance, type Dec } from '../../api/accountRead'
import { FuturesPnlReadError, getFuturesPnl, type AnalyticsBounds, type FuturesPnl, type PnlDay } from '../../api/futuresAnalytics'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { useRemote } from '../../app/data/useRemote'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { DataTable, DataTablePage, Num, Select, StateView, type Column } from '../../shared/ui'
import { AnalyticsFilters, CoverageNotice, recentBounds } from '../../shared/ui/AnalyticsFilters'
import { PnlChart } from './PnlChart'
import { amount } from './format'
import './assets.css'

const AMOUNTS = ['net', 'realized', 'fees', 'funding'] as const
const CHARTS = ['net', 'cumulative', 'equity', 'returnPercent'] as const
const DAILY = ['funding', ...CHARTS, 'netCashFlow'] as const
const OBSERVED = ['observedRealized', 'observedCumulativeRealized'] as const
const DEFAULT_ASSET = 'USDT'
const DAY_MS = 86_400_000

function number(value: Dec | null, percentage = false) {
  return <Num value={value === null ? null : amount(value)} suffix={percentage ? '%' : undefined} />
}

function chartPoints(days: readonly PnlDay[], key: Exclude<keyof PnlDay, 'date'>) {
  const points: { date: string; value: Dec | null }[] = []
  let previous: number | undefined
  for (const day of days) {
    const current = Date.parse(day.date)
    if (previous !== undefined) {
      for (let missing = previous + DAY_MS; missing < current; missing += DAY_MS) {
        points.push({ date: new Date(missing).toISOString().slice(0, 10), value: null })
      }
    }
    points.push({ date: day.date, value: day[key] })
    previous = current
  }
  return points
}

export function FuturesPnlPage() {
  const { t } = useTranslation('assets')
  usePageTitle(t('analytics.pnl'))
  const account = useCurrentAccount()
  if (account === null) return <DataTablePage title={t('analytics.pnl')} table={<StateView state={{ kind: 'loading' }}>{null}</StateView>} />
  return <PnlAccount key={JSON.stringify([account.key, account.token])} token={account.token} />
}

function PnlAccount({ token }: { token: string }) {
  const { t } = useTranslation('assets')
  const [asset, setAsset] = useState(DEFAULT_ASSET)
  const [bounds, setBounds] = useState(() => recentBounds(30))
  const balance = useRemote(() => getBalance(token), [token], { capability: 'accounts' })
  const assets = [...new Set([DEFAULT_ASSET, ...(balance.data?.assets.map((entry) => entry.asset) ?? [])])]
  return (
    <DataTablePage
      title={t('analytics.pnl')}
      description={t('analytics.description')}
      filters={<>
        {assets.length > 1 && <Select label={t('common.filterAsset')} value={asset} onChange={setAsset} options={assets.map((asset) => ({ value: asset, label: asset }))} />}
        <AnalyticsFilters bounds={bounds} onChange={setBounds} />
      </>}
      table={<PnlResults key={JSON.stringify([asset, bounds])} token={token} asset={asset} bounds={bounds} />}
    />
  )
}

function PnlResults({ token, asset, bounds }: { token: string; asset: string; bounds: AnalyticsBounds }) {
  const { t } = useTranslation('assets')
  const remote = useRemote((signal) => getFuturesPnl(token, asset, bounds, signal), [token, asset, bounds], {
    capability: 'futures-pnl',
    errorMessage: (error) => error instanceof FuturesPnlReadError
      ? t(error.reason === 'expired' ? 'analytics.snapshotChanged' : 'analytics.summaryIncomplete')
      : undefined,
  })
  const pnl = remote.data
  const partial = pnl?.coverage.booked.state === 'partial'
  const amountLabels = {
    net: partial ? t('analytics.observedNet') : t('analytics.net'),
    realized: partial ? t('analytics.observedRealizedTotal') : t('analytics.realized'),
    fees: partial ? t('analytics.observedFees') : t('analytics.fees'),
    funding: partial ? t('analytics.observedFunding') : t('analytics.funding'),
  }
  const observed = OBSERVED.filter((key) => pnl?.days.some((day) => day[key] !== null))
  const charts = [...observed, ...CHARTS.filter((key) => {
    if (key === 'net' && observed.includes('observedRealized')) return pnl?.days.some((day) => day.net !== null)
    if (key === 'cumulative' && observed.includes('observedCumulativeRealized')) return pnl?.days.some((day) => day.cumulative !== null)
    return true
  })]
  const cumulativeLabel = partial ? t('analytics.observedCumulativeNet') : t('analytics.cumulative')
  const dailyLabels: Partial<Record<Exclude<keyof PnlDay, 'date'>, string>> = {
    funding: amountLabels.funding, net: amountLabels.net, cumulative: cumulativeLabel,
  }
  const daily: Column<PnlDay>[] = [
    { key: 'date', header: t('analytics.date'), render: (day) => day.date },
    ...[...observed, ...DAILY].map((key) => ({ key, header: dailyLabels[key] ?? t(`analytics.${key}`), numeric: true, render: (day: PnlDay) => number(day[key], key === 'returnPercent') })),
  ]
  type SymbolSummary = FuturesPnl['symbols'][number]
  const symbols: Column<SymbolSummary>[] = [
    { key: 'symbol', header: t('common.filterSymbol'), render: (row) => row.symbol ?? t('analytics.unattributed') },
    ...AMOUNTS.map((key) => ({ key, header: amountLabels[key], numeric: true, render: (row: SymbolSummary) => number(row[key]) })),
  ]

  return (
    <StateView state={remote.state}>
      {pnl !== null && <div className="ui-analytics-results">
        <div className="as-analytics-summary" aria-label={t('analytics.settlementAsset', { asset })}>
          {AMOUNTS.map((key) => (
            <div key={key}><span>{amountLabels[key]}</span><strong>{number(pnl.totals[key])} {asset}</strong></div>
          ))}
        </div>
        <CoverageNotice coverage={pnl.coverage.booked} label={partial ? t('analytics.bookedSettlements') : t('analytics.booked')} />
        {pnl.coverage.equity.state === 'unavailable' && <p role="status">{t('analytics.noEquity')}</p>}
        {pnl.coverage.equity.state !== 'unavailable' && <CoverageNotice coverage={pnl.coverage.equity} label={t('analytics.equity')} />}
        <CoverageNotice coverage={pnl.coverage.cashFlows} label={t('analytics.netCashFlow')} />
        <div className="as-analytics-charts">
          {charts.map((key) => {
            const title = key === 'net' ? t(partial ? 'analytics.observedDailyNet' : 'analytics.dailyPnl')
              : key === 'cumulative' ? cumulativeLabel : t(`analytics.${key}`)
            const points = chartPoints(pnl.days, key)
            return <section key={key}>
              <h2>{title}</h2>
              {points.some((point) => point.value !== null)
                ? <PnlChart label={title} points={points} bars={key === 'net' || key === 'observedRealized'} />
                : <p className="muted">{t('analytics.noValues')}</p>}
            </section>
          })}
        </div>
        <h2>{t('analytics.daily')}</h2>
        <DataTable label={t('analytics.daily')} columns={daily} rows={pnl.days} rowKey={(day) => day.date} />
        <h2>{t('analytics.bySymbol')}</h2>
        <DataTable label={t('analytics.bySymbol')} columns={symbols} rows={pnl.symbols} rowKey={(row) => row.symbol ?? ''} />
      </div>}
    </StateView>
  )
}
