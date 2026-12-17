import { createApp } from 'vue'
import { createPinia } from 'pinia'
import { createHttpApi } from '../api/http.ts'
import { setApi, setMarketApi } from '../api/index.ts'
import { createHttpIamApi, setIamApi, type IamApi } from '../api/iam.ts'
import { createHttpMarketApi, type MarketApi } from '../api/market.ts'
import type { ApiFactory } from '../api/client.ts'
import { createAppI18n } from '../shared/i18n/index.ts'
import { useSessionStore } from '../stores/session.ts'
import App from './App.vue'
import { configuredIdleMs } from './env.ts'
import { createAppRouter } from './router.ts'

// apiFactory 缺省为真实 http 实现；mock 只由入口按构建开关传入（见 README「mock 开关」）。
export function buildApp(apiFactory: ApiFactory = createHttpApi, marketApi: MarketApi = createHttpMarketApi(), iamFactory: (getToken: () => string | null) => IamApi = createHttpIamApi) {
  const pinia = createPinia()
  const session = useSessionStore(pinia)
  setApi(apiFactory(() => apiFactory === createHttpApi ? session.whoami?.operator ?? null : session.loginName))
  setMarketApi(marketApi)
  setIamApi(iamFactory(() => iamFactory === createHttpIamApi ? session.whoami?.operator ?? null : session.loginName))
  const idle = configuredIdleMs()
  if (idle !== null) session.setIdleMs(idle)
  const restored = session.restore()
  const router = createAppRouter(undefined, () => restored)
  return createApp(App).use(pinia).use(router).use(createAppI18n())
}
