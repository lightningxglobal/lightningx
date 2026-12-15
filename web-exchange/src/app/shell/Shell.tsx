import { rust } from '../../api/rust/http'
// 全站外壳（规划 6.2）：顶栏每页相同，下面是全站提示条，再下面是页面。
import { forwardRef, type ButtonHTMLAttributes } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, Outlet, useLocation, useNavigate } from 'react-router'
import { BRAND } from '../../shared/brand'
import { useBreakpoint } from '../../shared/hooks/useBreakpoint'
import { setLanguage, useLanguage } from '../../shared/i18n'
import { LANGUAGES, setPref, THEMES, UP_DOWN, usePref, type Language, type Theme, type UpDown } from '../../shared/prefs/prefs'
import { setTheme, setUpDown, useTheme, useUpDown } from '../../shared/theme/theme'
import { BrandMark, cx, Icon, IconButton, Menu, type MenuEntry } from '../../shared/ui'
import { useAccounts } from '../account/CurrentAccount'
import { loginPath, PATHS } from '../paths'
import { NAV, type NavItem } from '../nav'
import { useSession } from '../session/SessionProvider'
import { useKnownPlatformState } from '../streams/Platform'
import { AccountSwitcher, useAccountMenuEntries } from '../../features/account/AccountSwitcher'
import { MockBar } from './MockBar'
import { useConnectionStatus } from '../streams/Streams'

const isActive = (item: NavItem, pathname: string) => pathname === item.match || pathname.startsWith(`${item.match}/`)

function MainNav() {
  const { t } = useTranslation()
  const { pathname } = useLocation()
  return (
    <nav className="app-nav" aria-label={t('nav.main')}>
      {NAV.map((item) => (
        <Link key={item.key} to={item.to} className={cx('app-nav-link', isActive(item, pathname) && 'on')} aria-current={isActive(item, pathname) ? 'page' : undefined}>
          {t(item.label)}
        </Link>
      ))}
    </nav>
  )
}

const TextMenuButton = forwardRef<HTMLButtonElement, ButtonHTMLAttributes<HTMLButtonElement> & { text: string }>(function TextMenuButton({ text, ...rest }, ref) {
  return (
    <button ref={ref} type="button" className="ui-btn ui-btn-ghost ui-btn-md app-user-button" {...rest}>
      <span className="app-user-name" data-testid="user-name">{text}</span>
      <Icon name="chevronDown" />
    </button>
  )
})

/** 偏好设置：语言、主题、涨跌配色、下单确认——全站一处（6.4、6.7、6.8）。 */
function PreferencesMenu() {
  const { t } = useTranslation()
  const language = useLanguage()
  const theme = useTheme()
  const upDown = useUpDown()
  const confirmOrder = usePref('confirmOrder') ?? true
  const entries: MenuEntry[] = [
    { kind: 'radio', label: t('settings.language'), value: language, onChange: (v) => void setLanguage(v as Language), options: LANGUAGES.map((l) => ({ value: l, label: t(`lang.${l}`) })) },
    { kind: 'separator' },
    { kind: 'radio', label: t('settings.theme'), value: theme, onChange: (v) => setTheme(v as Theme), options: THEMES.map((v) => ({ value: v, label: t(v === 'dark' ? 'settings.themeDark' : 'settings.themeLight') })) },
    { kind: 'separator' },
    { kind: 'radio', label: t('settings.upDown'), value: upDown, onChange: (v) => setUpDown(v as UpDown), options: UP_DOWN.map((v) => ({ value: v, label: t(v === 'green-up' ? 'settings.greenUp' : 'settings.redUp') })) },
    { kind: 'separator' },
    { kind: 'check', label: t('settings.confirmOrder'), checked: confirmOrder, onChange: (v) => setPref('confirmOrder', v) },
  ]
  return <Menu trigger={<IconButton icon="sliders" label={t('settings.open')} />} entries={entries} />
}

function ConnectionIndicator() {
  const { t } = useTranslation()
  const status = useConnectionStatus()
  if (status === null) return null
  // 状态同时用文字与颜色表示（6.4）
  return (
    <span className={cx('app-conn', `app-conn-${status}`)} role="status" data-testid="conn-status">
      <Icon name="dot" />
      <span>{t(`conn.${status}`)}</span>
    </span>
  )
}

