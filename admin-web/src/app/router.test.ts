import { describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { mountApp } from '../test-utils.ts'
import { createAppRouter } from './router.ts'
import { createMemoryHistory } from 'vue-router'
import { sanitizeNext } from './safeNext.ts'

describe('sanitizeNext（防开放重定向）', () => {
  it.each([
    ['//evil.com', null],
    ['/../..//evil.com', null],
    ['/%2e%2e//evil.com', null],
    ['///evil.com', null],
    ['https://evil.com/x', null],
    ['javascript:alert(1)', null],
    ['/\\evil.com', null],
    ['/a\\b', null],
    ['/\t/evil.com', null],
    ['/a\nb', null],
    ['relative', null],
    ['', null],
    [undefined, null],
    [['/x'], null],
    ['/login', null],
    ['/login?next=/x', null],
    ['/' + 'a'.repeat(600), null],
    ['/trading', '/trading'],
    ['/market?x=1#h', '/market?x=1#h'],
    ['/', '/'],
  ])('%j → %j', (raw, want) => {
    expect(sanitizeNext(raw)).toBe(want)
  })

  it('给 router 时：404、forbidden、login 页不能作为 next', () => {
    const r = createAppRouter(createMemoryHistory())
    expect(sanitizeNext('/no-such-page', r)).toBeNull()
    expect(sanitizeNext('/forbidden', r)).toBeNull()
    expect(sanitizeNext('/login', r)).toBeNull()
    expect(sanitizeNext('/trading', r)).toBe('/trading')
  })
})

describe('路由守卫', () => {
  it('未登录访问受保护页 → /login?next=原路径', async () => {
    const { router } = await mountApp('/trading')
    expect(router.currentRoute.value.name).toBe('login')
    expect(router.currentRoute.value.query['next']).toBe('/trading')
  })

  it('未登录访问总览：next=/ ；访问不存在的页：不带 next', async () => {
    const a = await mountApp('/')
    expect(a.router.currentRoute.value.query['next']).toBe('/')
    const b = await mountApp('/nope')
    expect(b.router.currentRoute.value.name).toBe('login')
    expect(b.router.currentRoute.value.query['next']).toBeUndefined()
  })

  it('恶意 next 登录后落到 /', async () => {
    const { router, session } = await mountApp('/login?next=//evil.com')
    expect(await session.login('mock:resumer', 'demo-password')).toBe(true)
    await router.push('/market')
    await router.push('/login?next=//evil.com')
    await flushPromises()
    expect(router.currentRoute.value.fullPath).toBe('/')
    expect(router.currentRoute.value.name).toBe('overview')
  })

  it('已登录访问登录页：回到合法 next', async () => {
    const { router } = await mountApp('/login?next=/market', { token: 'mock:resumer' })
    expect(router.currentRoute.value.fullPath).toBe('/market')
  })

  it('无权限 → forbidden，并说明所需权限', async () => {
    const { router, wrapper } = await mountApp('/risk', { token: 'mock:resumer' })
    expect(router.currentRoute.value.name).toBe('forbidden')
    expect(wrapper.find('[data-testid="forbidden-page"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="forbidden-features"]').text()).toContain('risk.view')
    expect(wrapper.text()).toContain('当前角色已隐藏该功能')
    expect(wrapper.text()).toContain('resumer')
  })

  it('forbidden 的 from 不可信：伪造的值不显示所需权限', async () => {
    const { wrapper } = await mountApp('/forbidden?from=//evil.com', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="forbidden-required"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="forbidden-features"]').exists()).toBe(false)
  })

  it('有权限的页面渲染待办与意图页（不再是占位）', async () => {
    const { wrapper, router } = await mountApp('/pending', { token: 'mock:resumer' })
    expect(router.currentRoute.value.name).toBe('pending')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="pending-page"]').exists()).toBe(true))
    expect(wrapper.find('[data-testid="read-only-notice"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('待实现')
  })

  it('审计页：没有 audit 功能项的角色进 forbidden，auditor 可进', async () => {
    const { router } = await mountApp('/audit', { token: 'mock:adjuster,risk-reader' })
    expect(router.currentRoute.value.name).toBe('forbidden')
    const ok = await mountApp('/audit', { token: 'mock:auditor' })
    expect(ok.router.currentRoute.value.name).toBe('audit')
    expect(ok.wrapper.find('[data-testid="audit-page-all"]').exists()).toBe(true)
  })

  it('功能项 none 的页面（深链接）进 forbidden 并说明已隐藏与所需功能项；read／write 档放行', async () => {
    const hidden = await mountApp('/funds', { token: 'mock:resumer' })
    expect(hidden.router.currentRoute.value.name).toBe('forbidden')
    expect(hidden.wrapper.text()).toContain('当前角色已隐藏该功能')
    expect(hidden.wrapper.find('[data-testid="forbidden-features"]').text()).toContain('funds.adjust')
    const ro = await mountApp('/risk', { token: 'mock:risk-reader' })
    expect(ro.router.currentRoute.value.name).toBe('riskFund')
    const rw = await mountApp('/funds', { token: 'mock:adjuster' })
    expect(rw.router.currentRoute.value.name).toBe('funds')
  })

  it('分析状态深链接沿用 risk.view 和 risk.read', async () => {
    const hidden = await mountApp('/analytics', { token: 'mock:resumer' })
    expect(hidden.router.currentRoute.value.name).toBe('forbidden')
    const shown = await mountApp('/analytics', { token: 'mock:risk-reader' })
    expect(shown.router.currentRoute.value.name).toBe('analytics')
    expect(shown.wrapper.find('[data-testid="analytics-page"]').exists()).toBe(true)
  })

  it('已登录访问不存在的页 → 404 页', async () => {
    const { wrapper } = await mountApp('/no-such', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="not-found-page"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('/no-such')
  })

  it('总览占位页', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="overview-page"]').exists()).toBe(true)
  })
})
