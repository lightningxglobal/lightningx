import {useAccountUpdates} from '../../app/rust/Account'
import {read,rust} from '../../api/rust/http'
// /account/overview：账户总览。身份卡（头像占位、用户名、账户编号、当前交易账户）、资产卡（当前账户的权益、可用、已用保证金、
// 未实现盈亏）、安全概况卡（只显示已知项）、快捷入口。数据只来自现有的读口；没有读口的项显示「—」而不是编一个值：
//   - 账户等级：今天没有读口，所以不显示等级徽章；
//   - 资产：余额读口没开（单进程后端）时按 7.4 显示「本环境尚未开启此功能」；缺标记价的权益显示「—」；
//   - 安全项：只显示本次登录期间在安全中心亲眼见到的结果。
// 不画资产曲线：后端没有历史权益。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { getBalance, type AssetBalance, type Dec } from '../../api/accountRead'
import { listApiKeys } from '../../api/apikeys'
import { useRemote } from '../../app/data/useRemote'
import { PATHS, tradePath } from '../../app/paths'
import { useSession } from '../../app/session/SessionProvider'
import { formatAmount } from '../../shared/format/number'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, ErrorState, Notice, Num, Skeleton, Tag, UnavailableState, type Tone } from '../../shared/ui'
import { useAccountName } from './AccountSwitcher'
import { useToken } from './common'
import { RowIcon } from './icons'
import { useSecurityKnown } from './securityKnown'
import { useTradingAccounts } from './tradingAccounts'

const fmt = (d: Dec | null | undefined): string | null => (d === null || d === undefined ? null : formatAmount(d.value, d.scale))

/** 展示用的资产：优先 USDT（结算币），没有就取第一个；一个币种一张，不跨币种相加。 */
function pickAsset(assets: readonly AssetBalance[]): AssetBalance | undefined {
  return assets.find((a) => a.asset === 'USDT') ?? assets[0]
}

function Stat({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="acct-stat">
      <span className="muted">{label}</span>
      <strong className="acct-stat-value">{children}</strong>
    </div>
  )
}