function UserArea() {
  const { t } = useTranslation()
  const { status, session, logout } = useSession()
  const { current, accounts } = useAccounts()
  const accountEntries = useAccountMenuEntries()
  const narrow = useBreakpoint() === 'narrow'
  const navigate = useNavigate()
  const location = useLocation()
  if (status === 'restoring') return null
  if (session === null) {
    return (
      <div className="app-auth-links">
        <Link className="ui-btn ui-btn-ghost ui-btn-md" to={loginPath(`${location.pathname}${location.search}`)}>{t('nav.login')}</Link>
        <Link className="ui-btn ui-btn-primary ui-btn-md" to={PATHS.register}>{t('nav.register')}</Link>
      </div>
    )
  }
  const entries: MenuEntry[] = [
    // 手机上顶栏的账户切换位收进用户菜单
    ...(narrow && accountEntries.length > 0 ? [...accountEntries, { kind: 'separator' } as const] : []),
    { kind: 'item', label: t('nav.futuresPnl'), onSelect: () => void navigate(PATHS.futuresPnl) },
    { kind: 'item', label: t('nav.security'), onSelect: () => void navigate(PATHS.security) },
    { kind: 'item', label: t('nav.apiKeys'), onSelect: () => void navigate(PATHS.apiKeys) },
    { kind: 'separator' },
    { kind: 'item', label: t('nav.logout'), onSelect: logout },
  ]
  return (
    <>
      {/* 账户切换位（第 9 节、docs/specs/trading-accounts.md）：有账户列表来源就是下拉，没有就是原来的静态标签 */}
      {accounts.length > 0 && current !== null && <AccountSwitcher />}
      <Menu trigger={<TextMenuButton text={session.username === '' ? t('session.signedIn') : session.username} aria-label={t('nav.userMenu')} />} entries={entries} />
    </>
  )
}

function MobileNav() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const entries: MenuEntry[] = NAV.map((item) => ({ kind: 'item', label: t(item.label), onSelect: () => void navigate(item.to) }))
  return <Menu align="start" trigger={<IconButton icon="menu" label={t('nav.menu')} />} entries={entries} />
}

export function TopBar() {
  const { t } = useTranslation()
  const narrow = useBreakpoint() === 'narrow'
  return (
    <header className="app-topbar">
      {narrow && <MobileNav />}
      <Link className="app-brand" to="/" aria-label={`${BRAND.name} · ${t('nav.home')}`}>
        <BrandMark />
        <span>{BRAND.name}</span>
      </Link>
      {!narrow && <MainNav />}
      <div className="app-topbar-end">
        <ConnectionIndicator />
        <UserArea />
        <PreferencesMenu />
      </div>
    </header>
  )
}

/** 全站提示条：断线重连中、平台已暂停、正在退出。没有要说的就不占位置。 */
export function GlobalBanner() {
  const { t } = useTranslation()
  const { session, leaving } = useSession()
  const status = useConnectionStatus()
  const platform = useKnownPlatformState()
  const items: { key: string; kind: 'warn' | 'danger'; text: string; testId: string }[] = []
  if (leaving && session !== null) items.push({ key: 'leaving', kind: 'warn', text: t('session.leavingRetry'), testId: 'leaving' })
  if (platform === 'PAUSED') items.push({ key: 'platform', kind: 'warn', text: t('platform.halted'), testId: 'banner-platform-paused' })
  if (status === 'reconnecting') items.push({ key: 'conn', kind: 'danger', text: t('conn.staleBanner'), testId: 'banner-reconnecting' })
  if (items.length === 0) return null
  return (
    <div className="app-banners" aria-live="polite">
      {items.map((i) => (
        <p key={i.key} className={cx('app-banner', `app-banner-${i.kind}`)} data-testid={i.testId}>
          <Icon name="warn" />
          {i.text}
        </p>
      ))}
    </div>
  )
}

export function Shell() {
  const { t } = useTranslation()
  return (
    <div className="app-shell">
      <TopBar />
      {!rust && <div className="app-banner app-banner-warn" role="status">
        {t('previewNotice')}
      </div>}
      <GlobalBanner />
      <MockBar />
      <div className="app-main">
        <Outlet />
      </div>
    </div>
  )
}
