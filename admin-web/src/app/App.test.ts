import { describe, expect, it } from 'vitest'
import { mountApp } from '../test-utils.ts'
import { buildApp } from './createApp.ts'
import { en } from '../shared/i18n/locales/en.ts'

describe('App 根节点', () => {
  it('未登录渲染根节点并落到登录页', async () => {
    const { wrapper } = await mountApp('/')
    expect(wrapper.find('[data-testid="app-root"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="login-page"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('buildApp 能挂载到节点上', () => {
    const el = document.createElement('div')
    buildApp().mount(el)
    expect(el.querySelector('[data-testid="app-root"]')).not.toBeNull()
  })

  it('buildApp 按 VITE_IDLE_TIMEOUT_MS 配置空闲时长', async () => {
    const { vi } = await import('vitest')
    vi.stubEnv('VITE_IDLE_TIMEOUT_MS', '1234')
    const app = buildApp()
    const { useSessionStore } = await import('../stores/session.ts')
    expect(useSessionStore(app.config.globalProperties['$pinia']).idleMs).toBe(1234)
    vi.unstubAllEnvs()
  })

  it('en 骨架存在', () => {
    expect(en.app.title).toBeTruthy()
  })
})
