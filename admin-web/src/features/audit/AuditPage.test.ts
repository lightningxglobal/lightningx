import { afterEach, describe, expect, it } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import { setApi } from '../../api/index.ts'
import { setIamApi } from '../../api/iam.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { createAppI18n } from '../../shared/i18n/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import AuditPage from './AuditPage.vue'
import { ApiError } from '../../api/client.ts'
import { createMockIamApi } from '../../api/mock/iam.ts'
import type { IamApi } from '../../api/iam.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
async function until(cond: () => boolean) {
  for (let i = 0; i < 60 && !cond(); i++) {
    await flushPromises()
    await new Promise((r) => setTimeout(r, 5))
  }
  await flushPromises()
}
const settled = (w: W) => !has(w, 'audit-loading')
afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
})

async function open(path: string, token: string, o: { scenario?: string; iam?: IamApi } = {}) {
  const m = await mountApp(path, { token, ...o })
  await until(() => settled(m.wrapper) && (has(m.wrapper, 'audit-table') || has(m.wrapper, 'audit-empty') || has(m.wrapper, 'audit-error') || has(m.wrapper, 'audit-forbidden')))
  return m
}
const rowCount = (w: W) => q(w, 'audit-table').findAll('tbody tr').length

describe('审计页：我的操作记录', () => {
  it('普通管理员：只有「我的操作记录」，只含本人的行；没有操作员列与操作员筛选；没有全部视图入口', async () => {
    const { wrapper: w, router } = await open('/history', 'mock:emergency-stopper')
    expect(router.currentRoute.value.name).toBe('history')
    expect(q(w, 'audit-title').text()).toBe('我的操作记录')
    expect(has(w, 'filter-operator')).toBe(false)
    expect(has(w, 'audit-switch')).toBe(false)
    expect(q(w, 'audit-table').text()).not.toContain('mock-account-admin')
    expect(q(w, 'audit-table').text()).not.toContain('操作员')
    expect(w.find('a[href="/audit"]').exists()).toBe(false)
    expect(w.find('a[href="/history"]').exists()).toBe(true)
  })

  it('普通管理员直接访问全部视图：进 forbidden', async () => {
    const { router } = await open('/audit', 'mock:emergency-stopper')
    expect(router.currentRoute.value.name).toBe('forbidden')
  })

  it('页头写明「审计记录不可删除」；页面上没有任何删除或编辑入口', async () => {
    const { wrapper: w } = await open('/audit', 'mock:super-admin')
    expect(q(w, 'audit-immutable').text()).toContain('审计记录不可删除')
    const labels = w.findAll('button, a[role="button"], [role="button"]').map((b) => b.text())
    for (const l of labels) expect(l, l).not.toMatch(/删除|编辑|修改|清除|delete|remove|edit|purge/i)
    expect(w.findAll('table button')).toHaveLength(0)
    expect(w.findAll('[data-testid*="delete"], [data-testid*="remove"], [data-testid*="edit"]')).toHaveLength(0)
  })
})

