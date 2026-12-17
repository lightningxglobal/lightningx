import { createRouter, createWebHistory, type RouteMeta, type RouteRecordRaw, type RouterHistory } from 'vue-router'
import { useSessionStore } from '../stores/session.ts'
import { NAV, accessOf, type NavItem } from './nav.ts'
import { entityPath, type EntityKind } from './commandTargets.ts'
import { sanitizeNext } from './safeNext.ts'

declare module 'vue-router' {
  interface RouteMeta {
    entity?: EntityKind
    public?: boolean
    permissions?: readonly string[]
    navItem?: NavItem
    titleKey?: string
    groupKey?: string
  }
}

const children: RouteRecordRaw[] = NAV.flatMap((g) =>
  g.items.map(
    (i): RouteRecordRaw => ({
      path: i.path,
      name: i.key,
      component: () =>
        i.key === 'liquidations' ? import('../features/risk/LiquidationsPage.vue') :
        i.key === 'matchers' ? import('../features/subsystems/MatchersPage.vue') :
        i.key === 'admission' ? import('../features/admission/AdmissionPage.vue') :
        i.key === 'overview'
          ? import('../features/overview/OverviewPage.vue')
          : i.key === 'marketStats'
            ? import('../features/market/MarketPage.vue')
            : i.key === 'tradingControl'
              ? import('../features/trading/TradingControlPage.vue')
              : i.key === 'accounts'
                ? import('../features/accounts/AccountsPage.vue')
                : i.key === 'pending'
                  ? import('../features/pending/PendingPage.vue')
                  : i.key === 'audit' || i.key === 'history'
                    ? import('../features/audit/AuditPage.vue')
                    : i.key === 'admins'
                      ? import('../features/iam/AdminsPage.vue')
                      : i.key === 'roles'
                        ? import('../features/iam/RolesPage.vue')
                        : i.key === 'subsystems'
                          ? import('../features/subsystems/SubsystemsPage.vue')
                          : i.key === 'instruments'
                            ? import('../features/instruments/InstrumentsPage.vue')
                            : i.key === 'riskFund'
                              ? import('../features/risk/RiskFundPage.vue')
                              : i.key === 'pricing'
                                ? import('../features/pricing/PricingPage.vue')
                                : i.key === 'funds'
                                  ? import('../features/funds/FundsPage.vue')
                                  : i.key === 'systemAccounts'
                                    ? import('../features/sysacct/SystemAccountsPage.vue')
                                    : i.key === 'analytics'
                                      ? import('../features/analytics/AnalyticsPage.vue')
                                      : import('../features/placeholder/PlaceholderPage.vue'),
      meta: { permissions: i.permissions, navItem: i, titleKey: `pages.${i.key}`, groupKey: g.key },
    }),
  ),
)

const entityRoutes: RouteRecordRaw[] = [
  ['marketStats', 'symbol', '/market/:symbol'],
  ['accounts', 'account', '/accounts/:account'],
  ['accounts', 'user', '/users/:user'],
  ['subsystems', 'subsystem', '/subsystems/:subsystem'],
  ['pending', 'intent', '/pending/:intent'],
].map(([parent, entity, path]) => {
  const page = children.find(r => r.name === parent)!
  return { ...page, path: path!, name: 'entity-' + entity, meta: { ...page.meta, entity: entity as EntityKind } }
})

// 页面在当前会话里是否已隐藏：有功能项的页面按档位判，其余按读权限判。守卫与「会话中档位被降级」的复查共用。
export function isRouteHidden(meta: RouteMeta, s: Parameters<typeof accessOf>[1]): boolean {
  if (meta.entity === 'user' && !s.hasAny(['risk.read'])) return true
  if (meta.entity === 'intent' && !s.hasAny(['audit.read'])) return true
  return meta.navItem ? accessOf(meta.navItem, s) === 'hidden' : !s.hasAny(meta.permissions ?? [])
}

export function createAppRouter(history: RouterHistory = createWebHistory(), restore?: () => Promise<void>) {
  const router = createRouter({
    history,
    routes: [
      { path: '/login', name: 'login', component: () => import('../features/login/LoginPage.vue'), meta: { public: true } },
      {
        path: '/',
        name: 'shell',
        component: () => import('./AppShell.vue'),
        children: [
          ...children,
          ...entityRoutes,
          { path: 'forbidden', name: 'forbidden', component: () => import('../features/placeholder/ForbiddenPage.vue'), meta: { titleKey: 'pages.forbidden' } },
          {
            path: ':pathMatch(.*)*',
            name: 'not-found',
            component: () => import('../features/placeholder/NotFoundPage.vue'),
            meta: { titleKey: 'pages.notFound' },
          },
        ],
      },
    ],
  })

  router.beforeEach(async (to) => {
    if (restore) await restore()
    const session = useSessionStore()
    if (to.meta.public) {
      // 已登录再访问登录页：回到 next 或总览。
      if (session.authenticated) return sanitizeNext(to.query['next'], router) ?? '/'
      return true
    }
    if (!session.authenticated) {
      const next = sanitizeNext(to.fullPath, router)
      return next ? { name: 'login', query: { next } } : { name: 'login' }
    }
    // 有功能项的页面按档位判（none＝已隐藏）；档位只是显隐，权威仍在后端。
    const entity = to.meta.entity
    if (entity && !entityPath(entity, String(to.params[entity] ?? ''))) return { name: 'not-found', params: { pathMatch: to.path.slice(1).split('/') } }
    if (isRouteHidden(to.meta, session)) {
      return { name: 'forbidden', query: { from: to.path } }
    }
    return true
  })

  return router
}
