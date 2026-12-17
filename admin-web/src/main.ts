import './shared/theme/tokens.css'
import { initTheme } from './shared/theme/theme.ts'
import { buildApp } from './app/createApp.ts'

initTheme()

async function start() {
  // 构建期常量：生产构建（默认）里这个分支被整段删除，mock 代码不进产物。
  if (__ADMIN_TEST_FIXTURES__) {
    const { createMockApi } = await import('./api/mock/index.ts')
    const { createMockMarketApi } = await import('./api/mock/market.ts')
    const { createMockIamApi } = await import('./api/mock/iam.ts')
    // 访问控制与审计页的 mock 取同一个会话令牌（超管令牌 mock:super-admin）
    buildApp(createMockApi, createMockMarketApi(), (getToken) => createMockIamApi(getToken)).mount('#app')
  } else {
    buildApp().mount('#app')
  }
}
void start()
