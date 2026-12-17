import { afterEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises } from '@vue/test-utils'
import { defineComponent } from 'vue'
import { baseApi, mountApp } from '../test-utils.ts'
import { NAV } from './nav.ts'
import { NAV_STORAGE_KEY } from './navPrefs.ts'
import { THEME_STORAGE_KEY, setTheme } from '../shared/theme/theme.ts'
import { LOCALE_STORAGE_KEY } from '../shared/i18n/index.ts'
import { PERMISSIONS } from '../api/generated/perms.ts'
import { ApiError, UnreachableError, type AdminApi } from '../api/client.ts'
import { createMockApi } from '../api/mock/index.ts'
import { stateWithLate, whoamiFor } from '../api/mock/fixtures.ts'

enableAutoUnmount(afterEach)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  delete document.documentElement.dataset['theme']
  vi.restoreAllMocks()
})

describe('导航权限分区', () => {
  it('有权限的项是链接，无权限的项不在 DOM 里（不灰显、不折叠）', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    const trading = wrapper.find('[data-testid="nav-group-trading"]')
    expect(trading.find('a[href="/trading"]').exists()).toBe(true) // resumer 有 trading.resume
    expect(wrapper.find('[data-testid="nav-disabled-riskFund"]').exists()).toBe(false)
    expect(wrapper.find('a[href="/risk"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('当前角色不可用')
    // 无权限项不渲染；分组下没有任何可访问项时分组标题也不渲染
    for (const g of NAV) {
      const shown = g.items.filter((i) => wrapper.find(`a[href="${i.path}"]`).exists())
      expect(wrapper.find(`[data-testid="nav-group-${g.key}"]`).exists()).toBe(shown.length > 0)
      for (const i of g.items) expect(wrapper.find(`[data-testid="nav-disabled-${i.key}"]`).exists()).toBe(false)
    }
    expect(wrapper.find('[data-testid="nav-group-access"]').exists()).toBe(false)
  })

  it('档位：write 正常显示无标记；read 带「只读」标记（图标＋文字）；none 不显示', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:risk-reader' })
    // read：risk.view
    const risk = wrapper.find('a[href="/risk"]')
    expect(risk.exists()).toBe(true)
    expect(wrapper.get('[data-testid="nav-group-platform"]').find('a[href="/analytics"]').exists()).toBe(true)
    expect(wrapper.get('[data-testid="nav-readonly-analytics"]').text()).toContain('只读')
    const mark = wrapper.find('[data-testid="nav-readonly-riskFund"]')
    expect(mark.text()).toContain('只读')
    expect(mark.find('svg').exists()).toBe(true)
    // 无功能项的页面：正常、无只读标记
    expect(wrapper.find('a[href="/market"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="nav-readonly-marketStats"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="nav-readonly-history"]').exists()).toBe(false)
    // 待办与意图：pending.cancel 为 none 时页面仍可见、按只读标
    expect(wrapper.find('[data-testid="nav-readonly-pending"]').exists()).toBe(true)
    // none：已隐藏
    expect(wrapper.find('[data-testid="nav-disabled-tradingControl"]').exists()).toBe(false)
    expect(wrapper.find('a[href="/trading"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('无权限')
  })

  it('档位：write 角色（emergency-stopper）交易控制正常、待办正常、其余写页不显示', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:emergency-stopper' })
    expect(wrapper.find('a[href="/trading"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="nav-readonly-tradingControl"]').exists()).toBe(false)
    expect(wrapper.find('a[href="/pending"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="nav-readonly-pending"]').exists()).toBe(false)
    expect(wrapper.find('a[href="/funds"]').exists()).toBe(false)
    expect(wrapper.find('a[href="/risk"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="nav-disabled-funds"]').exists()).toBe(false)
  })

  it('会话中档位被降级：已打开的页面被重定向到 forbidden', async () => {
    let roles = ['emergency-stopper']
    const api: AdminApi = { ...createMockApi(() => 'mock:' + roles.join(',')), whoami: async () => ({ ...whoamiFor(roles), operator: 'same-user' }), state: async () => ({ audit_degraded: false, groups: [], pending: [] }) }
    const { router, session, wrapper } = await mountApp('/trading', { token: 'x', api })
    expect(router.currentRoute.value.name).toBe('tradingControl')
    roles = ['risk-reader']
    await session.refreshWhoami()
    await flushPromises()
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('forbidden'))
    expect(wrapper.find('[data-testid="forbidden-features"]').text()).toContain('trade.stop')
    // 仍可读的页面不动
    await router.push('/risk')
    await session.refreshWhoami()
    await flushPromises()
    expect(router.currentRoute.value.name).toBe('riskFund')
  })

  it('risk-reader 能看到保险基金与对账', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:risk-reader' })
    expect(wrapper.find('a[href="/risk"]').exists()).toBe(true)
    expect(wrapper.find('a[href="/trading"]').exists()).toBe(false)
    expect(wrapper.find('a[href="/funds"]').exists()).toBe(true)
  })

  it('没有 audit 功能项时「意图与审计」不显示，「操作历史」恒可见', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:adjuster' })
    const g = wrapper.find('[data-testid="nav-group-audit"]')
    expect(g.findAll('a')).toHaveLength(1)
    expect(g.find('a[href="/history"]').exists()).toBe(true)
    expect(g.find('a[href="/audit"]').exists()).toBe(false)
    expect(g.findAll('[aria-disabled="true"]')).toHaveLength(0)
  })
})

