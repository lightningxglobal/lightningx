import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { ApiError, ERR_FORBIDDEN } from '../../api/client.ts'
import type { IntentsResponse } from '../../api/generated/adminApi.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { mountApp } from '../../test-utils.ts'
import { stateWithPending } from '../../api/mock/fixtures.ts'
import { resetUnresolved, UNRESOLVED_KEY } from '../danger/unresolved.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const INTENT = '9000000000000000101'
const STOP = 'mock:emergency-stopper'
const STOP_AUDIT = 'mock:emergency-stopper,auditor'

afterEach(() => {
  document.body.innerHTML = ''
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

// mock 的场景在创建 api 时读一次，所以先设地址再造 api；自定义 api 在 patch 里覆盖个别方法。
async function open(token: string, scenario = 'pending', patch?: (base: AdminApi) => Partial<AdminApi>) {
  history.replaceState({}, '', `/?scenario=${scenario}`)
  const base = createMockApi(() => token)
  const m = await mountApp('/pending', { token, api: { ...base, ...(patch ? patch(base) : {}) } })
  // 页面组件是懒加载的：等它出现，再让首轮读取跑完。
  await vi.waitFor(() => expect(m.wrapper.find('[data-testid="pending-page"]').exists()).toBe(true))
  await flushPromises()
  return m
}
// 写场景下 state 默认是无待办的普通状态：这里让它带上固定的那条待办。
const withPending = (b: AdminApi): Partial<AdminApi> => ({ state: async () => structuredClone(stateWithPending), cancelPending: b.cancelPending })

async function cancelIt(w: W, id = INTENT) {
  await q(w, `cancel-${id}`).trigger('click')
  await flushPromises()
  const d = w.get('[data-testid="danger-dialog"]')
  await d.get('[data-testid="field-ref"] input').setValue('INC-42')
  await d.get('[data-testid="field-reason"] textarea').setValue('不再需要')
  await d.get('[data-testid="danger-confirm-input"] input').setValue(id)
  await d.get('[data-testid="danger-submit"]').trigger('click')
  await flushPromises()
  return d
}

describe('待办区', () => {
  it('列出可见待办：意图号、类型、对象、操作员、引用、状态、已持续；页头说明只显示可见部分', async () => {
    const { wrapper: w } = await open(STOP)
    await vi.waitFor(() => expect(q(w, 'pending-list').exists()).toBe(true))
    expect(q(w, 'pending-scope-note').text()).toContain('仅显示您可见的待办')
    const t = q(w, 'pending-list').text()
    for (const s of [INTENT, 'trading_halt', 'trading:platform', 'mock-emergency-stopper', 'INC-42', '待生效']) expect(t).toContain(s)
    expect(q(w, `age-${INTENT}`).text()).toMatch(/天|小时|分|秒/)
    expect(q(w, `cancel-${INTENT}`).exists()).toBe(true)
  })

  it('<other> 显示为「其他管理员」', async () => {
    const { wrapper: w } = await open(STOP, 'normal', (base) => ({ state: async () => ({ ...(await base.state()), pending: [{ intent_id: 'x-g1', group: '1', kind: 'mark', resource: 'mark:7', operator: '<other>', ref: '<other>', state: 'pending', attempts: '1', created_at: '2026-11-22T06:00:00.000Z' }] }) }))
    expect(q(w, 'pending-list').text()).toContain('其他管理员')
    expect(q(w, 'pending-list').text()).not.toContain('<other>')
  })

  it('没有待办：具名空态，并说明只代表可见部分', async () => {
    const { wrapper: w } = await open(STOP, 'normal')
    expect(q(w, 'pending-empty').text()).toContain('没有待办意图')
    expect(q(w, 'pending-empty').text()).toContain('您可见的部分')
  })

  it('后端不可达：具名错误与重试，不当作没有待办', async () => {
    const { wrapper: w } = await open(STOP, 'down')
    expect(q(w, 'pending-error').exists()).toBe(true)
    expect(q(w, 'pending-empty').exists()).toBe(false)
    expect(q(w, 'pending-retry').exists()).toBe(true)
  })

  it('pending.cancel 只读档：仍能看列表，没有取消按钮，有只读提示', async () => {
    const { wrapper: w } = await open(STOP, 'pending', (base) => ({ whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => (f.id === 'pending.cancel' ? { ...f, tier: 'read' as const } : f)) }) }))
    expect(q(w, 'pending-list').text()).toContain(INTENT)
    expect(w.findAll('[data-testid^="cancel-"]')).toHaveLength(0)
    expect(q(w, 'read-only-notice').exists()).toBe(true)
  })
})

