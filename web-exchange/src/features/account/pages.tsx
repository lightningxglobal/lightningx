// 登录注册与账户中心包的页面入口。路由表（app/routes.tsx）从这里取页面组件；本包只替换这里的实现，不改路由表。
// 登录成功后的跳转不在这里做：会话一建立，路由守卫（AnonymousOnly）就把人送回原地址。
import { useSession } from '../../app/session/SessionProvider'
import { Login } from './Login'

export { ApiKeysPage } from './ApiKeys'
export { OverviewPage } from './Overview'
export { TradingAccountsPage } from './TradingAccountsPage'
export { ResetPasswordPage } from './ResetPassword'
export { UnfreezePage } from './Unfreeze'
export { SecurityHistoryPage } from './SecurityHistory'
export { SecurityPage } from './Security'
export { VerifyEmailPage } from './VerifyEmail'

/** /login：登录表单（含开了验证器时的第二步）。 */
export function LoginPage() {
  const { enter } = useSession()
  return <Login key="login" initialMode="login" onLogin={enter} />
}

/** /register：注册表单（与登录同一个组件）。 */
export function RegisterPage() {
  const { enter } = useSession()
  return <Login key="register" initialMode="register" onLogin={enter} />
}