export function OverviewPage() {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const token = useToken()
  const { session } = useSession()
  const ta = useTradingAccounts()
  const nameOf = useAccountName()
  const profile=useRemote(rust && token ? ()=>read<{id:number;email:string;full_name:string|null;kyc_status:string}>('user/profile',token):null,[token])
  const user = profile.data?.email ?? session?.username ?? ''
  const known = useSecurityKnown(user)
  const [copied, setCopied] = useState(false)
  usePageTitle(tc('nav.overview'))

  const balance = useRemote(token === null ? null : () => getBalance(token), [token], { capability: 'accounts' })
  useAccountUpdates(balance.reload)
  const keys = useRemote(token === null ? null : () => listApiKeys(token), [token], { capability: 'api-keys' })
  const active = ta.state === 'available' ? ta.list.find((a) => a.id === ta.currentId) : undefined
  // 所选账户存在而列表没读到（读失败、超时、不含它）：令牌属于它，按编号显示，不能写成主账户（与顶栏同一条规矩）
  const accountName = active !== undefined ? nameOf(active) : ta.selectedId !== null ? t('trading.accountById', { id: ta.selectedId }) : tc('nav.mainAccount')
  const accountId = active?.id ?? ta.selectedId ?? profile.data?.id.toString() ?? null
  const asset = balance.data === null ? undefined : pickAsset(balance.data.assets)

  const status = (v: boolean | undefined, yes: string, no: string): { tone: Tone; text: string } =>
    v === undefined ? { tone: 'neutral', text: tc('state.dash') } : v ? { tone: 'ok', text: yes } : { tone: 'neutral', text: no }
  const email = status(known.emailVerified, t('status.verified'), t('status.disabled'))
  const totp = status(known.totp, t('status.enabled'), t('status.disabled'))
  const recovery = known.recovery === undefined ? { tone: 'neutral' as const, text: tc('state.dash') } : { tone: known.recovery > 0 ? ('ok' as const) : ('neutral' as const), text: t('rows.recovery.count', { count: known.recovery }) }
  const activeKeys = keys.data === null ? null : keys.data.filter((k) => !k.revoked).length

  let assets
  if (balance.state.kind === 'unavailable') assets = <UnavailableState />
  else if (balance.state.kind === 'loading') assets = <Skeleton rows={3} />
  else if (balance.state.kind === 'error') assets = <ErrorState {...(balance.state.message === undefined ? {} : { message: balance.state.message })} {...(balance.state.onRetry === undefined ? {} : { onRetry: balance.state.onRetry })} />
  else if (asset === undefined) assets = <p className="muted">{t('overview.noAssets')}</p>
  else {
    const pnl = fmt(asset.trading.unrealizedPnl)
    assets = (
      <>
        <p className="muted acct-ov-asset">{t('overview.assetNote', { asset: asset.asset })}</p>
        <div className="acct-stats">
          <Stat label={t('overview.equity')}><Num value={fmt(asset.equity)} suffix={asset.equity === null ? undefined : ` ${asset.asset}`} /></Stat>
          <Stat label={t('overview.available')}><Num value={fmt(asset.trading.available)} suffix={` ${asset.asset}`} /></Stat>
          <Stat label={t('overview.margin')}><Num value={fmt(asset.trading.positionMargin)} suffix={` ${asset.asset}`} /></Stat>
          <Stat label={t('overview.pnl')}><Num value={pnl} signed suffix={pnl === null ? undefined : ` ${asset.asset}`} /></Stat>
        </div>
      </>
    )
  }

  const links: { to: string; label: string }[] = [
    { to: tradePath('BTC_USDT'), label: tc('nav.trade') },
    { to: PATHS.assets, label: tc('nav.assets') },
    { to: PATHS.historyOrders, label: tc('nav.historyOrders') },
    { to: PATHS.historyFills, label: tc('nav.historyFills') },
    { to: PATHS.apiKeys, label: tc('nav.apiKeys') },
  ]

  return (
    <main className="acct-main" data-testid="overview-page">
      <header className="acct-head">
        <div>
          <h1>{tc('nav.overview')}</h1>
          <p className="muted">{t('overview.description')}</p>
        </div>
      </header>

      <section className="acct-card acct-ov-id" aria-label={t('overview.identity')} data-testid="overview-identity">
        <span className="acct-avatar" aria-hidden="true">{(user.charAt(0) || '?').toUpperCase()}</span>
        <div className="acct-ov-id-text">
          <strong className="acct-ov-name">{user === '' ? tc('session.signedIn') : user}</strong>
          {profile.data?.full_name && <p>{profile.data.full_name}</p>}
          <span className="muted">
            {t('overview.accountId')}{' '}
            <span className="num" data-testid="overview-account-id">{accountId ?? tc('state.dash')}</span>
            {accountId !== null && (
              <Button size="sm" variant="ghost" onClick={() => { void navigator.clipboard?.writeText(accountId).then(() => setCopied(true), () => undefined) }}>{copied ? t('secret.copied') : t('secret.copy')}</Button>
            )}
          </span>
          <span className="muted">{t('overview.currentAccount')} <Tag tone="accent">{accountName}</Tag></span>
        </div>
      </section>

      <div className="acct-ov-grid">
        <section className="acct-card acct-ov-card" aria-label={t('overview.assets')} data-testid="overview-assets">
          <h2>{t('overview.assets')}</h2>
          {assets}
          <div className="acct-actions">
            <Link className="ui-btn ui-btn-primary ui-btn-md" to={PATHS.assets}>{t('overview.toAssets')}</Link>
            <Link className="ui-btn ui-btn-default ui-btn-md" to={PATHS.assets}>{t('overview.transferFunding')}</Link>
          </div>
        </section>

        <section className="acct-card acct-ov-card" aria-label={t('overview.security')} data-testid="overview-security">
          <h2>{t('overview.security')}</h2>
          <ul className="acct-ov-list">
            <li><RowIcon name="mail" /><span>{t('rows.email.name')}</span><Tag tone={email.tone}>{email.text}</Tag></li>
            <li><RowIcon name="shield" /><span>{t('rows.totp.name')}</span><Tag tone={totp.tone}>{totp.text}</Tag></li>
            <li><RowIcon name="recovery" /><span>{t('rows.recovery.name')}</span><Tag tone={recovery.tone}>{recovery.text}</Tag></li>
            <li><RowIcon name="key" /><span>{t('rows.apiKeys.name')}</span>{activeKeys === null ? <Tag tone="neutral">{tc('state.dash')}</Tag> : <Tag tone={activeKeys > 0 ? 'accent' : 'neutral'}>{t('overview.keyCount', { count: activeKeys })}</Tag>}</li>
          </ul>
          <p className="muted">{t('overview.securityNote')}</p>
          <div className="acct-actions"><Link className="ui-btn ui-btn-default ui-btn-md" to={PATHS.security}>{t('overview.toSecurity')}</Link></div>
        </section>
      </div>

      <nav className="acct-quick" aria-label={t('overview.quick')}>
        {links.map((l) => <Link key={l.to} className="acct-quick-link" to={l.to}>{l.label}</Link>)}
      </nav>

      {ta.state === 'available' && ta.currentId === null && <Notice kind="info">{t('overview.noAccountId')}</Notice>}
    </main>
  )
}