describe('取消', () => {
  it('成功：结果呈现已取消，待办列表随之更新，意图区读到 cancelled', async () => {
    const { wrapper: w } = await open(STOP_AUDIT)
    expect(q(w, 'intents-table').text()).toContain('待生效')
    const d = await cancelIt(w)
    expect(d.get('[data-testid="outcome-headline"]').text()).toContain('已取消')
    expect(q(w, `cancel-${INTENT}`).exists()).toBe(false)
    expect(q(w, 'pending-empty').exists()).toBe(true)
    const row = w.findAll('[data-testid="intents-table"] tr').find((r) => r.text().includes(INTENT))
    expect(row?.text()).toContain('已取消')
  })

  it('已终态再取消（6006）：呈现失败、不假装成功，列表不被改动', async () => {
    const { wrapper: w } = await open(STOP, 'write-6006', withPending)
    await cancelIt(w)
    expect(q(w, 'danger-result').exists()).toBe(true)
    expect(q(w, 'danger-result').text()).not.toContain('已取消')
    expect(q(w, 'pending-list').text()).toContain(INTENT)
  })

  it('结果未知（后端不可达）：记入未决请求，不当成功也不当失败', async () => {
    const { wrapper: w } = await open(STOP, 'write-down', withPending)
    await cancelIt(w)
    expect(q(w, 'result-unreachable').text()).toContain('结果未知')
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toContain('cancelPending')
    expect(q(w, 'pending-list').text()).toContain(INTENT)
  })
})

describe('意图区', () => {
  it('没有 audit.read：只显示待办区和具名说明', async () => {
    const { wrapper: w } = await open(STOP)
    expect(q(w, 'intents-section').exists()).toBe(false)
    expect(q(w, 'intents-noperm').text()).toContain('audit.read')
  })

  it('有 audit.read：列出近期意图，按状态过滤', async () => {
    const { wrapper: w } = await open('mock:auditor')
    expect(q(w, 'intents-table').text()).toContain('adm-5a1c20-g1')
    expect(w.get('[data-testid="intents-filter-from"]').attributes('step')).toBe('0.001')
    expect(q(w, 'intents-filter-to').exists()).toBe(true)
    await w.get('[data-testid="intents-filter-state"] select').setValue('failed')
    await q(w, 'intents-apply').trigger('submit')
    await flushPromises()
    const t = q(w, 'intents-table').text()
    expect(t).toContain('adm-ad4f53-g1')
    expect(t).not.toContain('adm-5a1c20-g1')
  })

  it('sends local millisecond bounds as UTC and refuses a reversed range', async () => {
    const intents = vi.fn(async () => ({ audit_degraded: false, items: [], next_cursor: '' }))
    const { wrapper: w } = await open('mock:auditor', 'normal', () => ({ intents }))
    const from = '2026-11-22T10:00:00.125'
    await q(w, 'intents-filter-from').setValue(from)
    await q(w, 'intents-filter-to').setValue('2026-11-22T09:59:59.999')
    expect(q(w, 'intents-apply').attributes('disabled')).toBeDefined()
    await q(w, 'intents-filter-to').setValue(from)
    await q(w, 'intents-filters').trigger('submit')
    await flushPromises()
    expect(intents).toHaveBeenLastCalledWith({ from: new Date(from).toISOString(), to: new Date(from).toISOString(), limit: '25' }, expect.any(AbortSignal))
    await q(w, 'intents-reset').trigger('click')
    expect(intents).toHaveBeenLastCalledWith({ limit: '25' }, expect.any(AbortSignal))
  })

  it('游标分页：加载更多追加下一页，到头后不再显示按钮', async () => {
    const item = (id: string) => ({ intent_id: id, derived_request_id: 'adm-1', group: '1', kind: 'mark', resource: 'mark:1', operator: 'a', permission: 'mark.set', state: 'applied' as const, attempts: '1', last_error: '', uncertain: false, created_at: '2026-11-22T06:00:00.000Z', final_at: '2026-11-22T06:00:01.000Z', late: '', ref: 'R', reason: 'why', source: '10.0.0.1' })
    const intents = vi.fn(async (query?: { cursor?: string }): Promise<IntentsResponse> => (query?.cursor ? { audit_degraded: false, items: [item('p2-g1')], next_cursor: '' } : { audit_degraded: false, items: [item('p1-g1')], next_cursor: 'c1' }))
    const { wrapper: w } = await open('mock:auditor', 'normal', () => ({ intents }))
    expect(q(w, 'intents-table').text()).toContain('p1-g1')
    await q(w, 'intents-more').trigger('click')
    await flushPromises()
    expect(q(w, 'intents-table').text()).toContain('p2-g1')
    expect(q(w, 'intents-table').text()).toContain('p1-g1')
    expect(q(w, 'intents-more').exists()).toBe(false)
    expect(intents).toHaveBeenLastCalledWith(expect.objectContaining({ cursor: 'c1' }))
  })

  it('读口 2014：具名无权限；读口不可用：具名错误，待办区不受影响', async () => {
    const forbidden = new ApiError({ status: 403, errCode: ERR_FORBIDDEN, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: '0', requestId: 'r' })
    const a = await open('mock:auditor', 'pending', () => ({ intents: async () => { throw forbidden } }))
    expect(q(a.wrapper, 'intents-error').text()).toContain('无权读取意图')
    expect(q(a.wrapper, 'pending-list').text()).toContain(INTENT)
    document.body.innerHTML = ''
    const b = await open('mock:auditor', 'pending', () => ({ intents: async () => { throw new Error('boom') } }))
    expect(q(b.wrapper, 'intents-error').text()).toContain('取不到意图列表')
    expect(q(b.wrapper, 'pending-list').text()).toContain(INTENT)
  })

  it('空列表：说明可能从未到达或已过保留期', async () => {
    const { wrapper: w } = await open('mock:auditor', 'normal', () => ({ intents: async () => ({ audit_degraded: false, items: [], next_cursor: '' }) }))
    expect(q(w, 'intents-empty').text()).toContain('不可区分')
  })
})
