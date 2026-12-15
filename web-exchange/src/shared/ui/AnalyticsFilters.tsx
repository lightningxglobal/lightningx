import { useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import type { AnalyticsBounds, AnalyticsCoverage } from '../../api/futuresAnalytics'
import { Button } from './Button'
import { Notice } from './states'

const DAY_MS = 86_400_000

function dayAt(milliseconds: number): string {
  return new Date(milliseconds).toISOString().slice(0, 10)
}

export function recentBounds(days: number, now = Date.now()): AnalyticsBounds {
  return {
    start: `${dayAt(now - (days - 1) * DAY_MS)}T00:00:00Z`,
    end: `${dayAt(now + DAY_MS)}T00:00:00Z`,
  }
}

export function AnalyticsFilters({ bounds, onChange }: { bounds: AnalyticsBounds; onChange: (bounds: AnalyticsBounds) => void }) {
  const { t } = useTranslation('assets')
  const [draft, setDraft] = useState<AnalyticsBounds | null>(null)
  const start = draft?.start ?? bounds.start.slice(0, 10)
  const end = draft?.end ?? dayAt(Date.parse(bounds.end) - DAY_MS)
  const endMs = Date.parse(`${end}T00:00:00Z`)
  const duration = endMs - Date.parse(`${start}T00:00:00Z`)
  const valid = Number.isFinite(duration) && duration >= 0 && duration < 366 * DAY_MS

  function submit(event: FormEvent) {
    event.preventDefault()
    if (!valid) return
    onChange({ start: `${start}T00:00:00Z`, end: `${dayAt(endMs + DAY_MS)}T00:00:00Z` })
    setDraft(null)
  }

  return (
    <form className="ui-analytics-filters" onSubmit={submit}>
      <div className="ui-analytics-filters">
        {([7, 30, 90, 365] as const).map((days) => (
          <Button key={days} type="button" size="sm" onClick={() => { setDraft(null); onChange(recentBounds(days)) }}>
            {t(`analytics.range.d${days}`)}
          </Button>
        ))}
      </div>
      <label>{t('analytics.from')} <input className="ui-input" type="date" required value={start} onChange={(event) => setDraft({ start: event.target.value, end })} /></label>
      <label>{t('analytics.to')} <input className="ui-input" type="date" required value={end} onChange={(event) => setDraft({ start, end: event.target.value })} /></label>
      <Button type="submit" size="sm" disabled={!valid}>{t('analytics.apply')}</Button>
      {!valid && <span role="status">{t('analytics.invalidRange')}</span>}
    </form>
  )
}

export function CoverageNotice({ coverage, label }: { coverage: AnalyticsCoverage; label: string }) {
  const { t } = useTranslation('assets')
  if (coverage.state === 'complete') return null
  return (
    <Notice kind="info">
      {label} · {t(`analytics.coverage.${coverage.state}`)}
      {coverage.from !== null && <span> · {t('analytics.coveredFrom', { time: coverage.from })}</span>}
      {coverage.through !== null && <span> · {t('analytics.through', { time: coverage.through })}</span>}
    </Notice>
  )
}