describe('导航折叠与记忆', () => {
  it('分组可收起，状态写入 localStorage 且重进后保持', async () => {
    const a = await mountApp('/', { token: 'mock:resumer' })
    const btn = a.wrapper.find('[data-testid="nav-group-trading"] button')
    expect(btn.attributes('aria-expanded')).toBe('true')
    await btn.trigger('click')
    expect(btn.attributes('aria-expanded')).toBe('false')
    expect(JSON.parse(localStorage.getItem(NAV_STORAGE_KEY) ?? '[]')).toEqual(['trading'])
    a.wrapper.unmount()
    const b = await mountApp('/', { token: 'mock:resumer' })
    expect(b.wrapper.find('[data-testid="nav-group-trading"] button').attributes('aria-expanded')).toBe('false')
    await b.wrapper.find('[data-testid="nav-group-trading"] button').trigger('click')
    expect(JSON.parse(localStorage.getItem(NAV_STORAGE_KEY) ?? 'x')).toEqual([])
  })

  it('localStorage 读写抛错时页面照常', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('denied')
    })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('denied')
    })
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    const btn = wrapper.find('[data-testid="nav-group-trading"] button')
    await btn.trigger('click')
    expect(btn.attributes('aria-expanded')).toBe('false')
  })

  it('损坏的存储值被忽略', async () => {
    localStorage.setItem(NAV_STORAGE_KEY, '{oops')
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="nav-group-trading"] button').attributes('aria-expanded')).toBe('true')
    localStorage.setItem(NAV_STORAGE_KEY, '{"a":1}')
    const b = await mountApp('/', { token: 'mock:resumer' })
    expect(b.wrapper.find('[data-testid="nav-group-trading"] button').attributes('aria-expanded')).toBe('true')
  })
})

