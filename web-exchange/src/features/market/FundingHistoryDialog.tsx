// 资金费率历史（行情条上资金费率格的「历史」入口）：已结算轮次的费率、覆盖率与备注，最近的在前；要更早的点「载入更早」。
// 数据进弹窗取一次，不轮询（useFundingHistory）。本环境没有这个接口（只有公共行情网关有）或取失败时在弹窗里说明，不影响行情条和别的区块。
import { useTranslation } from 'react-i18next'
import type { FetchFundingHistory, FundingRound } from '../../api/market'
import { formatFixed } from '../../shared/format/fixed'
import { Button, Dialog, EmptyState, HelpPopover, LocalTime, Num, Skeleton, Tag, Tooltip } from '../../shared/ui'
import { formatRate } from './TickerBar'
import { useFundingHistory } from './useFundingHistory'

/** 覆盖率千分比 → 百分数一位小数（1000 → 100.0%）。 */
export const formatCoverage = (permille: bigint): string => `${formatFixed(permille, 1)}%`

function Notes({ r }: { r: FundingRound }) {
  const { t } = useTranslation('market')
  const flags: { on: boolean; label: string; hint: string }[] = [
    { on: r.degraded, label: t('funding.degraded'), hint: t('funding.degradedHint') },
    { on: r.unpriced, label: t('funding.unpriced'), hint: t('funding.unpricedHint') },
    { on: r.fallback, label: t('funding.fallback'), hint: t('funding.fallbackHint') },
  ]
  const shown = flags.filter((f) => f.on)
  if (shown.length === 0) return null
  return (
    <span className="fh-notes">
      {shown.map((f) => (
        <Tooltip key={f.label} content={f.hint}><span tabIndex={0}><Tag tone="warn">{f.label}</Tag></span></Tooltip>
      ))}
    </span>
  )
}

function HistoryHelp() {
  const { t } = useTranslation('market')
  return (
    <HelpPopover title={t('funding.helpTitle')}>
      <dl className="fh-help">
        <dt>{t('funding.rate')}</dt>
        <dd>{t('funding.rateHelp')}</dd>
        <dt>{t('funding.coverage')}</dt>
        <dd>{t('funding.coverageHelp')}</dd>
        <dt>{t('funding.notes')}</dt>
        <dd>
          <ul>
            <li><strong>{t('funding.degraded')}</strong> — {t('funding.degradedHint')}</li>
            <li><strong>{t('funding.unpriced')}</strong> — {t('funding.unpricedHint')}</li>
            <li><strong>{t('funding.fallback')}</strong> — {t('funding.fallbackHint')}</li>
          </ul>
        </dd>
      </dl>
    </HelpPopover>
  )
}

function Body({ symbol, fetchPage }: { symbol: string; fetchPage: FetchFundingHistory }) {
  const { t } = useTranslation('market')
  const h = useFundingHistory(symbol, fetchPage, true)
  if (h.status === 'loading') return <Skeleton rows={4} />
  if (h.status === 'off') return <EmptyState>{t('funding.off')}</EmptyState>
  if (h.status === 'error' && h.rounds.length === 0) return <p className="fh-note" role="status">{t('funding.error')}</p>
  if (h.rounds.length === 0) return <EmptyState>{t('funding.empty')}</EmptyState>
  return (
    <div className="fh">
      <table className="ui-table fh-table" aria-label={t('funding.table')}>
        <thead>
          <tr>
            <th scope="col">{t('funding.settledAt')}</th>
            <th scope="col" className="r">{t('funding.rate')}</th>
            <th scope="col" className="r">{t('funding.coverage')}</th>
            <th scope="col">{t('funding.notes')}</th>
          </tr>
        </thead>
        <tbody>
          {h.rounds.map((r) => (
            <tr key={r.roundId.toString()}>
              <td><LocalTime tsNs={r.settledAtNs} /></td>
              <td className="r"><Num value={formatRate(r.settledRate)} direction={r.settledRate.value > 0n ? 'up' : r.settledRate.value < 0n ? 'down' : 'flat'} /></td>
              <td className="r num">{r.coverage === null ? '—' : formatCoverage(r.coverage)}</td>
              <td><Notes r={r} /></td>
            </tr>
          ))}
        </tbody>
      </table>
      {h.moreFailed && <p className="fh-note" role="status">{t('funding.moreFailed')}</p>}
      <div className="fh-foot">
        {h.exhausted ? (
          <span className="muted">{t('funding.exhausted')}</span>
        ) : (
          <Button size="sm" onClick={h.loadEarlier} loading={h.loadingMore}>{h.loadingMore ? t('funding.loadingEarlier') : t('funding.loadEarlier')}</Button>
        )}
      </div>
    </div>
  )
}

export function FundingHistoryDialog({ symbol, open, onOpenChange, fetchPage }: { symbol: string; open: boolean; onOpenChange: (open: boolean) => void; fetchPage: FetchFundingHistory }) {
  const { t } = useTranslation('market')
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={t('funding.title', { symbol: symbol.replace('_', '/') })} description={t('funding.description')} headerAction={<HistoryHelp />}>
      {open && <Body key={symbol} symbol={symbol} fetchPage={fetchPage} />}
    </Dialog>
  )
}