describe('审计页：全部审计记录', () => {
  it('持 audit.read：两个视图都可见、可互相切换；全部视图有操作员列与操作员筛选', async () => {
    const { wrapper: w, router } = await open('/audit', 'mock:auditor')
    expect(q(w, 'audit-title').text()).toBe('全部审计记录')
    expect(has(w, 'filter-operator')).toBe(true)
    expect(q(w, 'audit-table').text()).toContain('操作员')
    expect(q(w, 'audit-table').text()).toContain('mock-account-admin')
    await q(w, 'audit-switch').trigger('click')
    await until(() => router.currentRoute.value.name === 'history' && has(w, 'audit-table'))
    expect(q(w, 'audit-title').text()).toBe('我的操作记录')
    expect(has(w, 'filter-operator')).toBe(false)
  })

  it('每行有 时间、操作员、业务、操作、对象、引用、结果、请求 id；结果四种都有文字', async () => {
    const { wrapper: w } = await open('/audit', 'mock:super-admin')
    const head = q(w, 'audit-table').find('thead').text()
    for (const h of ['时间', '操作员', '业务', '操作', '对象', '引用', '结果', '请求 id']) expect(head).toContain(h)
    // 翻完全部页看全结果
    let guard = 0
    while (has(w, 'audit-load-more') && guard++ < 10) {
      await q(w, 'audit-load-more').trigger('click')
      await until(() => !q(w, 'audit-load-more').exists() || q(w, 'audit-load-more').attributes('disabled') === undefined)
    }
    const text = q(w, 'audit-table').text()
    for (const r of ['成功', '失败', '未知', '已发出未确认']) expect(text).toContain(r)
  })

  it('游标分页：先 25 条；有「还有更多」与「加载更多」；不显示总数；加载后追加且无重复；最后显示「没有更多了」', async () => {
    const { wrapper: w } = await open('/audit', 'mock:super-admin')
    expect(rowCount(w)).toBe(25)
    expect(q(w, 'audit-has-more').text()).toContain('还有更多')
    expect(w.text()).not.toMatch(/总数|共\s*\d+\s*条|total/i)
    await q(w, 'audit-load-more').trigger('click')
    await until(() => rowCount(w) > 25)
    expect(rowCount(w)).toBe(50)
    await q(w, 'audit-load-more').trigger('click')
    await until(() => has(w, 'audit-no-more'))
    expect(rowCount(w)).toBeGreaterThanOrEqual(60)
    expect(has(w, 'audit-load-more')).toBe(false)
    expect(q(w, 'audit-no-more').text()).toContain('没有更多了')
    const ids = w.findAll('tbody tr td:last-child code').map((c) => c.text())
    expect(new Set(ids).size).toBe(ids.length)
  })

  it('筛选：业务；操作员；两者叠加；重置回到全量', async () => {
    const { wrapper: w } = await open('/audit', 'mock:super-admin')
    await w.get('[data-testid="filter-business"] select').setValue('funds')
    await q(w, 'filter-apply').trigger('click')
    await until(() => settled(w))
    expect(rowCount(w)).toBeGreaterThan(0)
    expect(q(w, 'audit-table').findAll('tbody tr').every((r) => r.text().includes('资金与风控'))).toBe(true)
    const op = q(w, 'audit-table').findAll('tbody tr')[0]?.findAll('td')[1]?.text() ?? ''
    expect(op).toMatch(/^mock-/)
    await w.get('[data-testid="filter-operator"] input').setValue(op)
    await q(w, 'filter-apply').trigger('click')
    await until(() => settled(w))
    expect(rowCount(w)).toBeGreaterThan(0)
    expect(q(w, 'audit-table').findAll('tbody tr').every((r) => r.text().includes(op) && r.text().includes('资金与风控'))).toBe(true)
    await q(w, 'filter-reset').trigger('click')
    await until(() => rowCount(w) === 25)
    expect(rowCount(w)).toBe(25)
  })

  it('时间范围：起止经 ISO 字符串；开始晚于结束给出提示且不发请求；没有符合条件显示空态', async () => {
    const calls: string[] = []
    const base = createMockIamApi(() => 'mock:super-admin')
    const iam: IamApi = { ...base, auditRecords: async (qq, s) => (calls.push(JSON.stringify(qq)), base.auditRecords(qq, s)) }
    const { wrapper: w } = await open('/audit', 'mock:super-admin', { iam })
    const n = calls.length
    await w.get('[data-testid="filter-from"]').setValue('2026-11-22T10:00')
    await w.get('[data-testid="filter-to"]').setValue('2026-11-22T09:00')
    await q(w, 'filter-apply').trigger('click')
    await flushPromises()
    expect(q(w, 'filter-error').text()).toContain('不能晚于')
    expect(calls.length).toBe(n)
    // 2020 年没有记录
    await w.get('[data-testid="filter-from"]').setValue('2020-01-01T00:00')
    await w.get('[data-testid="filter-to"]').setValue('2020-02-01T00:00')
    await q(w, 'filter-apply').trigger('click')
    await until(() => has(w, 'audit-empty'))
    expect(has(w, 'audit-empty')).toBe(true)
    const sent = JSON.parse(calls.at(-1) as string) as { from: string; to: string }
    expect(sent.from).toMatch(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/)
    expect(sent.to > sent.from).toBe(true)
    expect(has(w, 'filter-error')).toBe(false)
  })
})

describe('审计页：页面自己也挡全部视图（不只靠路由守卫）', () => {
  it('没有 audit.read 直接渲染全部视图：只显示无权限，不读数据、不出现表格与筛选', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const session = useSessionStore()
    setApi(createMockApi(() => session.loginName))
    let reads = 0
    const base = createMockIamApi(() => session.loginName)
    setIamApi({ ...base, auditRecords: (qq, s) => (reads++, base.auditRecords(qq, s)) })
    await session.login('mock:emergency-stopper', 'demo-password')
    const router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/audit', name: 'audit', component: AuditPage }] })
    await router.push('/audit')
    const w = mount(AuditPage, { global: { plugins: [pinia, router, createAppI18n()] } })
    await flushPromises()
    expect(has(w, 'audit-forbidden')).toBe(true)
    expect(has(w, 'audit-table')).toBe(false)
    expect(has(w, 'audit-filters')).toBe(false)
    expect(reads).toBe(0)
  })
})