describe('顶栏', () => {
  it('面包屑、命令面板、全局状态、观测站、操作员菜单', async () => {
    const { wrapper } = await mountApp('/market', { token: 'mock:resumer' })
    const bc = wrapper.find('nav[aria-label="位置"]')
    expect(bc.text()).toContain('交易与合约')
    expect(bc.text()).toContain('市场统计')
    expect(wrapper.find('[data-testid="command-palette-button"]').attributes('disabled')).toBeUndefined()
    await vi.waitFor(() => expect(wrapper.find('[data-testid="global-status"]').text()).toContain('风控组 2/2 就绪'))
    // 主题与语言不在顶栏本体里，收进头像菜单（顶栏只有主题一键切换按钮）
    expect(wrapper.find('[data-testid="theme-select"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="locale-select"]').exists()).toBe(false)

    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    const a = wrapper.find('[data-testid="observatory-link"]')
    expect(a.attributes('rel')).toContain('noopener')
    expect(a.attributes('target')).toBe('_blank')
    const m = wrapper.find('[data-testid="operator-menu"]')
    expect(m.text()).toContain('mock-resumer')
    expect(m.text()).toContain('resumer')
    expect(m.text()).toContain(`5 / ${PERMISSIONS.length}`)
    expect(m.text()).toContain('退出将结束当前会话')
  })

  it('搜索只列可访问页面，支持快捷键、取消与键盘跳转', async () => {
    const { wrapper, router } = await mountApp('/market', { token: 'mock:resumer' })
    try {
      const open = () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true }))
      open()
      await flushPromises()
      const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]')!
      expect(dialog().textContent).toContain('交易控制')
      expect(dialog().textContent).not.toContain('系统账户')
      dialog().dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      await flushPromises()
      expect(dialog()).toBeNull()
      expect(router.currentRoute.value.path).toBe('/market')
      await wrapper.get('[data-testid="command-palette-button"]').trigger('click')
      const field = dialog().querySelector('input')!
      field.value = 'trading'
      field.dispatchEvent(new Event('input', { bubbles: true }))
      await flushPromises()
      expect(dialog().querySelectorAll('[role="option"]')).toHaveLength(1)
      const composing = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, isComposing: true })
      field.dispatchEvent(composing)
      await flushPromises()
      expect(composing.defaultPrevented).toBe(false)
      expect(dialog()).not.toBeNull()
      expect(router.currentRoute.value.path).toBe('/market')
      field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
      await vi.waitFor(() => expect(router.currentRoute.value.path).toBe('/trading'))
    } finally {
      wrapper.unmount()
    }
  })

  it('总览的面包屑只有一级；菜单可用 Esc 与点外面关闭', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.findAll('nav[aria-label="位置"] li')).toHaveLength(1)
    const btn = wrapper.find('[data-testid="operator-menu-button"]')
    await btn.trigger('click')
    await wrapper.find('[data-testid="operator-menu"]').trigger('keydown', { key: 'Escape' })
    expect(wrapper.find('[data-testid="operator-menu"]').exists()).toBe(false)
    await btn.trigger('click')
    document.body.dispatchEvent(new Event('pointerdown', { bubbles: true }))
    await flushPromises()
    expect(wrapper.find('[data-testid="operator-menu"]').exists()).toBe(false)
    await btn.trigger('click')
    await wrapper.find('[data-testid="operator-menu"]').trigger('pointerdown')
    expect(wrapper.find('[data-testid="operator-menu"]').exists()).toBe(true)
  })

  it('来源受限的操作员显示标记', async () => {
    const api: AdminApi = {
      ...baseApi,
      whoami: async () => ({ operator: 'x', roles: ['r'], permissions: ['state.read'], source_restricted: true, features: [], source: 'file' as const }),
      state: async () => ({ audit_degraded: false, groups: [], pending: [] }),
    }
    const { wrapper } = await mountApp('/', { token: 't', api })
    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    expect(wrapper.find('[data-testid="operator-menu"]').text()).toContain('来源受限')
  })

  it('头像菜单里的主题三档：写 data-theme 并存 localStorage，aria-checked 跟随', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    await wrapper.find('[data-testid="theme-option-dark"]').trigger('click')
    expect(document.documentElement.dataset['theme']).toBe('dark')
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark')
    expect(wrapper.find('[data-testid="theme-option-dark"]').attributes('aria-checked')).toBe('true')
    expect(wrapper.find('[data-testid="theme-option-light"]').attributes('aria-checked')).toBe('false')
    await wrapper.find('[data-testid="theme-option-system"]').trigger('click')
    expect(document.documentElement.dataset['theme']).toBeUndefined()
  })

  it('顶栏主题按钮：浅↔深切换，aria-label 写明当前态，存储失败仍可用，窄屏也在', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    const btn = () => wrapper.find('[data-testid="theme-toggle"]')
    expect(btn().attributes('aria-label')).toBe('当前：浅色，点击切换') // jsdom 无 matchMedia：system 显示浅色
    await btn().trigger('click')
    expect(document.documentElement.dataset['theme']).toBe('dark')
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark')
    expect(btn().attributes('aria-label')).toBe('当前：深色，点击切换')
    expect(btn().find('svg').attributes('aria-hidden')).toBe('true')
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('denied')
    })
    await btn().trigger('click')
    expect(document.documentElement.dataset['theme']).toBe('light')
    expect(btn().attributes('aria-label')).toBe('当前：浅色，点击切换')
  })

  it('头像菜单里的语言：文案换成英文、html lang 变、选择存 localStorage', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(document.documentElement.lang).toBe('zh-CN')
    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    await wrapper.find('[data-testid="locale-option-en"]').trigger('click')
    expect(wrapper.text()).toContain('Trading & instruments')
    expect(document.documentElement.lang).toBe('en')
    expect(localStorage.getItem(LOCALE_STORAGE_KEY)).toBe('en')
    expect(wrapper.find('[data-testid="locale-option-en"]').attributes('aria-checked')).toBe('true')
    await wrapper.find('[data-testid="locale-option-zh-CN"]').trigger('click')
    expect(wrapper.text()).toContain('交易与合约')
  })

  it('语言存储不可用时照常切换', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('denied')
    })
    await wrapper.find('[data-testid="locale-option-en"]').trigger('click')
    expect(wrapper.text()).toContain('Overview')
  })

  it('打开头像菜单时焦点移进面板；主题与语言的 radiogroup 支持方向键并跟随焦点', async () => {
    setTheme('system')
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    await flushPromises()
    expect(document.activeElement).toBe(wrapper.find('[data-testid="operator-menu"]').element)
    // 只有选中项在 tab 顺序里
    expect(wrapper.find('[data-testid="theme-option-system"]').attributes('tabindex')).toBe('0')
    expect(wrapper.find('[data-testid="theme-option-dark"]').attributes('tabindex')).toBe('-1')
    await wrapper.find('[data-testid="theme-option-system"]').trigger('keydown', { key: 'ArrowRight' })
    await flushPromises()
    expect(document.documentElement.dataset['theme']).toBe('light')
    expect(document.activeElement).toBe(wrapper.find('[data-testid="theme-option-light"]').element)
    await wrapper.find('[data-testid="theme-option-light"]').trigger('keydown', { key: 'ArrowLeft' })
    await wrapper.find('[data-testid="theme-option-system"]').trigger('keydown', { key: 'ArrowLeft' }) // 循环到最后一项
    await flushPromises()
    expect(document.documentElement.dataset['theme']).toBe('dark')
    await wrapper.find('[data-testid="theme-option-dark"]').trigger('keydown', { key: 'a' }) // 无关键不动
    expect(document.documentElement.dataset['theme']).toBe('dark')
    await wrapper.find('[data-testid="locale-option-zh-CN"]').trigger('keydown', { key: 'ArrowDown' })
    await flushPromises()
    expect(document.documentElement.lang).toBe('en')
    expect(document.activeElement).toBe(wrapper.find('[data-testid="locale-option-en"]').element)
    await wrapper.find('[data-testid="locale-option-en"]').trigger('keydown', { key: 'ArrowUp' })
    expect(document.documentElement.lang).toBe('zh-CN')
  })

  it('Esc 关闭头像菜单后焦点回到头像按钮', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    const btn = wrapper.find('[data-testid="operator-menu-button"]')
    await btn.trigger('click')
    await wrapper.find('[data-testid="operator-menu"]').trigger('keydown', { key: 'Escape' })
    await flushPromises()
    expect(document.activeElement).toBe(btn.element)
  })
})

