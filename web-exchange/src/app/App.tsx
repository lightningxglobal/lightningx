import { RustAccount } from './rust/Account'
import { rust } from '../api/rust/http'
import type { ReactNode } from 'react'
import { BrowserRouter, Route, Routes } from 'react-router'
import { ToastProvider, TooltipProvider } from '../shared/ui'
import { CurrentAccountProvider, useCurrentAccount } from './account/CurrentAccount'
import { ROUTES, type RouteDef } from './routes'
import { AnonymousOnly, RequireAuth } from './session/guards'
import { SessionProvider, useSession } from './session/SessionProvider'
import { Shell } from './shell/Shell'
import { PlatformProvider } from './streams/Platform'
import { StreamsProvider } from './streams/Streams'

function guarded(r: RouteDef): ReactNode {
  if (r.access === 'auth') return <RequireAuth>{r.element}</RequireAuth>
  if (r.access === 'anonymous') return <AnonymousOnly>{r.element}</AnonymousOnly>
  return r.element
}

function toRoute(r: RouteDef): ReactNode {
  if (r.children === undefined) return <Route key={r.path} path={r.path} element={guarded(r)} />
  return (
    <Route key={r.path} path={r.path} element={guarded(r)}>
      {r.children.map((c) => (c.path === '' ? <Route key="index" index element={c.element} /> : <Route key={c.path} path={c.path} element={c.element} />))}
    </Route>
  )
}

/** 两个数据流跟着当前账户走：私有连接用它的令牌，登录确认失效时交给会话处理。 */
function AccountStreams({ children }: { children: ReactNode }) {
  const account = useCurrentAccount()
  const { authLost } = useSession()
  if (rust) return <StreamsProvider token={null} onAuthLost={authLost}><RustAccount>{children}</RustAccount></StreamsProvider>
  return (
    <StreamsProvider token={account?.token ?? null} onAuthLost={authLost}>
      <PlatformProvider>{children}</PlatformProvider>
    </StreamsProvider>
  )
}

/** 整站：路由 → 会话 → 当前账户 → 两个数据流 → 外壳 → 页面。 */
export function App() {
  return (
    <BrowserRouter>
      <SessionProvider>
        <CurrentAccountProvider>
          <AccountStreams>
            <TooltipProvider delayDuration={300}>
              <ToastProvider>
                <Routes>
                  <Route element={<Shell />}>{ROUTES.map(toRoute)}</Route>
                </Routes>
              </ToastProvider>
            </TooltipProvider>
          </AccountStreams>
        </CurrentAccountProvider>
      </SessionProvider>
    </BrowserRouter>
  )
}
