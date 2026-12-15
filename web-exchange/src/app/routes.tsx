import {rust} from '../api/rust/http'
// 路由表（规划 6.1）：一次写全。功能包只替换自己的页面组件（features/<包>/pages.tsx、slots.tsx），不改这里。
// access：public 不登录可看；auth 需要登录（未登录跳登录页，登录后回到原地址）；anonymous 登录注册页（已登录就离开）。
import { lazy, Suspense, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, Navigate } from 'react-router'
import { ApiKeysPage, LoginPage, OverviewPage, RegisterPage, ResetPasswordPage, SecurityPage, TradingAccountsPage, UnfreezePage, VerifyEmailPage } from '../features/account/pages'
import { HomePage } from '../features/home/pages'
import { AssetsPage, FuturesPnlPage, HistoryFillsPage, HistoryLedgerPage, HistoryOrdersPage } from '../features/assets/pages'
import { MarketsPage } from '../features/market/pages'
import { usePageTitle } from '../shared/hooks/usePageTitle'
import { PageLayout, Skeleton } from '../shared/ui'
import { HOME, PATHS } from './paths'
import { SectionLayout } from './shell/SectionLayout'
import { TradeIndex, TradePage } from './trade/TradePage'

export type Access = 'public' | 'auth' | 'anonymous'

export interface RouteDef {
  path: string
  access: Access
  element: ReactNode
  /** 带子导航的分区：子路由渲染在分区布局里。 */
  children?: readonly RouteDef[]
}

// 组件样例页只在开发环境存在：生产构建里这个分支被摇掉，连同它的代码块。
const ComponentSamples = import.meta.env.DEV ? lazy(() => import('./dev/ComponentSamples')) : null

export function NotFound() {
  const { t } = useTranslation()
  usePageTitle(t('notFound.title'))
  return (
    <PageLayout title={t('notFound.title')} description={t('notFound.body')}>
      <p data-testid="not-found"><Link to={HOME}>{t('nav.home')}</Link></p>
    </PageLayout>
  )
}

function Pending({children}:{children:ReactNode}){
 const {t}=useTranslation()
 if(!rust)return children
 return <><p className="boot-note" role="status">{t('rust.missing')}</p><fieldset disabled style={{border:0,padding:0,minWidth:0}}>{children}</fieldset></>
}
export const ROUTES: readonly RouteDef[] = [
  { path: '/', access: 'public', element: <HomePage /> },
  { path: PATHS.markets, access: 'public', element: <MarketsPage /> },
  { path: PATHS.trade, access: 'public', element: <TradeIndex /> },
  { path: `${PATHS.trade}/:symbol`, access: 'public', element: <TradePage /> },
  { path: PATHS.assets, access: 'auth', element: <SectionLayout><AssetsPage /></SectionLayout> },
  {
    path: '/history',
    access: 'auth',
    element: <SectionLayout />,
    children: [
      { path: '', access: 'auth', element: <Navigate to={PATHS.historyOrders} replace /> },
      { path: 'orders', access: 'auth', element: <HistoryOrdersPage /> },
      { path: 'fills', access: 'auth', element: <HistoryFillsPage /> },
      { path: 'ledger', access: 'auth', element: <HistoryLedgerPage /> },
    ],
  },
  {
    path: '/account',
    access: 'auth',
    element: <SectionLayout />,
    children: [
      { path: '', access: 'auth', element: <Navigate to={PATHS.overview} replace /> },
      { path: 'overview', access: 'auth', element: <OverviewPage /> },
      { path: 'security', access: 'auth', element: <SecurityPage /> },
      { path: 'pnl', access: 'auth', element: <FuturesPnlPage /> },
      { path: 'trading-accounts', access: 'auth', element: <Pending><TradingAccountsPage /></Pending> },
      { path: 'api-keys', access: 'auth', element: <Pending><ApiKeysPage /></Pending> },
    ],
  },
  { path: PATHS.login, access: 'anonymous', element: <LoginPage /> },
  { path: PATHS.register, access: 'anonymous', element: <RegisterPage /> },
  // 验证邮箱：注册后（已登录）与登录前都可能来，所以不设门槛
  { path: PATHS.verifyEmail, access: 'public', element: <Pending><VerifyEmailPage /></Pending> },
  { path: PATHS.resetPassword, access: 'anonymous', element: <Pending><ResetPasswordPage /></Pending> },
  { path: PATHS.unfreeze, access: 'anonymous', element: <Pending><UnfreezePage /></Pending> },
  ...(ComponentSamples === null
    ? []
    : [{ path: PATHS.devComponents, access: 'public' as const, element: <Suspense fallback={<Skeleton rows={8} />}><ComponentSamples /></Suspense> }]),
  { path: '*', access: 'public', element: <NotFound /> },
]
