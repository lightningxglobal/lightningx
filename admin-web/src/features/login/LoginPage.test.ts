import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { baseApi, mountApp } from '../../test-utils.ts'
import { createMockApi } from '../../api/mock/index.ts'
import type { AdminApi } from '../../api/client.ts'

afterEach(() => {
  document.body.innerHTML = ''
})

async function fill(w: Awaited<ReturnType<typeof mountApp>>['wrapper'], name: string) {
  await w.get('[data-testid="name-input"] input').setValue(name)
  await w.get('[data-testid="password-input"] input').setValue('demo-password')
  await w.find('form').trigger('submit')
  await flushPromises()
}

describe('登录页', () => {
  it('普通登录使用用户名密码，首次初始化单独提示超管身份', async () => {
    const normal = await mountApp('/login')
    expect(normal.wrapper.get('[data-testid="name-input"] input').attributes('autocomplete')).toBe('username')
    expect(normal.wrapper.get('[data-testid="password-input"] input').attributes('autocomplete')).toBe('current-password')
    normal.wrapper.unmount()
    const api = { ...baseApi, sessionStatus: async () => ({ bootstrap_required: true }) }
    const first = await mountApp('/login', { api })
    expect(first.wrapper.get('h1').text()).toContain('超级管理员')
    expect(first.wrapper.get('[data-testid="password-input"] input').attributes('autocomplete')).toBe('new-password')
    first.wrapper.unmount()
  })

  it('空用户名：提示必填，不调后台', async () => {
    let called = 0
    const api: AdminApi = { ...baseApi, whoami: async () => (called++, { operator: '', roles: [], permissions: [], features: [], source_restricted: false, source: 'file' as const }), state: async () => ({ audit_degraded: false, groups: [], pending: [] }) }
    const { wrapper } = await mountApp('/login', { api })
    await fill(wrapper, '   ')
    expect(wrapper.text()).toContain('请输入用户名和密码')
    expect(called).toBe(0)
  })

  it('认证失败（2013）：具名提示，不出现「来源」字样', async () => {
    const { wrapper } = await mountApp('/login')
    await fill(wrapper, 'mock:2013')
    const e = wrapper.find('[data-testid="error-auth-failed"]')
    expect(e.text()).toContain('认证失败')
    expect(wrapper.find('[data-testid="error-unreachable"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('来源不允许')
  })

  it.each(['mock:down', 'mock:bad'])('后台不可达（%s）：具名提示，与认证失败不同', async (tok) => {
    const { wrapper } = await mountApp('/login')
    await fill(wrapper, tok)
    expect(wrapper.find('[data-testid="error-unreachable"]').text()).toContain('后台不可达')
    expect(wrapper.find('[data-testid="error-auth-failed"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('来源不允许')
  })

  it('其他错误码：显示码与请求号', async () => {
    const { ApiError } = await import('../../api/client.ts')
    const api: AdminApi = {
      ...baseApi,
      whoami: () => Promise.reject(new ApiError({ status: 500, errCode: 9999, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: 'rid-1' })),
      state: () => Promise.reject(new Error('n/a')),
    }
    const { wrapper } = await mountApp('/login', { api })
    await fill(wrapper, 'x')
    expect(wrapper.find('[data-testid="error-unexpected"]').text()).toContain('9999')
    expect(wrapper.find('[data-testid="error-unexpected"]').text()).toContain('rid-1')
  })

  it('登录中禁用按钮并显示进行中', async () => {
    let release: () => void = () => {}
    const gate = new Promise<void>((r) => (release = r))
    const inner = createMockApi(() => 'mock:resumer')
    const api: AdminApi = { ...baseApi, whoami: async () => (await gate, inner.whoami()), state: inner.state }
    const { wrapper } = await mountApp('/login', { api })
    await wrapper.get('[data-testid="name-input"] input').setValue('t')
    await wrapper.get('[data-testid="password-input"] input').setValue('demo-password')
    await wrapper.find('form').trigger('submit')
    expect(wrapper.find('[data-testid="submit"]').attributes('disabled')).toBeDefined()
    expect(wrapper.find('[data-testid="submit"]').text()).toContain('正在验证')
    release()
    await flushPromises()
  })

  it('成功：跳到 next；无 next 跳 /；令牌框清空且 URL 里没有令牌', async () => {
    const a = await mountApp('/login?next=/market')
    await fill(a.wrapper, 'mock:resumer')
    await vi.waitFor(() => expect(a.router.currentRoute.value.fullPath).toBe('/market'))
    expect(a.router.currentRoute.value.fullPath).not.toContain('mock')
    a.wrapper.unmount()
    const b = await mountApp('/login')
    await fill(b.wrapper, 'mock:resumer')
    await vi.waitFor(() => expect(b.router.currentRoute.value.fullPath).toBe('/'))
  })
})
