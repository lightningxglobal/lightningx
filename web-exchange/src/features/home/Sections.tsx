// 首页的其余几块：主视觉、能力卡、账户概况一行、注册引导、页脚。
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import openApiUrl from '../../../../docs/api/openapi.yaml?url'
import asyncApiUrl from '../../../asyncapi.yaml?url'
import { getBalance, type Dec } from '../../api/accountRead'
import type { SymbolInfo } from '../../api/types'
import { useRemote } from '../../app/data/useRemote'
import { PATHS } from '../../app/paths'
import { BRAND } from '../../shared/brand'
import { setLanguage, useLanguage } from '../../shared/i18n'
import { LANGUAGES, usePref, type Language } from '../../shared/prefs/prefs'
import { BrandMark, Dialog } from '../../shared/ui'
import { amountText } from './format'
import { FeatureIcon, type FeatureIconName } from './icons'
import { TradingPreview } from './TradingPreview'

/** 主视觉：交易入口与行情快照。 */
export function Hero({ loggedIn, previewSymbol, loadingSymbols }: { loggedIn: boolean; previewSymbol: SymbolInfo | undefined; loadingSymbols: boolean }) {
  const { t } = useTranslation('home')
  return (
    <section className="hm-hero" aria-labelledby="hm-hero-title">
      <div className="hm-hero-layout">
        <div className="hm-hero-copy">
          <h1 id="hm-hero-title">{t('hero.title')}</h1>
          <p className="hm-sub">{t('hero.subtitle')}</p>
          <div className="hm-cta">
            <Link to={PATHS.trade} className="ui-btn ui-btn-primary ui-btn-lg">{loggedIn ? t('hero.goTrade') : t('hero.tradeNow')}</Link>
            <Link to={loggedIn ? PATHS.assets : PATHS.register} className="ui-btn ui-btn-default ui-btn-lg">{loggedIn ? t('hero.assets') : t('hero.register')}</Link>
          </div>
        </div>
        <TradingPreview symbol={previewSymbol} loading={loadingSymbols} />
      </div>
    </section>
  )
}

const nonNegative = (d: Dec): Dec => (d.value < 0n ? { ...d, value: 0n } : d)

/** 已登录：一行账户概况（币种：有 USDT 用 USDT，否则第一个合计不为 0 的）（读口没开或取不到就整行不显示，不造假）。 */
export function AccountLine({ token }: { token: string }) {
  const { t } = useTranslation('home')
  const { t: tc } = useTranslation()
  const hidden = usePref('hideAmounts') === true
  const balance = useRemote(() => getBalance(token), [token], { capability: 'accounts' })
  const view = balance.data
  if (balance.state.kind !== 'ready' || view === null) return null
  const a = view.assets.find((x) => x.asset === 'USDT') ?? view.assets.find((x) => x.total.value !== 0n)
  if (a === undefined) return null
  const risk = view.risk.find((r) => r.asset === a.asset)
  // 与资产页同口径：没有 risk 行取交易账户可用的正数部分；缺标记价（unknown）时不是 0，是「—」
  const free = risk === undefined ? nonNegative(a.trading.available) : risk.riskState === 'unknown' ? null : nonNegative(risk.free)
  const show = (d: Parameters<typeof amountText>[0] | null): string => (d === null ? tc('state.dash') : hidden ? '••••••' : amountText(d))
  return (
    <section className="hm-account" aria-label={t('account.label')} data-testid="home-account">
      <span className="hm-account-label">{t('account.label')}</span>
      <dl>
        <div><dt className="muted">{t('account.equity')}</dt><dd className="num">{show(a.equity)} {a.asset}</dd></div>
        <div><dt className="muted">{t('account.available')}</dt><dd className="num">{show(free)} {a.asset}</dd></div>
      </dl>
      <Link to={PATHS.assets} className="hm-more">{t('account.viewAssets')}</Link>
    </section>
  )
}

const FEATURES: readonly { key: 'perp' | 'data' | 'api' | 'security'; icon: FeatureIconName }[] = [
  { key: 'perp', icon: 'perp' },
  { key: 'data', icon: 'data' },
  { key: 'api', icon: 'api' },
  { key: 'security', icon: 'security' },
]

/** 能力卡：只写系统真有的。 */
export function Features() {
  const { t } = useTranslation('home')
  return (
    <section className="hm-section hm-capabilities" aria-labelledby="hm-features-title">
      <header className="hm-section-head">
        <h2 id="hm-features-title">{t('features.title')}</h2>
      </header>
      <ul className="hm-features">
        {FEATURES.map((f) => (
          <li key={f.key} className="hm-feature">
            <span className="hm-feature-badge"><FeatureIcon name={f.icon} /></span>
            <div className="hm-feature-copy">
              <h3>{t(`features.${f.key}.title`)}</h3>
              <p>{t(`features.${f.key}.body`)}</p>
            </div>
          </li>
        ))}
      </ul>
    </section>
  )
}

