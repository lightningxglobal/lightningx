import { useEffect, useState } from 'react'
import { Link } from 'react-router'
import { useTranslation } from 'react-i18next'
import { read } from '../../api/rust/http'
import { PATHS } from '../../app/paths'
import { Button, ErrorNotice, Skeleton, Tag } from '../../shared/ui'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { useToken } from './common'

type Risk = { new_address: boolean; new_device: boolean; repeated_failures: boolean }
type Event = { risk?: Risk | null; id: string; action: string; time: string; ip: string | null; browser: string | null }

export function SecurityHistoryPage() {
  const token = useToken()
  const { t } = useTranslation('account')
  usePageTitle(t('history.title'))
  return <main className="acct-main">
    <header className="acct-head">
      <h1>{t('history.title')}</h1>
      <Link to={PATHS.security}>{t('history.back')}</Link>
    </header>
    {token && <History key={token} token={token} />}
  </main>
}

function History({ token }: { token: string }) {
  const { t } = useTranslation('account')
  const [events, setEvents] = useState<Event[]>([])
  const [before, setBefore] = useState('')
  const [more, setMore] = useState(false)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>()
  useEffect(() => {
    const controller = new AbortController()
    void read<{events: Event[]}>('auth/history' + (before ? '?before=' + before : ''), token, undefined, controller.signal)
      .then(({ events: rows }) => {
        if (controller.signal.aborted) return
        setEvents((prev) => before ? [...prev, ...rows] : rows)
        setMore(rows.length === 50)
        setLoading(false)
      }).catch((e: unknown) => {
        if (!controller.signal.aborted) setError(e)
      })
    return () => controller.abort()
  }, [before, token])
  return <>
    <ul className="acct-card">
      {events.map((item) => <li className="acct-row" key={item.id}>
        <div className="acct-row-text">
          <strong>{item.action.replaceAll('_', ' ')}</strong>
          {item.risk?.new_address && <Tag tone="warn">{t('history.address')}</Tag>}
          {item.risk?.new_device && <Tag tone="warn">{t('history.device')}</Tag>}
          {item.risk?.repeated_failures && <Tag tone="warn">{t('history.repeated')}</Tag>}
          {item.ip && <span className="muted">{item.ip} · {item.browser}</span>}
        </div>
        {item.action.endsWith('_failed') && <Tag tone="warn">{t('history.failed')}</Tag>}
        <time dateTime={item.time}>{new Date(item.time).toLocaleString()}</time>
      </li>)}
    </ul>
    {error !== undefined ? <ErrorNotice error={error} /> : loading ? <Skeleton rows={3} /> :
      more ? <Button onClick={() => { setLoading(true); setBefore(events.at(-1)!.id) }}>{t('history.more')}</Button> :
      events.length === 0 && <p>{t('history.empty')}</p>}
  </>
}