describe('审计页：会话中失去 audit.read', () => {
  it('全部视图不再显示数据（页面自己也挡，不只靠路由守卫）', async () => {
    const { wrapper: w, session } = await open('/audit', 'mock:super-admin')
    expect(has(w, 'audit-table')).toBe(true)
    const who = session.whoami
    if (!who) throw new Error('no whoami')
    session.whoami = { ...who, permissions: who.permissions.filter((p) => p !== 'audit.read'), features: who.features.map((f) => (f.id === 'audit' ? { ...f, tier: 'none' as const } : f)) }
    await until(() => !has(w, 'audit-table'))
    expect(has(w, 'audit-table')).toBe(false)
  })
})

describe('审计页：结果态', () => {
  it('场景 audit_degraded：显示降级提示，数据仍在', async () => {
    const { wrapper: w } = await open('/audit', 'mock:super-admin', { scenario: 'audit_degraded' })
    expect(q(w, 'audit-degraded').text()).toContain('审计降级')
    expect(has(w, 'audit-table')).toBe(true)
  })
  it('正常场景没有降级提示', async () => {
    const { wrapper: w } = await open('/audit', 'mock:super-admin')
    expect(has(w, 'audit-degraded')).toBe(false)
  })
  it('空：没有记录', async () => {
    const { wrapper: w } = await open('/history', 'mock:super-admin', { scenario: 'empty' })
    expect(has(w, 'audit-empty')).toBe(true)
  })
  it('错误：读取失败有重试', async () => {
    const { wrapper: w } = await open('/history', 'mock:super-admin', { scenario: 'down' })
    expect(has(w, 'audit-error')).toBe(true)
    expect(has(w, 'audit-table')).toBe(false)
    expect(has(w, 'audit-retry')).toBe(true)
  })
  it('加载：读取中显示骨架', async () => {
    const m = await mountApp('/history', { token: 'mock:super-admin', scenario: 'slow' })
    await flushPromises()
    expect(has(m.wrapper, 'audit-loading')).toBe(true)
  })
  it('后端回 2014：显示无权限（不是错误）', async () => {
    const base = createMockIamApi(() => 'mock:super-admin')
    const deny = (): Promise<never> => Promise.reject(new ApiError({ status: 403, errCode: 2014, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'r' }))
    const { wrapper: w } = await open('/history', 'mock:super-admin', { iam: { ...base, myHistory: deny } })
    expect(has(w, 'audit-forbidden')).toBe(true)
    expect(has(w, 'audit-error')).toBe(false)
  })
  it('加载更多失败：已有数据保留并提示', async () => {
    const base = createMockIamApi(() => 'mock:super-admin')
    let calls = 0
    const iam: IamApi = {
      ...base,
      auditRecords: (qq, s) => (++calls > 1 ? Promise.reject(new Error('boom')) : base.auditRecords(qq, s)),
    }
    const { wrapper: w } = await open('/audit', 'mock:super-admin', { iam })
    await q(w, 'audit-load-more').trigger('click')
    await until(() => has(w, 'audit-more-failed'))
    expect(rowCount(w)).toBe(25)
    expect(has(w, 'audit-load-more')).toBe(true)
  })
  it('筛选期间旧响应被丢弃（只认最后一次查询）', async () => {
    const base = createMockIamApi(() => 'mock:super-admin')
    const release: (() => void)[] = []
    const iam: IamApi = {
      ...base,
      auditRecords: (qq, s) =>
        qq.business === 'trade'
          ? new Promise((res) => release.push(() => res(base.auditRecords(qq, s))))
          : base.auditRecords(qq, s),
    }
    const { wrapper: w } = await open('/audit', 'mock:super-admin', { iam })
    await w.get('[data-testid="filter-business"] select').setValue('trade')
    await q(w, 'filter-apply').trigger('click')
    await w.get('[data-testid="filter-business"] select').setValue('iam')
    await q(w, 'filter-apply').trigger('click')
    await until(() => has(w, 'audit-table'))
    release.forEach((r) => r())
    await flushPromises()
    expect(q(w, 'audit-table').findAll('tbody tr').every((r) => r.text().includes('访问控制'))).toBe(true)
  })
})