describe('侧栏图标与角标', () => {
  it('每个可见项都有图标，图标 aria-hidden，链接的可访问名称来自文字', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    const items = wrapper.findAll('[data-testid="side-nav"] .item')
    expect(items.length).toBeGreaterThan(0)
    expect(items.length).toBe(wrapper.findAll('[data-testid="side-nav"] a.item').length)
    for (const it of items) {
      const svg = it.find('svg')
      expect(svg.exists()).toBe(true)
      expect(svg.attributes('aria-hidden')).toBe('true')
      expect(it.text().length).toBeGreaterThan(0)
    }
  })

  it('有迟到时总览项带数字角标（读屏文字写明条数）；没有迟到不显示', async () => {
    const late = await mountApp('/forbidden', { token: 'mock:resumer', api: { ...baseApi, whoami: createMockApi(() => 'mock:resumer').whoami, state: async () => structuredClone(stateWithLate) } })
    await vi.waitFor(() => expect(late.wrapper.find('[data-testid="nav-late-badge"]').exists()).toBe(true))
    expect(late.wrapper.find('[data-testid="nav-late-badge"]').text()).toContain('1 条迟到')
    late.wrapper.unmount()
    const none = await mountApp('/forbidden', { token: 'mock:resumer' })
    await flushPromises()
    expect(none.wrapper.find('[data-testid="nav-late-badge"]').exists()).toBe(false)
  })

  it('失联时不显示角标（不拿旧数据说话）', async () => {
    let fail = false
    const api: AdminApi = {
      ...baseApi,
      whoami: createMockApi(() => 'mock:resumer').whoami,
      state: async () => {
        if (fail) throw new UnreachableError()
        return structuredClone(stateWithLate)
      },
    }
    const { wrapper } = await mountApp('/forbidden', { token: 'mock:resumer', api })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="nav-late-badge"]').exists()).toBe(true))
    fail = true
    await wrapper.find('[data-testid="global-status"]').trigger('click') // 进总览
    await vi.waitFor(() => expect(wrapper.find('[data-testid="overview-page"]').exists()).toBe(true))
    await wrapper.find('[data-testid="refresh-now"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="nav-late-badge"]').exists()).toBe(false))
  })

  it('总览分组没有折叠标题（单项分组）；其余分组有', async () => {
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="nav-group-overview"] button').exists()).toBe(false)
    expect(wrapper.find('[data-testid="nav-group-trading"] button').exists()).toBe(true)
  })
})

