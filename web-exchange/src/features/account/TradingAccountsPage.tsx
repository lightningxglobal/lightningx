// /account/trading-accounts：交易账户管理。页首标题与数量；设置行列出全部账户（名称、编号、类型、「目前」徽章、切换、划转）；
// 新建与划转都在对话框里。设计里账户改名本期不做，所以没有改名入口。没有账户列表来源时显示「本环境尚未开启此功能」。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { MAX_TRADING_ACCOUNTS, type SubAccount } from '../../api/subaccounts'
import { describeError } from '../../shared/errors/errors'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, ErrorState, LocalTime, Skeleton, Tag, UnavailableState } from '../../shared/ui'
import { useAccountName, useSwitchAccount } from './AccountSwitcher'
import { RowIcon } from './icons'
import { MockHint } from './mock'
import { useTradingAccounts } from './tradingAccounts'
import { tradingAccountsEnabled } from './tradingMock'

export function TradingAccountsPage() {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const ta = useTradingAccounts()
  const nameOf = useAccountName()
  usePageTitle(tc('nav.tradingAccounts'))

  const switchAccount = useSwitchAccount()
  const [switchingId, setSwitchingId] = useState<string | null>(null)
  const switchTo = (a: SubAccount) => {
    setSwitchingId(a.id)
    void switchAccount(a.id).finally(() => setSwitchingId(null))
  }

  let body
  if (ta.state === 'idle' || ta.state === 'loading') body = <Skeleton rows={4} />
  else if (ta.state === 'unavailable') body = <><UnavailableState />{!tradingAccountsEnabled() && <MockHint trading />}</>
  else if (ta.state === 'error') body = <ErrorState message={t('trading.loadFailed')} detail={<span className="muted">{describeError(ta.error).message}</span>} onRetry={ta.reload} />
  else {
    body = (
      <ul className="acct-card" aria-label={tc('nav.tradingAccounts')} data-testid="trading-account-list">
        {ta.list.map((a) => {
          const current = a.id === ta.currentId
          return (
            <li key={a.id} className="acct-row" data-testid={`trading-row-${a.id}`}>
              <span className="acct-row-badge"><RowIcon name="wallet" /></span>
              <div className="acct-row-text">
                <strong>{nameOf(a)}</strong>
                <span className="muted">
                  <span className="num">{t('trading.idLabel', { id: a.id })}</span>
                  {a.createdAtNs !== null && <> · {t('trading.created')} <LocalTime tsNs={a.createdAtNs} /></>}
                </span>
              </div>
              <Tag tone={a.isMain ? 'accent' : 'neutral'}>{a.isMain ? t('trading.kind.main') : t('trading.kind.sub')}</Tag>
              {current && <Tag tone="ok">{t('trading.current')}</Tag>}
              <div className="acct-row-actions">
                <Button disabled={current || ta.switching} loading={switchingId === a.id} onClick={() => switchTo(a)}>{t('trading.switch')}</Button>
              </div>
            </li>
          )
        })}
      </ul>
    )
  }

  const available = ta.state === 'available'
  return (
    <main className="acct-main" data-testid="trading-accounts-page">
      <header className="acct-head">
        <div>
          <h1>{tc('nav.tradingAccounts')}</h1>
          <p className="muted">{t('trading.description')}</p>
          {available && <p className="muted num" data-testid="trading-count">{t('trading.count', { count: ta.list.length, max: MAX_TRADING_ACCOUNTS })}</p>}
        </div>
        {available && (
          <div className="acct-actions">
            <Button variant="primary" disabled={ta.full} onClick={() => ta.setCreateOpen(true)}>{ta.full ? t('trading.newAccountFull') : t('trading.newAccount')}</Button>
          </div>
        )}
      </header>
      {body}
    </main>
  )
}