export function Resources() {
  const { t } = useTranslation('home')
  return (
    <section className="hm-section" aria-labelledby="hm-resources-title">
      <header className="hm-section-head">
        <h2 id="hm-resources-title">{t('resources.title')}</h2>
      </header>
      <div className="hm-resources">
        <article className="hm-resource">
          <span className="hm-feature-badge"><FeatureIcon name="data" /></span>
          <h3>{t('footer.academy.title')}</h3>
          <p>{t('footer.academy.body')}</p>
          <div className="hm-resource-links">
            <Link to={PATHS.markets}>{t('resources.browseMarkets')}</Link>
            <Link to={PATHS.trade}>{t('footer.trade')}</Link>
          </div>
        </article>
        <article className="hm-resource">
          <span className="hm-feature-badge"><FeatureIcon name="api" /></span>
          <h3>{t('footer.apiDocs.title')}</h3>
          <p>{t('footer.apiDocs.body')}</p>
          <div className="hm-resource-links">
            <a href={openApiUrl} download="openapi.yaml">{t('footer.restContract')}</a>
            <a href={asyncApiUrl} download="asyncapi.yaml">{t('footer.wsContract')}</a>
          </div>
        </article>
      </div>
    </section>
  )
}

/** 未登录：注册引导。 */
export function CtaBand() {
  const { t } = useTranslation('home')
  return (
    <section className="hm-band" aria-labelledby="hm-band-title" data-testid="home-cta">
      <div>
        <h2 id="hm-band-title">{t('cta.title')}</h2>
        <p className="muted">{t('cta.body')}</p>
      </div>
      <div className="hm-cta">
        <Link to={PATHS.register} className="ui-btn ui-btn-primary ui-btn-lg">{t('cta.register')}</Link>
        <Link to={PATHS.login} className="ui-btn ui-btn-default ui-btn-lg">{t('cta.login')}</Link>
      </div>
    </section>
  )
}

const FOOTER_TOPICS = {
  platform: ['about', 'disclaimer'],
  resources: ['apiDocs', 'academy'],
  support: ['help', 'contact'],
} as const
type FooterTopic = (typeof FOOTER_TOPICS)[keyof typeof FOOTER_TOPICS][number]

/** 页脚：交易导航、平台与支持信息、语言切换。 */
export function Footer({ loggedIn }: { loggedIn: boolean }) {
  const { t } = useTranslation('home')
  const { t: tc } = useTranslation()
  const language = useLanguage()
  const [topic, setTopic] = useState<FooterTopic | null>(null)
  const trigger = useRef<HTMLButtonElement | null>(null)
  return (
    <footer className="hm-footer">
      <div className="hm-footer-content">
        <div className="hm-footer-brand">
          <strong><BrandMark />{BRAND.name}</strong>
          <span className="muted">{t('footer.copyright', { name: BRAND.name })}</span>
        </div>
        <nav className="hm-footer-links" aria-label={t('footer.explore')}>
          <div className="hm-footer-group" role="group" aria-labelledby="hm-footer-trading">
            <h2 id="hm-footer-trading">{t('footer.trading')}</h2>
            <Link to={PATHS.markets}>{t('footer.markets')}</Link>
            <Link to={PATHS.trade}>{t('footer.trade')}</Link>
            <Link to={PATHS.assets}>{t('footer.assets')}</Link>
          </div>
          {(['platform', 'resources', 'support'] as const).map((group) => (
            <div className="hm-footer-group" key={group} role="group" aria-labelledby={`hm-footer-${group}`}>
              <h2 id={`hm-footer-${group}`}>{t(`footer.${group}`)}</h2>
              {FOOTER_TOPICS[group].map((item) => (
                <button key={item} type="button" aria-haspopup="dialog" onClick={(event) => {
                  trigger.current = event.currentTarget
                  setTopic(item)
                }}>{t(`footer.${item}.title`)}</button>
              ))}
              {group === 'resources' && <Link to={PATHS.apiKeys}>{t('footer.apiKeys')}</Link>}
              {group === 'support' && <Link to={PATHS.security}>{t('features.security.title')}</Link>}
            </div>
          ))}
        </nav>
        <div className="hm-footer-lang" role="group" aria-label={t('footer.language')}>
          {LANGUAGES.map((l: Language) => (
            <button key={l} type="button" className="hm-lang" aria-pressed={language === l} onClick={() => void setLanguage(l)}>{tc(`lang.${l}`)}</button>
          ))}
        </div>
      </div>
      {topic !== null && (
        <Dialog open title={t(`footer.${topic}.title`)} description={t(`footer.${topic}.body`)} onOpenChange={(open) => {
          if (open) return
          setTopic(null)
          requestAnimationFrame(() => trigger.current?.focus({ preventScroll: true }))
        }}>
          {topic === 'help' && (
            <div className="hm-footer-help">
              <Link to={PATHS.markets}>{t('footer.markets')}</Link>
              <Link to={loggedIn ? PATHS.security : PATHS.resetPassword}>{loggedIn ? t('features.security.title') : t('footer.resetPassword')}</Link>
            </div>
          )}
          {topic === 'apiDocs' && (
            <div className="hm-footer-help">
              <a href={openApiUrl} download="openapi.yaml">{t('footer.restContract')}</a>
              <a href={asyncApiUrl} download="asyncapi.yaml">{t('footer.wsContract')}</a>
            </div>
          )}
          {topic === 'academy' && (
            <div className="hm-footer-help">
              <Link to={PATHS.markets}>{t('footer.markets')}</Link>
              <Link to={PATHS.trade}>{t('footer.trade')}</Link>
            </div>
          )}
        </Dialog>
      )}
    </footer>
  )
}
