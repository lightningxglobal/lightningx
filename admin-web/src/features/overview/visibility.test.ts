import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { resetUnresolved } from '../danger/unresolved.ts'
import { stateOther, stateVisible } from '../../api/mock/fixtures.ts'
import { LOCALE_STORAGE_KEY } from '../../shared/i18n/index.ts'
import { createMockApi } from '../../api/mock/index.ts'
import type { StateResponse } from '../../api/types.ts'
import { baseApi, mountApp } from '../../test-utils.ts'

// 后端按调用者过滤 /state（⓪c）：非本人的开启人／停止人／引用号是哨兵 <other>，前端只做显示映射。
const OTHER_ZH = '其他管理员'
type W = VueWrapper
async function mountWithState(state: () => Promise<StateResponse>) {
  const m = await mountApp('/', { token: 'mock:resumer', api: { ...baseApi, whoami: createMockApi(() => 'mock:resumer').whoami, state } })
  await vi.waitFor(() => expect(q(m.wrapper, 'group-card-1').exists()).toBe(true))
  await flushPromises()
  return m
}
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function openOverview(scenario: string, token = 'mock:resumer') {
  history.replaceState({}, '', `/?scenario=${scenario}`)
  const m = await mountApp('/', { token })
  await vi.waitFor(() => expect(q(m.wrapper, 'group-card-1').exists()).toBe(true))
  await flushPromises()
  return m
}

describe('state-other：<other> 的呈现', () => {
  it('风控组卡：开启人、暂停状态的 by／ref 显示「其他管理员」，不出现原始 <other>', async () => {
    const { wrapper: w } = await openOverview('state-other')
    const card = q(w, 'group-card-1')
    expect(card.text()).not.toContain('<other>')
    expect(card.text()).toContain(`打开者${OTHER_ZH}`)
    const halt = q(w, 'halt-1')
    expect(halt.text()).not.toContain('<other>')
    expect(halt.text().split(OTHER_ZH).length - 1).toBe(2) // by + ref
    const marks = card.findAll('[data-other="true"]')
    expect(marks).toHaveLength(3)
    for (const m of marks) {
      expect(m.attributes('aria-label')).toBe(OTHER_ZH)
      expect(m.attributes('title')).toContain('后端按调用者过滤')
    }
  })

  it('不做链接、不做筛选、不与 whoami 比较：<other> 与「是不是我」无关', async () => {
    const { wrapper: w } = await openOverview('state-other')
    const card = q(w, 'group-card-1')
    expect(card.findAll('a, button, [role="link"], [role="button"]')).toHaveLength(0)
    for (const m of card.findAll('[data-other="true"]')) expect(m.element.closest('a,button')).toBeNull()
  })

  it('opened_by 等于 whoami 操作员名：原样显示、无「我」标记（前端不得判定是不是我）', async () => {
    const real = 'mock-resumer'
    const m = await mountWithState(async () => {
      const s = structuredClone(stateOther)
      const g = s.groups[0]
      if (g) g.opened_by = real
      return s
    })
    const dd = q(m.wrapper, 'group-card-1').findAll('dl dd').find((d) => d.text().includes(real))
    const txt = q(m.wrapper, 'group-card-1').text()
    expect(txt).toContain(real)
    expect(txt).not.toMatch(/（我）|\(me\)|\(you\)|您自己|本人/)
    expect(dd?.text()).toBe(real)
  })

  it('待办表：只含本人行；operator／ref 若是 <other> 同样映射', async () => {
    const { wrapper: w } = await openOverview('state-other')
    const tbl = q(w, 'pending-table')
    expect(tbl.text()).toContain('9000000000000000101')
    expect(tbl.text()).toContain('mock-emergency-stopper')
    expect(tbl.text()).not.toContain('<other>')
    const m2 = await mountWithState(async () => {
      const s = structuredClone(stateOther)
      s.pending = [{ ...(s.pending[0] as NonNullable<(typeof s.pending)[0]>), operator: '<other>', ref: '<other>' }]
      return s
    })
    await vi.waitFor(() => expect(q(m2.wrapper, 'pending-table').text()).toContain(OTHER_ZH))
    const t2 = q(m2.wrapper, 'pending-table')
    expect(t2.text()).not.toContain('<other>')
    expect(t2.findAll('[data-other="true"]').length).toBeGreaterThanOrEqual(2)
    expect(t2.findAll('a').length).toBe(0)
  })

  it('「待办意图」「迟到结果」卡片与顶栏状态条说明仅统计您可见的待办', async () => {
    const { wrapper: w } = await openOverview('state-other')
    expect(q(w, 'scope-pending').text()).toBe('仅统计您可见的待办')
    expect(q(w, 'scope-late').text()).toBe('仅统计您可见的待办')
    expect(q(w, 'global-status').attributes('title')).toContain('仅统计您可见的待办')
  })
})

describe('全局状态条迟到胶囊', () => {
  it('可见文本带范围「您可见」', async () => {
    const { wrapper: w } = await openOverview('late')
    expect(q(w, 'global-status').text()).toContain('1 条迟到（您可见）')
  })
})

describe('state-visible：持 pending.cancel 者看到他人待办行', () => {
  it('他人的 operator 名原样显示（不是 <other>），不做链接', async () => {
    expect(stateVisible.pending.map((p) => p.operator)).toContain('mock-other-admin')
    const { wrapper: w } = await openOverview('state-visible')
    const tbl = q(w, 'pending-table')
    expect(tbl.text()).toContain('mock-other-admin')
    expect(tbl.findAll('[data-other="true"]')).toHaveLength(0)
    expect(tbl.findAll('a')).toHaveLength(0)
    expect(q(w, 'kpi-pending').text()).toContain('2')
  })
})

describe('交易控制页与危险对话框的状态面板', () => {
  async function openTrading(scenario: string) {
    history.replaceState({}, '', `/?scenario=${scenario}`)
    const m = await mountApp('/trading', { token: 'mock:emergency-stopper' })
    await vi.waitFor(() => expect(q(m.wrapper, 'status-group-1').exists()).toBe(true))
    await flushPromises()
    return m
  }
  it('状态面板：暂停人显示「其他管理员」，待办数标明仅您可见', async () => {
    const { wrapper: w } = await openTrading('state-other')
    const g = q(w, 'status-group-1')
    expect(g.text()).not.toContain('<other>')
    expect(g.find('[data-field="halt-by"]').text()).toContain(OTHER_ZH)
    expect(g.find('[data-other="true"]').attributes('aria-label')).toBe(OTHER_ZH)
    expect(g.findAll('a,button')).toHaveLength(0)
    expect(q(w, 'status-pending').text()).toContain('您可见的待办意图 1 条')
  })
  it('危险操作对话框里的状态面板同样映射', async () => {
    const { wrapper: w } = await openTrading('state-other')
    await q(w, 'open-haltAll').trigger('click')
    const panel = q(w, 'danger-status')
    expect(panel.exists()).toBe(true)
    expect(panel.text()).toContain(OTHER_ZH)
    expect(panel.text()).not.toContain('<other>')
    expect(panel.find('[data-other="true"]').attributes('aria-label')).toBe(OTHER_ZH)
  })
  it('en：Another admin', async () => {
    localStorage.setItem(LOCALE_STORAGE_KEY, 'en')
    const { wrapper: w } = await openOverview('state-other')
    expect(q(w, 'group-card-1').text()).toContain('Another admin')
    expect(q(w, 'scope-pending').text()).toBe('Counts only the pending items visible to you')
  })
})