describe('会话结束回登录页', () => {
  it('点退出：回 /login，不带 next，状态清空', async () => {
    const { wrapper, router, session } = await mountApp('/market', { token: 'mock:resumer' })
    await wrapper.find('[data-testid="operator-menu-button"]').trigger('click')
    await wrapper.find('[data-testid="logout"]').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/login'))
    expect(session.loginName).toBeNull()
    expect(wrapper.find('[data-testid="app-shell"]').exists()).toBe(false)
  })

  it('空闲退出：回 /login?next=原路径，登录页提示已因空闲退出', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { wrapper, router, session } = await mountApp('/market', { token: 'mock:resumer' })
    vi.advanceTimersByTime(session.idleMs)
    vi.useRealTimers()
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    expect(router.currentRoute.value.query['next']).toBe('/market')
    expect(wrapper.find('[data-testid="idle-ended"]').text()).toContain('15')
  })

  it('请求回 2013：清会话回登录并提示', async () => {
    const { wrapper, router, session } = await mountApp('/market', { token: 'mock:resumer' })
    session.handleApiError(new ApiError({ status: 401, errCode: 2013, errMsg: 'x', retry: '', retryAfterMs: '0', requestId: '' }))
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    await flushPromises()
    expect(wrapper.find('[data-testid="auth-ended"]').exists()).toBe(true)
  })
})

describe('错误边界', () => {
  it('页面渲染错误只影响内容区，壳还在，可重试', async () => {
    let boom = true
    const Bad = defineComponent({
      render() {
        if (boom) throw new Error('render fail')
        return null
      },
    })
    const { wrapper, router } = await mountApp('/', { token: 'mock:resumer' })
    router.addRoute('shell', { path: 'boom', name: 'boom', component: Bad })
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    await router.push('/boom').catch(() => {})
    await flushPromises()
    expect(wrapper.find('[data-testid="app-shell"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="side-nav"]').exists()).toBe(true)
    expect(wrapper.find('[role="alert"]').text()).toContain('这一块出错了')
    boom = false
    await wrapper.find('[role="alert"] button').trigger('click')
    await flushPromises()
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
  })
})

describe('响应式', () => {
  function stubMedia(width: number) {
    vi.stubGlobal('matchMedia', (q: string) => {
      const min = +(/min-width:\s*(\d+)px/.exec(q)?.[1] ?? 0)
      return { matches: width >= min, addEventListener() {}, removeEventListener() {} }
    })
  }
  afterEach(() => vi.unstubAllGlobals())

  it('≥1280 常驻侧栏、无菜单按钮', async () => {
    stubMedia(1440)
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.find('aside [data-testid="side-nav"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="menu-toggle"]').exists()).toBe(false)
  })

  it('768–1279 侧栏可折叠，默认收起', async () => {
    stubMedia(1000)
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="side-nav"]').exists()).toBe(false)
    await wrapper.find('[data-testid="menu-toggle"]').trigger('click')
    expect(wrapper.find('[data-testid="side-nav"]').exists()).toBe(true)
    await wrapper.find('[data-testid="menu-toggle"]').trigger('click')
    expect(wrapper.find('[data-testid="side-nav"]').exists()).toBe(false)
  })

  it('<768 抽屉导航：点开、点链接后关闭、Esc 关闭', async () => {
    stubMedia(500)
    const { wrapper } = await mountApp('/', { token: 'mock:resumer' })
    expect(wrapper.find('[data-testid="nav-drawer"]').exists()).toBe(false)
    await wrapper.find('[data-testid="menu-toggle"]').trigger('click')
    expect(wrapper.find('[data-testid="nav-drawer"]').exists()).toBe(true)
    await wrapper.find('[data-testid="nav-drawer"] a[href="/market"]').trigger('click')
    await flushPromises()
    expect(wrapper.find('[data-testid="nav-drawer"]').exists()).toBe(false)
    await wrapper.find('[data-testid="menu-toggle"]').trigger('click')
    await wrapper.find('[data-testid="nav-drawer"]').trigger('keydown', { key: 'Escape' })
    expect(wrapper.find('[data-testid="nav-drawer"]').exists()).toBe(false)
    await wrapper.find('[data-testid="menu-toggle"]').trigger('click')
    await wrapper.find('[data-testid="nav-drawer-scrim"]').trigger('mousedown')
    expect(wrapper.find('[data-testid="nav-drawer"]').exists()).toBe(false)
  })
})
