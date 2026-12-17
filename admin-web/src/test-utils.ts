import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory } from 'vue-router'
import { setApi, setMarketApi } from './api/index.ts'
import type { MarketApi } from './api/market.ts'
import { setIamApi, type IamApi } from './api/iam.ts'
import { createMockIamApi } from './api/mock/iam.ts'
import { createMockMarketApi } from './api/mock/market.ts'
import { createMockApi } from './api/mock/index.ts'
import type { AdminApi } from './api/client.ts'
import App from './app/App.vue'
import { createAppRouter } from './app/router.ts'
import { resetSources } from './shared/refresh/dataSource.ts'
import { createAppI18n } from './shared/i18n/index.ts'
import { useSessionStore } from './stores/session.ts'

// 测试用：只想替换 whoami／state 的部分实现时，用 { ...baseApi, whoami, state } 补齐其余方法。
// listSubsystems 无令牌会回 2013 并登出：总览矩阵与全局状态条都读它，所以基线给空列表（要测子系统的用例自己传）。
export const baseApi: AdminApi = { ...createMockApi(() => null), listSubsystems: async () => ({ subsystems: [] }) }

// 测试用：整个应用（路由＋Pinia＋i18n＋mock api），内存历史。
export async function mountApp(path = '/', opts: { token?: string; api?: AdminApi; market?: MarketApi; iam?: IamApi; scenario?: string } = {}) {
  resetSources()
  const pinia = createPinia()
  setActivePinia(pinia)
  const session = useSessionStore()
  setApi(opts.api ?? createMockApi(() => session.loginName))
  setMarketApi(opts.market ?? createMockMarketApi(null))
  setIamApi(opts.iam ?? createMockIamApi(() => session.loginName, opts.scenario))
  if (opts.token) await session.login(opts.token, 'demo-password')
  const router = createAppRouter(createMemoryHistory())
  const i18n = createAppI18n()
  await router.push(path)
  await router.isReady()
  const wrapper = mount(App, { global: { plugins: [pinia, router, i18n] }, attachTo: document.body })
  await flushPromises()
  return { wrapper, router, session, i18n }
}
