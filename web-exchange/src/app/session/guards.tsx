import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, Navigate, useLocation } from 'react-router'
import { loginPath, nextFromSearch } from '../paths'
import { useSession } from './SessionProvider'

/** 会话还没定下来时的整块提示（恢复中、正在退出）。 */
export function SessionPending({ status }: { status: 'restoring' | 'leaving' }) {
  const { t } = useTranslation()
  return <p className="app-pending muted" data-testid={status}>{status === 'restoring' ? t('session.restoring') : t('session.leaving')}</p>
}

/** 需要登录的页面：未登录跳登录页，登录后回到原地址（6.1）。 */
export function RequireAuth({ children }: { children: ReactNode }) {
  const { status, loggedOut } = useSession()
  const location = useLocation()
  if (status === 'restoring' || status === 'leaving') return <SessionPending status={status} />
  // 自己退出的不带回跳地址；没登录就来的、会话丢了的，登录后回到这里
  if (status === 'anonymous') return <Navigate to={loggedOut ? loginPath() : loginPath(`${location.pathname}${location.search}`)} replace />
  return <>{children}</>
}

/** 登录、注册这类页面：已登录就去回跳地址（没有就回首页）。 */
export function AnonymousOnly({ children }: { children: ReactNode }) {
  const { status } = useSession()
  const location = useLocation()
  if (status === 'restoring' || status === 'leaving') return <SessionPending status={status} />
  if (status === 'authenticated') return <Navigate to={nextFromSearch(location.search)} replace />
  return <>{children}</>
}

/** 不需要登录就能看的页面里、需要登录才能用的那一块（下单区、底部页签）。 */
export function LoginRequired() {
  const { t } = useTranslation()
  const location = useLocation()
  return (
    <div className="app-login-required" data-testid="login-required">
      <p className="muted">{t('session.loginRequiredBody')}</p>
      <Link className="ui-btn ui-btn-primary ui-btn-md" to={loginPath(`${location.pathname}${location.search}`)}>{t('session.loginRequired')}</Link>
    </div>
  )
}
